# v0.8 partitioned conversion: design, measurements, limits

## Goal

Convert one very large LAZ into one COPC with a predictable memory
footprint, quickly, and survive being killed at any moment.

## How it works

The v0.7 compact route kept only point ordinals on scratch and decoded the
source again for every subtree. On the 337M-point mosaic that was 64 s of
an 81 s run. v0.8 trades scratch space for a single decode.

**First pass, route.** The reader decodes batches of 100,000-point blocks.
Each point gets a 63-bit lattice code (21 bits per axis), so its cell and
octant at any octree level are bit shifts. A routing tree of *slots* mirrors
the top of the octree. An inner slot applies the engine's sampling rule
(first point per cell of a 128³ grid, up to the node size) and passes the
rest to a child. A leaf slot is a partition: its records are appended to a
buffer and spilled to its own scratch file.

* *Density plan.* Before the pass, a thin evenly spaced sample of the input
  (at most about 2 million points) is decoded and sorted by Morton code.
  Slots predicted to exceed the partition budget start as inner slots, so
  most points are written to scratch once.
* *Adaptive partitioning.* A partition that still outgrows its budget is
  converted to an inner slot and its records are replayed into children.
* *Memory budget.* One buffer pool is shared by all partitions. When it is
  full the largest buffers are flushed first. Occupancy grids are sparse
  (16³ chunks of 8³ bits) and their bytes are taken out of the pool.
* *Pipeline and backpressure.* Decoding the next batch, compressing and
  writing the previous batch's blocks, and routing the current batch run
  concurrently. Each stage holds one batch, so a slow disk slows the reader
  instead of growing memory.
* *Scratch format.* Blocks of up to 131,072 records, transposed into byte
  planes, X/Y/Z delta coded, compressed with zstd level 1 and checksummed.

**Second pass, build.** Partitions are visited in the octree's pre-order.
Small neighbours are grouped up to the partition budget. A producer thread
loads and splits the next group while the current one is LAZ-encoded, and
the single writer appends chunks in deterministic order. Consumed scratch
files are deleted as the pass advances.

**Recovery.** `--resume` keeps scratch, a state file and `out.partial` in
`OUT.checkpoints`. A checkpoint flushes and fsyncs the data it refers to,
then replaces the state file atomically (write, fsync, rename). The state
carries a SHA-256 and the job signature. First-pass state holds the next
input block and every slot (counts, file lengths, grids); files are
truncated back to the recorded lengths on resume. Second-pass state holds
the committed partitions, the output position and the hierarchy so far;
the partial output is truncated to that position. Files that a checkpoint
makes obsolete are deleted only after the next state is durable.

Output is byte-identical to the memory, disk and compact routes.

## Measurements

MacBook Air M4 (10 cores, 16 GB), internal SSD, macOS, ten threads.
Wall time and peak RSS from `wait4` via `measure.py`. Single runs.
Inputs are single LAZ 1.4 files, point format 7, 36-byte records, built
with `cargo run --release --example mosaic` from the Anoeta survey.

| Input | Points | LAZ | v0.7 compact, `--ram-mib 1228` | v0.8 partition, `--ram-mib 1024` |
|---|---:|---:|---:|---:|
| Anoeta | 42.1M | 0.17 GB | 7.79 s, 771 MiB | 3.83 s, 546 MiB |
| Mosaic ×8 | 336.8M | 1.33 GB | 97.3 s, 989 MiB | 39.4 s, 745 MiB |
| Mosaic ×56 | 2,357.6M | 9.34 GB | 765.4 s, 1,177 MiB | 269.9 s, 856 MiB |

The two smaller rows were taken back to back after the long runs, with the
machine warm; on a cool machine the ×8 mosaic took 28.6 s on v0.8 and
80.7 s on v0.7. v0.7 on the ×56 mosaic spent 618.8 s of its 765.4 s
rebuilding subtrees from re-read source blocks. Raw results are the
`*.json` files in this folder.

Mosaic ×56 on v0.8: first pass 144.7 s, second pass 125.2 s, 3,385 slots
(913 inner), scratch peak 12.26 GB, 213M points (9%) replayed, output
10.47 GB with 73,964 nodes. An earlier build converted a ×48 mosaic
(2,020.8M points, 8.00 GB) in 225.5 s at 960 MiB.

Normalized SHA-256 (`normhash.py`), equal for v0.7 and v0.8:

* Anoeta `f8cbf5c2887c52763c062ee2afa7b14b72d99ab86d8ed0edb2b89131c2c3a1da`
* Mosaic ×8 `498faa827449f5b9d2f398e410b34b02e5b427fcd5d48abf4ae595aa482cf470`
* Mosaic ×56 `534637481397ea84749c626eab220bd96dfc867b71998ca909a02a4b332a99e4` (v0.7 run confirmed)

