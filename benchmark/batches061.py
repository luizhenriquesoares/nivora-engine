"""Time three consecutive four-tile batches. Verify final files after stopping the clock."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

base = Path(__file__).resolve().parent
src, binary, log = map(Path, sys.argv[1:])
manifest = json.loads((base / 'originals.json').read_text())
refs = {r['tile']:r for r in map(json.loads,(base/'compact06.jsonl').read_text().splitlines())}

def digest(path, output=False):
    with path.open('rb') as f:
        if not output:
            return hashlib.file_digest(f,'sha256').hexdigest()
        header=bytearray(f.read(375))
        producer=header[58:90].rstrip(b'\0')
        if producer not in (b'Nivora Engine 0.6.1',b'Nivora Engine 0.6.0',b'Nivora Engine 0.4.1'):
            raise ValueError(producer)
        header[58:90]=b'Nivora Engine 0.6.0'.ljust(32,b'\0')
        result=hashlib.sha256(header)
        while block:=f.read(1048576):
            result.update(block)
        return result.hexdigest()

for name, meta in manifest.items():
    if digest(src/name) != meta['sha256']:
        raise ValueError(name)
rows = []
with tempfile.TemporaryDirectory() as work, tempfile.TemporaryFile() as messages:
    for k in range(3):
        start = time.perf_counter()
        peaks = []
        for name in manifest:
            out = Path(work)/(name+'.copc.laz')
            args = [binary,'convert',src/name,'--wkt',base/'25831.wkt','-o',out,'--threads','10']
            p = subprocess.Popen(args,stdout=messages,stderr=messages)
            _,status,r = os.wait4(p.pid,0)
            p.returncode = os.waitstatus_to_exitcode(status)
            if status or out.stat().st_size != refs[name]['bytes']:
                messages.seek(0)
                raise RuntimeError(messages.read().decode())
            peaks.append(r.ru_maxrss/(1048576 if sys.platform=='darwin' else 1024))
            if k < 2:
                out.unlink()
        rows.append(dict(round=k+1,wall=time.perf_counter()-start,rss_mib=max(peaks),peaks=peaks))
    for name in manifest:
        if digest(Path(work)/(name+'.copc.laz'),output=True) != refs[name]['sha256']:
            raise ValueError(name)
with log.open('x') as f:
    for row in rows:
        print(json.dumps(row),file=f)
        print(row)
