"""Measure compact partitions and compare to historical COPC bytes."""
from pathlib import Path
import tempfile, hashlib, subprocess, time, sys, os, json, re
import laspy
base=Path(__file__).resolve().parent
src=Path(sys.argv[1])
exe=base.parent/'target/release/nivora'
manifest=json.loads((base/'originals.json').read_text())
ref={r['tile']:r['sha256'] for r in map(json.loads,(base/'stream05.jsonl').read_text().splitlines())}
with tempfile.TemporaryDirectory() as work, open(sys.argv[2],'x') as log:
    out=Path(work)/'tile.copc.laz'
    for name,m in manifest.items():
        with (src/name).open('rb') as f:
            assert hashlib.file_digest(f,'sha256').hexdigest()==m['sha256']
        args=[exe,'convert',src/name,'--wkt',base/'25831.wkt','-o',out,'--threads','10','--compact']
        with tempfile.TemporaryFile() as f:
            start=time.monotonic()
            p=subprocess.Popen(args,stdout=f,stderr=f)
            _,status,r=os.wait4(p.pid,0)
            dt=time.monotonic()-start
            p.returncode=os.waitstatus_to_exitcode(status)
            f.seek(0)
            msg=f.read().decode()
        if status:raise RuntimeError(msg)
        with out.open('rb') as f:
            h=bytearray(f.read(375))
            assert h[58:90].rstrip(b'\0') in (b'Nivora Engine 0.6.0', b'Nivora Engine 0.6.1')
            digest=hashlib.sha256(h)
            h[74:77]=b'5.0'
            check=hashlib.sha256(h)
            while part:=f.read(1048576):
                digest.update(part)
                check.update(part)
            assert check.hexdigest()==ref[name],name
        with laspy.CopcReader.open(str(out)) as reader:
            assert reader.header.point_count==m['points']
            root=len(reader.query(level=0))
        rss=r.ru_maxrss/(1048576 if sys.platform=='darwin' else 1024)
        stats={k:int(v) for k,v in re.findall(r'(scratch_peak_bytes|scratch_written_bytes|reread_blocks)=(\d+)',msg)}
        lower_bound=(m['points']-root)*m['record_bytes']
        row=dict(tile=name,wall=dt,rss_mib=rss,sha256=digest.hexdigest(),bytes=out.stat().st_size,raw_root_bytes=lower_bound,**stats)
        assert stats['scratch_peak_bytes']<lower_bound*.2
        print(json.dumps(row),file=log,flush=True)
        print(row,flush=True)
        out.unlink()
