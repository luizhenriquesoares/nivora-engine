# `--ram-mib` as a ceiling · partition route

Before this change `--ram-mib 512` was a planning hint and the 1.33 GB
Anoeta mosaic (337M points) peaked at **528 MiB**. Two causes:

* Retired buffers waiting for compression, or being written, were not
  counted against the buffer pool, so the pool could hold about twice its
  budget.
* Each decoding thread costs about 22 MiB of resident memory on this route
  (batches in flight, routing keys, compression buffers). The thread limit
  assumed less, so 512 MiB allowed eight threads.

Fixes: the pool now counts every buffer until it is on disk; the thread
limit uses the measured cost per thread; and between batches the first pass
reads the process's resident size (`task_info` on macOS, `/proc/self/statm`
on Linux). Above 85% of the ceiling it halves the pool at most, writes the
buffers and returns free pages; below 70% it grows the pool back. The CLI
prints `peak_rss_mib` on success.

## Measurements

MacBook Air M4, 16 GiB, internal SSD, automatic route (partition), single
runs on 2026-12-18. Peak RSS is `ru_maxrss` of the child process.

| Input | `--ram-mib` | Before: peak / time | After: peak / time | Output |
|---|---:|---:|---:|---|
| Anoeta · 42.1M points · 0.17 GB | 512 | 430 MiB / 3.66 s | 319 MiB / 4.02 s | identical |
| Anoeta mosaic · 337M · 1.33 GB | 512 | **528 MiB** / 33.57 s | **423 MiB** / 31.60 s | identical |
| Anoeta · 42.1M points | 768 | – | 433 MiB / 3.34 s | identical |
| Anoeta mosaic · 337M | 768 | – | 509 MiB / 27.08 s | identical |
| Anoeta · 42.1M points | 1024 | 535 MiB / 3.14 s | 565 MiB / 3.07 s | identical |
| Anoeta mosaic · 337M | 1024 | 734 MiB / 27.89 s | 645 MiB / 26.91 s | identical |

"Identical" means the SHA-256 after zeroing the LAS producer field equals
the output of the previous v0.8 build.

## Not yet measured

* The 9.34 GB (2.36B point) mosaic: this machine had 13 GB free and the run
  needs about 21 GB (scratch plus output).
* Windows: there is no resident-size reader yet, so the governor is off and
  only the static budgets apply.
* The second pass is not governed. Its peak stayed under the ceiling in
  every run above.

`tests/ram.rs` converts three million points at 512 and 1024 MiB and fails
if the reported peak exceeds the ceiling or the output differs.
