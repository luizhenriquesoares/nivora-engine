# Nivora Engine

A local Rust CLI that converts LAS/LAZ 1.4 files into a single COPC file for spatial queries and progressive 3D viewing.

**v0.3.0** · [Resume interrupted jobs](docs/guide.md#resume-an-interrupted-job) · [4 of 4 Barcelona tiles recovered with identical SHA-256](benchmark/Recovery.md)

## Barcelona continuous benchmark · v0.4.1 · 14 Dec 2026

The experimental v0.4.1 build is separate from the v0.3.0 source on this branch.

**89,231,518 points in 9.109 s** (median across three consecutive batches). Each batch converted four original ICGC tiles sequentially. All three finished under 10 s, and all 12 processes stayed below 1.2 GiB peak RSS.

| Batch | Elapsed | Peak process RSS |
|---|---:|---:|
| 1 | 9.109 s | 1,197.27 MiB |
| 2 | 9.507 s | 1,183.95 MiB |
| 3 | 8.975 s | 1,199.72 MiB |

MacBook Air M4 · 10 threads · warm SSD input · 2 GiB RAM disk output. macOS reported battery power at 95% throughout. RSS excludes the RAM disk and OS file cache.

Timing included process startup and file writes, with no scheduled pauses or hashing between conversions. After timing, all four final COPC files matched their reference SHA-256 digests. An [earlier low-battery run](benchmark/barcelona-2026-12-14/back_to_back041.jsonl) took 15.89–16.13 s per batch.

[Report](benchmark/barcelona-2026-12-14/Report.md) · [Raw timings](benchmark/barcelona-2026-12-14/batches.jsonl) · [Power log](benchmark/barcelona-2026-12-14/power.jsonl) · [Test harness](benchmark/barcelona-2026-12-14/measure.py)

## Barcelona benchmark · v0.4.1

**89,231,518 points in 9.109 seconds** across four original ICGC tiles.

| Converter | Output format | Elapsed | Peak RSS | Output size |
|---|---|---:|---:|---:|
| **Nivora v0.4.1** | **COPC** | **9.109 s** | **1,199.72 MiB** | **1.38 GB** |
| PDAL 2.10 | COPC | 96.68 s | 2,069 MiB | 1.50 GB |
| PotreeConverter | Uncompressed Potree 2 | 37.33 s | 2,393 MiB | 3.84 GB |

MacBook Air M4 · 16 GiB RAM · SSD input · RAM disk output · Ten threads for Nivora.

Nivora reports the median time and highest peak RSS across [three consecutive batches](benchmark/barcelona-2026-12-14/Report.md). PDAL and PotreeConverter figures come from [earlier single runs per tile](benchmark/Barcelona.md).

## Architecture

![Local conversion from LAS or LAZ through parallel or disk-backed processing to a checked COPC file](docs/architecture.svg)

## Quick start

```sh
cargo build --release --locked
target/release/nivora convert input.laz -o output.copc.laz --resume
```

Run the same command again after an interruption. Supports point formats 6–8. If the input lacks embedded WKT, pass `--wkt crs.wkt` for its coordinate system.

[CLI options and memory usage](docs/guide.md#memory-and-parallelism) · [Reproduce the benchmark](docs/guide.md#reproduce-the-benchmark)
