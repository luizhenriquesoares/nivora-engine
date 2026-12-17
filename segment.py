"""Bounded POSIX segment driver for the Rust nivora converter."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import resource
import sys
import tempfile
import time


def rss(usage):
    return usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024)


def convert(engine, source, output, flags):
    args = [engine, "convert", str(source), "-o", str(output), *flags]
    start = time.monotonic()
    pid = os.posix_spawnp(engine, args, os.environ, file_actions=[
        (os.POSIX_SPAWN_DUP2, 2, 1)])
    _, status, usage = os.wait4(pid, 0)
    if status:
        raise RuntimeError(f"Conversion failed for {source}, status {status}")
    return time.monotonic() - start, rss(usage)


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def run():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path, help="New output directory")
    parser.add_argument("--engine", default="nivora")
    parser.add_argument("--threads", type=int, default=10)
    parser.add_argument("--wkt")
    parser.add_argument("--benchmark-discard", action="store_true",
                        help="Remove verified outputs after recording their SHA-256")
    args = parser.parse_args()
    args.directory.mkdir()
    flags = ["--threads", str(args.threads), "--ram-mib", "1228"]
    if args.wkt:
        flags.extend(["--wkt", args.wkt])
    total = written = peak = 0
    elapsed = 0.
    start = time.monotonic()
    with (args.directory / "manifest.jsonl").open("x", buffering=1) as log:
        for i, line in enumerate(sys.stdin, 1):
            source = Path(line.rstrip("\r\n")).resolve(strict=True)
            before = source.stat()
            name = f"{i:08}.copc.laz"
            with tempfile.TemporaryDirectory(dir=args.directory) as tmp:
                target = Path(tmp) / name
                seconds, worker = convert(args.engine, source, target, flags)
                if source.stat() != before:
                    raise RuntimeError("Source changed during conversion")
                size = target.stat().st_size
                sha = digest(target)
                if not args.benchmark_discard:
                    os.link(target, args.directory / name)
            total += before.st_size
            written += size
            elapsed += seconds
            parent = rss(resource.getrusage(resource.RUSAGE_SELF))
            peak = max(peak, parent + worker)
            row = dict(segment=i, source=str(source), input_bytes=before.st_size,
                       output=None if args.benchmark_discard else name,
                       output_bytes=size, sha256=sha, seconds=seconds,
                       worker_rss=worker, driver_rss=parent, peak_bound=peak,
                       total_input=total, total_output=written,
                       conversion_s=elapsed, wall_s=time.monotonic()-start)
            print(json.dumps(row), file=log)
            if peak >= 1.2 * 2**30:
                raise MemoryError("Segment exceeded RSS budget")


if __name__ == "__main__":
    run()
