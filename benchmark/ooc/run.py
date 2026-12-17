"""Unix, Python 3.11+. Isolate each RSS measurement with wait4."""
import argparse, hashlib, json, os, re, subprocess, sys, tempfile, time
from pathlib import Path
p=argparse.ArgumentParser()
p.add_argument('source',type=Path)
p.add_argument('baseline')
p.add_argument('candidate')
p.add_argument('--work',type=Path,required=True)
p.add_argument('--wkt')
p.add_argument('--spill-dir',type=Path)
p.add_argument('--candidate-only',action='store_true')
p.add_argument('--pairs',type=int,default=3)
p.add_argument('--baseline-first',action='store_true')
p.add_argument('--auto-route',action='store_true')
a=p.parse_args()
def sha(path):
    with open(path,'rb') as f:
        return hashlib.file_digest(f,'sha256').hexdigest()
def normalized(path):
    # LAS 1.4 generating software occupies bytes [58,90).
    with path.open('rb') as f:
        header = f.read(90)
        if not header[58:].startswith(b'Nivora Engine '):
            raise ValueError('unexpected LAS producer')
        digest = hashlib.sha256(header[:58] + bytes(32))
        return hashlib.file_digest(f,lambda: digest).hexdigest()
original=sha(a.source)
expected=None
for pair in range(a.pairs):
    runs=[('candidate',a.candidate),('baseline',a.baseline)]
    if a.candidate_only: runs=runs[:1]
    for label,exe in (runs[::-1] if bool(pair%2) != a.baseline_first else runs):
        with tempfile.TemporaryDirectory(dir=a.work) as tmp:
            out=Path(tmp)/'result.copc.laz'
            cmd=[exe,'convert',a.source,'-o',out,'--threads','10','--ram-mib','1228']
            if not a.auto_route: cmd.append('--compact')
            if a.spill_dir: cmd+=['--spill-dir',a.spill_dir]
            if a.wkt: cmd+=['--wkt',a.wkt]
            with tempfile.TemporaryFile() as logs:
                t=time.perf_counter()
                child=subprocess.Popen(cmd,stdout=logs,stderr=logs)
                _,status,u=os.wait4(child.pid,0)
                elapsed=time.perf_counter()-t
                child.returncode=os.waitstatus_to_exitcode(status)
                logs.seek(0)
                log=logs.read().decode()
            if child.returncode: raise RuntimeError(log)
            rss=u.ru_maxrss*(1 if sys.platform=='darwin' else 1024)
            digest=sha(out)
            comparable=normalized(out)
            if expected is None: expected=comparable
            row=dict(route="auto" if a.auto_route else "compact",pair=pair,spill=str(a.spill_dir or a.work),build=label,exe_sha=sha(exe),source_sha=original,input_bytes=a.source.stat().st_size,
                     seconds=elapsed,rss_mib=rss/2**20,output_bytes=out.stat().st_size,sha256=digest,normalized_sha256=comparable,
                     points=int(re.search(r'(\d+) points,',log)[1]),**{k:int(v) for k,v in re.findall(r'(scratch_peak_bytes|scratch_written_bytes|reread_blocks)=(\d+)',log)})
            print(json.dumps(row),flush=True)
            if comparable!=expected or not 0<rss<1.2*2**30: raise RuntimeError('output mismatch or RSS limit exceeded')
