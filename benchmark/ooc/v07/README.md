# Adaptive partition benchmark · 0.7.0

macOS arm64, ten threads, release profile, 100,000-point nodes, 1,228 MiB
RAM hint. Baseline binary from 6e766c8, without the 0.7 grouped scheduler.
Local internal scratch and output. [Design and sources](design.md).

## One file to one COPC, forced compact

Median elapsed time including process launch, maximum observed RSS per
version from wait4, logical 100k-point block rereads. The first two inputs
use alternating order over three pairs. The 8× mosaic uses two pairs in
opposite order. Counts exclude initial reads.

| Input | Prior s | 0.7 s | Prior MiB | 0.7 MiB | Rereads prior → 0.7 |
|---|---:|---:|---:|---:|---:|
| [Anoeta PF7, 42,121,613 points](anoeta.jsonl) | 6.258 | 5.933 | 764.3 | 810.5 | 968 → 906 |
| [Random PF8, 4M points](scattered.jsonl) | 2.935 | 0.948 | 163.6 | 288.6 | 320 → 40 |
| [8× mosaic](mosaic.jsonl) · [reverse order](reverse.jsonl) | 104.501 | 93.153 | 1043.2 | 1043.8 | 13,786 → 13,687 |

The mosaic took 76.34 vs 94.29 seconds with 0.7 first and 109.96 vs
114.72 seconds with the baseline first. The large spread and small change
in rereads preclude attributing the entire difference to the scheduler.

The randomized input is a stress case for scattered reads. Forcing compact
is slower than the normal packed route on this small file. Grouping trades
higher residency for fewer decodes. Hash comparisons mask only LAS header
bytes [58,90), the generating software field. Raw hashes are recorded too.
[Full record checks](validation.txt) use laspy/lazrs on five layouts in disk
and compact mode. Original Anoeta lacks WKT. A local metre WKT was used
only for benchmarking. The mosaic is synthetic, translated copies of
Anoeta, 1,334,330,021 bytes compressed and 12,131,024,544 decoded.

## Repeated USB input, automatic packed route

Same method as the [previous run](../segmented/README.md), two 4M-record
synthetic files, cached reads possible. Independent COPCs hashed and
recycled on internal storage. One run with two thresholds. Throughput uses
decimal compressed input MB per wall second. RSS bound sums converter and
driver peaks. No single 80 or 100 GB input, no global tree at this scale.

| Input GB | Segments | Wall s | MB/s | Peak MiB | Conversion p95 s |
|---:|---:|---:|---:|---:|---:|
|80.075|929|574.04|139.49|340.72|0.607|
|100.073|1161|728.08|137.45|340.72|0.618|

[Results](segmented.txt) · [Receipts](manifest.jsonl.gz) · [Before](baseline.jsonl.gz) · [After](warm.jsonl.gz)

Previous wall throughput was 167.09 MB/s, so sustained parity was not
achieved across sessions. This workload bypasses grouped decoding.
The new session averaged 0.5503 s per conversion, compared with 0.5241 s
and 0.5671 s for standalone sets before and after the long run. No cause
for cross-session variance has been isolated. All 1,161 hashes matched
the retained samples. Full point records were compared for both samples.

Reproduce with ../run.py SOURCE BASELINE CANDIDATE --work DIR --pairs 3,
adding --wkt FILE for Anoeta. Generate the mosaic with ../../mosaic.py
and --copies 8. Run one pair twice, appending --baseline-first on the
second invocation. See ../segmented/README.md for the cumulative protocol.


## Same-session packed control

[Ten alternating pairs](packed.jsonl) on tile0 with --auto-route gave
median times of 0.5927 s for the baseline and 0.6005 s for 0.7 (+1.3%).
Maximum RSS was 298.3 and 299.5 MiB respectively. This short control
does not establish sustained parity.
