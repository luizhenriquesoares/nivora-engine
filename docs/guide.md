# Nivora 0.8 operator guide

Run on a 64-bit machine. One input per conversion, LAS/LAZ 1.4 formats 6–8, no waveform records. Supply verified WKT with `--wkt` if missing. The engine does not reproject. It carries WKT and supported Extra Bytes definitions, not arbitrary metadata. Keep the source immutable throughout each operation.

## Select a route

```sh
cargo build --release --locked
target/release/nivora convert input.laz -o result.copc.laz --ram-mib 1228 --plan
target/release/nivora convert input.laz -o result.copc.laz --ram-mib 1228
target/release/nivora convert input.laz -o compact.copc.laz --compact --resume
```

* Default memory route accepts up to 1,024 MiB of raw records and at most 4,294,967,295 points. Indices, node buffers and metadata are additional.
* Default overflow route writes whole records to anonymous files. Force it with `--disk`, including when using a RAM hint. Do not combine it with `--compact`. This favors speed when storage is plentiful.
* `--compact` forces external partitions with compressed references. Use it when space is scarce and the LAZ supports fast seeking. Each child stores original point IDs in order. Subtract the previous ID plus one and encode the gap as a variable-length integer. Consecutive IDs cost one byte. A bounded window resolves IDs back to source blocks. This saves disk by spending CPU on additional decompression. Poor spatial locality can amplify reads.
* `--partition` forces the v0.8 partitioned route. It decodes the source once and spills full records, compressed, into adaptive spatial partitions, then builds each partition in memory. It is the fastest external route and needs scratch space of about 1.3 times the LAZ size (5.2 bytes per point for the test data). A thin sample of the input predicts dense regions so that most points are written once; about 9% were rewritten in the largest test.
* `--ram-mib N` is a planning hint of at least 128 MiB (512 for `--compact` and `--disk`). It lowers the packed threshold and caps worker count using record width, node size and a fixed reserve. It also sizes the partition route: after a reserve of half the ceiling (300 MiB at most), 30% of the rest is the shared write buffer pool and 28% bounds the points of one partition group. Scratch block size, read-back batches and decode-ahead follow from the pool, and the workers must fit in a quarter of the ceiling (up to four may use half of it): four at 256 MiB and eight at 512 MiB for 36-byte records. Occupancy grids that no point visited for eight batches move to the scratch log, so lower ceilings write more scratch. Inputs above the packed threshold use the partition route unless `--compact` or `--disk` is set. The hint is evaluated once. It does not sample OS pressure or enforce a hard RSS ceiling. `--threads N` limits the worker pool.

The reader waits for the current batch to be consumed before producing the next. External mode processes up to 16 blocks of 100,000 points at once, capped by worker count and a nominal 64 MiB input window, with a one-block minimum. Compression uses bounded reorder windows. A single writer commits nodes in deterministic order. Global counts and file offsets use 64 bits, local subtree indices use 32 bits. External modes select a raw subtree threshold of 96–480 MiB based on the RAM hint (480 MiB for 1228 with standard records and default node size). Widths above 64 bytes or node limits above 100,000 cap it at 192 MiB. Maximum record width is 1,024 bytes and raw nodes are limited to 64 MiB. Metadata grows with chunks and nodes. Highly coincident points may hit the depth limit.

## Storage and recovery

Set `--spill-dir` to an existing writable directory to move partition files away from the destination volume. Scratch metrics report logical file bytes including parent/child overlap. They exclude input, output, checkpoints, filesystem allocation and OS caches. In compact mode 5.49 billion points would need at least roughly 5.49 GB of first-level references with default node size, before further partitioning. The final COPC still needs its own space. The CLI does not reserve disk space.

Enable `--resume` from the start and repeat the same command after interruption. The partition route keeps its partitions, a checksummed state file and the partial output in `OUT.checkpoints` (partitions go to `--spill-dir` when set). It saves a consistent state every `--checkpoint-secs` (default 15) and resumes inside either pass: the first pass continues from the last saved input block, the second from the last committed partition. The input is identified by size, modification time and sampled content rather than a full hash. A state file that fails its checksum is discarded and the conversion starts over. Do not mix v0.7 checkpoints with v0.8. Compact mode caches compressed nodes only. It rebuilds partitions and rereads source records. Other routes also cache decoded blocks. Completed results use a receipt with SHA-256 verification. Use `--reuse` to check a completed result without partial checkpoints. Keep the same input, route, build, CRS and node size. Keep checkpoint folders private. Do not mix v0.5 checkpoints with v0.6.

