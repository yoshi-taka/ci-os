#!/usr/bin/env python3
"""Summarize install-eval artifacts, acquire jobs and syscall traces.

Usage: install_eval_summary.py <artifact-root> <jobs.json> <run.log> <outdir>
The summary keeps per-run rows and records median [min-max] for every phase,
dependency-install metric, trace category and Action acquisition component.
"""
import csv
import datetime as dt
import glob
import json
import os
import re
import statistics
import sys
from collections import defaultdict

TS_RE = re.compile(r"(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?Z)")


def parse_ts(s):
    s = s.replace("Z", "+00:00")
    s = re.sub(r"(\.\d{6})\d+", r"\1", s)
    return dt.datetime.fromisoformat(s).timestamp()


def num(v):
    try:
        return float(v)
    except (TypeError, ValueError):
        return None


def med(vals):
    vals = [v for v in vals if v is not None]
    return statistics.median(vals) if vals else None


def fmt_stat(rows, key):
    vals = [num(r.get(key)) for r in rows]
    vals = [v for v in vals if v is not None]
    if not vals:
        return ""
    return round(statistics.median(vals), 3), round(min(vals), 3), round(max(vals), 3)


def parse_kv(path):
    out = {}
    if not os.path.exists(path):
        return out
    for line in open(path, errors="replace"):
        line = line.strip()
        if "=" in line:
            k, v = line.split("=", 1)
            out[k.strip()] = v.strip()
    return out


def load_log(path):
    jobs = defaultdict(lambda: defaultdict(list))
    if not os.path.exists(path):
        return jobs
    for line in open(path, errors="replace"):
        parts = line.rstrip("\n").split("\t", 2)
        if len(parts) != 3:
            continue
        job, step, body = parts
        m = TS_RE.search(body)
        if not m:
            continue
        jobs[job][step].append((parse_ts(m.group(1)), body))
    return jobs


