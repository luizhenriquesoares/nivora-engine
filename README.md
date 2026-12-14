# Nivora Engine

A local Rust CLI that converts LAS/LAZ 1.4 files into a single COPC file for spatial queries and progressive 3D viewing.

**v0.3.0** · [Resume interrupted jobs](docs/guide.md#resume-an-interrupted-job) · [4 of 4 Barcelona tiles recovered with identical SHA-256](benchmark/Recovery.md)

## Barcelona benchmark · v0.2

**89,231,518 points in 13.57 seconds** across four original ICGC tiles.

| Converter | Output format | Elapsed | Peak RSS | Output size |
|---|---|---:|---:|---:|
| **Nivora v0.2** | **COPC** | **13.57 s** | **1,283 MiB** | **1.38 GB** |
| PDAL 2.10 | COPC | 96.68 s | 2,069 MiB | 1.50 GB |
| PotreeConverter | Uncompressed Potree 2 | 37.33 s | 2,393 MiB | 3.84 GB |

MacBook Air M4 · 16 GiB RAM · SSD input · RAM disk output · One run per tile and tool.

[Validation and methodology](benchmark/Barcelona.md) · [Raw results](benchmark/runs.csv)

## Architecture

![Local conversion from LAS or LAZ through parallel or disk-backed processing to a checked COPC file](docs/architecture.svg)

## Quick start

```sh
cargo build --release --locked
target/release/nivora convert input.laz -o output.copc.laz --resume
```

Run the same command again after an interruption. Supports point formats 6–8. If the input lacks embedded WKT, pass `--wkt crs.wkt` for its coordinate system.

[CLI options and memory usage](docs/guide.md#memory-and-parallelism) · [Reproduce the benchmark](docs/guide.md#reproduce-the-benchmark)
