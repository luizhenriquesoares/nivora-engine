"""Regression across standard PF6-8, four-byte extra data and fallback widths."""
from pathlib import Path
import tempfile,sys,subprocess
import laspy
import numpy as np
from pyproj import CRS

def ordered(records):
    # Unique GPS time makes the comparison independent of COPC traversal.
    return records.array[np.argsort(records.gps_time)].tobytes()

def verify(root,exe,fmt,extra):
    rng=np.random.default_rng(815)
    h=laspy.LasHeader(point_format=fmt,version='1.4')
    h.add_crs(CRS.from_epsg(25831))
    if extra:
        h.add_extra_dim(laspy.ExtraBytesParams(name='Sample',type=extra))
    cloud=laspy.LasData(h)
    n=200013
    cloud.X=rng.integers(-500000,500000,n)
    cloud.Y=rng.integers(10,800000,n)
    cloud.Z=rng.integers(-5000,9000,n)
    cloud.gps_time=np.arange(n,dtype='f8')
    cloud.return_number=np.ones(n,dtype='u1')
    cloud.number_of_returns=cloud.return_number
    cloud.scanner_channel=rng.integers(0,4,n,dtype='u1')
    for key in ['intensity','red','green','blue','nir','Sample']:
        if key in cloud.point_format.dimension_names:
            cloud[key]=rng.integers(0,65535,n,dtype='u2')
    src=root/'source.laz'
    cloud.write(src)
    expected=ordered(laspy.read(src).points)
    outputs=[]
    for route in ['--disk','--compact']:
        dst=root/f'{fmt}-{extra}-{route}.copc.laz'
        subprocess.run([exe,'convert',src,'-o',dst,route,'--ram-mib','1228','--node-size','19000'],check=True,capture_output=True)
        with laspy.CopcReader.open(dst) as reader:
            points=reader.query()
            assert len(points)==n and ordered(points)==expected, (fmt,extra,route)
        outputs.append(dst.read_bytes())
    assert outputs[0]==outputs[1]
    print(f'PF{fmt} extra={extra} OK, {n} records, both routes')

with tempfile.TemporaryDirectory() as d:
    for fmt,extra in [(6,None),(7,None),(8,None),(8,'u4'),(7,'u2')]:
        verify(Path(d),sys.argv[1],fmt,extra)