def acquire_summary(art_root, jobs_json, log, outdir):
    jobs = json.load(open(jobs_json))["jobs"]
    rows = []
    for job in jobs:
        name = job["name"]
        m = re.match(r"action-acquire-(x86_64|arm64)-r(\d+)$", name)
        if not m:
            continue
        arch, rep = m.groups()
        act = parse_kv(os.path.join(art_root, f"install-acquire-{arch}-r{rep}", "action.txt"))
        timings = {}
        for part in act.get("timings", "").split(";"):
            if "=" in part:
                k, v = part.split("=", 1)
                if k.endswith("_ms"):
                    try:
                        timings[k[:-3]] = float(v)
                    except ValueError:
                        pass
        joblog = log.get(name, {})
        all_ts = [t for lst in joblog.values() for t, _ in lst]
        job_elapsed = round((max(all_ts) - min(all_ts)) * 1000, 1) if all_ts else ""
        # step starts and durations in log chronological order
        step_names = [s["name"] for s in job.get("steps", [])
                      if s.get("conclusion") != "skipped"]
        starts = {}
        for sn in step_names:
            if sn in joblog and joblog[sn]:
                starts[sn] = min(t for t, _ in joblog[sn])
        step_dur = {}
        for i, sn in enumerate(step_names):
            t0 = starts.get(sn)
            if t0 is None:
                continue
            t1 = None
            for j in range(i + 1, len(step_names)):
                if step_names[j] in starts:
                    t1 = starts[step_names[j]]
                    break
            if t1 is None and all_ts:
                t1 = max(all_ts)
            if t1 is not None:
                step_dur[sn] = round((t1 - t0) * 1000, 1)
        # tmpdskfs action acquisition interval in Set up job
        setup = joblog.get("Set up job", [])
        rust = [(t, b) for t, b in setup if "Download action repository 'yoshi-taka/tmpdskfs@instant-clone-kernel'" in b]
        acq = ""
        if rust:
            t0 = rust[0][0]
            downloads = [t for t, b in setup if "Download action repository '" in b and t > t0]
            complete = [t for t, b in setup if "Complete job name" in b and t > t0]
            t1 = downloads[0] if downloads else (complete[0] if complete else None)
            if t1 is not None:
                acq = round((t1 - t0) * 1000, 1)
        rows.append({
            "arch": arch, "rep": rep, "success": 1 if job.get("conclusion") == "success" else 0,
            "job_elapsed_ms": job_elapsed,
            "set_up_job_ms": step_dur.get("Set up job", ""),
            "action_acquisition_ms": acq,
            "action_step_ms": step_dur.get("mount through public Action (real uses:)", ""),
            "action_verify_ms": timings.get("verify", ""),
            "action_insmod_ms": timings.get("insmod", ""),
            "action_mount_ms": timings.get("mount", ""),
            "action_total_ms": timings.get("total", ""),
            "post_action_ms": step_dur.get("Post mount through public Action (real uses:)", ""),
            "complete_job_ms": step_dur.get("Complete job", ""),
            "module_source": act.get("module_source", ""),
            "module_origin": act.get("module_origin", ""),
            "mounted": act.get("mounted", ""),
            "fallback": act.get("fallback", ""),
        })
    cols = ["arch", "rep", "success", "job_elapsed_ms", "set_up_job_ms",
            "action_acquisition_ms", "action_step_ms", "action_verify_ms",
            "action_insmod_ms", "action_mount_ms", "action_total_ms",
            "post_action_ms", "complete_job_ms", "module_source", "module_origin",
            "mounted", "fallback"]
    with open(os.path.join(outdir, "action-intro-runs.csv"), "w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=cols, extrasaction="ignore")
        w.writeheader()
        w.writerows(sorted(rows, key=lambda r: (r["arch"], int(r["rep"]))))
    # summaries
    metrics = ["job_elapsed_ms", "set_up_job_ms", "action_acquisition_ms",
               "action_step_ms", "action_verify_ms", "action_insmod_ms",
               "action_mount_ms", "action_total_ms", "post_action_ms",
               "complete_job_ms"]
    groups = defaultdict(list)
    for r in rows:
        groups[r["arch"]].append(r)
    with open(os.path.join(outdir, "action-intro-summary.csv"), "w", newline="") as f:
        fields = ["arch", "runs", "success", "success_rate"]
        for m in metrics:
            fields += [m + "_median", m + "_min", m + "_max"]
        w = csv.DictWriter(f, fieldnames=fields)
        w.writeheader()
        for arch, g in sorted(groups.items()):
            out = {"arch": arch, "runs": len(g),
                   "success": sum(int(x["success"]) for x in g),
                   "success_rate": round(sum(int(x["success"]) for x in g) / len(g), 3)}
            for m in metrics:
                vals = [num(x.get(m)) for x in g if num(x.get(m)) is not None]
                if vals:
                    out[m + "_median"] = round(statistics.median(vals), 3)
                    out[m + "_min"] = round(min(vals), 3)
                    out[m + "_max"] = round(max(vals), 3)
            w.writerow(out)
    return rows


def main():
    art_root, jobs_path, log_path, outdir = sys.argv[1:5]
    os.makedirs(outdir, exist_ok=True)
    os.makedirs(os.path.join(outdir, "raw"), exist_ok=True)
    jobs = load_log(log_path)
    acquire_rows = acquire_summary(art_root, jobs_path, jobs, outdir)
    all_rows = []
    trace_cat = defaultdict(lambda: defaultdict(lambda: defaultdict(list)))
    trace_sys = defaultdict(lambda: defaultdict(lambda: defaultdict(list)))
    for arch in ("x86_64", "arm64"):
        src = os.path.join(art_root, f"install-compare-{arch}", "runs.csv")
        if not os.path.exists(src):
            continue
        rows = list(csv.DictReader(open(src)))
        for r in rows:
            r["arch"] = arch
            all_rows.append(r)
        with open(os.path.join(outdir, f"runs-{arch}.csv"), "w", newline="") as f:
            w = csv.DictWriter(f, fieldnames=list(rows[0].keys()))
            w.writeheader()
            w.writerows(rows)
        # copy raw trace summaries and logs list? keep raw trace CSV files in outdir/raw
        raw = os.path.join(outdir, "raw", arch)
        os.makedirs(raw, exist_ok=True)
        for suf in ("detail.csv", "detail-syscalls.csv"):
            for p in glob.glob(os.path.join(art_root, f"install-compare-{arch}", "strace", f"*{suf}")):
                base = os.path.basename(p)
                with open(p) as fi, open(os.path.join(raw, base), "w") as fo:
                    fo.write(fi.read())
        for p in glob.glob(os.path.join(art_root, f"install-compare-{arch}", "strace", "*.csv")):
            base = os.path.basename(p)
            if not os.path.exists(os.path.join(raw, base)):
                with open(p) as fi, open(os.path.join(raw, base), "w") as fo:
                    fo.write(fi.read())
        # aggregate categories / syscalls over diag rows
        for r in rows:
            if r["diag"] == "0":
                continue
            cond, mode = r["condition"], r["mode"]
            detail = os.path.join(art_root, f"install-compare-{arch}", "strace",
                                  f"diag-{cond}-{mode}-r{r['rep']}-detail.csv")
            if os.path.exists(detail):
                for x in csv.DictReader(open(detail)):
                    c = x["category"]
                    for k in ("calls", "ms", "read_bytes", "write_bytes"):
                        trace_cat[(arch, mode, cond)][c][k].append(num(x[k]) or 0.0)
            sysp = detail.replace(".csv", "-syscalls.csv")
            if os.path.exists(sysp):
                for x in csv.DictReader(open(sysp)):
                    s = x["syscall"]
                    for k in ("calls", "ms", "read_bytes", "write_bytes"):
                        trace_sys[(arch, mode, cond)][s][k].append(num(x[k]) or 0.0)
    # Write per-run all rows
    if all_rows:
        with open(os.path.join(outdir, "runs-all.csv"), "w", newline="") as f:
            w = csv.DictWriter(f, fieldnames=list(all_rows[0].keys()))
            w.writeheader()
            w.writerows(all_rows)
    # Summary per arch/mode/condition for performance rows (diag=0)
    perf = [r for r in all_rows if r["diag"] == "0"]
    cols = ["arch", "mode", "condition", "runs", "success", "success_rate"]
    phase_metrics = ["setup_ms", "intro_ms", "backing_ms", "insmod_ms", "mount_ms",
                     "chown_ms", "action_step_ms", "checkout_ms", "install_ms",
                     "build_ms", "test_ms", "cleanup_ms", "run_total_ms",
                     "other_ms", "install_user_s", "install_sys_s",
                     "install_maxrss_kb", "install_fs_in_blocks",
                     "install_fs_out_blocks", "build_user_s", "build_sys_s",
                     "test_user_s", "test_sys_s", "files_before",
                     "files_after_install", "bytes_after_install",
                     "dirs_after_install", "symlinks_after_install",
                     "hardlinks_after_install", "cache_bytes_start",
                     "cache_bytes_end"]
    for m in phase_metrics:
        cols += [m + "_median", m + "_min", m + "_max"]
    summary = []
    groups = defaultdict(list)
    for r in perf:
        groups[(r["arch"], r["mode"], r["condition"])].append(r)
    for (arch, mode, cond), g in sorted(groups.items()):
        ok = [r for r in g if r["rc"] == "0"]
        out = {"arch": arch, "mode": mode, "condition": cond, "runs": len(g),
               "success": len(ok), "success_rate": round(len(ok) / len(g), 3)}
        for m in phase_metrics:
            vals = [num(r.get(m)) for r in g if num(r.get(m)) is not None]
            if vals:
                out[m + "_median"] = round(statistics.median(vals), 3)
                out[m + "_min"] = round(min(vals), 3)
                out[m + "_max"] = round(max(vals), 3)
        summary.append(out)
    with open(os.path.join(outdir, "summary.csv"), "w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=cols)
        w.writeheader()
        w.writerows(summary)
    # Explicit phase table (per-run decomposition medians + ranges)
    phase_cols = ["arch", "mode", "condition", "runs", "success_rate"]
    for m in ("setup_ms", "intro_ms", "checkout_ms", "install_ms", "build_ms",
              "test_ms", "cleanup_ms", "run_total_ms", "other_ms"):
        phase_cols += [m + "_median", m + "_min", m + "_max"]
    with open(os.path.join(outdir, "phases.csv"), "w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=phase_cols)
        w.writeheader()
        for row in summary:
            w.writerow({k: row.get(k, "") for k in phase_cols})
    # Dependency-install decomposition summary per arch/mode/condition
    dec_cols = ["arch", "mode", "condition", "runs"]
    dec_metrics = ["install_ms", "install_user_s", "install_sys_s",
                   "install_maxrss_kb", "install_fs_in_blocks",
                   "install_fs_out_blocks", "files_before", "files_after_install",
                   "bytes_after_install", "dirs_after_install",
                   "symlinks_after_install", "hardlinks_after_install",
                   "cache_bytes_start", "cache_bytes_end"]
    for m in dec_metrics:
        dec_cols += [m + "_median", m + "_min", m + "_max"]
    with open(os.path.join(outdir, "decomposition.csv"), "w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=dec_cols)
        w.writeheader()
        for row in summary:
            w.writerow({k: row.get(k, "") for k in dec_cols})
    # Trace category summary: median of per-run category values
    cat_cols = ["arch", "mode", "condition", "category", "runs"]
    cat_metrics = ["calls", "ms", "read_bytes", "write_bytes"]
    for m in cat_metrics:
        cat_cols += [m + "_median", m + "_min", m + "_max"]
    cat_rows = []
    for (arch, mode, cond), cats in sorted(trace_cat.items()):
        for cat, vals in sorted(cats.items()):
            row = {"arch": arch, "mode": mode, "condition": cond, "category": cat,
                   "runs": len(vals.get("calls", []))}
            for m in cat_metrics:
                v = vals.get(m, [])
                if v:
                    row[m + "_median"] = round(statistics.median(v), 3)
                    row[m + "_min"] = round(min(v), 3)
                    row[m + "_max"] = round(max(v), 3)
            cat_rows.append(row)
    with open(os.path.join(outdir, "trace-categories.csv"), "w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=cat_cols)
        w.writeheader()
        w.writerows(cat_rows)
    # Top syscall summary by median calls per arch/mode/condition
    sys_rows = []
    for (arch, mode, cond), sysd in sorted(trace_sys.items()):
        for sname, vals in sysd.items():
            med_calls = med(vals.get("calls", []))
            med_ms = med(vals.get("ms", []))
            sys_rows.append({"arch": arch, "mode": mode, "condition": cond,
                             "syscall": sname,
                             "calls_median": round(med_calls, 1) if med_calls is not None else "",
                             "ms_median": round(med_ms, 3) if med_ms is not None else "",
                             "read_bytes_median": round(med(vals.get("read_bytes", [])), 1)
                             if med(vals.get("read_bytes", [])) is not None else "",
                             "write_bytes_median": round(med(vals.get("write_bytes", [])), 1)
                             if med(vals.get("write_bytes", [])) is not None else ""})
    with open(os.path.join(outdir, "trace-syscalls.csv"), "w", newline="") as f:
        fields = ["arch", "mode", "condition", "syscall", "calls_median",
                  "ms_median", "read_bytes_median", "write_bytes_median"]
        w = csv.DictWriter(f, fieldnames=fields)
        w.writeheader()
        w.writerows(sorted(sys_rows, key=lambda r: (r["arch"], r["mode"], r["condition"],
                                                    -(float(r["calls_median"]) if r["calls_median"] != "" else 0))))
    print(f"wrote {len(perf)} perf rows, {len(acquire_rows)} acquire rows -> {outdir}")


if __name__ == "__main__":
    main()
