"""Repeat the standalone reference on the warm host."""
from pathlib import Path
import tempfile
import sys
import json

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from segment import convert, digest

engine, usb, dest = sys.argv[1:]
dest = Path(dest)
with (dest / "warm.jsonl").open("x") as log:
    for i in range(20):
        source = Path(usb) / f"tile{i%2}.laz"
        with tempfile.TemporaryDirectory(dir=dest) as tmp:
            target = Path(tmp) / "base.copc.laz"
            sec, mem = convert(engine, source, target, ["--threads","10","--ram-mib","1228"])
            print(json.dumps(dict(tile=source.name, seconds=sec, rss=mem,
                                  sha256=digest(target))), file=log, flush=True)
