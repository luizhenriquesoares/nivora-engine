"""Simulate SIGKILL during disk-backed input and a missing final receipt on Unix."""
from pathlib import Path
import tempfile, hashlib, subprocess, json, signal, sys, time
import laspy

base=Path(__file__).resolve().parent
exe=base.parent/'target/release/nivora'
with tempfile.TemporaryDirectory() as work:
    d=Path(work)
    src=d/'input.laz'
    with laspy.open(Path(sys.argv[1])/'430583.laz') as r:
        with laspy.open(src,mode='w',header=r.header) as w:
            w.write_points(r.read_points(1000000))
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
    assert 5<=saved<16
    manifest=(cache/'manifest.json').read_bytes()
    result=subprocess.run(cmd,check=True,capture_output=True,text=True)
    assert f'recovered blocks={saved} nodes=0' in result.stderr
    assert hashlib.sha256(out.read_bytes()).hexdigest()==expected and not cache.exists()
    # Reconstruct the narrow interval between the two no-clobber renames.
    receipt=Path(str(out)+'.nivora.json')
    cache.mkdir()
    (cache/'manifest.json').write_bytes(manifest)
    receipt.rename(cache/'pending.json')
    assert 'reused verified output' in subprocess.check_output(cmd,text=True)
    assert not cache.exists() and json.loads(receipt.read_text())['output_sha256']==expected
    print(json.dumps(dict(points=1000000,blocks_reused=saved,sha256=expected,identical=True,receipt_recovered=True)))
