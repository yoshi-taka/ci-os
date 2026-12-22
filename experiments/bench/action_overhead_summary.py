#!/usr/bin/env python3
"""Summarize GitHub Actions runner/action startup overhead from raw job logs.

Parses the raw logs captured by the action-overhead evaluation workflows and
writes per-step, per-action, Set up job phase, action-download and per-job CSVs.
The key definitions match the install evaluation:
  * step wall = next step's first log timestamp - this step's `##[group]Run` line
  * action acquisition = `Download action repository` line to the next download
    line (or `Complete job name` for the last download)
  * action internal time = times printed by the action itself (starts after the
    Node process has started and loaded its script)
"""
import csv
import glob
import json
import os
import re
import statistics
import sys
from datetime import datetime

TS_RE = re.compile(r'(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z)')


def parse_ts(s):
    s = s.rstrip('Z')
    head, frac = s.split('.')
    frac = (frac + '0000000')[:7]
    base = datetime.strptime(head + '.' + frac[:6], '%Y-%m-%dT%H:%M:%S.%f').timestamp()
    return base + int(frac[6]) / 1e7


def strip_body(msg):
    m = TS_RE.search(msg)
    if not m:
        return None, None
    body = msg[m.end():].lstrip('\ufeff').lstrip(' ')
    return parse_ts(m.group(1)), body


def step_type(step):
    if step.startswith('Post '):
        return 'post'
    if step.startswith('remote-empty-js') or step.startswith('empty-js'):
        return 'empty_js'
    if step.startswith('empty-composite'):
        return 'empty_composite'
    if step.startswith('normal-shell'):
        return 'shell'
    if step.startswith('node-inline'):
        return 'node_inline'
    if step.startswith('tmpdskfs-'):
        return 'tmpdskfs'
    if step.startswith('checkout'):
        return 'checkout'
    if step.startswith('record'):
        return 'record'
    return 'other'


def parse_job_log(log_path):
    jobs = {}
    with open(log_path, encoding='utf-8', errors='replace') as f:
        for line in f:
            line = line.rstrip('\n')
            parts = line.split('\t', 2)
            if len(parts) < 3:
                continue
            job, step, msg = parts
            ts, body = strip_body(msg)
            if ts is None:
                continue
            jobs.setdefault(job, []).append((step, ts, body))
    result = {}
    for job, rows in jobs.items():
        steps = []
        cur = None
        for step, ts, body in rows:
            if cur is None or cur['step'] != step:
                cur = {'step': step, 'lines': []}
                steps.append(cur)
            cur['lines'].append((ts, body))
        result[job] = steps
    return result


def write_csv(path, rows):
    if not rows:
        return
    keys = []
    for r in rows:
        for k in r:
            if k not in keys:
                keys.append(k)
    with open(path, 'w', newline='') as f:
        w = csv.DictWriter(f, fieldnames=keys)
        w.writeheader()
        w.writerows(rows)


def output_rows_for_step(step, lines):
    """Return action internal timing fields and first/last output timestamps."""
    rec = {}
    first_out = None
    last_out = None
    for ts, body in lines:
        if body.startswith('tmpdskfs-action: hash_ms='):
            if first_out is None:
                first_out = ts
        for key in ['hash_ms', 'modinfo_ms', 'sigstore_verify_ms', 'verify_ms',
                    'download_ms', 'build_ms', 'insmod_ms', 'mount_ms', 'total_ms']:
            m = re.search(rf'tmpdskfs-action: {key}=([0-9.]+)', body)
            if m:
                rec[key] = float(m.group(1))
        m = re.search(r'tmpdskfs workspace mounted .*verify_ms=([0-9.]+);insmod_ms=([0-9.]+);mount_ms=([0-9.]+);total_ms=([0-9.]+)', body)
        if m:
            rec['verify_ms'] = float(m.group(1))
            rec['insmod_ms'] = float(m.group(2))
            rec['mount_ms'] = float(m.group(3))
            rec['total_ms'] = float(m.group(4))
            last_out = ts
        m = re.search(r'empty-js: start node=([^ ]+) exec=([^ ]+) uptime_ms=([0-9.]+)', body)
        if m:
            rec['node'] = m.group(1)
            rec['node_exec'] = m.group(2)
            rec['uptime_ms'] = float(m.group(3))
            if first_out is None:
                first_out = ts
        m = re.search(r'empty-js: end internal_ms=([0-9.]+)', body)
        if m:
            rec['internal_ms'] = float(m.group(1))
            last_out = ts
        m = re.search(r'node-inline: start node=([^ ]+) uptime_ms=([0-9.]+)', body)
        if m:
            rec['node'] = m.group(1)
            rec['uptime_ms'] = float(m.group(2))
            if first_out is None:
                first_out = ts
        m = re.search(r'node-inline: end internal_ms=([0-9.]+)', body)
        if m:
            rec['internal_ms'] = float(m.group(1))
            last_out = ts
        if body.startswith('empty-composite: start'):
            if first_out is None:
                first_out = ts
        m = re.search(r'empty-composite: end internal_us=([0-9]+)', body)
        if m:
            rec['internal_ms'] = round(float(m.group(1)) / 1000, 2)
            last_out = ts
    rec['first_out_ts'] = first_out
    rec['last_out_ts'] = last_out
    return rec


