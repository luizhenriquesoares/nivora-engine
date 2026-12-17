"""Measure standalone conversions and feed the same two tiles to segment.py."""
import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

root = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(root))
from segment import convert, digest

engine, usb, dest = sys.argv[1:]
dest = Path(dest)
dest.mkdir()
tiles = [Path(usb) / f"tile{i}.laz" for i in range(2)]
with (dest / "baseline.jsonl").open("x") as log:
    for i in range(20):
        source = tiles[i%2]
        with tempfile.TemporaryDirectory(dir=dest) as tmp:
            target = Path(tmp) / "base.copc.laz"
            sec, mem = convert(engine, source, target, ["--threads","10","--ram-mib","1228"])
            print(json.dumps(dict(tile=source.name, seconds=sec, rss=mem,
                                  sha256=digest(target))), file=log, flush=True)
with (dest / "queue").open("w+") as queue:
    total = 0
    for source in itertools.cycle(tiles):
        print(source, file=queue)
        total += source.stat().st_size
        if total >= 100_000_000_000:
            break
    queue.seek(0)
    subprocess.run([sys.executable, root / "segment.py", dest / "stream",
                    "--engine",engine,"--benchmark-discard"],stdin=queue,check=True)
