#!/usr/bin/env python3
"""Summarize final-action-eval artifacts, job metadata and runner log.

Usage: action_eval_summary.py <artifact-root> <jobs.json> <run.log> <outdir>
Writes runs.csv (one row per job) and summary.csv (median/min/max by arch/fs).
Phase times come from runner log timestamps where available and from the
per-step timing CSV for install/build/test. Failed jobs stay in the table.
"""
import csv
import datetime as dt
import glob
import json
import os
import re
import statistics
import sys

TS_RE = re.compile(r"(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?Z)")


def parse_ts(s):
    s = s.replace("Z", "+00:00")
    # runner logs may have 7 fractional digits; normalize to 6 for Python.
    s = re.sub(r"(\.\d{6})\d+", r"\1", s)
    return dt.datetime.fromisoformat(s).timestamp()


def load_log(path):
    # job -> step -> [timestamps]
    by_job = {}
    if not os.path.exists(path):
        return by_job
    with open(path, errors="replace") as f:
        for line in f:
            parts = line.rstrip("\n").split("\t", 2)
            if len(parts) != 3:
                continue
            job, step, body = parts
            m = TS_RE.search(body)
            if not m:
                continue
            t = parse_ts(m.group(1))
            by_job.setdefault(job, {}).setdefault(step, []).append(t)
    return by_job


def parse_kv_file(path):
    out = {}
    if not os.path.exists(path):
        return out
    for line in open(path, errors="replace"):
        line = line.strip()
        if "=" in line and "\t" not in line:
            k, v = line.split("=", 1)
            out[k.strip()] = v.strip()
        elif ":" in line and line.startswith(("MemTotal", "MemAvailable", "Cached", "Dirty", "Writeback")):
            k, v = line.split(":", 1)
            val = v.strip().split()[0] if v.strip() else "0"
            try:
                out[k.strip().lower()] = int(val)
            except ValueError:
                pass
    return out


def parse_snapshot(path):
    out = {}
    if not os.path.exists(path):
        return out
    for line in open(path, errors="replace"):
        line = line.strip()
        if "=" in line:
            k, v = line.split("=", 1)
            out[k] = v
        elif ":" in line:
            k, v = line.split(":", 1)
            v = v.strip().split()[0] if v.strip() else "0"
            try:
                out[k.strip().lower()] = int(v)
            except ValueError:
                pass
    return out


def num(v):
    try:
        return float(v)
    except (TypeError, ValueError):
        return None


def med(vals):
    vals = [v for v in vals if v is not None]
    return statistics.median(vals) if vals else ""


