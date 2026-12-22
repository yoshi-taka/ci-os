#!/usr/bin/env python3
"""Validate fs-body-eval raw artifacts before upload/deletion."""
import csv, os, sys, glob, hashlib

out, suite = sys.argv[1], sys.argv[2]
fses = (sys.argv[3] if len(sys.argv) > 3 else 'ext4 ext4_nojrnl ext4_loop tmpfs tmpdskfs').split()
errors = []
stats = {}

def req(path):
    p = os.path.join(out, path)
    if not os.path.isfile(p) or os.path.getsize(p) == 0:
        errors.append(f'missing/empty {path}')
        return None
    return p

def rows(path):
    p = req(path)
    if not p:
        return []
    with open(p, newline='') as f:
        return list(csv.DictReader(f))

def need_fs(rs, path, key='fs'):
    got = {r.get(key, '') for r in rs}
    for fs in fses:
        if fs not in got:
            errors.append(f'{path}: missing fs {fs}')
    stats[path] = len(rs)

if not req('done.txt'):
    pass
elif not open(os.path.join(out, 'done.txt')).read().startswith('done '):
    errors.append('done.txt does not start with done')
req('meta.txt')
if not os.path.isfile(os.path.join(out, 'errors.log')):
    errors.append('missing errors.log')
else:
    el = open(os.path.join(out, 'errors.log')).read().strip()
    if el:
        lines = [l for l in el.splitlines() if l.strip()]
        if suite == 'memory':
            lines = [l for l in lines if 'memory cell oom-killed' not in l]
        if lines:
            errors.append('errors.log non-empty: ' + ' | '.join(lines)[:400])

if suite == 'micro':
    for f, k in [('micro/ops.csv', None), ('micro/sizes.csv', None), ('micro/conc.csv', None)]:
        rs = rows(f)
        need_fs(rs, f, 'fs')
        if any(int(r.get('errors', '0') or 0) != 0 for r in rs):
            errors.append(f'{f}: nonzero op errors')
elif suite == 'read':
    rs = rows('read/results.csv')
    need_fs(rs, 'read/results.csv')
    for lbl in ['large_cold_preopen', 'large_warm_preopen', 'small_cold_preopen', 'small_warm_preopen']:
        if not any(r.get('label') == lbl for r in rs):
            errors.append(f'read/results.csv: missing label {lbl}')
    if any(int(r.get('errors', '0') or 0) != 0 for r in rs):
        errors.append('read/results.csv: nonzero errors')
elif suite == 'counters':
    rs = rows('counters/results.csv')
    if not any(r.get('fs') == 'tmpdskfs' for r in rs):
        errors.append('counters/results.csv: tmpdskfs rows missing')
    stats['counters/results.csv'] = len(rs)
    if not req('counters/path-ops.csv'):
        pass
elif suite == 'scale':
    rs = rows('scale/results.csv')
    need_fs(rs, 'scale/results.csv')
    ns = (os.environ.get('SCALE_N') or '1000 10000 100000 1000000').split()
    for fs in fses:
        for n in ns:
            if not any(r.get('fs') == fs and r.get('label', '').startswith('n' + n + '-') for r in rs):
                errors.append(f'scale/results.csv: missing {fs} n{n}')
    if any(int(r.get('errors', '0') or 0) != 0 for r in rs):
        errors.append('scale/results.csv: nonzero errors')
elif suite == 'memory':
    rs = rows('memory/runs.csv')
    limits = (os.environ.get('MEM_LIMITS') or '128M 256M 512M 1G 4G').split()
    reps = int(os.environ.get('MEM_REPS') or 2)
    got = {(r.get('fs'), r.get('limit'), r.get('rep')) for r in rs}
    for fs in fses:
        for lim in limits:
            for rep in range(1, reps + 1):
                if (fs, lim, str(rep)) not in got:
                    errors.append(f'memory/runs.csv: missing {fs}/{lim}/r{rep}')
    if any(r.get('exit', '') == '125' for r in rs):
        errors.append('memory/runs.csv: internal skip rc=125 present')
    stats['memory/runs.csv'] = len(rs)
elif suite == 'disk':
    rs = rows('disk/results.csv')
    need_fs(rs, 'disk/results.csv')
    pats = {r.get('pattern') for r in rs}
    for p in ['small64', 'small4k', 'large64m']:
        if p not in pats:
            errors.append(f'disk/results.csv: missing pattern {p}')
    for r in rs:
        if not r.get('create_ms') or int(float(r['create_ms'])) <= 0:
            errors.append('disk/results.csv: nonpositive create_ms')
            break
    stats['disk/results.csv'] = len(rs)

# manifest and tarball
files = []
for dirpath, _, fns in os.walk(out):
    for fn in fns:
        p = os.path.join(dirpath, fn)
        rel = os.path.relpath(p, out)
        if rel in ('manifest.sha256', 'fs-body-raw.tar.gz', 'validation.txt'):
            continue
        files.append(rel)
files.sort()
with open(os.path.join(out, 'manifest.sha256'), 'w') as mf:
    for rel in files:
        h = hashlib.sha256(open(os.path.join(out, rel), 'rb').read()).hexdigest()
        mf.write(f'{h}  {rel}\n')
status = 'complete=true' if not errors else 'complete=false'
with open(os.path.join(out, 'validation.txt'), 'w') as vf:
    vf.write(f'suite={suite}\n')
    for k, v in stats.items():
        vf.write(f'rows_{k}={v}\n')
    vf.write(status + '\n')
    for e in errors:
        vf.write('error=' + e + '\n')
print(open(os.path.join(out, 'validation.txt')).read(), end='')
sys.exit(0 if not errors else 1)
