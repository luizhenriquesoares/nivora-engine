# Nivora Engine 0.3.0 · User guide

[Back to the project](../README.md)

## Quick start

Build the prototype with a Rust toolchain that supports the 2024 edition. We tested it on macOS arm64. PDAL and PotreeConverter are only needed for the comparative benchmark.

```sh
cargo build --release --locked
cargo test --release --locked
target/release/nivora convert /data/430583.laz \
  --wkt benchmark/25831.wkt \
  --output 430583.copc.laz
```

**Check the coordinate reference system before converting.** The example uses ETRS89 / UTM zone 31N (EPSG:25831) for the Barcelona tiles. Nivora preserves coordinates without reprojection. Embedded WKT takes precedence. If the file contains only GeoTIFF keys, supply the matching WKT with `--wkt`. The CLI performs a basic syntax check.

Choose a new output path ending in `.copc.laz`. Nivora will refuse to overwrite an existing file.

## Planning and retries

```sh
target/release/nivora convert input.laz -o tile.copc.laz --plan
target/release/nivora convert input.laz -o tile.copc.laz --reuse
```

Use the same WKT and conversion options in both commands. The flags are mutually exclusive.

- `--plan` reads metadata and prints JSON without creating output files. The reported record bytes exclude indexes, worker buffers and temporary space. This is a route estimate, not a full data validation or a disk reservation.
- Use `--reuse` from the first conversion. It takes an advisory lock at `<output>.lock` and creates `<output>.nivora.json` with SHA-256 digests of the input, effective WKT and output. The receipt also identifies the engine version, node size and processing path. Keep both files beside the COPC. A leftover lock file is normal. The OS releases its lock when the process exits.
- An identical retry reads and hashes both files, checks the output header and skips conversion. Worker count and temporary paths may differ. A competing local job using the same flag fails while the lock is held. Different output paths are independent.
- Use immutable inputs and a trusted local filesystem. Hashing adds full-file reads. The COPC and receipt are published separately. A crash between those writes can leave an output without a receipt. On missing or mismatched metadata, preserve the existing files and use a new destination. Use `--resume` from the start to keep partial work.

Run `python benchmark/retries.py` with the benchmark dependencies to test both processing paths.

## Resume an interrupted job

```sh
target/release/nivora convert /data/430583.laz --wkt benchmark/25831.wkt -o tile.copc.laz --resume
```

Use `--resume` on **the first run and every retry**. Repeat the command after a process crash. It includes `--reuse` and creates `tile.copc.laz.checkpoints/` beside the destination. With no flags the CLI still performs a single conversion. The plan flag is a separate dry run.

| Stage | What survives interruption |
|---|---|
| Input | Both paths reuse verified blocks of decoded point records. |
| Index | Both paths rebuild the spatial index. |
| Compression | The in-memory path reuses verified compressed nodes in tree order. The disk-backed writer repeats compression. |
| Publication | If a process stops after publishing the COPC but before publishing its receipt, the retry checks the pending receipt, output digest and header before restoring the receipt. |

The engine checks a manifest against the input SHA-256, effective WKT hash, version, route and node size. It refuses incompatible retries. Changing thread count is allowed. Each block and node has its own checksum bound to its job and index. Workers sync temporary files before renaming them. Missing or damaged entries are recomputed. On success, the engine removes its checkpoints and retains the receipt and lock file.

**Storage and scope.** Use immutable inputs and a trusted local volume. Reserve room beside the output for the full uncompressed records, compressed nodes and a temporary COPC. Disk mode needs additional scratch capacity. The checkpoint directory contains source data. Keep it private. After a hard kill, orphaned scratch files may need manual cleanup. A damaged manifest requires a fresh destination. Recovery covers process interruption. Power loss, network filesystems and distributed locks have not been tested.

See the [Barcelona recovery tests](../benchmark/Recovery.md) for reproduction steps.

## Architecture

The CLI reads the header and selects a processing path based on the uncompressed record size and point count. Both paths write a temporary COPC file in the destination directory.

```mermaid
flowchart TD
    input[("LAS or LAZ 1.4<br/>Point formats 6, 7, 8")] --> cli["nivora convert<br/>Check format, WKT and output path"]
    cli --> fit{"Records fit the budget<br/>and point count fits in 32 bits?"}
    fit -->|Yes| read
    fit -->|No| stream

    subgraph fast["In memory · fast.rs"]
        read["Parallel reads with Rayon<br/>100,000 points per block"]
        read --> tree["Octree of 32-bit indices<br/>Sample each level of detail"]
        tree --> encode["Compress nodes in parallel<br/>Write in tree order"]
    end

    subgraph disk["Disk-backed · copc-writer"]
        stream["Sequential reads<br/>65,536 points per batch"]
        stream --> spill[("Temporary indices and<br/>memory-mapped records")]
        spill --> writer["Build the octree<br/>Compress and write COPC"]
    end

    encode --> tmp[("Temporary COPC file")]
    writer --> tmp
    tmp --> check{"Point count matches and<br/>COPC Info record exists?"}
    check -->|Yes| output[("Final .copc.laz file<br/>No overwrite")]
    check -->|No| fail["Return an error and discard the temporary file"]

    classDef io fill:#102a43,stroke:#486581,color:#ffffff
    classDef compute fill:#d9f5ef,stroke:#087f72,color:#073d38
    classDef decision fill:#fff1d6,stroke:#b76500,color:#653400
    classDef error fill:#fee2e2,stroke:#be3636,color:#781616
    class input,tmp,output io
    class read,tree,encode compute
    class fit,check decision
    class fail error
```

