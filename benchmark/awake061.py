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
src, folder, log = map(Path, sys.argv[1:])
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
import datetime, re
def shell(*args):
    return subprocess.check_output(args, text=True).strip()
def snapshot():
    return dict(power=shell('pmset','-g','batt').splitlines()[0],
                swap=shell('sysctl','-n','vm.swapusage'),
                paging=[s for s in shell('vm_stat').splitlines() if s.startswith(('Pageouts','Swapins','Swapouts'))],
                thermal=shell('pmset','-g','therm'))
for line in (base/'perf061/binaries.sha256').read_text().splitlines():
    sha,name=line.split()
    if name in ('v061','v041') and digest(folder/name)!=sha:raise ValueError(name)
with log.open('x') as f, tempfile.TemporaryDirectory() as work:
    for k,version in enumerate(['v061','v041','v041','v061','v041','v061','v061','v041']):
        state=snapshot()
        tiles=[]
        stamp=time.time()
        start=time.perf_counter()
        for name in manifest:
            out=Path(work)/(name+'.copc.laz')
            args=[folder/version,'convert',src/name,'--wkt',base/'25831.wkt','-o',out,'--threads','10']
            with tempfile.TemporaryFile() as messages:
                a=time.perf_counter()
                p=subprocess.Popen(args,stdout=messages,stderr=messages)
                _,status,r=os.wait4(p.pid,0)
                p.returncode=os.waitstatus_to_exitcode(status)
                messages.seek(0)
                msg=messages.read().decode()
                if status or out.stat().st_size!=refs[name]['bytes']:raise RuntimeError(msg)
                tiles.append(dict(name=name,elapsed=time.perf_counter()-a,cpu=r.ru_utime+r.ru_stime,rss_mib=r.ru_maxrss/1048576,major_faults=r.ru_majflt))
        elapsed=time.perf_counter()-start
        real=time.time()-stamp
        for name in manifest:
            out=Path(work)/(name+'.copc.laz')
            if digest(out,True)!=refs[name]['sha256']:raise ValueError(name)
            out.unlink()
        row=dict(batch=k+1,version=version,start=datetime.datetime.fromtimestamp(stamp).astimezone().isoformat(),
                 elapsed=elapsed,real=real,clock_gap=real-elapsed,peak_mib=max(t['rss_mib'] for t in tiles),
                 cpu=sum(t['cpu'] for t in tiles),tiles=tiles,before=state,after=snapshot())
        print(json.dumps(row),file=f,flush=True)
        print(k+1,version,round(elapsed,3),row['peak_mib'],round(row['cpu']/elapsed,2),flush=True)
        if abs(real-elapsed)>.25:raise RuntimeError("Interrupted clocks")