def main():
    art_root, jobs_path, log_path, outdir = sys.argv[1:5]
    os.makedirs(outdir, exist_ok=True)
    jobs = json.load(open(jobs_path))["jobs"]
    log = load_log(log_path)
    rows = []
    for job in jobs:
        name = job["name"]
        m = re.match(r"final-action-(x86_64|arm64)-(ext4|tmpdskfs)-r(\d+)$", name)
        if not m:
            continue
        arch, fs, rep = m.groups()
        rd = os.path.join(art_root, name)
        if not os.path.isdir(rd):
            cands = glob.glob(os.path.join(art_root, f"*{name}*"))
            rd = cands[0] if cands else rd
        joblog = log.get(name, {})
        all_ts = [t for ts in joblog.values() for t in ts]
        first_ts = min(all_ts) if all_ts else None
        last_ts = max(all_ts) if all_ts else None
        job_ms = round((last_ts - first_ts) * 1000, 1) if first_ts and last_ts else ""
        # step durations: start timestamp of step to first timestamp of next step
        step_names = []
        for s in job.get("steps", []):
            if s.get("conclusion") != "skipped":
                step_names.append(s["name"])
        starts = {}
        for sn in step_names:
            if sn in joblog and joblog[sn]:
                starts[sn] = min(joblog[sn])
        # some log step names differ slightly; match by prefix if needed
        step_start_times = []
        for i, sn in enumerate(step_names):
            t0 = starts.get(sn)
            if t0 is None:
                # try prefix match
                for k, v in joblog.items():
                    if k.startswith(sn) and v:
                        t0 = min(v)
                        break
            step_start_times.append(t0)
        step_dur = {}
        for i, sn in enumerate(step_names):
            t0 = step_start_times[i]
            if t0 is None:
                continue
            t1 = None
            for j in range(i + 1, len(step_names)):
                if step_start_times[j] is not None:
                    t1 = step_start_times[j]
                    break
            if t1 is None:
                t1 = last_ts
            if t1 is not None:
                step_dur[sn] = round((t1 - t0) * 1000, 1)
        # action acquisition from Set up job lines
        setup_lines = []
        if os.path.exists(log_path):
            # find timestamps of download lines in Set up job for this job
            pass
        action_download_ms = ""
        # parse from run.log fresh for exact line order (below)
        # load external pre-parsed event list if present
        # we parse in second pass later
        # artifact timings
        steps = {}
        p = os.path.join(rd, "steps.csv")
        if os.path.exists(p):
            for r in csv.DictReader(open(p)):
                steps[r.get("step", "")] = r
        action = parse_kv_file(os.path.join(rd, "action.txt"))
        timings = {}
        for part in action.get("timings", "").split(";"):
            if "=" in part:
                k, v = part.split("=", 1)
                if k.endswith("_ms"):
                    try:
                        timings[k[:-3]] = float(v)
                    except ValueError:
                        pass
        snap_before = parse_snapshot(os.path.join(rd, "snapshot-after-checkout.txt"))
        snap = parse_snapshot(os.path.join(rd, "snapshot-after-test.txt"))
        success = 1 if job.get("conclusion") == "success" else 0
        rows.append({
            "job": name, "arch": arch, "fs": fs, "rep": rep, "success": success,
            "job_elapsed_ms": job_ms,
            "set_up_job_ms": step_dur.get("Set up job", ""),
            "action_download_ms": action_download_ms,
            "action_exec_ms": step_dur.get("mount tmpdskfs workspace (public Action)", ""),
            "action_verify_ms": timings.get("verify", ""),
            "action_insmod_ms": timings.get("insmod", ""),
            "action_mount_ms": timings.get("mount", ""),
            "action_total_ms": timings.get("total", ""),
            "checkout_ms": step_dur.get("checkout", ""),
            "setup_node_ms": step_dur.get("setup node", ""),
            "install_ms": steps.get("install", {}).get("elapsed_ms", ""),
            "build_ms": steps.get("build", {}).get("elapsed_ms", ""),
            "test_ms": steps.get("test", {}).get("elapsed_ms", ""),
            "install_user_s": steps.get("install", {}).get("user_s", ""),
            "install_sys_s": steps.get("install", {}).get("sys_s", ""),
            "build_user_s": steps.get("build", {}).get("user_s", ""),
            "build_sys_s": steps.get("build", {}).get("sys_s", ""),
            "test_user_s": steps.get("test", {}).get("user_s", ""),
            "test_sys_s": steps.get("test", {}).get("sys_s", ""),
            "maxrss_kb": max([num(steps.get(k, {}).get("maxrss_kb", 0)) or 0 for k in ("install", "build", "test")] or [0]),
            "fs_out_blocks": sum([num(steps.get(k, {}).get("fs_out_blocks", 0)) or 0 for k in ("install", "build", "test")]),
            "fs_in_blocks": sum([num(steps.get(k, {}).get("fs_in_blocks", 0)) or 0 for k in ("install", "build", "test")]),
            "workspace_files": snap.get("workspace_files", ""),
            "workspace_alloc_bytes": snap.get("workspace_du_allocated", ""),
            "backing_alloc_bytes": snap.get("backing_allocated", ""),
            "backing_apparent_bytes": snap.get("backing_apparent", ""),
            "fs_alloc_bytes": snap.get("backing_allocated", "") if fs == "tmpdskfs" else snap.get("workspace_du_allocated", ""),
            "cgroup_peak_bytes": snap.get("cg_memory_peak", ""),
            "cgroup_oom_kill": None,
            "post_setup_node_ms": step_dur.get("Post setup node", ""),
            "post_checkout_ms": step_dur.get("Post checkout", ""),
            "post_action_ms": step_dur.get("Post mount tmpdskfs workspace (public Action)", ""),
            "complete_job_ms": step_dur.get("Complete job", ""),
            "module_source": action.get("module_source", ""),
            "module_origin": action.get("module_origin", ""),
            "mounted": action.get("mounted", "true" if fs == "ext4" else ""),
            "fallback": action.get("fallback", "false" if fs == "ext4" else ""),
        })
    # second pass: action acquisition intervals from raw log lines
    downloads = {}
    if os.path.exists(log_path):
        with open(log_path, errors="replace") as f:
            for line in f:
                parts = line.rstrip("\n").split("\t", 2)
                if len(parts) != 3:
                    continue
                job, step, body = parts
                if step != "Set up job":
                    continue
                mt = TS_RE.search(body)
                if not mt:
                    continue
                t = parse_ts(mt.group(1))
                downloads.setdefault(job, []).append((t, body))
    for r in rows:
        ev = downloads.get(r["job"], [])
        rfs = [i for i, (_, b) in enumerate(ev) if "Download action repository 'yoshi-taka/tmpdskfs@instant-clone-kernel'" in b]
        if rfs:
            i = rfs[0]
            t0 = ev[i][0]
            t1 = ev[i + 1][0] if i + 1 < len(ev) else ev[-1][0]
            r["action_download_ms"] = round((t1 - t0) * 1000, 1)
        else:
            r["action_download_ms"] = 0
        # cleanup = post hooks + complete job (post cleanup is included in job total)
        cleanup = sum(num(r.get(k)) or 0 for k in ("post_setup_node_ms", "post_checkout_ms", "post_action_ms", "complete_job_ms"))
        r["cleanup_ms"] = round(cleanup, 1)
        # whole pipeline measured interval (exclude Set up job/action acquisition? keep explicit)
        r["cpu_s"] = round(sum(num(r.get(k)) or 0 for k in ("install_user_s", "install_sys_s", "build_user_s", "build_sys_s", "test_user_s", "test_sys_s")), 3)
    cols = [
        "job", "arch", "fs", "rep", "success", "job_elapsed_ms", "set_up_job_ms",
        "action_download_ms", "action_exec_ms", "action_verify_ms", "action_insmod_ms",
        "action_mount_ms", "action_total_ms", "checkout_ms", "setup_node_ms",
        "install_ms", "build_ms", "test_ms", "cleanup_ms",
        "post_setup_node_ms", "post_checkout_ms", "post_action_ms", "complete_job_ms",
        "install_user_s", "install_sys_s", "build_user_s", "build_sys_s",
        "test_user_s", "test_sys_s", "cpu_s", "maxrss_kb",
        "fs_in_blocks", "fs_out_blocks", "workspace_files", "workspace_alloc_bytes",
        "backing_alloc_bytes", "backing_apparent_bytes", "fs_alloc_bytes",
        "cgroup_peak_bytes", "module_source", "module_origin", "mounted", "fallback",
    ]
    with open(os.path.join(outdir, "runs.csv"), "w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=cols, extrasaction="ignore")
        w.writeheader()
        for r in sorted(rows, key=lambda x: (x["arch"], x["fs"], int(x["rep"]))):
            w.writerow(r)
    metrics = [
        "job_elapsed_ms", "set_up_job_ms", "action_download_ms", "action_exec_ms",
        "action_verify_ms", "action_insmod_ms", "action_mount_ms", "action_total_ms",
        "checkout_ms", "setup_node_ms", "install_ms", "build_ms", "test_ms",
        "cleanup_ms", "post_setup_node_ms", "post_checkout_ms", "post_action_ms",
        "complete_job_ms", "cpu_s", "maxrss_kb", "fs_in_blocks", "fs_out_blocks",
        "workspace_files", "fs_alloc_bytes", "cgroup_peak_bytes",
    ]
    groups = {}
    for r in rows:
        groups.setdefault((r["arch"], r["fs"]), []).append(r)
    summary_cols = ["arch", "fs", "runs", "success", "success_rate"]
    for m in metrics:
        summary_cols += [m + "_median", m + "_min", m + "_max"]
    srows = []
    for (arch, fs), g in sorted(groups.items()):
        row = {"arch": arch, "fs": fs, "runs": len(g), "success": sum(int(x["success"]) for x in g),
               "success_rate": round(sum(int(x["success"]) for x in g) / len(g), 3)}
        ok = [x for x in g if int(x["success"]) == 1]
        for m in metrics:
            vals = [num(x.get(m)) for x in ok]
            vals = [v for v in vals if v is not None]
            row[m + "_median"] = round(med(vals), 1) if vals else ""
            row[m + "_min"] = round(min(vals), 1) if vals else ""
            row[m + "_max"] = round(max(vals), 1) if vals else ""
        srows.append(row)
    with open(os.path.join(outdir, "summary.csv"), "w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=summary_cols)
        w.writeheader()
        w.writerows(srows)
    print(f"wrote {len(rows)} action rows -> {outdir}")


if __name__ == "__main__":
    main()