### Follow-up: idle time in the first pass

Per-thread sampling showed workers idle 30% of the first pass and 12% of
the second. Three changes, all with identical output:

* The reader moved to its own threads and its own pool: two lanes decode
  alternate batches, one block per worker. In a shared pool the long decode
  tasks left the router running on about one thread.
* Appends run in parallel, one task per partition. Only the first point of
  a block piece that reaches a free cell of an inner node takes the serial
  path (39% of points before, 5% after).
* The descent reuses the previous point's partition when the code bits
  that decided it are equal.

| Mosaic ×8, alternating runs with pauses | Before | After |
|---|---:|---:|
| Wall time, three runs each | 31.0, 35.5, 32.8 s | 28.0, 28.2, 29.6 s |
| Median | 32.8 s | 28.2 s (−14%) |
| First pass, median | 18.6 s | 15.2 s (−18%) |
| Peak RSS | 726 to 748 MiB | 729 to 748 MiB |

| Mosaic ×56, back to back | Before | After (two runs) |
|---|---:|---:|
| Wall time | 291.6 s | 297.3 s, 280.7 s |
| First pass | 170.7 s | 140.6 s, 125.2 s |
| Second pass | 120.9 s | 156.8 s, 155.5 s |
| Peak RSS | 811 MiB | 741 MiB, 776 MiB |

At the larger size the total did not improve: the first pass got faster and
the second pass, whose code did not change, got slower by about the same
amount. The slowdown did not reproduce on the ×8 mosaic, even with the
buffer pool shrunk to a sixth. The untested explanation is thermal: the
machine has no fan, and a busier first pass leaves less headroom for the
second. This needs a machine with stable cooling to settle. The 269.9 s
in the table above was measured earlier on a cooler machine with the
previous build.

**Interleaved arithmetic decoders: no gain.** Decoding two chunks in
lockstep, alternating points, in one thread reached 9.46M points/s against
9.42M sequentially (three rounds, 10M points, Anoeta). The per-point chains
are longer than the reorder window, and the separate layers of a point
already overlap. The experiment was removed.

### Interruption tests

All with `--resume --checkpoint-secs 3`, process ended with `kill -9`.

* Mosaic ×8, five kills in a row (8, 5, 4, 6 and 3 s into each attempt,
  covering both passes): final output identical.
* Mosaic ×8, kill at 22 s in the second pass: resumed run took 10.2 s,
  output identical.
* Mosaic ×8, one bit flipped in the state file after a kill: checksum
  failure detected, conversion restarted, output identical.
* Mosaic ×48, kill at 150 s in the second pass (default 15 s interval):
  resumed run took 92.8 s, output identical to the uninterrupted run.

`tests/partition.rs` checks route equality and a resumable run on a small
generated file with tiny budgets.

## Limits and what is estimated

* **No 80 GB LAZ was converted.** The machine had about 30 GB free; the job
  needs the input plus roughly 105 GB of scratch and a 90 GB output. The
  largest measured single file is 9.34 GB of LAZ (84.9 GB of decoded
  records).
* **Estimate for 80 GB of LAZ at this density (about 20 billion points):**
  35 to 40 minutes on this laptop, from 8.7M points/s on the largest run.
  Throughput fell from 11.8M to 8.7M points/s between 0.34 and 2.36
  billion points on a fanless machine, so the estimate may be optimistic.
  The 20 minute goal is not met here. Profiles show the first pass bound by
  LAZ decoding and the second by LAZ encoding across all cores, so the
  remaining gains are in the codec or in more cores, not in the routing.
* **Memory at that scale is also an estimate.** Pool, partition group and
  sample sizes are fixed. Per-slot metadata and sparse grids grow with the
  input: 30.5 MB of grids at 2.36 billion points, which suggests about
  260 MB at 20 billion; that amount is taken from the buffer pool, down to
  a quarter of the pool. The hierarchy and chunk table grow by about
  40 bytes per node.
* The mosaics repeat one survey. Other densities, extra bytes or poor
  spatial locality in the source will change scratch size and replay share.
* `fsync` is used, not `F_FULLFSYNC`: recovery covers process death, not
  sudden power loss on drives that ignore flushes.
* The input is fingerprinted by size, mtime and sampled content for
  `--resume`, not a full hash.
* The route supports at most 2^31 points per partition group and uses the
  same 128³ sampling rule and node size as the other routes.

## Reproduce

```sh
cargo build --release --locked --example mosaic
target/release/examples/mosaic anoeta.laz m56.laz 56 8
python3 benchmark/v08/measure.py v08 -- target/release/nivora convert m56.laz -o m56.copc.laz --ram-mib 1024 --wkt local.wkt
python3 benchmark/v08/normhash.py m56.copc.laz
```