def parse_run(label, run_dir, steps_rows, action_rows, setup_rows, download_rows, job_rows):
    log_path = os.path.join(run_dir, 'all.log')
    jobs_json = os.path.join(run_dir, 'jobs.json')
    job_steps = parse_job_log(log_path)
    api = {}
    if os.path.exists(jobs_json):
        api = {j['name']: j for j in json.load(open(jobs_json))['jobs']}

    for job in sorted(job_steps):
        steps = job_steps[job]
        m = re.match(r'(?:action-overhead|isolation)-([^-]+(?:-[^-]+)?)-([^-]+(?:-[^-]+)*)-r(\d+)$', job)
        # Job names are action-overhead-<arch>-<variant>-r<rep> or isolation-<variant>-<arch>-r<rep>
        if job.startswith('isolation-'):
            rest = job[len('isolation-'):]
            rep = int(rest.rsplit('-r', 1)[1])
            pre = rest.rsplit('-r', 1)[0]
            if pre.startswith('empty-js-only-'):
                variant, arch = 'empty-js-only', pre[len('empty-js-only-'):]
            elif pre.startswith('runner-only-'):
                variant, arch = 'runner-only', pre[len('runner-only-'):]
            elif pre.startswith('tmpdskfs-only-'):
                variant, arch = 'tmpdskfs-only', pre[len('tmpdskfs-only-'):]
            else:
                arch, variant = pre.rsplit('-', 1)
        else:
            rest = job[len('action-overhead-'):]
            rep = int(rest.rsplit('-r', 1)[1])
            pre = rest.rsplit('-r', 1)[0]
            arch = 'x86_64' if pre.startswith('x86_64-') else 'arm64'
            variant = pre[len(arch) + 1:]

        step_range = []
        for i, st in enumerate(steps):
            lines = st['lines']
            first_ts = lines[0][0]
            last_ts = lines[-1][0]
            next_ts = steps[i + 1]['lines'][0][0] if i + 1 < len(steps) else None
            group_ts = None
            for ts, body in lines:
                if body.startswith('##[group]Run '):
                    group_ts = ts
                    break
            typ = step_type(st['step'])
            step_range.append((st['step'], typ, first_ts, last_ts, next_ts, group_ts))
            steps_rows.append({
                'run': label,
                'job': job, 'arch': arch, 'variant': variant, 'rep': rep,
                'step': st['step'], 'type': typ,
                'active_ms': round((last_ts - first_ts) * 1000, 1),
                'wall_from_first_ms': round((next_ts - first_ts) * 1000, 1) if next_ts is not None else '',
                'wall_from_group_ms': round((next_ts - group_ts) * 1000, 1) if (next_ts is not None and group_ts is not None) else '',
                'group_to_first_ms': round((first_ts - group_ts) * 1000, 1) if group_ts is not None else '',
                'last_to_next_ms': round((next_ts - last_ts) * 1000, 1) if next_ts is not None else '',
                'first_body': lines[0][1][:120],
                'last_body': lines[-1][1][:120],
            })

        # Set up job and action download durations
        setup = next((s for s in steps if s['step'] == 'Set up job'), None)
        if setup:
            ls = setup['lines']
            t0 = ls[0][0]
            marks = {}
            downloads = []
            for ts, body in ls:
                if body.startswith('Prepare workflow directory'):
                    marks['prepare_workflow'] = ts
                elif body.startswith('Prepare all required actions'):
                    marks['prepare_actions'] = ts
                elif body.startswith('Getting action download info'):
                    marks['getting_info'] = ts
                elif body.startswith('Complete job name:'):
                    marks['complete'] = ts
                m = re.match(r"Download action repository '([^']+)'", body)
                if m:
                    downloads.append((m.group(1), ts))
            idx = steps.index(setup)
            next_step_ts = steps[idx + 1]['lines'][0][0] if idx + 1 < len(steps) else None
            row = {'run': label, 'job': job, 'arch': arch, 'variant': variant, 'rep': rep}
            prev = t0
            if 'prepare_workflow' in marks:
                row['prepare_workflow_ms'] = round((marks['prepare_workflow'] - t0) * 1000, 1)
                prev = marks['prepare_workflow']
            if 'prepare_actions' in marks:
                row['prepare_actions_ms'] = round((marks['prepare_actions'] - prev) * 1000, 1)
                prev = marks['prepare_actions']
            if 'getting_info' in marks:
                row['getting_info_ms'] = round((marks['getting_info'] - prev) * 1000, 1)
                prev = marks['getting_info']
            if downloads:
                row['getting_info_to_download_ms'] = round((downloads[0][1] - prev) * 1000, 1)
            dl_total = 0.0
            for i, (name, ts) in enumerate(downloads):
                end_ts = downloads[i + 1][1] if i + 1 < len(downloads) else marks.get('complete', ls[-1][0])
                duration = round((end_ts - ts) * 1000, 1)
                dl_total += duration
                download_rows.append({
                    'run': label, 'job': job, 'arch': arch, 'variant': variant, 'rep': rep,
                    'action': name, 'start_ms': round((ts - t0) * 1000, 1), 'duration_ms': duration,
                })
            if downloads:
                row['download_total_ms'] = round(dl_total, 1)
            if 'complete' in marks:
                row['complete_name_ms'] = round((marks['complete'] - t0) * 1000, 1)
                if downloads:
                    row['last_download_to_complete_ms'] = round((marks['complete'] - downloads[-1][1]) * 1000, 1)
                if next_step_ts is not None:
                    row['complete_to_first_step_ms'] = round((next_step_ts - marks['complete']) * 1000, 1)
            if next_step_ts is not None:
                row['setup_to_first_step_ms'] = round((next_step_ts - t0) * 1000, 1)
            setup_rows.append(row)

        # Action / step internal timing
        for st_name, typ, first_ts, last_ts, next_ts, group_ts in step_range:
            if typ not in ('empty_js', 'empty_composite', 'shell', 'node_inline', 'tmpdskfs', 'checkout'):
                continue
            st = next(s for s in steps if s['step'] == st_name)
            rec = output_rows_for_step(st_name, st['lines'])
            first_out = rec.pop('first_out_ts', None)
            last_out = rec.pop('last_out_ts', None)
            row = {'run': label, 'job': job, 'arch': arch, 'variant': variant, 'rep': rep,
                   'step': st_name, 'type': typ}
            if group_ts is not None and first_out is not None:
                row['group_to_first_out_ms'] = round((first_out - group_ts) * 1000, 1)
            if first_out is not None and last_out is not None:
                row['first_to_last_out_ms'] = round((last_out - first_out) * 1000, 1)
            row.update({k: rec[k] for k in [
                'node', 'node_exec', 'uptime_ms', 'internal_ms', 'verify_ms', 'hash_ms',
                'modinfo_ms', 'sigstore_verify_ms', 'insmod_ms', 'mount_ms', 'total_ms'] if k in rec})
            action_rows.append(row)

        # Per-job summary
        first_ts = steps[0]['lines'][0][0]
        last_ts = steps[-1]['lines'][-1][0]
        complete = next((s for s in steps if s['step'] == 'Complete job'), None)
        post_steps = [s for s in steps if s['step'].startswith('Post ')]
        setup_first = next_step = None
        if setup:
            idx = steps.index(setup)
            setup_first = steps[idx + 1]['lines'][0][0] if idx + 1 < len(steps) else None
        post_start = post_steps[0]['lines'][0][0] if post_steps else None
        complete_start = complete['lines'][0][0] if complete else None
        jrow = {'run': label, 'job': job, 'arch': arch, 'variant': variant, 'rep': rep,
                'log_span_ms': round((last_ts - first_ts) * 1000, 1),
                'setup_ms': round((setup_first - first_ts) * 1000, 1) if setup_first else '',
                'post_ms': round((complete_start - post_start) * 1000, 1) if (post_start and complete_start) else 0.0,
                'complete_job_active_ms': round((complete['lines'][-1][0] - complete['lines'][0][0]) * 1000, 1) if complete else ''}
        if job in api:
            a = api[job]
            try:
                s = datetime.strptime(a['startedAt'], '%Y-%m-%dT%H:%M:%SZ').timestamp()
                e = datetime.strptime(a['completedAt'], '%Y-%m-%dT%H:%M:%SZ').timestamp()
                jrow['api_elapsed_ms'] = round((e - s) * 1000, 1)
            except Exception:
                pass
        job_rows.append(jrow)


