# Nivora external-memory experiment

Local macOS arm64, 17 Dec 2026. Comparison against ac9edfe (0.6.1), same release profile, ten threads, 100,000-point nodes, compact mode, RAM hint 1,228 MiB. Both builds retain the same producer string. No external drive, PGO, checkpoints or RAM disk. The inputs have no embedded CRS. Both runs supplied a local metre WKT solely for the test. Do not treat these outputs as georeferenced deliverables.

| Input | Points | Pairs | Baseline seconds | Candidate seconds | Baseline peak MiB | Candidate peak MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Anoeta interior PF7, 166,787,481 B | 42,121,613 | 3 | 11.225 | 5.919 | 793.44 | 783.06 |
| Synthetic four-copy mosaic, 667,164,946 B | 168,486,452 | 1 | 64.609 | 31.123 | 795.66 | 836.94 |

Times are medians of separate conversions. The mosaic is one LAZ file, one process, one tree and one COPC. It has 6,065,512,272 bytes of decoded records and is not an independent survey. Only one pair was measured for this case. Each pair starts with the candidate on even iterations and baseline on odd ones. Inputs were read for SHA-256 before timing. The clock includes process launch through exit and writing the result to the local filesystem. Output hashing and cleanup are outside this interval. Peak process RSS comes from wait4 and excludes OS file cache. The test checks the peak after exit. It cannot enforce a runtime memory ceiling.

Every output matched its reference byte for byte by SHA-256. The mosaic reduced logical scratch writes from 811,113,820 to 300,728,707 bytes and source block rereads from 15,317 to 4,634, at an additional 41.28 MiB peak RSS. Anoeta rereads fell from 2,657 to 968. laspy/lazrs read 8,728 root points and 35,675 level-one points on an Anoeta output. Five generated point layouts additionally passed full record comparisons in both external modes.

[Original runs](anoeta.jsonl) · [Mosaic runs](mosaic.jsonl) · [Validation](validation.txt)

## Scope of the 80 and 100 GB checks

Only metadata was exercised at the larger scale. The fixture derives counts using the compressed byte/point ratio in ../originals.json, not the ratio of the indoor survey. It writes and reads back the variable LASzip chunk table and checks 64-bit entry offsets using 16 synthetic payload bytes per point. There is no physical cloud or valid octree in that test. No end-to-end throughput, accuracy, storage or RSS claim is possible at these sizes yet.

| Nominal decimal GB | Estimated points | Simulated entries |
| ---: | ---: | ---: |
| 80 | 5,487,049,547 | 392,953 |
| 100 | 6,858,811,934 | 491,188 |

Memory still depends on LAS metadata, layer sizes, the hierarchy, record width and worker count. Compact rereads depend on point order. The physical tests require enough free space for the source, one output, overlapping scratch runs and headroom. Use a filesystem that supports large individual files. Keep both versions on the same volumes. Measure cold and warm runs separately and monitor disk usage.

## Reproduce from the checkout

Build ac9edfe in a separate checkout and set BASE to its absolute executable path. Set WORK to a writable benchmark directory and SOURCE to one immutable LAZ. For this survey only, set WKT to a file containing LOCAL_CS["Benchmark",LOCAL_DATUM["Local",0],UNIT["metre",1]]. For real work supply a verified WKT or omit --wkt when embedded. Install benchmark/requirements.txt with Python 3.12.

```sh
cargo build --release --locked
cargo test --release --locked -- --nocapture
NEW="$PWD/target/release/nivora"
python3 benchmark/ooc/verify.py "$NEW"
python3 benchmark/ooc/run.py "$SOURCE" "$BASE" "$NEW" --work "$WORK" --wkt "$WKT" --pairs 3
python3 benchmark/mosaic.py "$SOURCE" "$WORK/mosaic.laz" --copies 4
python3 benchmark/ooc/run.py "$WORK/mosaic.laz" "$BASE" "$NEW" --work "$WORK" --wkt "$WKT" --pairs 1
```

The benchmark driver removes only its own temporary outputs after hashing. For a permanent COPC, use the normal convert command in docs/guide.md. For the physical 80/100 GB comparison, replace SOURCE with each actual file, confirm its size and checksum, and keep the JSONL records on separate paths.

## USB scratch comparison

Eight translated copies of Anoeta in a single 1,334,330,021-byte LAZ. Both runs processed 336,972,904 points (12,131,024,544 decoded bytes). Same candidate executable, same internal input and output, one run per placement, USB first. No cache flush. Both 1,496,612,366-byte COPCs had identical SHA-256. Peak logical scratch was 359,393,858 bytes with 912,346,771 bytes written overall. This workload does not test the FAT32 individual file limit or prove 80/100 GB performance.

| Temporary indices | Time | Peak process RSS |
| --- | ---: | ---: |
| [FAT32 USB](usb.jsonl) | 130.36 s | 1,046.39 MiB |
| [Internal](internal.jsonl) | 74.40 s | 1,044.02 MiB |

Reproduce with mosaic.py --copies 8 and run.py --candidate-only --pairs 1. Set --spill-dir to the mounted drive for the USB run and omit it for the internal run. The temporary outputs were discarded after hashing.
