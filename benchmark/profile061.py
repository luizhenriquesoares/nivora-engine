import os,subprocess,sys,time,json,re,hashlib,tempfile
from pathlib import Path
src=Path(sys.argv[1])
base=Path(__file__).resolve().parent
inputs=json.loads((base/'originals.json').read_text())
ref={r['tile']:r for r in map(json.loads,(base/'compact06.jsonl').read_text().splitlines())}
for name,m in inputs.items():
 with (src/name).open('rb') as f:assert hashlib.file_digest(f,'sha256').hexdigest()==m['sha256']
with tempfile.TemporaryDirectory() as d:
 for binary in sys.argv[2:]:
    start=time.monotonic()
    rows=[]
    for name in inputs:
        out=Path(d)/(name+'.copc.laz')
        with tempfile.TemporaryFile() as log:
            p=subprocess.Popen([binary,'convert',src/name,'--wkt',base/'25831.wkt','-o',out,'--threads','10'],stdout=log,stderr=log)
            _,status,r=os.wait4(p.pid,0)
            p.returncode=os.waitstatus_to_exitcode(status)
            log.seek(0)
            msg=log.read().decode()
        if status:raise RuntimeError(msg)
        times={k:float(v)*({'ms':.001,'s':1,'µs':.000001}[u]) for k,v,u in re.findall(r'(read|index|encode) ([\d.]+)(ms|s|µs)',msg)}
        rows.append(dict(tile=name,rss_mib=r.ru_maxrss/1048576,**times))
    wall=time.monotonic()-start
    for name in inputs:
        out=Path(d)/(name+'.copc.laz')
        with out.open('rb') as f:
            h=bytearray(f.read(375))
            h[58:90]=b'Nivora Engine 0.6.0'.ljust(32,b'\0')
            digest=hashlib.sha256(h)
            while b:=f.read(1048576):digest.update(b)
            assert digest.hexdigest()==ref[name]['sha256']
        out.unlink()
    print(json.dumps(dict(build=Path(binary).name,wall=wall,peak=max(r['rss_mib'] for r in rows),stages={k:sum(r.get(k,0) for r in rows) for k in ['read','index','encode']},tiles=rows)),flush=True)
