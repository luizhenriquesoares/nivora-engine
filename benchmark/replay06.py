"""One worker at a time. Stop after the first complete tile reaching the byte target."""
import os, json, hashlib, subprocess, sys, time
from pathlib import Path
base=Path(__file__).resolve().parent
src=Path(sys.argv[1])
exe=Path(os.environ.get('NIVORA',base.parent/'target/release/nivora')).resolve()
target=int(sys.argv[3]) if len(sys.argv)>3 else 80_000_000_000
manifest=json.loads((base/'originals.json').read_text())
for name,m in manifest.items():
    with (src/name).open('rb') as f:
        assert hashlib.file_digest(f,'sha256').hexdigest()==m['sha256']
with open(sys.argv[2],'x') as log:
    total=points=peak=i=0
    start=time.monotonic()
    while total<target:
        name=list(manifest)[i%4]
        m=manifest[name]
        args=[exe,'replay',src/name,'--wkt',base/'25831.wkt','--threads','10','--shift-x',str(4000*(i//4))]
        before=time.monotonic()
        p=subprocess.Popen(args,stdout=subprocess.PIPE,stderr=subprocess.PIPE)
        _,status,usage=os.wait4(p.pid,0)
        p.returncode=os.waitstatus_to_exitcode(status)
        if status:raise RuntimeError(p.stderr.read())
        row=json.loads(p.stdout.read())
        assert row['points']==m['points'] and row['route']=='memory' and row['output_bytes']>0
        total+=m['bytes']
        points+=row['points']
        rss=usage.ru_maxrss/(1048576 if sys.platform=='darwin' else 1024)
        peak=max(peak,rss)
        i+=1
        row.update(i=i,tile=name,wall=time.monotonic()-before,rss_mib=rss,elapsed=time.monotonic()-start,total_bytes=total,total_points=points,peak_mib=peak)
        print(json.dumps(row),file=log,flush=True)
    print(row)
