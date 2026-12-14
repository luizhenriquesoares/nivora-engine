"""Kill and recover full Barcelona conversions. Run in an empty directory on Unix."""
from pathlib import Path
import tempfile, hashlib, subprocess, json, os, re, signal, sys, time
import laspy

base=Path(__file__).resolve().parent
exe=base.parent/'target/release/nivora'
src=Path(sys.argv[1]).resolve()
def sha(p):
    with p.open('rb') as f:
        return hashlib.file_digest(f,'sha256').hexdigest()
def timed(cmd):
    start=time.monotonic()
    p=subprocess.run(cmd,capture_output=True,text=True,timeout=240)
    if p.returncode:
        raise RuntimeError(p.stderr[-500:])
    return round(time.monotonic()-start,3),p.stderr

def test(file,meta,fraction,d):
    assert sha(file)==meta['sha256']
    out=d/'tile.copc.laz'
    cmd=[exe,'convert',file,'-o',out,'--wkt',base/'25831.wkt']
    ref_s,_=timed(cmd)
    expected=sha(out)
    out.unlink()
    cmd.append('--resume')
    cache=Path(str(out)+'.checkpoints')
    with subprocess.Popen(cmd,stderr=subprocess.PIPE,text=True) as p:
        try:
            for line in p.stderr:
                m=re.fullmatch(r'checkpoint nodes=(\d+)/(\d+)\n',line)
                if m:
                    completed,total=map(int,m.groups())
                    if completed>=fraction*total:
                        p.kill()
                        break
            else:
                raise RuntimeError('No interruption at checkpoint')
            assert p.wait(timeout=10)==-signal.SIGKILL
        finally:
            if p.poll() is None:p.kill()
    assert not out.exists()
    saved=len(list(cache.glob('node-*')))
    blocks=len(list(cache.glob('block-*')))
    assert completed<=saved<total
    if fraction==0.5:
        (cache/'node-0').write_bytes(b'corrupt')
        (cache/'block-0').write_bytes(b'corrupt')
        conflict=subprocess.run(cmd+['--node-size','12000'],capture_output=True,text=True)
        assert conflict.returncode and 'checkpoint input' in conflict.stderr and not out.exists()
    resumed_s,log=timed(cmd+['--threads','6'])
    match=re.search(r'recovered blocks=(\d+) nodes=(\d+)',log)
    used_blocks,used_nodes=map(int,match.groups())
    assert used_nodes==saved-int(fraction==0.5) and used_blocks==blocks-int(fraction==0.5)
    assert not cache.exists() and sha(out)==expected
    with laspy.CopcReader.open(out) as c:
        assert c.header.point_count==meta['points'] and c.header.parse_crs().to_epsg()==25831
        assert len(c.query(level=0))>0
    assert 'reused verified output' in subprocess.check_output(cmd,text=True)
    return dict(file=file.name,points=meta['points'],signal='SIGKILL',target=fraction,
                blocks_reused=used_blocks,blocks_saved=blocks,nodes_reused=used_nodes,nodes_saved=saved,nodes_total=total,
                clean_s=ref_s,resumed_s=resumed_s,sha256=expected,identical=True)
for (name,meta),fraction in zip(json.loads((base/'originals.json').read_text()).items(),[.25,.5,.75,.9]):
    print(name,flush=True)
    with tempfile.TemporaryDirectory() as tmp:
        row=test(src/name,meta,fraction,Path(tmp))
        print(row,flush=True)
        with open('recovery.jsonl','a') as f: print(json.dumps(row),file=f)
