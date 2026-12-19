# Nivora bench

`nivora-bench` measures how Nivora converts a large LAZ into one COPC on
your own machine and writes a one-page report you can send back.

## Run it

1. Download the archive for your system from the
   [Releases page](https://github.com/luizhenriquesoares/nivora-engine/releases)
   and unpack it.
2. Put one LAS 1.4 LAZ tile (point format 6, 7 or 8) in the same folder.
   A PNOA-LiDAR tile from the CNIG download centre works.
3. Double-click `nivora-bench` (`nivora-bench.exe` on Windows).
   On Windows, SmartScreen may ask for confirmation because the program is
   not signed: choose *More info* → *Run anyway*. On macOS, right-click →
   *Open* the first time.
4. Read the plan it prints and press Enter.
5. When it finishes, send `nivora-bench-report/report.html` (and `report.json`).

From a terminal you can choose the size and memory ceiling:

```sh
nivora bench tile.laz --size-gb 80 --ram-mib 1024
```

## What it does

* Replicates the tile into a larger LAZ by translating whole compressed
  chunks, so building an 80 GB input takes minutes, not hours. Without
  `--size-gb` it picks the largest of 80, 40, 20, 10, 5 or 1 GB that fits.
* Converts it with `--ram-mib` (default 1024) and records time, peak
  resident memory and peak disk use (temporary files plus output).
* Kills a resumable conversion twice, resumes it and checks that the
  output is byte-identical to the clean run.
* Checks the COPC: LAS 1.4 header, COPC info record and every hierarchy
  page; node counts must add up to the input point count.
* If `untwine` is on the `PATH`, converts the same input with it first.

## Disk space

Plan for about 3.5 times the size of the replicated input, plus 5 GB: the
input itself, roughly 1.3 times its size in temporary partitions (deleted
as the second pass advances) and about 1.1 times for the COPC. An 80 GB
run therefore needs close to 300 GB free. The replicated input and the
temporary files are deleted at the end; the report stays.
