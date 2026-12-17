"""Validate the retained sample independently and check all benchmark receipts."""
import hashlib
import json
from pathlib import Path
import statistics
import sys


def rows(path):
    with path.open() as f:
        for line in f:
            yield json.loads(line)


def verify_samples(sample):
    import laspy
    import numpy as np
    reference = {}
    for item in rows(sample / "manifest.jsonl"):
        source = Path(item["source"])
        target = sample / item["output"]
        with target.open("rb") as f:
            assert hashlib.file_digest(f, "sha256").hexdigest() == item["sha256"]
        with laspy.CopcReader.open(target) as reader:
            records = reader.query()
            assert reader.header.parse_crs().to_epsg() == 25831
        order = np.argsort(records.gps_time)
        offset = 0
        with laspy.open(source) as src:
            for chunk in src.chunk_iterator(100000):
                stop = offset + len(chunk)
                assert chunk.array.tobytes() == records.array[order[offset:stop]].tobytes()
                offset = stop
        assert offset == len(records) == 4000000
        reference[source.name] = item["sha256"]
        print(source.name, offset, "records identical")
    assert len(reference) == 2
    return reference


def report(folder, reference):
    baseline = list(rows(folder / "baseline.jsonl"))
    assert len(baseline) == 20
    for item in baseline:
        assert item["sha256"] == reference[item["tile"]]
    mean = statistics.mean(i["seconds"] for i in baseline)
    print("Standalone mean seconds",mean)
    count = total = written = peak = 0
    times = []
    milestones = [80,100]
    for item in rows(folder / "stream/manifest.jsonl"):
        assert item["sha256"] == reference[f"tile{count%2}.laz"]
        count += 1
        total += item["input_bytes"]
        written += item["output_bytes"]
        peak = max(peak, item["worker_rss"] + item["driver_rss"])
        times.append(item["seconds"])
        assert (count,total,written,peak) == tuple(item[k] for k in
            ["segment","total_input","total_output","peak_bound"])
        assert peak < 1.2*2**30
        if milestones and total >= milestones[0]*10**9:
            print(milestones.pop(0), "GB", count, total, written, peak/2**20,
                  sum(times),item["wall_s"],total/item["wall_s"]/1e6,
                  statistics.median(times),statistics.quantiles(times,n=100)[94],
                  "conversion rate vs standalone",mean/statistics.mean(times))
    assert not milestones, "Incomplete run"


if __name__ == "__main__":
    ref = verify_samples(Path(sys.argv[1]))
    if len(sys.argv)>2:
        report(Path(sys.argv[2]),ref)
