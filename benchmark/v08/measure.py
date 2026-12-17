"""Unix, Python 3.9+. Run one command, report wall time and peak RSS from wait4.
Usage: measure.py LABEL -- COMMAND...   Appends one JSON line to stdout."""
import json, os, re, subprocess, sys, tempfile, time
i = sys.argv.index('--')
label, cmd = ' '.join(sys.argv[1:i]), sys.argv[i + 1:]
with tempfile.TemporaryFile() as logs:
    t = time.perf_counter()
    child = subprocess.Popen(cmd, stdout=logs, stderr=logs)
    _, status, u = os.wait4(child.pid, 0)
    elapsed = time.perf_counter() - t
    logs.seek(0)
    log = logs.read().decode(errors='replace')
code = os.waitstatus_to_exitcode(status)
rss = u.ru_maxrss * (1 if sys.platform == 'darwin' else 1024)
row = dict(label=label, exit=code, seconds=round(elapsed, 3), rss_mib=round(rss / 2**20, 2),
           user_s=round(u.ru_utime, 1), sys_s=round(u.ru_stime, 1))
m = re.search(r'(\d+) points', log)
if m: row['points'] = int(m[1])
row.update({k: int(v) for k, v in re.findall(r'(\w+)=(\d+)\b', log)[-12:]})
row['log'] = log.strip().splitlines()[-4:]
print(json.dumps(row), flush=True)
sys.exit(code)
