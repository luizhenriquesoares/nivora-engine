import json,sys,hashlib,time,os,tempfile,subprocess
from pathlib import Path
src,pdal,pot=[Path(x).resolve() for x in sys.argv[1:]]
base=Path(__file__).resolve().parent
exe=base.parent/'target/release/nivora'
log=Path('runs.jsonl')
done={(r['file'],r['tool']) for r in map(json.loads,log.read_text().splitlines())} if log.exists() else set()
for i,(name,meta) in enumerate(json.loads((base/'originals.json').read_text()).items()):
 f=src/name
 with f.open('rb') as fp:
  if hashlib.file_digest(fp,'sha256').hexdigest()!=meta['sha256']:raise ValueError(name)
 order=['Nivora','PDAL','Potree']
 for tool in order[i%3:]+order[:i%3]:
  if (name,tool) in done or tool not in os.getenv("TOOLS","PDAL Potree Nivora").split():continue
  with tempfile.TemporaryDirectory() as d:
   out=Path(d)/('pot' if tool=='Potree' else 'out.copc.laz')
   cmd={'Nivora':[exe,'convert',f,'-o',out,'--wkt',base/'25831.wkt'],
        'PDAL':[pdal,'translate',f,out,'--readers.las.override_srs=EPSG:25831','--writers.copc.extra_dims=all','--writers.copc.forward=all','--writers.copc.a_srs=EPSG:25831'],
        'Potree':[pot,f,'-o',out,'--projection','EPSG:25831']}[tool]
   print(name,tool,flush=True)
   with tempfile.TemporaryFile() as buf:
    start=time.perf_counter()
    proc=subprocess.Popen(cmd,cwd=d,stdout=buf,stderr=buf)
    _,status,r=os.wait4(proc.pid,0)
    sec=time.perf_counter()-start
    proc.returncode=os.waitstatus_to_exitcode(status)
    if proc.returncode:
     buf.seek(0);raise RuntimeError(buf.read()[-1200:])
   row=dict(file=name,tool=tool,points=meta['points'],seconds=sec,cpu_s=r.ru_utime+r.ru_stime,rss_mib=r.ru_maxrss/(1048576 if sys.platform=='darwin' else 1024),output_bytes=sum(p.stat().st_size for p in out.rglob('*') if p.is_file()) if out.is_dir() else out.stat().st_size)
   print(row,flush=True)
   row['validation']=json.loads(subprocess.check_output([sys.executable,base/'validate.py',f,out]))
   with log.open('a') as h:print(json.dumps(row),file=h)
