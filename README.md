# Nivora Engine · v0.6 experimental

Local Rust conversion from LAS/LAZ 1.4 to one COPC. Compact mode stores compressed point references in temporary partitions and reopens source blocks as needed.

```sh
cargo build --release --locked
target/release/nivora convert input.laz -o result.copc.laz --ram-mib 1228 --plan
target/release/nivora convert input.laz -o result.copc.laz --compact --resume
```

[Route selection, storage and recovery](docs/guide.md) · [Measured results](benchmark/summary06.json)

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

## Barcelona stress test

An early v0.6 replay build processed **80.020 GB cumulatively in 12 min 36 s**, reaching **1,206.47 MiB peak worker RSS** on a MacBook Air M4. The driver launched 246 sequential workers using the four original ICGC tiles and changed the X offset between cycles. It counted 5,488,202,071 points and 85.112 GB of output without retaining payloads. Some compilation and regression tests overlapped this stress run.

This measures repeated in-memory jobs with warm input caches. It does not establish a time or memory guarantee for a single 80 GB tree or include storage throughput. The pilot binary predated compact mode. The release build was checked with a separate four-tile replay.

[Full replay log](benchmark/replay06.jsonl) · [Release build replay](benchmark/verify06.jsonl) · [Real compact conversions](benchmark/compact06.jsonl) · [Crash recovery](benchmark/interrupt06.json)

## Compact mode on the four original tiles

The packaged build converted 89,231,518 points in 58.86 s across four separate files, with 683.11 MiB peak process RSS. All four outputs matched the v0.5 SHA-256 after normalizing the generating software version. Each passed a laspy root query.

Peak logical scratch fell from a lower bound of 951.21 MB for raw partitions to 23.59 MB for compressed references, a reduction of at least 97.5% across the workload. This excludes the COPC and optional checkpoints. The trade-off was 4,816 additional block reads. Prefer memory mode for speed when a tile fits.

A separate test killed a compact conversion, damaged one checkpoint and resumed with a different thread count. The recovered COPC matched the clean file byte for byte.

## Barcelona benchmark · v0.6.0

**89,231,518 points in 9.825 seconds** (median) across four original ICGC tiles.

| Converter | Output format | Elapsed | Peak RSS | Output size |
|---|---|---:|---:|---:|
| **Nivora v0.6.0 · in-memory** | **COPC** | **9.825 s** | **1,201.13 MiB** | **1.38 GB** |
| PDAL 2.10 | COPC | 96.68 s | 2,069 MiB | 1.50 GB |
| PotreeConverter | Uncompressed Potree 2 | 37.33 s | 2,393 MiB | 3.84 GB |

MacBook Air M4 · 16 GiB RAM · SSD input · 2 GiB RAM disk output for Nivora · 10 threads for Nivora.

Nivora reports the median of [three consecutive batches](benchmark/batches06.jsonl) (9.609 s, 9.825 s, 10.840 s) and the highest process RSS across all 12 conversions. RSS excludes the RAM disk and OS file cache. The [test script](benchmark/batches06.py) verified the four final COPC files against the compact-mode SHA-256 hashes after timing.

PDAL and PotreeConverter figures come from [earlier single runs per tile](benchmark/Barcelona.md).
