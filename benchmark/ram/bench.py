"""RAM-first comparison of LAZ -> COPC converters. Unix, Python 3.9+.

For every input and tool it records wall time, peak RSS of the converter
process (wait4), peak temporary disk use (sampled every 0.25 s), output size,
and checks the output: point count with `pdal info`, structure with the
COPC validator. Nivora also runs a kill -9 / --resume test.

Usage:
  bench.py --nivora BIN --untwine BIN --pdal BIN --copcc BIN --wkt FILE \
           --work DIR --out results.jsonl [--runs 3] [--pdal-runs 1] \
           [--ram 512,1024] INPUT.laz...
Each result is one JSON line appended to --out.
"""
import argparse, hashlib, json, os, platform, signal, shutil, subprocess, sys, threading, time
from pathlib import Path


def du(paths):
    total = 0
    for p in paths:
        if p.is_file():
            total += p.stat().st_size
        elif p.is_dir():
            for root, _, files in os.walk(p):
                for f in files:
                    try:
                        total += os.lstat(os.path.join(root, f)).st_size
                    except FileNotFoundError:
                        pass
    return total


RSS_CAP = [None]


def rss_now(pid):
    """Resident bytes of a child process now; 0 if unknown."""
    if sys.platform == 'darwin':
        import ctypes
        lib = ctypes.CDLL('/usr/lib/libproc.dylib')
        buf = (ctypes.c_uint64 * 32)()
        # rusage_info_v0: 16-byte uuid, then u64 fields; resident_size is the 7th.
        if lib.proc_pid_rusage(pid, 0, ctypes.byref(buf)) != 0:
            return 0
        return buf[2 + 6]
    try:
        with open(f'/proc/{pid}/statm') as f:
            return int(f.read().split()[1]) * os.sysconf('SC_PAGE_SIZE')
    except (OSError, ValueError, IndexError):
        return 0


