"""Check planning, local locking, safe retries and tamper detection."""
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile

import laspy
import numpy as np
from pyproj import CRS

exe = Path(__file__).resolve().parents[1] / 'target/release/nivora'
with tempfile.TemporaryDirectory() as work:
    root = Path(work)
    src = root / 'input.laz'
    header = laspy.LasHeader(version="1.4", point_format=8)
    header.add_crs(CRS.from_epsg(25831))
    cloud = laspy.LasData(header)
    cloud.X = np.arange(120001)
    cloud.Y = cloud.X % 1000
    cloud.Z = cloud.X % 100
    cloud.gps_time = cloud.X + 1.0
    cloud.write(src)
    for route, budget in [('memory', '128'), ('disk', '0')]:
        out = root / f'{route}.copc.laz'
        cmd = [exe, 'convert', src, '-o', out, '--packed-mib', budget]

        def run(*options, ok=True):
            result = subprocess.run(cmd + list(options), capture_output=True, text=True)
            assert (result.returncode == 0) == ok, (result.stdout, result.stderr)
            return result.stdout if ok else result.stderr

        before = set(root.iterdir())
        plan = json.loads(run('--plan'))
        assert plan['route'] == route and plan['points'] == 120001
        assert set(root.iterdir()) == before
        run('--reuse')
        receipt = json.loads(Path(str(out)+'.nivora.json').read_text())
        assert receipt['job']['input_sha256'] == hashlib.sha256(src.read_bytes()).hexdigest()
        assert receipt['output_sha256'] == hashlib.sha256(out.read_bytes()).hexdigest()
        stamp = out.stat().st_mtime_ns
        assert 'reused verified output' in run('--reuse', '--threads', '1')
        assert out.stat().st_mtime_ns == stamp
        assert 'already exists' in run(ok=False)
        assert 'settings' in run('--reuse', '--node-size', '512', ok=False)
        if hasattr(__import__('os'), 'uname'):
            import fcntl
            with open(str(out)+'.lock', 'r+') as lock:
                fcntl.flock(lock, fcntl.LOCK_EX)
                assert 'cannot lock' in run('--reuse', ok=False)
        original = src.read_bytes()
        src.write_bytes(original + b'changed')
        assert 'settings' in run('--reuse', ok=False)
        src.write_bytes(original)
        with out.open('ab') as stream:
            stream.write(b'corrupt')
        assert 'checksum mismatch' in run('--reuse', ok=False)
        assert out.read_bytes().endswith(b'corrupt')
        print(route, 'OK')
