# Nivora Engine · v0.6.1 experimental

Nivora is a local Rust CLI that converts each LAS/LAZ 1.4 input into a single COPC file for spatial queries and progressive 3D viewing. It supports point formats 6–8 without waveform records.

## Quick start

Build the CLI, preview the processing route, then run the conversion with the same memory hint.

```sh
cargo build --release --locked
target/release/nivora convert input.laz -o result.copc.laz --ram-mib 1228 --plan
target/release/nivora convert input.laz -o result.copc.laz --ram-mib 1228 --resume
```

The memory hint guides route selection and worker count. Actual peak RSS can exceed it. To resume an interrupted conversion, rerun the last command with the original input unchanged. If the file lacks a coordinate system, add `--wkt crs.wkt` to both commands. Nivora does not reproject coordinates.

[Route selection, storage and recovery](docs/guide.md) · [Performance report](benchmark/perf061/Report.md)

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
