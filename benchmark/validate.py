import sys,json,laspy,numpy as np,struct
from pathlib import Path
f,out=map(Path,sys.argv[1:])
def check(path):
 with laspy.open(path) as r:
  h=r.header
  assert h.parse_crs().to_epsg()==25831
  assert h.point_format.id==8 and 'Distance' in h.point_format.dimension_names
  hist=np.zeros(256,dtype='int64')
  sums=np.zeros(6,dtype='uint64')
  for b in r.chunk_iterator(500000):
   hist+=np.bincount(b.classification,minlength=256)
   for i,k in enumerate(['red','green','blue','nir','intensity','Distance']):
    sums[i]+=np.ascontiguousarray(b[k],dtype='<f8' if k=='Distance' else None).view('u1').sum(dtype='uint64')
  assert hist.sum()==h.point_count
  return hist,sums,h
cache=Path(f.stem+'.source.json')
if not cache.exists():
 hist,sums,h=check(f)
 cache.write_text(json.dumps([hist.tolist(),sums.tolist(),h.mins.tolist(),h.maxs.tolist()]))
hist,sums,lo,hi=json.loads(cache.read_text())
n=sum(hist)
if out.is_dir():
 m=json.loads((out/'metadata.json').read_text())
 assert m['points']==n and m['projection']=='EPSG:25831'
 attrs=m['attributes'];stride=sum(x['size'] for x in attrs)
 names=[x['name'] for x in attrs]
 idx=sum(x['size'] for x in attrs[:names.index('classification')])
 raw=out/'octree.bin'
 assert raw.stat().st_size==stride*n
 data=np.memmap(raw,mode='r',dtype='u1',shape=(n,stride))
 hh=np.bincount(data[:,idx],minlength=256)
 spans=sorted(set((off,size) for kind,mask,num,off,size in struct.iter_unpack('<BBIqq',(out/'hierarchy.bin').read_bytes()) if kind!=2 and size))
 pos=0
 for off,size in spans:
  assert pos==off
  pos+=size
 assert pos==stride*n
 result=dict(nodes=len(spans),attributes=names)
else:
 hh,ss,h=check(out)
 with laspy.CopcReader.open(out) as c:
  root=len(c.query(level=0))
  assert root>0
  if h.generating_software.startswith('Nivora'):
   # Query across the root split. Compare complete records against a
   # sequential scan of the same XYZ window in the original LAZ.
   from laspy.copc import Bounds
   mid=(np.array(lo)+hi)*0.5
   bounds=Bounds(mins=mid[:2]-50,maxs=mid[:2]+50)
   low=np.round((bounds.mins-h.offsets[:2])/h.scales[:2])
   high=np.round((bounds.maxs-h.offsets[:2])/h.scales[:2])
   window=c.query(bounds=bounds)
   with laspy.open(f) as source:
    assert np.array_equal(h.scales,source.header.scales) and np.array_equal(h.offsets,source.header.offsets)
    expected=[]
    for block in source.chunk_iterator(500000):
     mask=(block.X>=low[0])&(block.X<=high[0])&(block.Y>=low[1])&(block.Y<=high[1])
     expected.append(block.array[mask])
   def records(a):
    assert a.dtype.itemsize==42
    return np.sort(a.view('V42')).tobytes()
   assert len(window)>0 and records(window.array)==records(np.concatenate(expected))
 result=dict(distance_normalized=True,root=root,different_byte_sums=[k for k,a,b in zip(["red","green","blue","nir","intensity","Distance"],ss,sums) if a!=b],dimensions=str(h.point_format),distance_dtype=str(h.point_format.dimension_by_name("Distance").dtype),max_bounds_delta=float(np.max(np.abs(np.array([lo,hi])-[h.mins,h.maxs]))))
if 'window' in globals():result['matching_window_points']=len(window)
assert sum(hh)==n
result.update(classes_equal=bool(np.array_equal(hist,hh)),points=int(sum(hh)),epsg=25831)
print(json.dumps(result))
