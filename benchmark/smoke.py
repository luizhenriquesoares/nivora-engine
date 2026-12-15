"""Small end-to-end regression, independent of Barcelona data."""
from pathlib import Path
import tempfile, subprocess, laspy, numpy as np
from pyproj import CRS
exe=Path(__file__).resolve().parents[1]/'target/release/nivora'
with tempfile.TemporaryDirectory() as d:
    d=Path(d)
    for fmt in [6,7,8]:
        h=laspy.LasHeader(version="1.4",point_format=fmt)
        h.add_crs(CRS.from_epsg(25831))
        h.add_extra_dim(laspy.ExtraBytesParams(name='Distance',type=np.int32))
        a=laspy.LasData(h)
        n=70001
        i=np.arange(n)
        a.X=i; a.Y=(i*167)%50000; a.Z=i%2000
        a.gps_time=1000+i*0.25
        a.return_number=np.ones(n,dtype=np.uint8); a.number_of_returns=np.ones(n,dtype=np.uint8)
        a.classification=np.array([1,12,95,255],dtype=np.uint8)[i%4]
        a.overlap=(i//4)%2; a.scan_angle=i%3000-1500
        a.Distance=i-500
        if fmt>=7:a.red=i%65536
        if fmt==8:a.nir=(i*2)%65536
        src=d/f'{fmt}.laz';out=d/f'{fmt}.copc.laz'
        a.write(src)
        cmd=[exe,'convert',src,'-o',out,'--node-size','10000']
        subprocess.run(cmd,check=True)
        with laspy.CopcReader.open(out) as c:
            b=c.query()
            assert len(b)==n and c.header.parse_crs().to_epsg()==25831
            assert b.array[np.argsort(b.X)].tobytes()==a.points.array.tobytes()
        assert subprocess.run(cmd,capture_output=True).returncode!=0
        for mode,options in [('single',['--threads','1']),('spill',['--packed-mib','0']),('compact',['--compact'])]:
            other=d/f'{mode}-{fmt}.copc.laz'
            subprocess.run([exe,'convert',src,'-o',other,'--node-size','10000',*options],check=True)
            with laspy.CopcReader.open(other) as c:
                b=c.query()
                assert b.array[np.argsort(b.X)].tobytes()==a.points.array.tobytes()
            if mode=='single':
                assert other.read_bytes()==out.read_bytes()
    bad=d/'bad.laz'; bad.write_bytes(b'bad')
    assert subprocess.run([exe,'convert',bad,'-o',d/'bad.copc.laz'],capture_output=True).returncode!=0
    assert not (d/'bad.copc.laz').exists()
    print('OK 6/7/8, all record bytes, existing destination and invalid input')