def parse_old_acquire(run_dir, rows):
    for path in sorted(glob.glob(os.path.join(run_dir, 'action-acquire-*.log'))):
        name = os.path.basename(path)[len('action-acquire-'):-len('.log')]
        arch = 'x86_64' if name.startswith('x86_64-') else 'arm64'
        rep = int(name.rsplit('-r', 1)[1])
        steps = []
        cur = None
        with open(path, encoding='utf-8', errors='replace') as f:
            for line in f:
                p = line.rstrip('\n').split('\t', 2)
                if len(p) < 3:
                    continue
                ts, body = strip_body(p[2])
                if ts is None:
                    continue
                if cur is None or cur['step'] != p[1]:
                    cur = {'step': p[1], 'lines': []}
                    steps.append(cur)
                cur['lines'].append((ts, body))
        by_step = {s['step']: s['lines'] for s in steps}
        su = by_step['Set up job']
        setup_ms = (su[-1][0] - su[0][0]) * 1000
        dl = []
        for ts, body in su:
            m = re.match(r"Download action repository '([^']+)'", body)
            if m:
                dl.append((m.group(1), ts))
        ci_idx = next(i for i, (n, t) in enumerate(dl) if n.startswith('yoshi-taka'))
        ci_ts = dl[ci_idx][1]
        end_ts = dl[ci_idx + 1][1] if ci_idx + 1 < len(dl) else next(ts for ts, b in su if b.startswith('Complete job name'))
        download_ms = (end_ts - ci_ts) * 1000
        act = by_step['mount through public Action (real uses:)']
        grp = next(ts for ts, b in act if b.startswith('##[group]Run'))
        first_out = next(ts for ts, b in act if b.startswith('tmpdskfs-action: hash_ms='))
        last_out = next(ts for ts, b in act if b.startswith('tmpdskfs workspace mounted'))
        total_ms = float(re.search(r'total_ms=([0-9.]+)', next(b for ts, b in act if b.startswith('tmpdskfs workspace mounted'))).group(1))
        next_grp = by_step['record action outputs'][0][0]
        rec = by_step['record action outputs']
        up = by_step['upload acquire result']
        rows.append({
            'run': 'old-acquire-50910905573', 'arch': arch, 'rep': rep,
            'setup_ms': round(setup_ms, 1),
            'download_ms': round(download_ms, 1),
            'action_step_wall_ms': round((next_grp - grp) * 1000, 1),
            'group_to_first_out_ms': round((first_out - grp) * 1000, 1),
            'internal_total_ms': total_ms,
            'record_outputs_ms': round((rec[-1][0] - rec[0][0]) * 1000, 1),
            'upload_artifact_ms': round((up[-1][0] - up[0][0]) * 1000, 1),
        })


