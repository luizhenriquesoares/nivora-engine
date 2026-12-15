"""Simulate SIGKILL during disk-backed input and a missing final receipt on Unix."""
from pathlib import Path
import tempfile, hashlib, subprocess, json, signal, sys, time


base=Path(__file__).resolve().parent
exe=base.parent/'target/release/nivora'
with tempfile.TemporaryDirectory() as work:
    d=Path(work)
    src=Path(sys.argv[1])/'430583.laz'
    out=d/'result.copc.laz'
    cmd=[exe,'convert',src,'-o',out,'--packed-mib','0','--wkt',base/'25831.wkt']
    subprocess.run(cmd,check=True)
    expected=hashlib.sha256(out.read_bytes()).hexdigest()
    out.unlink()
    cmd.append('--resume')
    cache=Path(str(out)+'.checkpoints')
    with subprocess.Popen(cmd) as proc:
        deadline=time.monotonic()+30
        try:
            while not (cache/'block-4').exists():
                if proc.poll() is not None or time.monotonic()>deadline:
                    raise RuntimeError("no checkpoint")
                time.sleep(.002)
        finally:
            if proc.poll() is None:proc.kill()
        assert proc.wait()==-signal.SIGKILL
    assert not out.exists()
    saved=len(list(cache.glob('block-*')))
    assert 1<=saved<228
    manifest=(cache/'manifest.json').read_bytes()
    result=subprocess.run(cmd,check=True,capture_output=True,text=True)
    assert f'recovered blocks={saved} nodes=0' in result.stderr
    assert hashlib.sha256(out.read_bytes()).hexdigest()==expected and not cache.exists()
    out.unlink()
    Path(str(out)+'.nivora.json').unlink()
    with subprocess.Popen(cmd) as proc:
        deadline=time.monotonic()+60
        try:
            while not (cache/'node-0').exists():
                if proc.poll() is not None or time.monotonic()>deadline:
                    raise RuntimeError('missing compressed node')
                time.sleep(.002)
        finally:
            if proc.poll() is None:proc.kill()
        assert proc.wait()==-signal.SIGKILL
    nodes=len(list(cache.glob('node-*')))
    assert nodes>0 and not out.exists()
    (cache/'block-0').write_bytes(b'broken')
    result=subprocess.run(cmd+['--threads','6'],check=True,capture_output=True,text=True)
    assert f'recovered blocks=227 nodes={nodes}' in result.stderr,result.stderr[-500:]
    assert hashlib.sha256(out.read_bytes()).hexdigest()==expected and not cache.exists()
    # Reconstruct the narrow interval between the two no-clobber renames.
    receipt=Path(str(out)+'.nivora.json')
    cache.mkdir()
    (cache/'manifest.json').write_bytes(manifest)
    receipt.rename(cache/'pending.json')
    assert 'reused verified output' in subprocess.check_output(cmd,text=True)
    assert not cache.exists() and json.loads(receipt.read_text())['output_sha256']==expected
    print(json.dumps(dict(points=22701992,blocks_reused=saved,nodes_reused=nodes,valid_blocks_reused=227,sha256=expected,identical=True,receipt_recovered=True)))
