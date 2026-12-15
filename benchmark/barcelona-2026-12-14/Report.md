# Nivora Engine 0.4.1 · Barcelona continuous benchmark

2026-12-14T23:16:28.385095+01:00 to 2026-12-14T23:16:57.041006+01:00 · MacBook Air M4 · 10 threads · 2 GiB RAM disk for output.

**PASS** under observed conditions. Each four-tile batch must take less than 10 seconds. Each converter process must peak below 1.2 GiB (1,228.8 MiB).

| Batch | Seconds | Peak MiB | Million points/s |
|---|---:|---:|---:|
| 1 | 9.1090 | 1197.27 | 9.80 |
| 2 | 9.5065 | 1183.95 | 9.39 |
| 3 | 8.9746 | 1199.72 | 9.94 |

Median time was 9.1090 s, compared with 15.9985 s in the archived test. Peak process RSS was 1199.72 MiB (1.1716 GiB). RAM disk capacity, operating system cache and monitoring are outside that metric.

## Power

AppleSmartBattery reported external power in 0/15 samples. Battery level stayed at 95%. All pmset readings indicated battery power. Continuous external power was not confirmed. This run cannot isolate the effect of the charger.

## Validation

The original v0.4.1 harness processed 89,231,518 points per batch, 267,694,554 total. Input SHA-256 verification preceded timing. No scheduled pauses, conversion cache, checkpoints or inter-file hashing. Each process and file size was checked. The first eight outputs were discarded. The final four COPC SHA-256 digests matched the v0.4.1 references after timing. File order in the raw RSS arrays follows originals.json.

Binary SHA-256 `7eb1e6773cf315935d68d0f17aa321fa9d6b90c05324b001bef5b5f5e1fb53f0`

The [benchmark script](back_to_back.py) uses the [reference hashes](continuous041.jsonl). The tested v0.4.1 binary is not distributed in this repository. Reproduce with the v0.4.1 bundle, Python 3.11+ and TMPDIR pointing to an empty RAM disk using `python3 measure.py /path/to/tiles /path/to/nivora-engine-v0.4.1 new-results`.
