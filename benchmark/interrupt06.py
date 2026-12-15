"""Compact mode persists compressed nodes only. Exercise a kill and a corrupt node."""
from pathlib import Path
import tempfile, hashlib, subprocess, signal, time, sys, json
import laspy
base=Path(__file__).resolve().parent
exe=base.parent/'target/release/nivora'
with tempfile.TemporaryDirectory() as work:
    d=Path(work)
    src=d/'input.laz'
    with laspy.open(Path(sys.argv[1])/'430583.laz') as r:
        with laspy.open(src,mode='w',header=r.header) as w:
            for i in range(12):w.write_points(r.read_points(100000))
    out=d/'result.copc.laz'
    cmd=[exe,'convert',src,'-o',out,'--compact','--node-size','12000','--wkt',base/'25831.wkt','--threads','2']
    subprocess.run(cmd,check=True,stdout=sys.stderr)
    expected=hashlib.sha256(out.read_bytes()).hexdigest()
    out.unlink()
    cmd.append('--resume')
    cache=Path(str(out)+'.checkpoints')
    with subprocess.Popen(cmd) as proc:
        deadline=time.monotonic()+60
        try:
            while not (cache/'node-1').exists():
                if proc.poll() is not None or time.monotonic()>deadline:
                    raise RuntimeError('missing compressed checkpoint')
                time.sleep(.001)
        finally:
            if proc.poll() is None:proc.kill()
        assert proc.wait()==-signal.SIGKILL
    nodes=len(list(cache.glob('node-*')))
    assert nodes>=2 and not out.exists() and not list(cache.glob('block-*'))
    (cache/'node-0').write_bytes(b'broken')
    cmd[cmd.index('--threads')+1]='3'
    result=subprocess.run(cmd,check=True,capture_output=True,text=True)
    assert f'recovered blocks=0 nodes={nodes-1}' in result.stderr,result.stderr[-500:]
    assert hashlib.sha256(out.read_bytes()).hexdigest()==expected and not cache.exists()
    assert 'reused verified output' in subprocess.check_output(cmd,text=True)
    print(json.dumps(dict(points=1200000,nodes_reused=nodes-1,bad_nodes=1,sha256=expected,identical=True)))
