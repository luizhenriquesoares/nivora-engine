"""Verify direct and fallback decoding, final partial chunks, and mixed scanner channels."""
import subprocess
import tempfile
from pathlib import Path
import laspy
import numpy as np
from pyproj import CRS

exe=Path(__file__).resolve().parents[1]/'target/release/nivora'
with tempfile.TemporaryDirectory() as work:
    root=Path(work)
    for count in (255,256,257,50000,100001,510001):
        h=laspy.LasHeader(version='1.4',point_format=8)
        h.add_crs(CRS.from_epsg(25831))
        h.add_extra_dim(laspy.ExtraBytesParams(name='Distance',type=np.int32))
        a=laspy.LasData(h)
        i=np.arange(count)
        a.X=i
        a.Y=(i*173)%17000
        a.Z=i%317
        a.scanner_channel=(i//(7 if count<50000 else 1024))%4
        a.gps_time=1000+i*0.25
        a.return_number=np.ones(count,dtype=np.uint8)
        a.number_of_returns=np.ones(count,dtype=np.uint8)
        a.red=i%65536
        a.green=65535-a.red
        a.blue=i%256
        a.nir=i%32768
        a.Distance=i-1000
        outputs=[]
        for ext,threads in [('las',1),('laz',10)]:
            src=root/f'{count}.{ext}'
            dst=root/f'{count}-{ext}.copc.laz'
            a.write(src)
            subprocess.run([exe,'convert',src,'-o',dst,'--threads',str(threads)],check=True)
            with laspy.CopcReader.open(dst) as c:
                b=c.query()
                assert b.array[np.argsort(b.X)].tobytes()==a.points.array.tobytes()
            outputs.append(dst.read_bytes())
        assert outputs[0]==outputs[1]
        print(count,'records verified')
