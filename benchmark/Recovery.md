# Nivora 0.3.0 · Process recovery

All four resumed COPC files matched the SHA-256 of their uninterrupted controls. The inputs were the four original [Barcelona LAZ tiles](originals.json), totaling 89,231,518 points. See the [run log](recovery.jsonl) for digests.

| Tile | Target fraction of nodes | Blocks reused / saved | Nodes reused / total | Clean run | Restart to finish |
|---|---:|---:|---:|---:|---:|
| 430583 | 25% | 228 / 228 | 140 / 509 | 3.819 s | 3.835 s |
| 430584 | 50% | 223 / 224 | 239 / 466 | 3.141 s | 3.219 s |
| 431583 | 75% | 220 / 220 | 460 / 587 | 3.164 s | 2.988 s |
| 431584 | 90% | 223 / 223 | 440 / 472 | 3.203 s | 2.775 s |

The harness sent SIGKILL after the first completed group at or above the target. Node counts are not elapsed-time percentages. No partial output was visible under the final name. On 430584 we damaged one of 224 saved blocks and one of 240 saved nodes. The CLI refused a changed node size, then rebuilt both damaged entries on retry. We checked the final point count, EPSG:25831, level-zero query and reuse of completed output.

Clean runs used default threads without checkpointing. Restart times cover only the new six-thread process, including hashing, reading checkpoints, rebuilding the index, writing output and cleanup. They exclude the killed attempt. One trial per tile on a MacBook Air M4 with SSD inputs and a 3 GiB RAM disk for temporary files and outputs. These are recovery checks, not throughput comparisons. The first two restarts took slightly longer than fresh conversions.

## Disk-backed check

We forced disk mode on the first 1,000,000 records of 430583 and killed the process during ingestion. It reused five saved blocks, repeated indexing and compression, and produced the same SHA-256 as the control (`e7ccfe8a9a334c8194ee0b0f39863fe2b280d413bdbad5e025e655bfd041da7f`). A separate test reconstructed the gap between output and receipt publication and verified receipt recovery.

## Reproduce

Use Unix, [the benchmark environment](../docs/guide.md#reproduce-the-benchmark) and a release build. Set TMPDIR to a volume with sufficient free space. Run from a fresh directory so the log does not include earlier trials.

```sh
cargo build --release --locked
mkdir recovery-run
cd recovery-run
../.venv/bin/python ../benchmark/recovery.py /data
../.venv/bin/python ../benchmark/disk_recovery.py /data
```

The test programs use temporary files and kill only the converter processes they start. The original files stay untouched.
