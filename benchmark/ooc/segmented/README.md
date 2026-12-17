# Cumulative segmented conversion · 2026-12-17

MacBook Air M4, 10 threads, release binary SHA-256
`f2ea4d4f1ff17aae0728061332f24808aa36e7c41dfb9ca68ee1ea37a23d4287`.
Python 3.12 driver, Rust conversion, 1228 MiB planning hint. One uninterrupted
run with two thresholds in decimal GB. Each row ends on a complete tile.

| LAZ GB | Segments | COPC GB | Conversion s | Wall s | MB/s wall | P95 conversion s | RSS bound MiB |
|---:|---:|---:|---:|---:|---:|---:|---:|
|80.075|929|82.941|413.992|465.846|171.89|0.498|339.125|
|100.073|1161|103.654|531.483|598.903|167.09|0.519|339.125|

Two synthetic LAS 1.4 PF8 + 4 byte extra tiles (172,390,435 compressed
bytes combined, 8M distinct input records) alternated from a FAT32 USB
drive with OS caching enabled. Each fits the memory route. The driver
wrote separate COPCs to internal temporary storage, hashed and recycled
them. No fsync. No single-file, disk-route, sustained physical USB bandwidth
or global octree claim. The 4.644 billion processed records include repeats.
RSS is the maximum sum of worker and driver peaks per job, excluding OS
file cache. Worker alone peaked at 318 MiB.

All hashes matched individual runs. Independent laspy COPC queries matched
every original point record in the retained pair after ordering by GPS time.
The 20 individual conversions before and after the run averaged 0.3780
and 0.5006 seconds respectively. The continuous run averaged 0.4578 seconds
of conversion per tile (17.4% less throughput than the initial reference).
Last 20 averaged 0.5126 seconds (2.3% lower throughput than the final
reference). Host conditions varied. No proof of performance parity.
Hashing, file lifecycle and orchestration added 67.42 seconds overall.
Compressed JSONL receipts omit the USB directory prefix.

## Reproduce from repository root

Use fresh paths for SAMPLE and RUN. USB is an existing empty test folder.
Install laspy 2.7.0, lazrs 0.9.0, numpy 2.5.5 and pyproj 3.8.0.

```sh
cargo build --release --locked
ENGINE=target/release/nivora
python3 benchmark/ooc/fixture.py "$USB"
printf '%s\n' "$USB"/tile*.laz | python3 segment.py "$SAMPLE" --engine "$ENGINE"
python3 benchmark/ooc/continuous.py "$ENGINE" "$USB" "$RUN"
python3 benchmark/ooc/control.py "$ENGINE" "$USB" "$RUN"
python3 benchmark/ooc/check_segments.py "$SAMPLE" "$RUN"
```
