"""Summarize only the controlled, awake Barcelona comparison."""
from pathlib import Path
import json
from statistics import median

base = Path(__file__).resolve().parent
rows = list(map(json.loads, (base / "awake.jsonl").read_text().splitlines()))
assert [r["batch"] for r in rows] == list(range(1, 9))


def summarize(version):
    trials = [r for r in rows if r["version"] == version]
    assert len(trials) == 4
    for r in trials:
        assert len(r["tiles"]) == 4 and abs(r["real"] - r["elapsed"]) < 0.25
        assert max(t["rss_mib"] for t in r["tiles"]) == r["peak_mib"]
    times = [r["elapsed"] for r in trials]
    return dict(times=times, median_s=median(times), peak_mib=max(r["peak_mib"] for r in trials))


current = summarize("v061")
previous = summarize("v041")
historical = {"median_s": median(r["wall"] for r in map(json.loads,
    (base / "../barcelona-2026-12-14/batches.jsonl").read_text().splitlines()))}
print(json.dumps({
    'candidate': current,
    'baseline041': previous,
    'historical041': historical,
    'time_reduction_pct_vs_historical': 100 * (1-current['median_s']/historical['median_s']),
    'time_reduction_pct_vs_same_session': 100 * (1-current['median_s']/previous['median_s']),
    'million_points_per_s': 89.231518 / current['median_s'],
    'passes': current['median_s'] < min(previous['median_s'],historical['median_s'])
              and current['peak_mib'] < 1.2*1024,
}, indent=2))
