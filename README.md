# Nivora Engine

**Convert one LAS/LAZ file of any size into one [COPC](https://copc.io) file, under a fixed RAM budget, with crash recovery and byte-identical output.**

Nivora is a local command-line converter written in Rust. It reads LAS/LAZ 1.4
(point formats 6–8, no waveform records) and writes a Cloud Optimized Point
Cloud for spatial queries and progressive 3D viewing. It does not reproject
coordinates.

> **Status:** v0.8.0, experimental. Interfaces and checkpoint formats may still change.

| | |
|---|---|
| **2.36 billion points** | one 9.34 GB LAZ to one COPC in 4 min 30 s, 856 MiB peak RSS |
| **21.7 billion points** | one 86 GB LAZ to a 97 GB COPC with 800,552 nodes |
| **12× faster than PDAL** | four Barcelona ICGC tiles: 8.1 s vs 96.7 s, with less memory |
| **`kill -9` safe** | resumes from the last checkpoint to the same bytes |

## Contents

- [Quick start](#quick-start)
- [How it works](#how-it-works)
- [Results](#results)
- [Crash recovery](#crash-recovery)
- [Benchmark on your own machine](#benchmark-on-your-own-machine)
- [Documentation](#documentation)
- [Release history](#release-history)

## Quick start

Build the CLI, preview the processing route, then run the conversion with the
same memory budget.

```sh
cargo build --release --locked
target/release/nivora convert input.laz -o result.copc.laz --ram-mib 1024 --plan
target/release/nivora convert input.laz -o result.copc.laz --ram-mib 1024 --resume
```

- `--ram-mib` is the memory budget the engine plans buffers, partitions and
  worker count around.
- `--resume` checkpoints progress; rerun the same command to continue after an
  interruption, with the input unchanged.
- `--wkt crs.wkt` supplies a coordinate system when the file has none.
- `--spill-dir DIR` puts scratch files on another drive;
  `--fast-spill-dir DIR --fast-spill-gib N` uses up to N GiB of a faster drive
  first.

Full usage:

```text
nivora convert INPUT.laz --output OUT.copc.laz [--wkt FILE] [--spill-dir DIR]
               [--fast-spill-dir DIR [--fast-spill-gib 8]] [--node-size 100000]
               [--packed-mib 1024] [--threads N] [--partition | --compact | --disk]
               [--ram-mib 1024] [--checkpoint-secs 15] [--resume | --reuse | --plan]
nivora replay  INPUT.laz [--wkt FILE] [--shift-x METRES] [--compact | --partition]
nivora bench   [INPUT.laz] [--size-gb N] [--ram-mib 1024] [--work DIR] [--wkt FILE]
               [--no-kill] [--no-untwine] [--yes]
```

## How it works

Nivora picks a route from the input size and the memory budget:

| Route | When | How |
|---|---|---|
| **Memory** | the records fit the budget | one in-memory octree, compressed in parallel |
| **Partition** (default for large inputs) | inputs above the budget, or `--partition` | two passes through compressed scratch, described below |
| **Compact** | `--compact`, when disk space is scarce | compressed point references, source blocks reread as needed |
| **Disk** | `--disk` | whole records on scratch, when storage is plentiful |

![Nivora Engine v0.8 partition route](docs/architecture.svg)

1. **Input.** The LAZ is decoded once, in parallel, one chunk per core. A thin
   sample of Morton codes predicts dense regions so that most points are
   written only once.
2. **Pass 1 · Route.** Every point goes to one partition of an adaptive
   octree. Inner nodes keep an occupancy grid that decides which points stay
   at the upper levels. Points wait in a RAM pool, and the largest buffers are
   written out first. A full partition becomes an inner node and replays its
   points into eight children. At the end, the partitions are sealed and the
   grids are dropped.
3. **Scratch.** Blocks are column-encoded (SIMD byte transpose, zigzag and
   deltas for GPS time and colour) and compressed with zstd level 3. They are
   appended to one sequential log of 256 MiB segments, written in 4 MiB
   blocks, with an extent index per partition. The log can fill a fast drive
   first and continue on a larger one.
4. **Pass 2 · Build.** Partitions are read back in depth-first tree order. A
   loader thread fetches groups of small neighbouring partitions in as few
   disk requests as possible, then each group is split into COPC nodes and
   encoded as LAZ chunks on every core.
5. **Output.** A single writer commits the chunks in tree order. Hierarchy
   entries go to an append-only log and the chunk table is written at the end.

Across every stage, the RAM governor keeps the pool under `--ram-mib`, and
checkpoints let `--resume` continue from either pass.

## Results

### Partitioned conversion · v0.8.0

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

[Design, measurements and limitations](benchmark/v08/README.md)

### First 80 GB run

A synthetic mosaic of 515 Anoeta copies (86 GB LAZ, 21.7 billion points)
became a 97 GB COPC with 800,552 nodes in 6 h 50 min on a MacBook Air M4,
with scratch on a USB hard disk and a 1,863 MiB peak RSS under
`--ram-mib 1024`. That run used a build from before the sequential scratch
log, the hierarchy entry log, dropped routing grids and the SIMD codec, so it
does not yet show the 1 GiB ceiling or the 20-minute goal on an SSD.

**Where the time goes.** On a hard disk the CPU sat about 96% idle: scratch
seeks are the limit. On an SSD the CPU is the limit, and about 80% of it is
LAZ arithmetic decoding and encoding. Since that run, dropping the routing
grids made the second-pass checkpoint 97% smaller on a real tile, gathered
reads removed 21% of scratch seeks, and the SIMD codec decodes scratch 63%
faster (1.6 to 2.6 GB/s), saving about 10% of total CPU on a four-tile ICGC
cloud. Outputs stayed byte-identical.

### Barcelona comparison · v0.6.1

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

### Memory-first comparison

The [memory-first comparison](benchmark/ram/README.md) runs Nivora, untwine
and PDAL under the same RAM ceiling.

## Crash recovery

With `--resume`, progress is checkpointed every 15 seconds
(`--checkpoint-secs`). After `kill -9` the same command continues from the
last checkpoint in either pass. Five consecutive kills on the 337M-point
input and a kill in the second pass of a 2.02 billion point input both
finished with byte-identical output. A damaged checkpoint is detected by its
checksum and the conversion restarts from the beginning.

## Benchmark on your own machine

`nivora bench tile.laz --size-gb 80 --ram-mib 1024` replicates a LAZ tile
into a large input, converts it under the memory ceiling, kills and resumes
the conversion, validates the COPC and writes `report.html`. A copy of the
program named `nivora-bench` (or `nivora-bench.exe`) does the same on a
double click. Prebuilt Windows, macOS and Linux archives come from the
[build workflow](.github/workflows/release.yml).

## Documentation

- [Operator guide](docs/guide.md): route selection, storage, recovery and reproduction
- [Benchmark kit](docs/bench.md)
- [v0.8 design, measurements and limitations](benchmark/v08/README.md)
- [RAM ceiling](benchmark/v08/ram-ceiling.md)
- [Performance report v0.6.1](benchmark/perf061/Report.md)

## Release history

<details>
<summary><b>v0.7.0 · Adaptive compact conversion</b></summary>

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
<summary><b>v0.6 · 80 GB cumulative replay</b></summary>

An early v0.6 replay build processed **80.020 GB cumulatively in 12 min 36 s**, reaching **1,206.47 MiB peak worker RSS** on a MacBook Air M4. The driver launched 246 sequential workers using the four original ICGC tiles and changed the X offset between cycles. It counted 5,488,202,071 points and 85.112 GB of output without retaining payloads. Some compilation and regression tests overlapped this stress run.

This measures repeated in-memory jobs with warm input caches. It does not establish a time or memory guarantee for a single 80 GB tree or include storage throughput. The pilot binary predated compact mode. The release build was checked with a separate four-tile replay.

[Full replay log](benchmark/replay06.jsonl) · [Release build replay](benchmark/verify06.jsonl) · [Real compact conversions](benchmark/compact06.jsonl) · [Crash recovery](benchmark/interrupt06.json)

</details>

<details>
<summary><b>v0.6 · Compact mode</b></summary>

Use `--compact` when temporary disk space is limited. The engine saves compressed point references and rereads source blocks as needed.

The packaged v0.6 build converted 89,231,518 points in 58.86 s across four separate files, with 683.11 MiB peak process RSS. All four outputs matched the v0.5 SHA-256 after normalizing the generating software version. Each passed a laspy root query.

Peak logical scratch fell from a lower bound of 951.21 MB for raw partitions to 23.59 MB for compressed references, a reduction of at least 97.5% across the workload. This excludes the COPC and optional checkpoints. The trade-off was 4,816 additional block reads. Prefer memory mode for speed when a tile fits.

A separate test killed a compact conversion, damaged one checkpoint and resumed with a different thread count. The recovered COPC matched the clean file byte for byte.

</details>