| Module | Responsibility |
|---|---|
| [src/main.rs](../src/main.rs) | Parses arguments, selects the processing path, handles disk-backed conversion and checks the temporary file before publishing it. |
| [src/fast.rs](../src/fast.rs) | Reads blocks in parallel, partitions point indices and writes compressed nodes, the chunk table and the COPC hierarchy. |
| [benchmark/validate.py](../benchmark/validate.py) | Runs additional checks outside the CLI, including a byte-for-byte comparison of a spatial query against the original Barcelona LAZ. |

## Memory and parallelism

| Option | Default | Effect |
|---|---|---|
| `--packed-mib` | 1,024 MiB | Budget for uncompressed point records. Set it to 0 to force the disk-backed path. |
| `--threads` | Rayon default | Sets the number of worker threads. |
| `--node-size` | 100,000 | Target maximum points per node. Smaller values produce more nodes. |
| `--spill-dir` | Output directory | Places temporary point records on the specified volume during disk-backed conversion. |

The memory estimate is **point count × uncompressed record length**. Indices, buffers and worker threads consume additional memory. Peak resident memory can exceed the budget on either path.

The in-memory path keeps packed LAS records and partitions their indices. A grid of 128 cells per axis selects representative points. Workers feed up to 2,048 records at a time to each compressor. The writer emits nodes in tree order regardless of thread scheduling. This path uses a single hierarchy page and rejects subdivisions beyond level 30.

For disk-backed conversion, allow space in `TMPDIR` for indices and on the destination volume for the output. An abrupt shutdown can leave temporary files behind. Check free space before retrying.

**Data preservation.** Check input XYZ bounds before conversion. Nivora reads classification and the overlap flag separately and preserves standard Extra Bytes descriptors. Keep the original file for archival use, as custom metadata, dates and individual VLRs or EVLRs may change.

## Barcelona benchmark

[Results and methodology](../benchmark/Barcelona.md) · [CSV](../benchmark/runs.csv) · [Raw measurements](../benchmark/runs.jsonl) · [Input checksums](../benchmark/originals.json)

The benchmark uses four full LiDAR Territorial v3r1 tiles © ICGC 2021–2023 under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). The repository excludes the original clouds and converted files. Replace `ID` in the following URL with `430583`, `430584`, `431583` or `431584` and save each file as `ID.laz`.

```text
https://datacloud.icgc.cat/datacloud/lidar-territorial/laz_unzip/full10km4358/lidar-territorial-v3r1-full1kmID-2021-2023.laz
```

### Reference environment

- **PDAL 2.10.0** used the conda-forge osx-arm64 package `libpdal-core-2.10.0-h0a9ed1f_0`, GDAL 3.12.2 and PROJ 9.8.1 from Rasterio 1.5.2, geotiff 1.7.4 and libxml2-16. The benchmark requires `readers.las` and `writers.copc`.
- **PotreeConverter** used [commit db42c63](https://github.com/potree/PotreeConverter/commit/db42c63da3d3f4c620e4c110479076b39536175e) with uncompressed Potree 2.0 output. The [Mac-specific patch](../benchmark/mac.patch) removes TBB, makes some calls sequential, uses mmap and fseeko, replaces internal telemetry and disables the internal memory monitor. PotreeConverter's own workers remain active. The patch contains hardware constants specific to this Mac. The benchmark measures resource use through the operating system.

### Reproduce the benchmark

Start from the repository root after building the release binary. Install Python 3.12, PDAL and PotreeConverter. Adjust the paths below and set `PROJ_DATA` and `GDAL_DATA` if required. To match the original setup, point `TMPDIR` at an empty RAM disk. Keep Python assertions enabled for validation.

```sh
python3.12 -m venv .venv
.venv/bin/python -m pip install -r benchmark/requirements.txt
.venv/bin/python benchmark/smoke.py
mkdir new-run
cd new-run
export TMPDIR=/path/to/scratch
../.venv/bin/python ../benchmark/bench.py /data /path/to/pdal /path/to/PotreeConverter
../.venv/bin/python ../benchmark/report.py
```

The runner checks input hashes, rotates tool order by tile and runs one conversion at a time. Set `TOOLS` to a space-separated subset of `Nivora PDAL Potree` to filter runs. The report requires all twelve results. The runner discards converted files after validation and skips completed pairs on restart. Use a fresh directory after changing inputs, settings or binaries.

The published [run log](../benchmark/runs.jsonl) records execution order. We repeated tile 430583 with 100,000 records per block after a [500,000-record pilot](../benchmark/pilot.json). The totals exclude the pilot. [Historical v0.1 results](../benchmark/v01.jsonl) provide the comparison baseline. The report generator includes notes specific to this session. Update those notes when reporting a different environment.
