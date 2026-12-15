# Barcelona · v0.6.1

## Controlled results

Four batches per version, with the same four original tiles in each batch. The [controlled log](awake.jsonl) retains all timings, process CPU, memory and clock differences. The [summary](summary.json) excludes exploratory and sleep-interrupted runs.

| Build | Batch times (s) | Median (s) | Peak worker RSS (MiB) |
|---|---|---:|---:|
| v0.4.1 | 8.573, 8.607, 10.278, 8.774 | 8.690 | 1,199.78 |
| v0.6.1 | 8.114, 8.128, 8.302, 8.080 | 8.121 | 1,170.23 |

A [previous run](interrupted.jsonl) ended during a macOS maintenance wake after repeated idle sleep events. Its 21.187 s outlier cannot be attributed to a specific stage. The [initial three batches](batches.jsonl) and the [earlier baseline](baseline041.jsonl) are retained separately. The later 1,024-record retest was also affected by sleep, so it did not establish a repeatable advantage over 256.

The controlled repeat used battery power and prevented idle sleep for the duration of the command. The two clocks differed by less than 0.1 ms per batch. All 32 outputs matched the v0.6.0 reference after normalizing only the producer field. Hashing and deletion were outside the timed interval. No swap activity or thermal warning was observed in the sampled counters.

Run from the repository root with Python 3.11+ on macOS. The original comparison requires the exact binaries named v041 and v061 in BIN, checked against [their digests](binaries.sha256). For new builds use the independent three-batch procedure below.

```sh
caffeinate -i python3 benchmark/awake061.py "$TILES" "$BIN" repeat.jsonl
python3 benchmark/perf061/summary.py
```

## Why v0.6.0 slowed down

The original v0.4.1 benchmark used a native, profile-guided binary. The v0.6.0 package used the standard release profile. The four input tiles fit the in-memory route in both versions, so the v0.6.0 compact partition rereads were not involved.

An [instrumented comparison](exploration.jsonl) used the original binaries and a new build of the unmodified v0.6.0 source. The program reports elapsed stage times. Encoding includes output and residual setup. Process launch, shutdown and driver overhead explain the rest of the wall time.

| One four-tile pass | Read and validate | Index | Encode and write | Wall time |
|---|---:|---:|---:|---:|
| v0.4.1 native PGO | 4.671 | 0.786 | 3.711 | 9.649 |
| v0.6.0 release | 5.033 | 0.864 | 4.608 | 10.908 |
| v0.6.0 native PGO | 4.677 | 0.692 | 3.908 | 9.780 |

In that comparison, 0.897 s of the 1.258 s gap came from the last stage. Rebuilding with native code generation and profile-guided optimization (PGO) recovered 1.128 s without changing source. These are diagnostic samples in seconds. Power, temperature and scheduling can change between runs. The experiment does not separate the compiler flags from one another or establish a cause for every millisecond of the historical gap.

## Changes

* Decode and encode the specialized LASzip v3 format 8 + four extra bytes path in groups of 256. Within each group, run XYZ first and carry its scanner context into RGB and NIR/extra bytes. Every layer retains its original point order.
* Open scanner contexts on first use. Initialize uniform probability distributions directly, use a leading-zero count for residual widths and avoid division inside a dominant zero interval. The range coder still uses exact integer endpoints.
* Use a sliding FIFO of up to 128 compression jobs, weighted by raw record bytes (7 MiB per worker up to 12 workers). The writer consumes results in tree order while subsequent jobs continue. A node larger than the window runs alone. The bound covers scheduled records, not total process RSS.
* Keep all points, the original node-size default and the same output layout. No checkpoint reuse, lossy sampling or cached conversions.

The exploratory variants were cumulative, except for the group-size sweep. They reused the initial compiler profile where compatible. A single time from that series is not a release benchmark. The final candidate used its own profile collected on tile 430583, also part of the test set. Generalization to other sensors and CPUs is unmeasured.

## Reproduction

MacBook Air M4, 16 GiB RAM, macOS arm64, rustc 1.99.1, LLVM 23. Ten Rayon workers, one converter at a time, warm SSD input, temporary 4 GiB RAM disk shared with build files. The historical benchmark used 2 GiB for output. RSS is the macOS wait4 high-water mark per converter and excludes the RAM disk and file cache. Use an empty results directory and a temporary volume with enough space. Use only a calibration input with the correct CRS for the provided WKT.

```sh
export LLVM_PROFDATA=/opt/homebrew/opt/llvm/bin/llvm-profdata
export TMPDIR=/path/to/temporary-volume
export TILES=/absolute/path/to/ICGC
sh benchmark/build061.sh "$TILES/430583.laz" "$TMPDIR/training"
python3 benchmark/batches061.py "$TILES" "$TMPDIR/training/nivora" batches.jsonl
python3 benchmark/profile061.py "$TILES" "$TMPDIR/training/nivora"
cargo test --release --locked
```

The separate three-batch harness checks the input SHA-256 digests before timing. Each pass writes four COPCs. It checks all file lengths, deletes interim files and checks all four final SHA-256 digests outside timing after normalizing the generating-software field to v0.6.0. The profile harness checks each diagnostic pass separately. See [binary digests](binaries.sha256). Native optimized executables should be built on the intended host.

## Tuning sweep

The [one-pass sweep](sweep.jsonl) brackets six variations with the same v0.6.1 executable. Times are end-to-end seconds for all four tiles. This screen used the same compiler profile for each variant and changed one parameter at a time.

| Variant | Wall time | Peak RSS (MiB) |
|---|---:|---:|
| Reference, before | 8.573 | 1,164.72 |
| Narrow queue, 4 MiB per worker | 9.041 | 1,164.09 |
| Wide queue, 10 MiB per worker | 8.751 | 1,179.64 |
| 1,024 records per layer batch | 8.521 | 1,169.06 |
| 128 records per layer batch | 9.047 | 1,166.30 |
| Decoder table at 1× alphabet size, rounded up | 8.879 | 1,166.69 |
| Decoder table at 4× alphabet size, rounded up | 8.631 | 1,174.20 |
| Reference, after | 9.086 | 1,166.14 |

The two identical reference runs varied by 0.513 s. The fastest single alternative beat the first reference by just 0.052 s. We therefore retested that alternative over three consecutive passes. The sweep measures a practical limit for this configuration, not a lower bound for LAZ compression. Decoding and validation remain the largest stage.
