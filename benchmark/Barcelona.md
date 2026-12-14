# Nivora Engine 0.2 | Barcelona benchmark

**89,231,518 points across four full tiles** · 1,300.98 MB of LAZ · EPSG:25831 · December 14, 2026

Nivora converted the four tiles in **13.57 seconds**. Elapsed time changed by -63.6% relative to PotreeConverter and -86.0% relative to PDAL. Peak RSS changed by -46.4% relative to PotreeConverter.

PDAL is the direct comparison for COPC output. PotreeConverter produced its own uncompressed octree in this test.

| Converter and output | Elapsed (s) | Total CPU (s) | Peak RSS (MiB) | Output (MB) | Million points/s |
|---|---:|---:|---:|---:|---:|
| Nivora · COPC | 13.57 | 97.59 | 1,282.8 | 1,383.77 | 6.575 |
| PDAL · COPC | 96.68 | 147.16 | 2,068.8 | 1,501.25 | 0.923 |
| PotreeConverter · 2.0 | 37.33 | 220.38 | 2,393.2 | 3,837.79 | 2.390 |

## Elapsed time by tile

| LAZ | Points | Nivora (s) | PDAL (s) | PotreeConverter (s) |
|---|---:|---:|---:|---:|
| 430583.laz | 22,701,992 | 3.48 | 22.23 | 9.07 |
| 430584.laz | 22,377,481 | 3.36 | 25.86 | 9.10 |
| 431583.laz | 21,904,304 | 3.40 | 23.01 | 9.06 |
| 431584.laz | 22,247,741 | 3.34 | 25.58 | 10.09 |

## Changes since v0.1

In an earlier session, v0.1 took 56.30 seconds and reached 1,558.4 MiB on the same inputs. Relative to that baseline, elapsed time changed by -75.9% and peak RSS by -17.7%.

Total CPU time went from 86.23 to 97.59 seconds (+13.2%). This trade-off matters for services billed by CPU usage. Both versions compress in parallel. The v0.2 in-memory path also reads records in parallel and avoids expanding each point and staging it on disk before indexing.

## Peak memory and spatial validation

| Tile | Nivora (MiB) | PDAL (MiB) | Potree (MiB) | Matching records in query window |
|---|---:|---:|---:|---:|
| 430583.laz | 1,282.8 | 2,039.7 | 2,391.0 | 325,537 |
| 430584.laz | 1,255.8 | 2,060.8 | 2,393.2 | 278,817 |
| 431583.laz | 1,226.5 | 1,985.9 | 2,313.3 | 258,778 |
| 431584.laz | 1,249.5 | 2,068.8 | 2,357.2 | 262,664 |

## Validation

- The runner verified all four original files against their SHA-256 checksums. Each tool processed the full inputs without cropping, interpolation or rewriting.
- All twelve outputs matched the source point count, coordinate reference system and classification histogram. Nivora reads class 12 independently of the overlap bit.
- We read all eight COPC outputs with laspy and queried level zero with CopcReader. XYZ bounds matched. Byte sums matched for RGB, NIR, intensity and Distance after converting Distance to float64. Aggregate checks alone cannot establish point-by-point equality.
- For each Nivora COPC, we queried a 100 × 100 m window at the center of the tile. We sorted the full 42-byte records and compared them byte for byte with an independent scan of the original LAZ.
- For Potree, we checked metadata, record size and coverage of unique physical ranges in the hierarchy. We did not compare every attribute against the COPC files.
- A separate test used three synthetic clouds of 70,001 points each. All record bytes matched after sorting by X for point formats 6, 7 and 8.

## Test conditions and limitations

We used a MacBook Air M4 with 16 GiB of RAM, macOS arm64, a Rust release build, PDAL 2.10.0 and the [Mac-specific PotreeConverter build](../docs/guide.md#reference-environment). Each table includes one validated conversion per tool and tile. We ran tools sequentially and repeated the first Nivora tile with the final 100,000-record block size after a 500,000-record pilot. We did not control cache state or randomize run order. Background development activity may have affected timings.

Inputs came from the SSD. All tools wrote output and working files to the same 2.5 GiB RAM disk. Peak RSS is the largest child process resident set size, excluding the RAM disk and validator. Elapsed time includes process startup and writes through exit, without a forced fsync. CPU time sums user and system time across threads. Validation ran outside the timed interval. MB uses decimal units and MiB uses binary units.

These measurements cover local conversion. For server sizing, repeat the benchmark on Linux with a physical SSD, multiple runs and equal CPU and memory limits. Browser latency, cloud cost and visual quality were outside the scope of this test.

Data source — LiDAR Territorial v3r1 © ICGC 2021–2023, [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). See the [reproduction instructions](../docs/guide.md#reproduce-the-benchmark).