def measure(cmd, watch, kill_after=None, log=None):
    """Run cmd; return seconds, peak RSS MiB, peak disk bytes under watch, exit code."""
    peak = [0]
    capped = [False]
    done = threading.Event()

    def sample():
        while not done.is_set():
            peak[0] = max(peak[0], du(watch))
            if RSS_CAP[0] and rss_now(child.pid) > RSS_CAP[0]:
                capped[0] = True
                try:
                    os.kill(child.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            done.wait(0.25)

    t = threading.Thread(target=sample, daemon=True)
    with open(log or os.devnull, 'ab') as sink:
        start = time.perf_counter()
        child = subprocess.Popen(cmd, stdout=sink, stderr=sink)
        t.start()
        if kill_after is not None:
            # Not poll(): it would reap the child before wait4 reads its usage.
            time.sleep(kill_after)
            try:
                os.kill(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        _, status, usage = os.wait4(child.pid, 0)
        seconds = time.perf_counter() - start
    done.set()
    t.join()
    peak[0] = max(peak[0], du(watch))
    rss = usage.ru_maxrss * (1 if sys.platform == 'darwin' else 1024)
    extra = dict(aborted_over_rss_cap_mib=RSS_CAP[0] >> 20) if capped[0] else {}
    return dict(extra, seconds=round(seconds, 3), rss_mib=round(rss / 2**20, 1),
                disk_peak_bytes=peak[0], exit=os.waitstatus_to_exitcode(status),
                user_s=round(usage.ru_utime, 1), sys_s=round(usage.ru_stime, 1))


def normhash(path):
    data = bytearray(Path(path).read_bytes())
    data[58:90] = bytes(32)  # LAS generating software
    return hashlib.sha256(data).hexdigest()


def count(pdal, path):
    r = subprocess.run([pdal, 'info', '--summary', str(path)], capture_output=True, text=True)
    if r.returncode:
        return None
    return json.loads(r.stdout)['summary']['num_points']


def validate(copcc, path, work):
    report = work / 'copcc.json'
    r = subprocess.run([copcc, str(path), '-m', '-o', str(report)], capture_output=True, text=True)
    if not report.exists():
        return dict(status='error', detail=(r.stderr or r.stdout)[-300:])
    rep = json.loads(report.read_text())
    report.unlink()
    checks = rep.get('checks', [])
    fails = [c for c in checks if c.get('status') == 'fail']
    warns = [c for c in checks if c.get('status') == 'warn']
    return dict(status='fail' if fails else 'pass', checks=len(checks),
                failed=[c.get('id') for c in fails], warned=[c.get('id') for c in warns])


def main():
    a = argparse.ArgumentParser()
    for k in ('nivora', 'untwine', 'pdal', 'copcc', 'wkt', 'work', 'out'):
        a.add_argument('--' + k, required=True)
    a.add_argument('--runs', type=int, default=3)
    a.add_argument('--nivora-version', default='unknown')
    a.add_argument('--rss-cap-mib', type=int, default=8192,
                   help='kill a converter whose resident size passes this, to protect the machine')
    a.add_argument('--pdal-runs', type=int, default=1)
    a.add_argument('--ram', default='512,1024')
    a.add_argument('--tools', default='nivora,untwine,pdal,resume')
    a.add_argument('inputs', nargs='+')
    o = a.parse_args()
    RSS_CAP[0] = o.rss_cap_mib << 20
    work = Path(o.work)
    work.mkdir(parents=True, exist_ok=True)
    wkt = Path(o.wkt).read_text().strip()
    tools = o.tools.split(',')
    machine = dict(system=platform.platform(), machine=platform.machine(),
                   cpus=os.cpu_count(), python=platform.python_version())
    try:
        machine['ram_bytes'] = int(subprocess.run(['sysctl', '-n', 'hw.memsize'],
                                                  capture_output=True, text=True).stdout)
        machine['cpu'] = subprocess.run(['sysctl', '-n', 'machdep.cpu.brand_string'],
                                        capture_output=True, text=True).stdout.strip()
    except (ValueError, OSError):
        pass
    versions = dict(
        nivora=o.nivora_version,
        pdal=subprocess.run([o.pdal, '--version'], capture_output=True, text=True).stdout.split('\n')[1].strip(),
    )
    out = open(o.out, 'a')

    def emit(row):
        row.update(machine=machine, versions=versions, date=time.strftime('%Y-%m-%dT%H:%M:%S'))
        out.write(json.dumps(row) + '\n')
        out.flush()
        print({k: row[k] for k in row if k not in ('machine', 'versions')}, flush=True)

    for src in map(Path, o.inputs):
        expected = count(o.pdal, src)
        base = dict(input=src.name, input_bytes=src.stat().st_size, points=expected)
        reference = None

        def finish(tool, run, res, dst, tmp, extra=None):
            row = dict(base, tool=tool, run=run, **res, **(extra or {}))
            if res['exit'] == 0 and dst.exists():
                row['output_bytes'] = dst.stat().st_size
                row['output_points'] = count(o.pdal, dst)
                row['count_ok'] = row['output_points'] == expected
                row['validator'] = validate(o.copcc, dst, work)
                if tool.startswith('nivora'):
                    row['normhash'] = normhash(dst)
            emit(row)
            shutil.rmtree(tmp, ignore_errors=True)
            return row

        for ram in [int(r) for r in o.ram.split(',')] if 'nivora' in tools else []:
            for run in range(1, o.runs + 1):
                tmp, dst = work / 'tmp', work / 'out.copc.laz'
                shutil.rmtree(tmp, ignore_errors=True); tmp.mkdir()
                dst.unlink(missing_ok=True)
                res = measure([o.nivora, 'convert', str(src), '-o', str(dst), '--wkt', o.wkt,
                               '--ram-mib', str(ram), '--spill-dir', str(tmp)],
                              [tmp, dst], log=work / 'log.txt')
                row = finish(f'nivora-{ram}', run, res, dst, tmp)
                reference = reference or row.get('normhash')
                dst.unlink(missing_ok=True)

        if 'untwine' in tools:
            for run in range(1, o.runs + 1):
                tmp, dst = work / 'tmp', work / 'out.copc.laz'
                shutil.rmtree(tmp, ignore_errors=True); tmp.mkdir()
                dst.unlink(missing_ok=True)
                res = measure([o.untwine, '-i', str(src), '-o', str(dst), '--temp_dir', str(tmp),
                               '--a_srs', wkt], [tmp, dst], log=work / 'log.txt')
                finish('untwine', run, res, dst, tmp)
                dst.unlink(missing_ok=True)

        if 'pdal' in tools:
            for run in range(1, o.pdal_runs + 1):
                tmp, dst = work / 'tmp', work / 'out.copc.laz'
                shutil.rmtree(tmp, ignore_errors=True); tmp.mkdir()
                dst.unlink(missing_ok=True)
                pipe = tmp / 'pipeline.json'
                pipe.write_text(json.dumps([
                    dict(type='readers.las', filename=str(src), override_srs=wkt),
                    dict(type='writers.copc', filename=str(dst))]))
                res = measure([o.pdal, 'pipeline', str(pipe)], [dst], log=work / 'log.txt')
                finish('pdal', run, res, dst, tmp)
                dst.unlink(missing_ok=True)

        if 'resume' in tools:
            # Clean time from the 1024 MiB runs above, else a probe run.
            tmp, dst = work / 'tmp', work / 'out.copc.laz'
            rows = [json.loads(l) for l in open(o.out) if l.strip()]
            clean = [r['seconds'] for r in rows if r.get('input') == src.name
                     and r.get('tool') == 'nivora-1024' and r.get('exit') == 0]
            clean = sorted(clean)[len(clean) // 2] if clean else 30.0
            shutil.rmtree(tmp, ignore_errors=True); tmp.mkdir()
            dst.unlink(missing_ok=True)
            cmd = [o.nivora, 'convert', str(src), '-o', str(dst), '--wkt', o.wkt, '--ram-mib', '1024',
                   '--spill-dir', str(tmp), '--resume', '--checkpoint-secs', '2']
            kills, total, peak = [], 0.0, 0.0
            # Two kills, each 30% of a clean run after the (re)start: the first
            # lands in the first pass, the second after resuming from it.
            r = None
            for _ in range(2):
                r = measure(cmd, [tmp, dst], kill_after=clean * 0.3, log=work / 'log.txt')
                kills.append(dict(after_s=round(clean * 0.3, 2), exit=r['exit']))
                total += r['seconds']; peak = max(peak, r['rss_mib'])
                if r['exit'] == 0:
                    break
            if r['exit'] != 0:
                r = measure(cmd, [tmp, dst], log=work / 'log.txt')
                total += r['seconds']; peak = max(peak, r['rss_mib'])
            res = dict(r, seconds=round(total, 3), rss_mib=peak)
            row = finish('nivora-resume', 1, res, dst, tmp,
                         dict(kills=kills, clean_seconds=clean))
            if reference and row.get('normhash'):
                row['matches_clean'] = row['normhash'] == reference
                emit(dict(base, tool='nivora-resume-check', matches_clean=row['matches_clean']))
            dst.unlink(missing_ok=True)


if __name__ == '__main__':
    main()
