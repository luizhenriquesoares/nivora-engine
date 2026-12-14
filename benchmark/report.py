"""Generate the Barcelona report from the twelve validated conversions."""
from pathlib import Path
import json,csv
rows=list(map(json.loads,Path("runs.jsonl").read_text().splitlines()))
tools=['Nivora','PDAL','Potree']
src=json.loads((Path(__file__).parent/'originals.json').read_text())
assert len(rows)==12 and {(r['file'],r['tool']) for r in rows}=={(f,t) for t in tools for f in src}
for r in rows:
    v=r['validation']
    assert v['classes_equal'] and v['points']==src[r['file']]['points'] and v['epsg']==25831
    if r['tool']=='Nivora':assert v['matching_window_points']>0
    if r['tool']!='Potree':
        assert not v['different_byte_sums'] and v['max_bounds_delta']<0.00001
with open('runs.csv','w') as f:
    w=csv.DictWriter(f,fieldnames=list(rows[0])[:-1],extrasaction='ignore')
    w.writeheader();w.writerows(rows)
totals={}
points=sum(x['points'] for x in src.values())
size=sum(x['bytes'] for x in src.values())
for t in tools:
    a=[x for x in rows if x['tool']==t]
    sec=sum(x['seconds'] for x in a)
    totals[t]=dict(seconds=sec,cpu_s=sum(x['cpu_s'] for x in a),rss_mib=max(x['rss_mib'] for x in a),output_bytes=sum(x['output_bytes'] for x in a),million_pts_s=points/sec/1e6)
print(points,size,totals)
Path('summary.json').write_text(json.dumps(totals,indent=2))
def fmt(x,n=2):
    return f'{x:,.{n}f}'

def change(new,old):
    return f'{(new/old-1)*100:+.1f}%'

names=dict(Nivora='Nivora · COPC',PDAL='PDAL · COPC',Potree='PotreeConverter · 2.0')
current=totals['Nivora']
s=f"""# Nivora Engine 0.2 | Barcelona benchmark

**{fmt(points,0)} points across four full tiles** · {fmt(size/1e6)} MB of LAZ · EPSG:25831 · December 14, 2026

Nivora converted the four tiles in **{fmt(current['seconds'])} seconds**. Elapsed time changed by {change(current['seconds'],totals['Potree']['seconds'])} relative to PotreeConverter and {change(current['seconds'],totals['PDAL']['seconds'])} relative to PDAL. Peak RSS changed by {change(current['rss_mib'],totals['Potree']['rss_mib'])} relative to PotreeConverter.

PDAL is the direct comparison for COPC output. PotreeConverter produced its own uncompressed octree in this test.

| Converter and output | Elapsed (s) | Total CPU (s) | Peak RSS (MiB) | Output (MB) | Million points/s |
|---|---:|---:|---:|---:|---:|
"""
for t,x in totals.items():
    s+=f"| {names[t]} | {fmt(x['seconds'])} | {fmt(x['cpu_s'])} | {fmt(x['rss_mib'],1)} | {fmt(x['output_bytes']/1e6)} | {fmt(x['million_pts_s'],3)} |\n"
s+="""
## Elapsed time by tile

| LAZ | Points | Nivora (s) | PDAL (s) | PotreeConverter (s) |
|---|---:|---:|---:|---:|
"""
for f,m in src.items():
    s+='| '+f+' | '+fmt(m['points'],0)+' | '+' | '.join(fmt(next(r['seconds'] for r in rows if r['file']==f and r['tool']==t)) for t in tools)+' |\n'
old=[r for r in map(json.loads,(Path(__file__).parent/'v01.jsonl').read_text().splitlines()) if r['tool']=='Nivora']
assert len(old)==4
prev=sum(r['seconds'] for r in old)
peak=max(r['rss_mib'] for r in old)
s+=f"""
## Changes since v0.1

In an earlier session, v0.1 took {fmt(prev)} seconds and reached {fmt(peak,1)} MiB on the same inputs. Relative to that baseline, elapsed time changed by {change(current['seconds'],prev)} and peak RSS by {change(current['rss_mib'],peak)}.

Total CPU time went from {fmt(sum(r['cpu_s'] for r in old))} to {fmt(current['cpu_s'])} seconds ({change(current['cpu_s'],sum(r['cpu_s'] for r in old))}). This trade-off matters for services billed by CPU usage. Both versions compress in parallel. The v0.2 in-memory path also reads records in parallel and avoids expanding each point and staging it on disk before indexing.

## Peak memory and spatial validation

| Tile | Nivora (MiB) | PDAL (MiB) | Potree (MiB) | Matching records in query window |
|---|---:|---:|---:|---:|
"""
for f in src:
    group={r['tool']:r for r in rows if r['file']==f}
    s+='| '+f+' | '+' | '.join(fmt(group[t]['rss_mib'],1) for t in tools)+' | '+fmt(group['Nivora']['validation']['matching_window_points'],0)+' |\n'
s+="""
## Validation

- The runner verified all four original files against their SHA-256 checksums. Each tool processed the full inputs without cropping, interpolation or rewriting.
- All twelve outputs matched the source point count, coordinate reference system and classification histogram. Nivora reads class 12 independently of the overlap bit.
- We read all eight COPC outputs with laspy and queried level zero with CopcReader. XYZ bounds matched. Byte sums matched for RGB, NIR, intensity and Distance after converting Distance to float64. Aggregate checks alone cannot establish point-by-point equality.
- For each Nivora COPC, we queried a 100 × 100 m window at the center of the tile. We sorted the full 42-byte records and compared them byte for byte with an independent scan of the original LAZ.
- For Potree, we checked metadata, record size and coverage of unique physical ranges in the hierarchy. We did not compare every attribute against the COPC files.
- A separate test used three synthetic clouds of 70,001 points each. All record bytes matched after sorting by X for point formats 6, 7 and 8.

## Test conditions and limitations

We used a MacBook Air M4 with 16 GiB of RAM, macOS arm64, a Rust release build, PDAL 2.10.0 and the [Mac-specific PotreeConverter build](../docs/guide.md#reference-environment). Each table includes one validated conversion per tool and tile. We ran tools sequentially and repeated the first Nivora tile with the final 100,000-record block size after a 500,000-record pilot. We did not control cache state or randomize run order. Background development activity may have affected timings.

Inputs came from the SSD. All tools wrote output and working files to the same 2.5 GiB RAM disk. Peak RSS is the largest child process resident set size, excluding the RAM disk and validator. Elapsed time includes process startup and writes through exit, without a forced fsync. CPU time sums user and system time across threads. Validation ran outside the timed interval. MB uses decimal units and MiB uses binary units.

These measurements cover local conversion. For server sizing, repeat the benchmark on Linux with a physical SSD, multiple runs and equal CPU and memory limits. Browser latency, cloud cost and visual quality were outside the scope of this test.

Data source — LiDAR Territorial v3r1 © ICGC 2021–2023, [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). See the [reproduction instructions](../docs/guide.md#reproduce-the-benchmark).
"""
Path('Barcelona.md').write_text(s)
