"""Generate two deterministic synthetic PF8 survey tiles for segmented stress tests."""
import sys
import laspy
import numpy as np
from pyproj import CRS
for tile in range(2):
    rng = np.random.default_rng(815 + tile)
    h = laspy.LasHeader(point_format=8, version="1.4")
    h.scales = np.full(3, .001)
    h.offsets = np.array([430000.+tile*1000, 4580000., 0.])
    h.add_crs(CRS.from_epsg(25831))
    h.add_extra_dim(laspy.ExtraBytesParams(name="Sample", type="u4"))
    with laspy.open(f"{sys.argv[1]}/tile{tile}.laz", mode="w", header=h) as out:
        for i in range(20):
            n = 200000
            p = laspy.ScaleAwarePointRecord.zeros(n, header=h)
            p.X[:] = rng.integers(0,1000000,n)
            p.Y[:] = rng.integers(0,1000000,n)
            p.Z[:] = rng.integers(0,100000,n)
            p.gps_time[:] = 100000 + (i*n+np.arange(n))*.00001
            p.return_number[:] = p.number_of_returns[:] = 1
            for field in ("intensity","red","green","blue","nir"):
                p[field][:] = rng.integers(0,65536,n)
            p.Sample[:] = rng.integers(0,2**32,n)
            out.write_points(p)
