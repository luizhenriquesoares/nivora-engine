"""Run the unmodified v0.4.1 test and sample power separately on macOS."""
import datetime, hashlib, json, os, re, subprocess, sys, time
from pathlib import Path
src,engine,dest = map(Path,sys.argv[1:])
dest.mkdir(exist_ok=False)
binary=engine/'target/release/nivora'
sha=hashlib.sha256(binary.read_bytes()).hexdigest()
if sha!='7eb1e6773cf315935d68d0f17aa321fa9d6b90c05324b001bef5b5f5e1fb53f0':
    raise ValueError('Different binary')
def sample(f):
    hw=subprocess.check_output(['ioreg','-r','-c','AppleSmartBattery'],text=True)
    power=subprocess.check_output(['pmset','-g','batt'],text=True).splitlines()[0]
    row={'timestamp':datetime.datetime.now().astimezone().isoformat(),'source':power}
    for key in ['ExternalConnected','ExternalChargeCapable','IsCharging','CurrentCapacity']:
        m=re.search(r'"'+key+r'" = (Yes|No|\d+)',hw)
        row[key]=m[1] if m else None
    print(json.dumps(row),file=f,flush=True)
with (dest/'power.jsonl').open('x') as f:
    sample(f)
    p=subprocess.Popen([sys.executable,engine/'benchmark/back_to_back.py',src,binary,dest/'batches.jsonl'])
    while p.poll() is None:
        try: p.wait(timeout=2)
        except subprocess.TimeoutExpired: sample(f)
    sample(f)
    print('Exit',p.returncode,flush=True)
    sys.exit(p.returncode)