## Reproduce the experiments

Set TILES to the directory containing the four original files listed in benchmark/originals.json. Use Python 3.12 with benchmark/requirements.txt and fresh log destinations. The benchmark drivers require Unix. The recorded benchmarks used macOS arm64.

```sh
cargo test --release --locked
cargo build --release --locked
python3 benchmark/smoke.py
python3 benchmark/layers04.py
python3 benchmark/retries.py
python3 benchmark/plan06.py "$TILES"
python3 benchmark/interrupt06.py "$TILES"
python3 benchmark/replay06.py "$TILES" /tmp/nivora-replay.jsonl
python3 benchmark/compact06.py "$TILES" /tmp/nivora-compact.jsonl
```

The replay driver verifies four input hashes before timing and repeats whole files until cumulative compressed bytes reach 80 decimal GB. Pass a third argument to set a different byte target. Each worker decodes, indexes and compresses a single tile, with a synthetic 4 km X translation per four-tile cycle via the LAS offset and bounds. A seekable counting sink handles header rewrites without persisting payloads. The driver starts a fresh process for each tile, with ten threads. This workload does not test a single global tree, long-lived allocator growth, physical 80 GB reads, upload, or final SSD writes. The OS may cache the same four inputs.

The compact test writes one real COPC at a time and removes it after verification. It compares all bytes to the v0.5 reference SHA-256 after normalizing the generating software version. It also checks the header point count and queries the root via laspy. The raw reference is the first partition alone, excluding deeper levels, so the reported scratch saving is conservative. Earlier documents and benchmark scripts are historical.

## External processing changes since ac9edfe

The compact path can route two octree levels during one initial decode. This avoids rereading the parent references for each root octant. Only the root can activate this optimization. It requires a record budget of at least 192 MiB per subtree, more than eight subtree capacities in the input, and at most 6 MiB of record and ordinal buffers per child. A child buffers its initial records until it exceeds the leaf limit. Only then can it resolve collisions. This preserves first-in-cell order and original point IDs. Standard 50,000-point layered chunks for PF6–8 without extra bytes and PF8 with four extra bytes share a file-wide seek index. Other layouts use the generic reader.

Run compact mode first on large LAZ with spatially ordered points. For shuffled sources, compare the cost of rereads with the storage required for a disk partition run on a representative sample. In disk mode, scratch can exceed the full uncompressed record size during parent and child overlap. Checkpoints cost additional space. For compact mode allow for overlapping ordinal runs, the final COPC, and any checkpoint cache. Do not estimate free space solely from the compressed input size.

See [controlled local runs](../benchmark/ooc/README.md) for reproduction and limits.

### Continuous segment conversion (macOS and Linux, Python 3.11+)

Build the release binary, then pipe one complete LAS/LAZ path per line to
the driver. Paths containing spaces are supported. Use a new directory on a
filesystem supporting hard links for retained output.

```sh
printf '%s\n' /data/tiles/*.laz | python3 segment.py /data/run-01 --engine target/release/nivora --threads 10
```

The driver waits for each Rust converter to exit before consuming the next
path. This bounds concurrent conversions to one, isolates allocators and
allows a producer to feed a pipe without buffering the project in memory.
Each segment has its own CRS, bounds, COPC hierarchy and point count.
It does not split a single LAZ or produce a globally indexed mosaic.
Publish inputs only after closing them. Supply --wkt FILE for missing CRS
only if it applies to every such segment.

Each published file is numbered in input order. The manifest.jsonl receipt
contains the source path, byte counts, SHA-256, elapsed times and process
RSS in bytes. The worker checks COPC info and count before publication.
On failure the driver stops. Keep previous files, inspect any unlogged
output after interruption and feed remaining inputs to a new directory.
The manifest is flushed per line but is not a crash-durable transaction.

The converter receives --ram-mib 1228 as a planning hint. After each job,
the driver checks the sum of peak worker and driver RSS against 1.2 GiB.
This is a post-run guard, not an OS allocation limit. Reduce input tile
sizes or thread count if the workload requires it. Storage must accommodate
the retained files plus temporary scratch for the active job.

Only for stress testing, --benchmark-discard recycles each temporary COPC
after hashing it. This mode retains receipts only. Keep the original LAZ.
