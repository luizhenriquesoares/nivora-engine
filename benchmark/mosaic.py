"""Generate one synthetic LAS 1.4 LAZ tree with disjoint copies of a survey."""
import argparse, laspy, numpy as np
from pathlib import Path
p=argparse.ArgumentParser()
p.add_argument('source',type=Path)
p.add_argument('output',type=Path)
p.add_argument('--copies',type=int,default=4)
a=p.parse_args()
with laspy.open(a.source) as source:
    h=source.header.copy()
step=int(np.ceil((h.maxs[0]-h.mins[0]+10)/h.scales[0]))
if a.copies<1 or (h.maxs[0]-h.offsets[0])/h.scales[0]+step*(a.copies-1)>=2**31:
    raise ValueError('invalid extent')
with a.output.open('xb') as f, laspy.open(f,mode='w',header=h,do_compress=True,closefd=False) as dest:
    for i in range(a.copies):
        with laspy.open(a.source) as src:
            for pts in src.chunk_iterator(500000):
                pts.X[:]+=i*step
                dest.write_points(pts)
        print(i+1, f.tell(),flush=True)
