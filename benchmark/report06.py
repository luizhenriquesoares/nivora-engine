"""Audit the recorded workloads before writing the benchmark summary."""
import json, statistics, hashlib
from pathlib import Path
base=Path(__file__).resolve().parent
def read(name):return list(map(json.loads,(base/name).read_text().splitlines()))
manifest=json.loads((base/'originals.json').read_text())
ref={r['tile']:r for r in read('stream05.jsonl')}
def verify(rows,goal):
    total=points=0
    elapsed=peak=0.0
    for i,r in enumerate(rows):
        name=list(manifest)[i%4]
        assert total<goal and r['tile']==name and r['i']==i+1
        assert r['route']=='memory' and r['shift_x']==(i//4)*4000
        assert r['points']==manifest[name]['points']
        assert r['output_bytes']==ref[name]['bytes']
        total+=manifest[name]['bytes']
        points+=r['points']
        peak=max(peak,r['rss_mib'])
        assert total==r['total_bytes'] and points==r['total_points']
        assert r['elapsed']>elapsed and r['peak_mib']==peak
        elapsed=r['elapsed']
    assert total>=goal
    return dict(tiles=len(rows),input_bytes=total,points=points,wall_seconds=elapsed,peak_worker_mib=peak,median_tile_seconds=statistics.median(r['wall'] for r in rows),counted_output_bytes=sum(r['output_bytes'] for r in rows),million_points_sec=points/elapsed/1e6)
if __name__=='__main__':
    replay=verify(read('replay06.jsonl'),80_000_000_000)
    short=verify(read('verify06.jsonl'),sum(m['bytes'] for m in manifest.values()))
    c=read('compact06.jsonl')
    assert [r['tile'] for r in c]==list(manifest)
    assert all(r['bytes']==ref[r['tile']]['bytes'] for r in c)
    raw=max(r['raw_root_bytes'] for r in c)
    compact=max(r['scratch_peak_bytes'] for r in c)
    result=dict(replay_pilot=replay,replay_release=short,compact_release=dict(wall_seconds=sum(r['wall'] for r in c),peak_worker_mib=max(r['rss_mib'] for r in c),raw_scratch_lower_bound=raw,compact_peak_scratch=compact,min_peak_saving_pct=100*(1-compact/raw),min_per_tile_saving_pct=min(100*(1-r['scratch_peak_bytes']/r['raw_root_bytes']) for r in c)),interruption=json.loads((base/'interrupt06.json').read_text()))
    print(json.dumps(result,indent=2))
