# Low memory ceilings

Measured on 22 December 2026 on a MacBook Air M4 (16 GiB RAM, macOS). Peaks
are the peak resident set size that macOS reports for the process. "Identical"
means the same SHA-256 after normalizing the LAS producer field.

## What changed

- `--ram-mib` accepts 128 MiB and up on the partition route (it was 512).
- Occupancy grids that no point visited for eight batches move to the scratch
  log and come back on demand.
- Workers must fit in a quarter of the ceiling: four at 256 MiB for 36-byte
  records. Up to four may use half of it.

## 80 GB of real data at 256 MiB

Input: `icgc-276tiles.laz`, 80.23 GB, 5,662,799,586 points. Input, scratch and
output were on one USB hard disk. One run per row.

| | Ceiling 1024 | Ceiling 1024, NEON codec | Ceiling 256 |
|---|---:|---:|---:|
| Engine | build with dropped grids | build with NEON codec | `eb6ecda` |
| Peak RSS | 640 MiB | 623 MiB | **257.2 MiB** |
| Time | 1 h 40 min | 2 h 1 min | 2 h 34 min |
| Peak scratch | 91 GB | 91 GB | 126 GB |
| `kill -9` and resume | no | no | yes |

- The process was killed after 30 minutes, at block 18,942 of 56,628, and
  resumed from that block. The peak was 257.2 MiB before the kill, 1.2 MiB
  above the budget, and 254.3 MiB after it.
- The time includes the interruption. The engines differ and the disk varies by
  at least 20% between runs, so the table does not isolate the cost of the
  lower ceiling.
- The COPC is identical to the one from the NEON codec run at 1024 MiB.
- `eb6ecda` allowed twice as many workers at 256 MiB as the current build. The
  80 GB run was not repeated with fewer workers.

## Workers and ceilings

Input: four ICGC tiles merged, 93.4 million points, internal SSD, engine
`eb6ecda` with `--threads`. Median of three runs, range in parentheses. The
machine was in light use. All 24 outputs are identical.

| Ceiling (MiB) | Workers | Peak RSS (MiB) | Time (s) |
|---:|---:|---:|---:|
| 512 | 8 | 333 (323–335) | 23.8 (21.7–25.3) |
| 512 | 5 | 281 (281–295) | 26.7 (24.4–31.1) |
| 512 | 4 | 255 (249–255) | 25.4 (22.2–25.6) |
| 512 | 3 | 229 (229–229) | 29.2 (28.3–35.5) |
| 256 | 7 | 239 (236–241) | 25.9 (23.6–27.6) |
| 256 | 5 | 230 (227–242) | 26.0 (25.9–29.5) |
| 256 | 4 | 197 (196–199) | 28.6 (26.5–29.2) |
| 256 | 3 | 182 (181–188) | 31.6 (30.3–32.7) |

The current build picks four workers at 256 MiB by itself. Two runs of it on
the same input peaked at 198.5 and 203.8 MiB in 31.1 and 32.4 s, with identical
output.

At 128 MiB, two runs of `eb6ecda` peaked at 125 and 128.6 MiB in 31 to 35 s.
Treat 128 MiB as a minimum mode: it leaves almost no margin.

## Limits

- An input whose points follow no spatial order keeps every grid in memory, so
  its peak still grows with the cloud.
- Lower ceilings write more scratch. On the 93.4M point input (1.36 GB LAZ) it
  peaked at 1.85 GB at 512 MiB, 2.00 GB at 256 MiB with four workers and
  2.40 GB at 128 MiB.
- At 512 MiB the build before `eb6ecda` peaked lower, at 250 to 257 MiB, because
  it ran five workers instead of eight. Choose 256 MiB when memory matters.