def main():
    repo = os.path.abspath(os.path.join(os.path.dirname(__file__), '..', '..'))
    raw_root = os.path.join(repo, 'results', 'final-eval', 'action-overhead', 'raw')
    out_dir = os.path.join(repo, 'results', 'final-eval', 'action-overhead', 'summary')
    if len(sys.argv) > 1:
        raw_root = sys.argv[1]
    if len(sys.argv) > 2:
        out_dir = sys.argv[2]
    os.makedirs(out_dir, exist_ok=True)
    steps_rows, action_rows, setup_rows, download_rows, job_rows, old_rows = [], [], [], [], [], []
    for d in sorted(glob.glob(os.path.join(raw_root, '*'))):
        if not os.path.isdir(d):
            continue
        label = os.path.basename(d)
        if label.startswith('old-acquire-'):
            parse_old_acquire(d, old_rows)
        elif os.path.exists(os.path.join(d, 'all.log')):
            parse_run(label, d, steps_rows, action_rows, setup_rows, download_rows, job_rows)
    write_csv(os.path.join(out_dir, 'steps.csv'), steps_rows)
    write_csv(os.path.join(out_dir, 'actions.csv'), action_rows)
    write_csv(os.path.join(out_dir, 'setup.csv'), setup_rows)
    write_csv(os.path.join(out_dir, 'downloads.csv'), download_rows)
    write_csv(os.path.join(out_dir, 'jobs.csv'), job_rows)
    write_csv(os.path.join(out_dir, 'old-acquire.csv'), old_rows)

    def med(vals):
        vals = [float(v) for v in vals if v not in ('', None)]
        if not vals:
            return '-'
        return f'{statistics.median(vals):.1f} [{min(vals):.1f}-{max(vals):.1f}]'

    print(f'wrote {len(steps_rows)} steps, {len(action_rows)} actions, {len(setup_rows)} setup rows, {len(download_rows)} downloads, {len(job_rows)} jobs, {len(old_rows)} old acquire rows')
    for label, run_rows, run_actions in [
        ('matrix-50914473144', [r for r in steps_rows if r['run'] == 'matrix-50914473144'], [r for r in action_rows if r['run'] == 'matrix-50914473144']),
        ('isolation-50914881115', [r for r in steps_rows if r['run'] == 'isolation-50914881115'], [r for r in action_rows if r['run'] == 'isolation-50914881115']),
    ]:
        for arch in ['x86_64', 'arm64']:
            variants = []
            for r in run_actions:
                if r['arch'] == arch and r['variant'] not in variants:
                    variants.append(r['variant'])
            for variant in variants:
                print(f'\n{label} {arch} {variant}')
                for typ in ['shell', 'node_inline', 'empty_js', 'empty_composite', 'tmpdskfs', 'checkout']:
                    rr = [r for r in run_actions if r['arch'] == arch and r['variant'] == variant and r['type'] == typ]
                    if not rr:
                        continue
                    walls = []
                    g2f = []
                    internal = []
                    for r in rr:
                        s = next((x for x in run_rows if x['job'] == r['job'] and x['step'] == r['step']), None)
                        if s and s['wall_from_group_ms'] != '':
                            walls.append(s['wall_from_group_ms'])
                        if r.get('group_to_first_out_ms', '') != '':
                            g2f.append(r['group_to_first_out_ms'])
                        for k in ['internal_ms', 'total_ms']:
                            if r.get(k, '') != '':
                                internal.append(r[k])
                                break
                    print(f"  {typ:16s} n={len(rr):2d} wall={med(walls):>30} g2first={med(g2f):>30} internal={med(internal):>24}")
                ss = [r for r in setup_rows if r['run'] == label and r['arch'] == arch and r['variant'] == variant]
                if ss:
                    print('  setup complete_name_ms', med([r.get('complete_name_ms', '') for r in ss]), 'to_first_step', med([r.get('setup_to_first_step_ms', '') for r in ss]))
                dd = [r for r in download_rows if r['run'] == label and r['arch'] == arch and r['variant'] == variant]
                for action in sorted({r['action'] for r in dd}):
                    print(f"  download {action:52s} {med([r['duration_ms'] for r in dd if r['action'] == action])}")
                jj = [r for r in job_rows if r['run'] == label and r['arch'] == arch and r['variant'] == variant]
                if jj:
                    print('  job log_span', med([r['log_span_ms'] for r in jj]), 'post', med([r['post_ms'] for r in jj]))


if __name__ == '__main__':
    main()
