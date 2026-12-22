# Nivora Engine

**Fast, memory-budgeted conversion of LAS/LAZ point clouds to COPC, on a laptop.**

Nivora is a Rust command-line tool that turns one LAS/LAZ 1.4 file into one
[Cloud Optimized Point Cloud](https://copc.io) (COPC) for spatial queries and
progressive 3D viewing. It converts inputs far larger than RAM under a memory
budget, survives `kill -9` without losing work, and writes byte-identical
output on every run.

> **Status:** v0.8.0, experimental. Point formats 6, 7 and 8 without waveform
> records. No reprojection.

![Nivora Engine v0.8: from LAZ to COPC](docs/architecture.svg)

## Contents

- [Highlights](#highlights)
- [Quick start](#quick-start)
- [Usage](#usage)
- [How it works](#how-it-works)
- [Performance](#performance)
- [Reliability](#reliability)
- [Limitations](#limitations)
- [Documentation](#documentation)
- [Earlier results](#earlier-results)
- [Data credits](#data-credits)

## Highlights

| | |
|---|---|
| **Real 80 GB** | 5.66 billion real ICGC points, 80.23 GB LAZ, into one COPC on a USB hard disk: 1 h 40 min at 640 MiB peak RSS, or 2 h 34 min at 257 MiB with a `kill -9` and resume on the way |
| **Scale** | 21.7 billion points, 86 GB LAZ, into one 97 GB COPC |
| **Speed** | 2.36 billion points in 4 min 30 s on a MacBook Air M4 |
| **Memory** | About 200 MiB peak RSS for 93 million real points with `--ram-mib 256`; 856 MiB for the 2.36 billion point run with `--ram-mib 1024` |
| **Recovery** | `--resume` continues after `kill -9` in either pass, with byte-identical output |
| **Determinism** | The same input and options give the same COPC, also after interruptions |
| **Portability** | One binary for macOS, Linux and Windows; NEON on ARM |

## Quick start

```sh
cargo build --release --locked

# Show the route the engine would take, then convert.
target/release/nivora convert input.laz -o result.copc.laz --ram-mib 1024 --plan
target/release/nivora convert input.laz -o result.copc.laz --ram-mib 1024 --resume
```

If the input has no coordinate system, add `--wkt crs.wkt` to both commands.
Use `--ram-mib 256` to keep memory low; see [low memory](#low-memory).
To resume an interrupted conversion, run the same command again with the
input unchanged. Prebuilt Windows, macOS and Linux archives come from the
[build workflow](.github/workflows/release.yml).

## Usage

```text
nivora convert INPUT.laz --output OUT.copc.laz [options]
nivora bench [INPUT.laz] [--size-gb N] [--ram-mib 1024] [--work DIR] [--no-kill] [--yes]
nivora replay INPUT.laz [--wkt FILE] [--shift-x METRES] [--compact | --partition]
```

| Option | Purpose |
|---|---|
| `--ram-mib N` | Memory budget (at least 128; `--compact` and `--disk` need 512). Picks the route and sizes buffers, partitions and workers. A planning budget, not an enforced ceiling. |
| `--resume` | Checkpoint progress and continue after an interruption. |
| `--checkpoint-secs N` | Seconds between checkpoints (default 15). |
| `--plan` | Print the chosen route and budgets, convert nothing. |
| `--reuse` | Verify a completed result instead of converting again. |
| `--wkt FILE` | Coordinate system for inputs that lack one. |
| `--spill-dir DIR` | Where scratch partitions go (default: next to the output). |
| `--fast-spill-dir DIR`, `--fast-spill-gib N` | Put up to N GiB (default 8) of scratch on a faster drive, keeping 4 GiB free there. |
| `--threads N` | Limit the worker pool. |
| `--node-size N` | Maximum points per COPC node (default 100,000). |
| `--partition`, `--compact`, `--disk` | Force a route instead of the automatic choice. |

### Routes

| Route | When | Trade-off |
|---|---|---|
| Memory | The input fits the budget | Fastest, no scratch |
| Partition (v0.8) | Default for large inputs with `--ram-mib` | Decodes once, about 1.1x to 1.8x the LAZ size in scratch, more at low budgets |
| Compact | `--compact`, little free disk | Smallest scratch, rereads the source |
| Disk | `--disk`, plenty of disk | Whole records on scratch files |

### Benchmark your own machine

`nivora bench tile.laz --size-gb 80 --ram-mib 1024` replicates a LAZ tile into
a large input, converts it under the memory budget, kills and resumes the
conversion, validates the COPC and writes `report.html`. A copy of the
program named `nivora-bench` (or `nivora-bench.exe`) does the same on a
double click. See the [benchmark guide](docs/bench.md).

## How it works

The partition route, used for inputs larger than memory, makes two passes.

1. **Input.** LAZ chunks are decoded in parallel, one per core, layer by layer.
2. **Pass 1, route.** Morton codes of a thin sample plan the octree. Every point
   is routed to one spatial partition; inner nodes keep occupancy grids. At the
   seal the grids are dropped and a checkpoint is written.
3. **Scratch.** Partition blocks are delta-coded (XYZ, GPS time, colour),
   transposed into byte planes in 16x16 NEON tiles, compressed with zstd and
   appended to a sequential log of 256 MiB segments, optionally split across
   two drives.
4. **Pass 2, build.** Partitions are read back in octree order, sampled into
   nodes of up to 100,000 points and encoded to LAZ, one node per core.
5. **Output.** A single writer commits nodes in order. The hierarchy is kept in
   an append-only entry log with a SHA-256 and streamed into the COPC at close.

Across every stage `--ram-mib` splits one budget between batches, partitions,
buffers and workers, and a rayon pool runs one block or node per core. The
occupancy grids of the octree grow with the cloud, but almost all of them are
idle at any time: idle grids move to the scratch log and come back on demand.
Budgets under 512 MiB also run fewer workers, because each one holds its own
buffers: with 256 MiB and PF8 points, four workers instead of the former seven.

```mermaid
flowchart LR
  subgraph IN[1. Input]
    A[/LAZ 1.4, PF6 to PF8/] --> B[Parallel decode<br/>one LAZ chunk per core, by layer]
    B --> H[Header and CRS<br/>bounds, scale, WKT]
  end
  subgraph P1[2. Pass 1: route]
    S[Density sample<br/>Morton codes of a thin sample plan the octree] --> R[Octree router<br/>every point to one partition, occupancy grids in inner nodes]
    R --> SE[Seal<br/>drop the grids, checkpoint]
  end
  subgraph SC[3. Scratch]
    C[Codec<br/>XYZ, GPS and colour deltas, 16x16 NEON transpose, zstd 3] --> L[Sequential log<br/>256 MiB segments, extents per partition]
    L --> D[(Two drives<br/>internal SSD up to N GiB, the rest on the scratch dir)]
  end
  subgraph P2[4. Pass 2: build]
    LO[Load partitions<br/>in octree order, gathered reads] --> N[Build nodes<br/>per-level sampling, up to 100k points]
    N --> E[Encode LAZ<br/>by layer, one node per core]
  end
  subgraph OUT[5. Output]
    W[Ordered COPC writer] --> HI[Hierarchy<br/>entry log with SHA-256, streamed chunk table]
    HI --> O[/out.copc.laz/]
  end
  B -- points --> S
  R -- blocks per partition --> C
  D -- read back --> LO
  E -- finished nodes --> W
```

<details>
<summary>All routes at a glance</summary>

```mermaid
flowchart LR
  A[LAS / LAZ] --> B[Parallel decode]
  B --> C{Route}
  C -->|Memory| D[In-memory octree]
  C -->|Disk| E[Packed records]
  C -->|Compact| F[Delta-coded indices]
  F --> G[Bounded source rereads]
  G --> H[Local subtrees]
  E --> H
  D --> I[Parallel compression]
  H --> I
  I --> J[Ordered COPC writer]
```
</details>

## Performance

### v0.8 partition route

MacBook Air M4, ten threads, internal SSD, `--ram-mib 1024`.

| One LAZ to one COPC | v0.7.0 compact | v0.8.0 partition | v0.8 peak RSS |
|---|---:|---:|---:|
| Anoeta · 42.1M points · 0.17 GB LAZ | 7.79 s | 3.83 s | 546 MiB |
| Anoeta mosaic · 337M points · 1.33 GB LAZ | 97.3 s | 39.4 s | 745 MiB |
| Anoeta mosaic · 2,358M points · 9.34 GB LAZ | 765.4 s | 269.9 s | 856 MiB |

Single runs. v0.7 used `--ram-mib 1228`, its documented setting; v0.8 used
`--ram-mib 1024`. Every v0.8 output is byte-identical to the v0.7 output
after normalizing the LAS producer field.

[Design, measurements and limitations](benchmark/v08/README.md)

### 80 GB of real data · ICGC Barcelona

276 adjacent LiDAR Territorial tiles of Barcelona, merged into one 80.23 GB
LAZ with 5,662,799,586 points (PF8, RGB and NIR), converted with
`nivora bench` and `--ram-mib 1024` on a MacBook Air M4 (16 GiB RAM, ten
threads). Input, scratch and output were all on one USB hard disk.

| | |
|---|---:|
| Conversion time | **1 h 40 min** (6,003 s) |
| Read / index / encode | 25 / 65 / 10 min |
| Throughput | 0.94 million points/s |
| Peak RSS | **640 MiB** |
| Peak scratch | 91.1 GB |
| Output | 85.7 GB COPC, 154,769 nodes |
| Validation | every point counted in the COPC |

This is the first 80 GB conversion inside the 1 GiB budget, without the
kill-and-resume step, on a build with dropped grids but without the NEON
codec. The time is bound by the hard disk; the same machine converts 8.7
million points/s from its internal SSD.

A second run with the NEON codec and EPSG:25831 WKT, on the same disk the
next hour, took **2 h 1 min (7,262 s)** at **623 MiB** peak RSS: read 38 min,
index 68 min, encode 15 min, with the same 91.1 GB of scratch and the same
154,769 nodes. Its read and encode stages ran about 50% slower, so the
difference reflects the hard disk, not the build: two runs on one USB disk
vary by at least 20%, and they do not compare codec versions. The COPC opens
in Nivora Studio.

### Low memory

**80 GB with `--ram-mib 256`.** The same Barcelona file, machine and USB hard
disk, killed once with `kill -9` after 30 minutes and resumed:

| | `--ram-mib 1024`, two runs | `--ram-mib 256`, killed and resumed |
|---|---:|---:|
| Peak RSS | 640 and 623 MiB | **257 MiB** before the kill, **254 MiB** after |
| Conversion time | 1 h 40 min and 2 h 01 min | 2 h 34 min (9,229 s) |
| Peak scratch | 91.1 GB | 126.1 GB |

Peak memory fell by about 60%, for more scratch and a longer run. The times are
not a clean comparison: the builds differ, one run includes the interruption,
and this disk alone varies by at least 20%. The run resumed at the block of the
last checkpoint, and its COPC has the same SHA-256 as the one from a
`--ram-mib 1024` run after normalizing the LAS producer field. It used commit
`eb6ecda`, with up to seven workers; the current four-worker setting has not
been run at 80 GB.

**93 million points, internal SSD.** Four ICGC tiles in one 1.36 GB LAZ,
`--threads 8`, on the same MacBook Air M4:

| Budget | Workers | Peak RSS | Time | Peak scratch | Runs |
|---|---:|---:|---:|---:|---:|
| `--ram-mib 512` | 8 | 323–335 MiB | 21.7–31.0 s | 1.85 GB | 6 |
| `--ram-mib 256`, before | 7 | 236–243 MiB | 23.6–30.4 s | 2.10 GB | 6 |
| `--ram-mib 256`, now | 4 | **199–204 MiB** | 31.1–32.4 s | 2.00 GB | 2 |
| `--ram-mib 128` | 3 | 125–129 MiB | 30.6–35.3 s | 2.40 GB | 2 |

All outputs whose hash was taken are identical after the same normalization.
The laptop was in use, partly on battery, so differences of a few seconds are
noise. At 512 MiB the previous build peaked lower, at 250–257 MiB, because it
ran five workers instead of eight; choose 256 when memory matters.

### First 80 GB conversion · synthetic

A synthetic mosaic of 515 Anoeta copies (86 GB LAZ, 21.7 billion points)
became a 97 GB COPC with 800,552 nodes in **6 h 50 min**, writing scratch to
a USB hard disk, with a **1,863 MiB** peak RSS under `--ram-mib 1024`. That run
used the build before the sequential scratch log, the entry log, dropped grids
and the NEON codec, and served as the baseline for them.

### Where the time goes

- **On a hard disk** the CPU sat about 96% idle: scratch I/O is the limit.
  The sequential log and the two-drive scratch target it.
- **On an SSD** the CPU is the limit. About 80% of it is LAZ arithmetic
  decoding and encoding, which is sequential bit by bit and already runs on
  every core.
- Dropping the routing grids at the seal made the second-pass checkpoint 97%
  smaller on a real tile. The NEON codec decodes scratch 63% faster
  (1.6 to 2.6 GB/s) and saves about 10% of total CPU on a 4-tile ICGC cloud.
  Gathered reads cut scratch seeks in the second pass by 21%.

## Reliability

With `--resume`, progress is checkpointed every 15 seconds
(`--checkpoint-secs`). After `kill -9` the same command continues from the last
checkpoint in either pass: the first pass from the last saved input block, the
second from the last committed partition. Five consecutive kills on a
337M-point input, a kill in the second pass of a 2.02 billion point input and
13 kills during a real ICGC tile all finished with byte-identical output. So
did one kill in the first pass of the real 80 GB conversion, a third of the way
through the input, apart from the producer field. A
damaged checkpoint is detected by its checksum and the conversion restarts.

## Limitations

- One input file per conversion; LAS/LAZ 1.4 point formats 6 to 8, no
  waveform records.
- No reprojection: the engine carries WKT and supported Extra Bytes, not
  arbitrary metadata.
- `--ram-mib` is a planning budget, not an enforced ceiling. The synthetic
  80 GB baseline run exceeded it (1,863 MiB against 1,024). The real 80 GB
  runs peaked at 640 MiB with a budget of 1,024 and at 257 MiB with 256.
- All 80 GB results ran on a USB hard disk. An 80 GB run on an SSD, and untwine
  or PDAL on the same input, are not yet measured.
- Do not mix checkpoints across minor versions (v0.7 with v0.8).

## Documentation

- [Operator guide: routes, storage and recovery](docs/guide.md)
- [Benchmark guide](docs/bench.md)
- [v0.8 design, measurements and limitations](benchmark/v08/README.md)
- [Memory-first comparison with untwine and PDAL](benchmark/ram/README.md)
- [Performance report](benchmark/perf061/Report.md)

## Earlier results

<details>
<summary><b>Adaptive compact conversion · v0.7.0</b></summary>

Compact mode now schedules adjacent octants together when their records and
source indices fit the subtree budget. This avoids decoding shared blocks
repeatedly. Use `--compact` to force this route for smaller inputs.

**337 million points in one COPC, with 1,044 MiB peak RSS.** The largest
single input was a synthetic 1.33 GB LAZ built from eight translated
copies of the Anoeta survey (12.13 GB of decoded records).

| Compact conversion | Previous build | v0.7.0 | v0.7 peak RSS |
|---|---:|---:|---:|
| Anoeta · 42.1M points | 6.26 s | 5.93 s | 811 MiB |
| Anoeta mosaic · 337M points | 104.50 s | 93.15 s | 1,044 MiB |
| Synthetic scattered tile · 4M points | 2.93 s | 0.95 s | 289 MiB |

Median wall times against commit `6e766c8`, ten threads, three pairs for
Anoeta and the scattered tile, two for the mosaic. Outputs matched after
normalizing the LAS producer field. The 1.2 GiB target held in these tests.
Grouping can increase memory use. Prefer automatic routing for small tiles.

**Continuous USB test.** Repeated synthetic tiles reached 80.08 GB in
9m 34s and 100.07 GB in 12m 08s with 341 MiB combined peak RSS.
Each tile produced an independent COPC on internal storage. Throughput
fell from 167.09 to 137.45 MB/s across sessions. These tiles used the
in-memory route. A single 100 GB input remains untested.

[Implementation and sources](benchmark/ooc/v07/design.md) · [Measurements and limitations](benchmark/ooc/v07/README.md)
</details>

<details>
<summary><b>Barcelona benchmark · v0.6.1</b></summary>

**89,231,518 points in 8.121 seconds** across four ICGC tiles, or **10.99 million points/s**. Each batch converted the files sequentially into four COPC outputs. Median conversion time fell 6.56% against v0.4.1 in the same session.

| Converter | Output format | Elapsed | Peak RSS | Output size |
|---|---|---:|---:|---:|
| **Nivora v0.6.1 · in-memory** | **COPC** | **8.121 s** | **1,170.23 MiB** | **1.38 GB** |
| Nivora v0.4.1 · in-memory | COPC | 8.690 s | 1,199.78 MiB | 1.38 GB |
| PDAL 2.10 | COPC | 96.68 s | 2,069 MiB | 1.50 GB |
| PotreeConverter | Uncompressed Potree 2 | 37.33 s | 2,393 MiB | 3.84 GB |

**Controlled comparison.** Both Nivora versions used four batches on a MacBook Air M4 with 16 GiB RAM, 10 threads, warm SSD input and a 4 GiB RAM disk for output. The table shows median batch time and highest process RSS, excluding the RAM disk and file cache. All 32 outputs matched the reference SHA-256 after normalizing the producer field.

The benchmark used native builds with profile-guided optimization (PGO). The v0.6.1 training tile was also in the test set. The standard release build above does not enable PGO.

**Historical results.** The original v0.4.1 median was **9.109 s** across three batches. The table uses the **8.690 s** retest for a same-session comparison. PDAL and PotreeConverter timings come from earlier single runs per tile. PDAL wrote COPC. PotreeConverter wrote an uncompressed Potree 2 octree, so its time and size reflect a different output format.

[Benchmark method](benchmark/perf061/Report.md) · [Raw timings](benchmark/perf061/awake.jsonl) · [Median calculations](benchmark/perf061/summary.json) · [PDAL and PotreeConverter runs](benchmark/Barcelona.md)
</details>

<details>
<summary><b>80 GB cumulative replay · v0.6</b></summary>

An early v0.6 replay build processed **80.020 GB cumulatively in 12 min 36 s**, reaching **1,206.47 MiB peak worker RSS** on a MacBook Air M4. The driver launched 246 sequential workers using the four original ICGC tiles and changed the X offset between cycles. It counted 5,488,202,071 points and 85.112 GB of output without retaining payloads. Some compilation and regression tests overlapped this stress run.

This measures repeated in-memory jobs with warm input caches. It does not establish a time or memory guarantee for a single 80 GB tree or include storage throughput. The pilot binary predated compact mode. The release build was checked with a separate four-tile replay.

[Full replay log](benchmark/replay06.jsonl) · [Release build replay](benchmark/verify06.jsonl) · [Real compact conversions](benchmark/compact06.jsonl) · [Crash recovery](benchmark/interrupt06.json)
</details>

<details>
<summary><b>Compact mode · v0.6</b></summary>

Use `--compact` when temporary disk space is limited. The engine saves compressed point references and rereads source blocks as needed.

The packaged v0.6 build converted 89,231,518 points in 58.86 s across four separate files, with 683.11 MiB peak process RSS. All four outputs matched the v0.5 SHA-256 after normalizing the generating software version. Each passed a laspy root query.

Peak logical scratch fell from a lower bound of 951.21 MB for raw partitions to 23.59 MB for compressed references, a reduction of at least 97.5% across the workload. This excludes the COPC and optional checkpoints. The trade-off was 4,816 additional block reads. Prefer memory mode for speed when a tile fits.

A separate test killed a compact conversion, damaged one checkpoint and resumed with a different thread count. The recovered COPC matched the clean file byte for byte.
</details>

## Data credits

- Anoeta survey: SUM4Re project, CC BY 4.0,
  [doi:10.5281/zenodo.23808860](https://doi.org/10.5281/zenodo.23808860).
  The large inputs above are translated copies of it.
- Barcelona tiles: LiDAR Territorial, © ICGC, CC BY 4.0.
