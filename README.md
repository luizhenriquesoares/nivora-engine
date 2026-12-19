# Nivora Engine · v0.8.0 experimental

Nivora is a local Rust CLI that converts each LAS/LAZ 1.4 input into a single COPC file for spatial queries and progressive 3D viewing. It supports point formats 6–8 without waveform records.

## Quick start

Build the CLI, preview the processing route, then run the conversion with the same memory hint.

```sh
cargo build --release --locked
target/release/nivora convert input.laz -o result.copc.laz --ram-mib 1024 --plan
target/release/nivora convert input.laz -o result.copc.laz --ram-mib 1024 --resume
```

The memory hint guides route selection, buffer sizes and worker count. It is a budget the engine plans for, not an enforced ceiling. To resume an interrupted conversion, rerun the last command with the original input unchanged. If the file lacks a coordinate system, add `--wkt crs.wkt` to both commands. Nivora does not reproject coordinates.

[Route selection, storage and recovery](docs/guide.md) · [Performance report](benchmark/perf061/Report.md)

## Benchmark on your own machine

`nivora bench tile.laz --size-gb 80 --ram-mib 1024` replicates a LAZ tile
into a large input, converts it under the memory ceiling, kills and resumes
the conversion, validates the COPC and writes `report.html`. A copy of the
program named `nivora-bench` (or `nivora-bench.exe`) does the same on a
double click. Prebuilt Windows, macOS and Linux archives come from the
[build workflow](.github/workflows/release.yml). [Guide](docs/bench.md) ·
[Memory-first comparison with untwine and PDAL](benchmark/ram/README.md)

## Partitioned conversion · v0.8.0

Large inputs now take a new route: the source is decoded once, points are
routed into adaptive spatial partitions on scratch storage, and each
partition is then indexed and encoded in memory. It replaces the compact
route as the default whenever `--ram-mib` is set and the input does not fit
in memory. `--partition` forces it.

**2.36 billion points from one LAZ into one COPC in 4 min 30 s, with
856 MiB peak RSS.** The input was a single synthetic 9.34 GB LAZ built from
56 translated copies of the Anoeta survey (84.9 GB of decoded 36-byte
records). MacBook Air M4, ten threads, internal SSD, `--ram-mib 1024`.

| One LAZ to one COPC | v0.7.0 compact | v0.8.0 partition | v0.8 peak RSS |
|---|---:|---:|---:|
| Anoeta · 42.1M points · 0.17 GB LAZ | 7.79 s | 3.83 s | 546 MiB |
| Anoeta mosaic · 337M points · 1.33 GB LAZ | 97.3 s | 39.4 s | 745 MiB |
| Anoeta mosaic · 2,358M points · 9.34 GB LAZ | 765.4 s | 269.9 s | 856 MiB |

Single runs. v0.7 used `--ram-mib 1228`, its documented setting; v0.8 used
`--ram-mib 1024`. Every v0.8 output is byte-identical to the v0.7 output
after normalizing the LAS producer field.

**What was not measured.** No 80 GB LAZ was converted: the test machine had
about 30 GB of free storage. At the throughput of the largest run
(8.7 million points per second), a LAZ with 80 GB of compressed data at this
density, about 20 billion points, is *estimated* at 35 to 40 minutes on this
laptop, with roughly 105 GB of scratch and a 90 GB output. That is an
extrapolation, not a result, and it misses the 20 minute goal. The time is
bounded by LAZ decoding and encoding, which already use every core. Memory
stays inside the budget by design: buffers, partitions and the density
sample have fixed sizes, and only small per-partition metadata grows with
the input.

**Crash recovery.** With `--resume`, progress is checkpointed every
15 seconds (`--checkpoint-secs`). After `kill -9` the same command continues
from the last checkpoint in either pass. Five consecutive kills on the
337M-point input and a kill in the second pass of a 2.02 billion point
input both finished with byte-identical output. A damaged checkpoint is
detected by its checksum and the conversion restarts from the beginning.

[Design, measurements and limitations](benchmark/v08/README.md)

### How the partitioned route works

