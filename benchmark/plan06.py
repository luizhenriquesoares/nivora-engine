from pathlib import Path
import tempfile, json, subprocess, sys
base=Path(__file__).resolve().parent
exe=base.parent/'target/release/nivora'
with tempfile.TemporaryDirectory() as work:
    dest=Path(work)/'test.copc.laz'
    cmd=[exe,'convert',Path(sys.argv[1])/'430583.laz','--wkt',base/'25831.wkt','-o',dest,'--threads','10','--plan']
    for options,route in [([], 'memory'),(['--packed-mib','0'],'disk'),(['--compact'],'compact'),(['--ram-mib','512'],'compact')]:
        plan=json.loads(subprocess.check_output(cmd+options))
        assert plan['route']==route
        if '--ram-mib' in options:assert 1<=plan['threads']<10
    for extra in [['--ram-mib','256'],['--threads','0']]:
        assert subprocess.run(cmd+extra,capture_output=True).returncode
    assert not dest.exists()
    print('Adaptive plan checks passed')
