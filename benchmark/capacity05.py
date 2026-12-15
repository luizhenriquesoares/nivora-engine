"""Plan-only LAS headers. There is deliberately no point payload."""
from pathlib import Path
import tempfile, struct, json, subprocess
base=Path(__file__).resolve().parent
exe=base.parent/'target/release/nivora'
with tempfile.TemporaryDirectory() as work:
    path=Path(work)/'header.las'
    for n in [2**32-2,2**32-1,2**32,5487049547,68588119339]:
        h=bytearray(375)
        h[:4]=b'LASF'
        h[24:26]=bytes([1,4])
        struct.pack_into('<HIIBH',h,94,375,375,0,8,42)
        struct.pack_into('<3d',h,131,.001,.001,.001)
        struct.pack_into('<QQ',h,247,n,n)
        path.write_bytes(h)
        plan=json.loads(subprocess.check_output([exe,'convert',path,'--plan','--wkt',base/'25831.wkt','-o',path.with_suffix('.copc.laz'),'--packed-mib','200000']))
        assert plan['points']==n and plan['record_bytes']==n*42
        assert plan['route']==('disk' if n>=2**32 else 'memory')
        print(json.dumps(plan))