```mermaid
flowchart LR
  IN[(Input LAZ)] --> DEC

  subgraph P1[Pass 1 · read, route, store]
    DEC[Parallel LAZ decode<br/>one chunk per core] --> RT[Router<br/>adaptive octree of partitions<br/>occupancy grids on inner nodes]
    RT --> POOL[RAM pool<br/>one buffer per partition<br/>largest evicted first]
    RT -.->|partition full| SPLIT[Split into 8 children<br/>replay stored points]
    POOL --> COD[Column codec<br/>SIMD byte transpose · zigzag/delta · zstd 3]
    COD -.->|end of input| SEAL[Seal<br/>flush all · drop grids]
  end

  subgraph SC[Scratch]
    LOG[Sequential log<br/>256 MiB segments · 4 MiB writes]
    FAST[(Fast disk<br/>--fast-spill-dir up to --fast-spill-gib)]
    SLOW[(Large disk<br/>--spill-dir)]
    IDX[Extent index per partition<br/>disk · segment · offset · length]
    LOG --> FAST
    LOG --> SLOW
  end

  COD --> LOG
  COD --> IDX

  subgraph P2[Pass 2 · build the COPC in tree order]
    UNITS[Units in depth-first order<br/>small neighbours grouped] --> LOAD[Loader thread<br/>gathered reads for groups ≤ 16 MiB<br/>streamed reads otherwise]
    LOAD --> SPLIT2[Decode · split into nodes]
    SPLIT2 --> EMIT[Emitter<br/>LAZ chunk per node]
    EMIT --> HIER[Hierarchy entries<br/>append-only log · chunk table at the end]
  end

  IDX --> UNITS
  LOG --> LOAD
  EMIT --> OUT[(COPC<br/>4 MiB writes)]
  HIER --> OUT

  GOV[RAM governor<br/>--ram-mib] -.-> POOL
  CK[Checkpoints<br/>--resume · --checkpoint-secs] -.-> P1
  CK -.-> P2
```

- **Pass 1** decodes the input once. Every point goes to one partition of an
  adaptive octree; inner nodes keep an occupancy grid that decides which
  points stay at the upper levels. Points wait in a RAM pool and the largest
  buffers are written out first.
- **Scratch** is one append-only log of 256 MiB segments, written in 4 MiB
  blocks, plus an extent index per partition. Blocks are column-encoded
  (byte transpose with NEON or SSE2, zigzag and delta for GPS time and
  color) and compressed with zstd level 3. With `--fast-spill-dir` the log
  fills a fast drive up to `--fast-spill-gib`, keeping 4 GiB free, and
  continues on `--spill-dir`.
- **Sealing** writes what is left in RAM and drops the occupancy grids, which
  pass 2 does not need.
- **Pass 2** walks the partitions in depth-first tree order. A loader thread
  reads each group of small neighbouring partitions in as few disk requests
  as possible, decodes it and splits it into COPC nodes. The emitter encodes
  each node as a LAZ chunk and writes the COPC in order; hierarchy entries go
  to an append-only log and the chunk table is written at the end.
- **Across both passes** the RAM governor shrinks the pool to stay under
  `--ram-mib`, and checkpoints let `--resume` continue after a crash with
  byte-identical output.


## Adaptive compact conversion · v0.7.0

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

## Barcelona benchmark · v0.6.1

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

## Conversion pipeline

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

## 80 GB cumulative replay · v0.6

An early v0.6 replay build processed **80.020 GB cumulatively in 12 min 36 s**, reaching **1,206.47 MiB peak worker RSS** on a MacBook Air M4. The driver launched 246 sequential workers using the four original ICGC tiles and changed the X offset between cycles. It counted 5,488,202,071 points and 85.112 GB of output without retaining payloads. Some compilation and regression tests overlapped this stress run.

This measures repeated in-memory jobs with warm input caches. It does not establish a time or memory guarantee for a single 80 GB tree or include storage throughput. The pilot binary predated compact mode. The release build was checked with a separate four-tile replay.

[Full replay log](benchmark/replay06.jsonl) · [Release build replay](benchmark/verify06.jsonl) · [Real compact conversions](benchmark/compact06.jsonl) · [Crash recovery](benchmark/interrupt06.json)

## Compact mode · v0.6

Use `--compact` when temporary disk space is limited. The engine saves compressed point references and rereads source blocks as needed.

The packaged v0.6 build converted 89,231,518 points in 58.86 s across four separate files, with 683.11 MiB peak process RSS. All four outputs matched the v0.5 SHA-256 after normalizing the generating software version. Each passed a laspy root query.

Peak logical scratch fell from a lower bound of 951.21 MB for raw partitions to 23.59 MB for compressed references, a reduction of at least 97.5% across the workload. This excludes the COPC and optional checkpoints. The trade-off was 4,816 additional block reads. Prefer memory mode for speed when a tile fits.

A separate test killed a compact conversion, damaged one checkpoint and resumed with a different thread count. The recovered COPC matched the clean file byte for byte.
