# Nivora 0.6 operator guide

Run on a 64-bit machine. One input per conversion, LAS/LAZ 1.4 formats 6–8, no waveform records. Supply verified WKT with `--wkt` if missing. The engine does not reproject. It carries WKT and supported Extra Bytes definitions, not arbitrary metadata. Keep the source immutable throughout each operation.

## Select a route

```sh
cargo build --release --locked
target/release/nivora convert input.laz -o result.copc.laz --ram-mib 1228 --plan
target/release/nivora convert input.laz -o result.copc.laz --ram-mib 1228
target/release/nivora convert input.laz -o compact.copc.laz --compact --resume
```

* Default memory route accepts up to 1,024 MiB of raw records and at most 4,294,967,295 points. Indices, node buffers and metadata are additional.
* Default overflow route writes whole records to anonymous files. Force it with `--packed-mib 0` without a RAM hint. This favors speed when storage is plentiful.
* `--compact` forces external partitions with compressed references. Use it when space is scarce and the LAZ supports fast seeking. Each child stores original point IDs in order. Subtract the previous ID plus one and encode the gap as a variable-length integer. Consecutive IDs cost one byte. A bounded window resolves IDs back to source blocks. This saves disk by spending CPU on additional decompression. Poor spatial locality can amplify reads.
* `--ram-mib N` is a planning hint of at least 512 MiB. It lowers the packed threshold and caps worker count using record width, node size and a fixed reserve. Inputs above that threshold use compact partitions. The hint is evaluated once. It does not sample OS pressure or enforce a hard RSS ceiling. `--threads N` limits the worker pool.

The reader waits for the current batch to be consumed before producing the next. External mode processes up to 16 blocks of 100,000 points at once, capped by worker count and a nominal 64 MiB input window, with a one-block minimum. Compression uses bounded reorder windows. A single writer commits nodes in deterministic order. Global counts and file offsets use 64 bits, local subtree indices use 32 bits. External modes use a 192 MiB raw subtree threshold, maximum 1,024-byte records and 64 MiB raw nodes. Metadata grows with chunks and nodes. Highly coincident points may hit the depth limit.

## Storage and recovery

Set `--spill-dir` to an existing writable directory to move partition files away from the destination volume. Scratch metrics report logical file bytes including parent/child overlap. They exclude input, output, checkpoints, filesystem allocation and OS caches. In compact mode 5.49 billion points would need at least roughly 5.49 GB of first-level references with default node size, before further partitioning. The final COPC still needs its own space. The CLI does not reserve disk space.

Enable `--resume` from the start and repeat the same command after interruption. Compact mode caches compressed nodes only. It rebuilds partitions and rereads source records. Other routes also cache decoded blocks. Completed results use a receipt with SHA-256 verification. Use `--reuse` to check a completed result without partial checkpoints. Keep the same input, route, build, CRS and node size. Keep checkpoint folders private. Do not mix v0.5 checkpoints with v0.6.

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
