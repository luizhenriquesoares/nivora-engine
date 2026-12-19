# Memory first: Nivora, untwine and PDAL · 2026-12-18

People who convert large point clouds report that RAM, not time, is what
breaks real projects. This benchmark therefore records, for every converter,
peak resident memory, peak disk use (temporary files plus output) and time,
and checks every output.

## Setup

* MacBook Air M4, 10 cores, 16 GiB RAM, internal SSD, macOS. About 23 GB of
  free disk at the start, which matters for untwine (below).
* Nivora 0.8.0 with the `--ram-mib` ceiling (`claude/ram-ceiling`, 0d7a5f5),
  automatic route (partition), `--spill-dir` on the same SSD.
* untwine and PDAL 2.7.2 (`writers.copc`) from conda-forge, default settings.
* Inputs: the Anoeta terrestrial survey (42.1M points, 0.17 GB LAZ, LAS 1.4
  PF7) and a synthetic mosaic of eight translated copies of it (337M points,
  1.33 GB LAZ). No PNOA data yet.
* Three runs per converter and ceiling, one PDAL run. Peak RSS is
  `ru_maxrss` from `wait4`. Disk is sampled every 0.25 s. Runs were
  sequential with nothing else heavy on the machine.
* Checks: point count with `pdal info`, structure with
  [copc-validator](https://github.com/hobuinc/copc-validator) 
  (`copcc -m`), and for Nivora the SHA-256 of the output with the LAS
  producer field zeroed.

Raw rows: [results.jsonl](results.jsonl). Script: [bench.py](bench.py).

## Results

| Input | Converter | Time (median) | Peak RAM (max) | Peak disk | COPC size |
|---|---|---:|---:|---:|---:|
| Anoeta · 42.1M | **Nivora, `--ram-mib 512`** | **3.5 s** | **336 MiB** | 0.22 GB | 0.19 GB |
| Anoeta · 42.1M | Nivora, `--ram-mib 1024` | 2.9 s | 566 MiB | 0.22 GB | 0.19 GB |
| Anoeta · 42.1M | untwine | 22.5 s | 715 MiB | **3.11 GB** | 0.21 GB |
| Anoeta · 42.1M | PDAL `writers.copc` | 37.0 s | **3,099 MiB** | 0.23 GB | 0.24 GB |
| Mosaic · 337M | **Nivora, `--ram-mib 512`** | **33.0 s** | **431 MiB** | 1.76 GB | 1.50 GB |
| Mosaic · 337M | Nivora, `--ram-mib 1024` | 29.1 s | 650 MiB | 1.75 GB | 1.50 GB |
| Mosaic · 337M | untwine | failed ×3 | 757 MiB | **> 23.9 GB** (disk full) | – |
| Mosaic · 337M | PDAL `writers.copc` | 609 s | **5,617 MiB** | 1.88 GB | 1.88 GB |

A separate run of `nivora bench` on a six-copy mosaic (252M points,
1.0 GB LAZ) let untwine finish: **untwine 289 s, 765 MiB, 18.6 GB peak
disk**; Nivora `--ram-mib 1024` 18.2 s, 630 MiB, 1.30 GB peak disk (single
runs, same machine).

**Crash recovery.** Nivora was killed with SIGKILL twice per input and then
resumed (`--resume --checkpoint-secs 2`). Both outputs were byte-identical
to the clean runs. Every Nivora output at 512 and 1024 MiB was identical
too. untwine and PDAL have no resume: a killed run starts over.

## What this shows

* **Memory.** Nivora stayed under its ceiling in every run: 431 MiB at most
  with `--ram-mib 512`. PDAL's memory grows with the input: 3.0 GiB for 42M
  points and 5.5 GiB for 337M. At that rate a 20-billion-point project
  (about 80 GB of LAZ) does not fit in the RAM of an ordinary workstation;
  that is an extrapolation, not a measurement.
* **Disk.** untwine keeps its memory low (about 0.7 GiB) by writing
  uncompressed temporary data: 18 times the LAZ size for Anoeta and 18.6 GB
  for a 1 GB LAZ. The 1.33 GB mosaic exhausted the 23 GB that were free and
  untwine crashed (SIGSEGV) in all three runs. At that ratio an 80 GB LAZ
  would need well over 1 TB of scratch. Nivora's scratch is compressed and
  deleted as it is consumed: its peak, output included, was 1.3 times the
  LAZ size.
* **Time.** Nivora was 6 to 16 times faster than untwine and 11 to 21 times
  faster than PDAL here.
* **Storage.** Nivora's COPC was the smallest: 1.50 GB against PDAL's
  1.88 GB for the mosaic (untwine: 0.21 vs 0.19 GB on Anoeta).

## Validator findings, stated plainly

* `pointCountByReturn` fails for **every** converter: the Anoeta source has
  no return numbers (a terrestrial scanner), so the header sums are zero.
  It is a property of the input.
* On the mosaic, `copcc` reports `xyz` (points outside their node's bounds)
  for Nivora and PDAL, listing nodes on the boundary between cells, and its
  `pointsReachable` check crashes with a JavaScript stack overflow for both.
  PDAL also fails `xyz` on Anoeta. A laspy read of one listed Nivora node
  found no point outside its bounds; this still needs a closer look before
  calling it a validator artefact.
* Point counts matched the input for every output that was written.

## Not covered yet

* PNOA-LiDAR tiles (download pending), an 80 GB input (needs about 300 GB
  free), Windows and Linux. `nivora bench` exists for the last two and for
  machines with more disk.
* untwine on a disk large enough for the mosaic.
