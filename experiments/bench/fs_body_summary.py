#!/usr/bin/env python3
"""Summarize fs_body_eval.sh artifacts into compact CSV tables.

Usage: fs_body_summary.py <artifact-root> <outdir>
Artifact-root must contain subdirectories named micro, read, perf, scale,
memory, disk, workloads (as copied from the GitHub Actions artifacts).
Missing suites are skipped.
"""
import csv
import glob
import os
import statistics
import sys


def med(vals):
    vals = [v for v in vals if v is not None]
    if not vals:
        return ""
    return statistics.median(vals)


def num(v):
    if v is None:
        return None
    s = str(v).strip()
    if s == "":
        return None
    try:
        return float(s)
    except ValueError:
        return None


def parse_csv(path):
    if not os.path.exists(path):
        return []
    with open(path, newline="") as f:
        return list(csv.DictReader(f))


def parse_series(path):
    """CSV with possible leading comment lines; header starts with op,."""
    rows = []
    if not os.path.exists(path):
        return rows
    lines = open(path, errors="replace").read().splitlines()
    start = None
    for i, l in enumerate(lines):
        if l.startswith("#"):
            continue
        fields = l.split(",")
        if "op" in fields and "mean_ns" in fields:
            start = i
            break
    if start is None:
        return rows
    r = csv.DictReader(lines[start:])
    for d in r:
        if not d.get("op"):
            continue
        out = dict(d)
        for k in (
            "threads", "files_per_thread", "file_size", "bytes_per_op",
            "ops", "bytes", "entries", "errors", "total_ns", "mean_ns",
            "p50_ns", "p95_ns", "p99_ns", "p999_ns", "max_ns", "mb_per_s",
            "total_cycles", "cycles_per_op", "rep",
        ):
            if k in out:
                out[k] = num(out[k])
        rows.append(out)
    return rows


def write_csv(path, rows, fields):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=fields, extrasaction="ignore",
                           lineterminator="\n")
        w.writeheader()
        for r in rows:
            w.writerow(r)


def summarize_micro(root, out):
    rows = parse_series(os.path.join(root, "micro", "ops.csv"))
    res = []
    keys = sorted({(r["fs"], r["op"]) for r in rows})
    for fs, op in keys:
        g = [r for r in rows if r["fs"] == fs and r["op"] == op]
        res.append({
            "fs": fs, "op": op, "reps": len(g),
            "mean_ns": round(med([r["mean_ns"] for r in g]), 1),
            "mean_ns_min": round(min(r["mean_ns"] for r in g), 1),
            "mean_ns_max": round(max(r["mean_ns"] for r in g), 1),
            "p50_ns": round(med([r["p50_ns"] for r in g]), 1),
            "p95_ns": round(med([r["p95_ns"] for r in g]), 1),
            "p99_ns": round(med([r["p99_ns"] for r in g]), 1),
            "cycles_per_op": round(med([r["cycles_per_op"] for r in g]), 1),
        })
    write_csv(os.path.join(out, "micro-ops.csv"), res,
              ["fs", "op", "reps", "mean_ns", "mean_ns_min", "mean_ns_max",
               "p50_ns", "p95_ns", "p99_ns", "cycles_per_op"])

    rows = parse_series(os.path.join(root, "micro", "sizes.csv"))
    res = []
    for fs in ("ext4", "tmpfs", "tmpdskfs", "tmpdskfs_old"):
        for sz in sorted({r["file_size"] for r in rows}):
            for op in ("create", "stat", "open", "read", "write", "rename",
                       "unlink"):
                g = [r for r in rows if r["fs"] == fs
                     and r["file_size"] == sz and r["op"] == op]
                if not g:
                    continue
                res.append({
                    "fs": fs, "file_size": int(sz), "op": op, "reps": len(g),
                    "mean_ns": round(med([r["mean_ns"] for r in g]), 1),
                    "p50_ns": round(med([r["p50_ns"] for r in g]), 1),
                    "p95_ns": round(med([r["p95_ns"] for r in g]), 1),
                    "p99_ns": round(med([r["p99_ns"] for r in g]), 1),
                    "mb_per_s": round(med([r["mb_per_s"] for r in g]), 2),
                    "cycles_per_op": round(med([r["cycles_per_op"] for r in g]), 1),
                })
    write_csv(os.path.join(out, "micro-sizes.csv"), res,
              ["fs", "file_size", "op", "reps", "mean_ns", "p50_ns", "p95_ns",
               "p99_ns", "mb_per_s", "cycles_per_op"])

    rows = parse_series(os.path.join(root, "micro", "conc.csv"))
    res = []
    for fs in ("ext4", "tmpfs", "tmpdskfs", "tmpdskfs_old"):
        for op in ("create", "stat", "open", "read", "write", "rename",
                   "unlink"):
            t1 = None
            for t in sorted({int(r["threads"]) for r in rows}):
                g = [r for r in rows if r["fs"] == fs and r["op"] == op
                     and int(r["threads"]) == t]
                if not g:
                    continue
                m = med([r["mean_ns"] for r in g])
                if t == 1:
                    t1 = m
                res.append({
                    "fs": fs, "op": op, "threads": t, "reps": len(g),
                    "mean_ns": round(m, 1),
                    "p50_ns": round(med([r["p50_ns"] for r in g]), 1),
                    "p99_ns": round(med([r["p99_ns"] for r in g]), 1),
                    "throughput_op_s": round(t * 1e9 / m, 1) if m else "",
                    "speedup_vs_t1": round((t * 1e9 / m) / (1e9 / t1), 2)
                    if t1 and m else "",
                })
    write_csv(os.path.join(out, "micro-conc.csv"), res,
              ["fs", "op", "threads", "reps", "mean_ns", "p50_ns", "p99_ns",
               "throughput_op_s", "speedup_vs_t1"])


def summarize_read(root, out):
    rows = parse_series(os.path.join(root, "read", "results.csv"))
    res = []
    for fs in ("ext4", "tmpfs", "tmpdskfs", "tmpdskfs_old"):
        for label in sorted({r["label"] for r in rows}):
            g = [r for r in rows if r["fs"] == fs and r["label"] == label]
            if not g:
                continue
            res.append({
                "fs": fs, "label": label, "reps": len(g),
                "mean_ns": round(med([r["mean_ns"] for r in g]), 1),
                "p50_ns": round(med([r["p50_ns"] for r in g]), 1),
                "p99_ns": round(med([r["p99_ns"] for r in g]), 1),
                "mb_per_s": round(med([r["mb_per_s"] for r in g]), 2),
                "cycles_per_op": round(med([r["cycles_per_op"] for r in g]), 1),
            })
    write_csv(os.path.join(out, "read.csv"), res,
              ["fs", "label", "reps", "mean_ns", "p50_ns", "p99_ns",
               "mb_per_s", "cycles_per_op"])


def summarize_perf(root, out):
    events = {}
    bench = {}
    for p in glob.glob(os.path.join(root, "perf", "runs", "*",
                                    "perf-normalized.csv")):
        run = os.path.basename(os.path.dirname(p))
        parts = run.rsplit("-", 2)
        if len(parts) != 3:
            continue
        fs, rep, op = parts[0], parts[1], parts[2]
        for r in parse_csv(p):
            val = num(r.get("value"))
            if val is None:
                continue
            key = (fs, op, r.get("event", ""))
            events.setdefault(key, []).append(val)
        bp = os.path.join(os.path.dirname(p), "bench.csv")
        for r in parse_series(bp):
            if r.get("op") == op:
                bench.setdefault((fs, op), []).append(r)
    hw = {"cycles", "instructions", "cache-references", "cache-misses",
          "L1-dcache-loads", "L1-dcache-load-misses",
          "L1-icache-load-misses", "LLC-loads", "LLC-load-misses",
          "dTLB-loads", "dTLB-load-misses", "branch-instructions",
          "branch-misses"}
    res = []
    for (fs, op, event), vals in sorted(events.items()):
        res.append({
            "fs": fs, "op": op, "event": event,
            "class": "HW" if event in hw else "SW",
            "value_median": round(med(vals), 3),
            "value_min": round(min(vals), 3),
            "value_max": round(max(vals), 3),
            "runs": len(vals),
        })
    write_csv(os.path.join(out, "perf-perfstat.csv"), res,
              ["fs", "op", "event", "class", "value_median", "value_min",
               "value_max", "runs"])
    res = []
    for (fs, op), g in sorted(bench.items()):
        res.append({
            "fs": fs, "op": op, "runs": len(g),
            "mean_ns": round(med([r["mean_ns"] for r in g]), 1),
            "cycles_per_op": round(med([r["cycles_per_op"] for r in g]), 1),
            "p99_ns": round(med([r["p99_ns"] for r in g]), 1),
        })
    write_csv(os.path.join(out, "perf-bench.csv"), res,
              ["fs", "op", "runs", "mean_ns", "cycles_per_op", "p99_ns"])
    probe = os.path.join(root, "perf", "perf-probe.txt")
    if os.path.exists(probe):
        with open(probe) as f, open(os.path.join(out, "perf-probe.txt"), "w") as o:
            o.write(f.read())


def summarize_scale(root, out):
    rows = parse_series(os.path.join(root, "scale", "results.csv"))
    res = []
    for fs in ("ext4", "tmpfs", "tmpdskfs", "tmpdskfs_old"):
        for n in sorted({round(r["files_per_thread"]) for r in rows}):
            g_n = [r for r in rows if r["fs"] == fs and
                   round(r["files_per_thread"]) == n]
            dirs = g_n[0]["label"].split("-d")[-1] if g_n else ""
            for op in ("create", "stat", "open", "read", "rename", "unlink",
                       "readdir"):
                g = [r for r in g_n if r["op"] == op]
                if not g:
                    continue
                m = med([r["mean_ns"] for r in g])
                entries = med([r["entries"] for r in g])
                ops = med([r["ops"] for r in g])
                res.append({
                    "fs": fs, "files": n, "dirs": dirs, "op": op,
                    "reps": len(g),
                    "mean_ns": round(m, 1),
                    "p50_ns": round(med([r["p50_ns"] for r in g]), 1),
                    "p95_ns": round(med([r["p95_ns"] for r in g]), 1),
                    "p99_ns": round(med([r["p99_ns"] for r in g]), 1),
                    "ops": int(ops) if ops else "",
                    "entries": int(entries) if entries else "",
                    "ns_per_entry": round(m * ops / entries, 1)
                    if op == "readdir" and entries else "",
                    "cycles_per_op": round(med([r["cycles_per_op"] for r in g]), 1),
                })
    write_csv(os.path.join(out, "scale.csv"), res,
              ["fs", "files", "dirs", "op", "reps", "mean_ns", "p50_ns",
               "p95_ns", "p99_ns", "ops", "entries", "ns_per_entry",
               "cycles_per_op"])


def summarize_memory(root, out):
    runs = parse_csv(os.path.join(root, "memory", "runs.csv"))
    res = []
    for fs in ("ext4", "tmpfs", "tmpdskfs", "tmpdskfs_old"):
        for lim in sorted({r["limit"] for r in runs}):
            g = [r for r in runs if r["fs"] == fs and r["limit"] == lim]
            if not g:
                continue
            ok = [r for r in g if r.get("rc") == "0" and r.get("exit") == "0"]
            res.append({
                "fs": fs, "limit": lim, "runs": len(g), "success": len(ok),
                "success_rate": round(len(ok) / len(g), 2),
                "elapsed_s_median": round(med([num(r.get("elapsed_s")) for r in g]), 2)
                if ok else "",
                "elapsed_s_min": round(min(num(r.get("elapsed_s")) for r in ok), 2)
                if ok else "",
                "elapsed_s_max": round(max(num(r.get("elapsed_s")) for r in ok), 2)
                if ok else "",
                "user_s_median": round(med([num(r.get("user_s")) for r in g]), 2)
                if ok else "",
                "sys_s_median": round(med([num(r.get("sys_s")) for r in g]), 2)
                if ok else "",
                "peak_kb_median": round(med([num(r.get("peak_kb")) for r in g]), 0)
                if ok else "",
                "fail_rc": ",".join(sorted({r.get("rc", "") for r in g if r not in ok})),
            })
    write_csv(os.path.join(out, "memory-runs.csv"), res,
              ["fs", "limit", "runs", "success", "success_rate",
               "elapsed_s_median", "elapsed_s_min", "elapsed_s_max",
               "user_s_median", "sys_s_median", "peak_kb_median", "fail_rc"])
    rows = parse_series(os.path.join(root, "memory", "bench.csv"))
    res = []
    for fs in ("ext4", "tmpfs", "tmpdskfs", "tmpdskfs_old"):
        for lim in sorted({r["limit"] for r in rows}):
            for op in ("create", "stat", "open", "read", "rename", "unlink"):
                g = [r for r in rows if r["fs"] == fs and r["limit"] == lim
                     and r["op"] == op]
                if not g:
                    continue
                res.append({
                    "fs": fs, "limit": lim, "op": op, "reps": len(g),
                    "mean_ns": round(med([r["mean_ns"] for r in g]), 1),
                    "p99_ns": round(med([r["p99_ns"] for r in g]), 1),
                    "cycles_per_op": round(med([r["cycles_per_op"] for r in g]), 1),
                })
    write_csv(os.path.join(out, "memory-ops.csv"), res,
              ["fs", "limit", "op", "reps", "mean_ns", "p99_ns",
               "cycles_per_op"])


def _parse_series_max(path):
    best = None
    peak = 0
    anon = ""
    for line in open(path, errors="replace"):
        toks = line.split()
        if len(toks) < 2:
            continue
        try:
            cur = int(toks[1])
        except ValueError:
            continue
        if cur > peak:
            peak = cur
            best = toks
    if best is None:
        return {}, peak
    vals = {}
    for t in best[2:]:
        if "=" in t:
            k, v = t.split("=", 1)
            try:
                vals[k] = int(v)
            except ValueError:
                pass
    return vals, peak


def _parse_mem_sections(path):
    sec = {}
    if not os.path.exists(path):
        return sec
    key = None
    for line in open(path, errors="replace"):
        line = line.strip()
        if line.startswith("# "):
            key = line[2:]
            continue
        if key is None:
            continue
        if key in ("cgroup memory.current before", "cgroup memory.current after",
                   "root memory.current before", "root memory.current after"):
            try:
                sec[key] = int(line)
            except ValueError:
                pass
    return sec


def summarize_memory_breakdown(root, out):
    cells = os.path.join(root, "memory", "cells")
    if not os.path.isdir(cells):
        return
    records = {}
    for p in sorted(glob.glob(os.path.join(cells, "*", "*.series"))):
        label = os.path.basename(p)[:-len(".series")]
        parts = label.split("-")
        # label = mem-<fs>-<limit>-r<rep>
        if len(parts) < 4:
            continue
        fsname = parts[1]
        limit = parts[2]
        vals, peak = _parse_series_max(p)
        memp = os.path.join(os.path.dirname(p), label + ".mem")
        sec = _parse_mem_sections(memp)
        rec = {
            "peak_sample_kb": peak / 1024.0,
            "file_kb": vals.get("file", 0) / 1024.0,
            "kernel_kb": vals.get("kernel", 0) / 1024.0,
            "slab_kb": vals.get("slab", 0) / 1024.0,
            "shmem_kb": vals.get("shmem", 0) / 1024.0,
            "anon_kb": vals.get("anon", 0) / 1024.0,
            "file_dirty_kb": vals.get("file_dirty", 0) / 1024.0,
            "file_writeback_kb": vals.get("file_writeback", 0) / 1024.0,
            "cg_before_kb": sec.get("cgroup memory.current before", 0) / 1024.0,
            "root_before_kb": sec.get("root memory.current before", 0) / 1024.0,
            "root_after_kb": sec.get("root memory.current after", 0) / 1024.0,
        }
        records.setdefault((fsname, limit), []).append(rec)
    res = []
    fields = ["peak_sample_kb", "file_kb", "kernel_kb", "slab_kb",
              "shmem_kb", "anon_kb", "file_dirty_kb", "file_writeback_kb",
              "cg_before_kb", "root_before_kb", "root_after_kb"]
    for (fsname, limit) in sorted(records):
        g = records[(fsname, limit)]
        row = {"fs": fsname, "limit": limit, "runs": len(g)}
        for k in fields:
            row[k] = round(med([r[k] for r in g]), 0)
        res.append(row)
    write_csv(os.path.join(out, "memory-breakdown.csv"), res,
              ["fs", "limit", "runs"] + fields)


def summarize_disk(root, out):
    rows = parse_csv(os.path.join(root, "disk", "results.csv"))
    res = []
    for fs in ("ext4", "tmpfs", "tmpdskfs", "tmpdskfs_old"):
        for pat in ("small64", "small4k", "large64m"):
            g = [r for r in rows if r["fs"] == fs and r["pattern"] == pat]
            if not g:
                continue
            def m(k):
                return med([num(r.get(k)) for r in g])
            logical = m("logical_bytes")
            img_delta = m("img_create") - m("img_before")
            write_bytes = m("disk_write_create")
            fs_alloc = img_delta if fs.startswith("tmpdskfs") else m("used_create")
            res.append({
                "fs": fs, "pattern": pat, "n": int(m("n")), "size": int(m("size")),
                "logical_bytes": int(logical),
                "df_used_create": int(m("used_create")),
                "df_used_unlink": int(m("used_unlink")),
                "img_before": int(m("img_before")),
                "img_create": int(m("img_create")),
                "img_unlink": int(m("img_unlink")),
                "img_delta": int(img_delta),
                "fs_alloc_create": int(fs_alloc),
                "fs_alloc_amp": round(fs_alloc / logical, 3) if logical else "",
                "img_amp": round(img_delta / logical, 3) if logical else "",
                "disk_write_create": int(write_bytes),
                "write_amp": round(write_bytes / logical, 3) if logical else "",
                "disk_write_unlink": int(m("disk_write_unlink")),
                "create_ms": int(m("create_ms")),
                "unlink_ms": int(m("unlink_ms")),
            })
    write_csv(os.path.join(out, "disk.csv"), res,
              ["fs", "pattern", "n", "size", "logical_bytes", "df_used_create",
               "df_used_unlink", "img_before", "img_create", "img_unlink",
               "img_delta", "fs_alloc_create", "fs_alloc_amp", "img_amp",
               "disk_write_create", "write_amp", "disk_write_unlink",
               "create_ms", "unlink_ms"])


def summarize_lifecycle(root, out):
    rows = parse_csv(os.path.join(root, "lifecycle", "results.csv"))
    if not rows:
        return
    res = []
    for fs in sorted({r["fs"] for r in rows}):
        g = [r for r in rows if r["fs"] == fs]
        row = {"fs": fs, "reps": len(g)}
        for k in ("image_ms", "mount_ms", "populate_ms", "export_ms",
                  "destroy_ms", "total_ms"):
            row[k] = round(med([num(r.get(k)) for r in g]), 2)
        res.append(row)
    write_csv(os.path.join(out, "lifecycle.csv"), res,
              ["fs", "reps", "image_ms", "mount_ms", "populate_ms",
               "export_ms", "destroy_ms", "total_ms"])


def summarize_longrun(root, out):
    rows = parse_csv(os.path.join(root, "longrun", "churn.csv"))
    if rows:
        res = []
        keys = sorted({(r["fs"], int(float(r["cycle"]))) for r in rows})
        for fs, cy in keys:
            g = [r for r in rows if r["fs"] == fs and int(float(r["cycle"])) == cy]
            row = {"fs": fs, "cycle": cy, "reps": len(g)}
            for k in ("files", "size", "create_ms", "unlink_ms",
                      "img_after_create", "img_after_unlink",
                      "used_after_create", "used_after_unlink"):
                row[k] = round(med([num(r.get(k)) for r in g]), 1)
            res.append(row)
        write_csv(os.path.join(out, "longrun-churn.csv"), res,
                  ["fs", "cycle", "reps", "files", "size", "create_ms",
                   "unlink_ms", "img_after_create", "img_after_unlink",
                   "used_after_create", "used_after_unlink"])
    nrows = parse_csv(os.path.join(root, "longrun", "npm-cycles.csv"))
    if nrows:
        res = []
        keys = sorted({(r["fs"], int(float(r["cycle"]))) for r in nrows})
        for fs, cy in keys:
            g = [r for r in nrows if r["fs"] == fs and int(float(r["cycle"])) == cy]
            res.append({
                "fs": fs, "cycle": cy, "reps": len(g),
                "img_after_cycle": round(med([num(r.get("img_after_cycle")) for r in g]), 0),
                "img_delta": round(med([num(r.get("img_delta")) for r in g]), 0),
                "used_after_cycle": round(med([num(r.get("used_after_cycle")) for r in g]), 0),
                "ws_bytes": round(med([num(r.get("ws_bytes")) for r in g]), 0),
                "npm_ms": round(med([num(r.get("npm_ms")) for r in g]), 1),
                "errors": sum(int(float(r.get("rc") or 0)) for r in g),
            })
        write_csv(os.path.join(out, "longrun-npm.csv"), res,
                  ["fs", "cycle", "reps", "img_after_cycle", "img_delta",
                   "used_after_cycle", "ws_bytes", "npm_ms", "errors"])


def summarize_counters(root, out):
    rows = parse_csv(os.path.join(root, "counters", "results.csv"))
    if not rows:
        return
    fields = ["locks", "extents", "backing_calls", "copy_events",
              "copy_bytes", "bounce_bytes", "temp_alloc_bytes"]
    res = []
    for op in sorted({r["op"] for r in rows}):
        for fs in sorted({r["fs"] for r in rows if r["op"] == op}):
            g = [r for r in rows if r["op"] == op and r["fs"] == fs]
            row = {"op": op, "fs": fs, "reps": len(g)}
            for k in fields:
                row[k] = int(med([num(r.get(k)) for r in g]) or 0)
            res.append(row)
    write_csv(os.path.join(out, "counters.csv"), res,
              ["op", "fs", "reps"] + fields)


def summarize_path_ops(root, out):
    rows = parse_csv(os.path.join(root, "counters", "path-ops.csv"))
    if not rows:
        return
    fields = ["locks", "extents", "backing_calls", "copy_events",
              "copy_bytes", "bounce_bytes", "temp_alloc_bytes",
              "chunk_allocs", "chunk_frees", "elapsed_ns"]
    res = []
    for op in sorted({r["op"] for r in rows}):
        g = [r for r in rows if r["op"] == op]
        row = {"op": op, "fs": "tmpdskfs", "reps": len(g)}
        for k in fields:
            row[k] = int(med([num(r.get(k)) for r in g]) or 0)
        res.append(row)
    write_csv(os.path.join(out, "path-ops.csv"), res,
              ["op", "fs", "reps"] + fields)


def summarize_workloads(root, out):
    cells = parse_csv(os.path.join(root, "workloads", "cells.csv"))
    res = []
    all_fs = sorted({r.get("fs", "") for r in cells if r.get("fs")})
    order = {"ext4": 0, "tmpfs": 1, "tmpdskfs": 2}
    ordered_fs = sorted(all_fs, key=lambda f: (order.get(f, 3), f))
    wks = [w for w in ("npm", "pnpm", "cargo", "git", "agent") if any(r.get("workload") == w for r in cells)]
    for wk in wks + sorted({r.get("workload", "") for r in cells} - set(wks)):
        for fs in ordered_fs:
            g = [r for r in cells if r["workload"] == wk and r["fs"] == fs]
            if not g:
                continue
            ok = [r for r in g if r.get("rc") == "0" and r.get("exit") == "0"]
            res.append({
                "workload": wk, "fs": fs, "runs": len(g), "success": len(ok),
                "elapsed_s": round(med([num(r.get("elapsed_s")) for r in ok]), 2)
                if ok else "",
                "user_s": round(med([num(r.get("user_s")) for r in ok]), 2)
                if ok else "",
                "sys_s": round(med([num(r.get("sys_s")) for r in ok]), 2)
                if ok else "",
                "maxrss_kb": round(med([num(r.get("maxrss_kb")) for r in ok]), 0)
                if ok else "",
                "peak_kb": round(med([num(r.get("peak_kb")) for r in ok]), 0)
                if ok else "",
            })
    write_csv(os.path.join(out, "workloads.csv"), res,
              ["workload", "fs", "runs", "success", "elapsed_s", "user_s",
               "sys_s", "maxrss_kb", "peak_kb"])
    steps = {}
    for p in glob.glob(os.path.join(root, "workloads", "cells", "*",
                                    "steps.csv")):
        for r in parse_csv(p):
            key = (r.get("workload"), r.get("fs"), r.get("step"))
            steps.setdefault(key, []).append(num(r.get("elapsed_ms")))
    res = []
    for (wk, fs, step), vals in sorted(steps.items()):
        res.append({
            "workload": wk, "fs": fs, "step": step,
            "runs": len(vals),
            "elapsed_ms_median": round(med(vals), 1),
            "elapsed_ms_min": round(min(vals), 1),
            "elapsed_ms_max": round(max(vals), 1),
        })
    write_csv(os.path.join(out, "workloads-steps.csv"), res,
              ["workload", "fs", "step", "runs", "elapsed_ms_median",
               "elapsed_ms_min", "elapsed_ms_max"])
    dcount = parse_csv(os.path.join(root, "workloads", "data-counters.csv"))
    if dcount:
        fields = ["locks", "extents", "backing_calls", "copy_events",
                  "copy_bytes", "bounce_bytes", "temp_alloc_bytes"]
        res = []
        for wk in sorted({r["workload"] for r in dcount}):
            for fs in sorted({r["fs"] for r in dcount if r["workload"] == wk}):
                g = [r for r in dcount if r["workload"] == wk and r["fs"] == fs]
                row = {"workload": wk, "fs": fs, "reps": len(g)}
                for k in fields:
                    row[k] = int(med([num(r.get(k)) for r in g]) or 0)
                res.append(row)
        write_csv(os.path.join(out, "workloads-counters.csv"), res,
                  ["workload", "fs", "reps"] + fields)


    # Actual workload filename-length and extent-count distributions.
    nrows = parse_csv(os.path.join(root, "workloads", "names.csv"))
    if nrows:
        agg = {}
        for r in nrows:
            key = (r.get("workload", ""), int(float(r.get("len") or 0)))
            agg[key] = agg.get(key, 0) + int(float(r.get("count") or 0))
        res = [{"workload": wk, "length": n, "files": c}
               for (wk, n), c in sorted(agg.items())]
        write_csv(os.path.join(out, "workloads-names.csv"), res,
                  ["workload", "length", "files"])
    hrows = parse_csv(os.path.join(root, "workloads", "file-hist.csv"))
    if hrows:
        agg = {}
        for r in hrows:
            wk = r.get("workload", "")
            d = agg.setdefault(wk, [0] * 16)
            for i in range(16):
                d[i] += int(float(r.get(f"e{i}") or 0))
        res = []
        for wk in sorted(agg):
            for i, c in enumerate(agg[wk]):
                if c:
                    res.append({"workload": wk, "extents": i, "files": c})
        write_csv(os.path.join(out, "workloads-extents.csv"), res,
                  ["workload", "extents", "files"])
    mrows = parse_csv(os.path.join(root, "workloads", "mmap-stats.csv"))
    if mrows:
        res = []
        for wk in sorted({r.get("workload", "") for r in mrows}):
            g = [r for r in mrows if r.get("workload") == wk]
            row = {"workload": wk, "reps": len(g)}
            for k in ("read_folios", "read_bytes", "wp_folios", "wp_bytes"):
                row[k] = int(med([num(r.get(k)) for r in g]) or 0)
            res.append(row)
        write_csv(os.path.join(out, "workloads-mmap.csv"), res,
                  ["workload", "reps", "read_folios", "read_bytes",
                   "wp_folios", "wp_bytes"])


def summarize_pnpmprobe(root, out):
    runs = parse_csv(os.path.join(root, "pnpmprobe", "runs.csv"))
    if runs:
        res = []
        for fs in ("ext4", "tmpfs", "tmpdskfs", "tmpdskfs_old"):
            for run in ("clean", "strace"):
                g = [r for r in runs if r["fs"] == fs and r["run"] == run]
                if not g:
                    continue
                ok = [r for r in g if r.get("rc") == "0"]
                res.append({
                    "fs": fs, "run": run, "runs": len(g), "success": len(ok),
                    "elapsed_s": round(med([num(r.get("elapsed_s")) for r in ok]), 3)
                    if ok else "",
                    "user_s": round(med([num(r.get("user_s")) for r in ok]), 3)
                    if ok else "",
                    "sys_s": round(med([num(r.get("sys_s")) for r in ok]), 3)
                    if ok else "",
                    "maxrss_kb": int(med([num(r.get("maxrss_kb")) for r in ok]) or 0)
                    if ok else "",
                })
        write_csv(os.path.join(out, "pnpmprobe-runs.csv"), res,
                  ["fs", "run", "runs", "success", "elapsed_s", "user_s",
                   "sys_s", "maxrss_kb"])
    dcount = parse_csv(os.path.join(root, "pnpmprobe", "data-counters.csv"))
    if dcount:
        fields = ["locks", "extents", "backing_calls", "copy_events",
                  "copy_bytes", "bounce_bytes", "temp_alloc_bytes"]
        res = []
        for fs in sorted({r["fs"] for r in dcount}):
            for run in sorted({r["run"] for r in dcount if r["fs"] == fs}):
                g = [r for r in dcount if r["fs"] == fs and r["run"] == run]
                row = {"fs": fs, "run": run, "reps": len(g)}
                for k in fields:
                    row[k] = int(med([num(r.get(k)) for r in g]) or 0)
                res.append(row)
        write_csv(os.path.join(out, "pnpmprobe-counters.csv"), res,
                  ["fs", "run", "reps"] + fields)
    group = {}
    for p in glob.glob(os.path.join(root, "pnpmprobe", "strace-*.txt")):
        name = os.path.basename(p)[len("strace-"):-len(".txt")]
        parts = name.rsplit("-r", 1)
        if len(parts) != 2:
            continue
        fs, rep = parts[0], parts[1]
        with open(p, errors="replace") as f:
            for line in f:
                toks = line.split()
                if len(toks) < 5 or toks[-1] in ("total", "syscall"):
                    continue
                if not toks[0].replace(".", "", 1).isdigit():
                    continue
                try:
                    pct = float(toks[0])
                    sec = float(toks[1])
                    us = float(toks[2])
                    calls = int(toks[3])
                except ValueError:
                    continue
                if len(toks) >= 6:
                    errs = int(toks[4]) if toks[4].isdigit() else 0
                    name_sys = toks[5]
                else:
                    errs = 0
                    name_sys = toks[4]
                group.setdefault((fs, rep, name_sys), []).append(
                    (pct, sec, us, calls, errs))
    if group:
        res = []
        keys = sorted({(k[0], k[2]) for k in group})
        for fs, sysname in keys:
            g = [v for k, vals in group.items() if k[0] == fs and k[2] == sysname
                 for v in vals]
            res.append({
                "fs": fs, "syscall": sysname,
                "runs": len(g),
                "calls_median": round(med([v[3] for v in g]), 1),
                "errors_median": round(med([v[4] for v in g]), 1),
                "time_s_median": round(med([v[1] for v in g]), 4),
                "usec_per_call_median": round(med([v[2] for v in g]), 2),
                "pct_median": round(med([v[0] for v in g]), 2),
            })
        res.sort(key=lambda r: (r["fs"], -r["time_s_median"], r["syscall"]))
        write_csv(os.path.join(out, "pnpmprobe-strace.csv"), res,
                  ["fs", "syscall", "runs", "calls_median", "errors_median",
                   "time_s_median", "usec_per_call_median", "pct_median"])


def summarize_arm64_pmu(root, out):
    pmu = os.path.join(root, "arm64-pmu")
    probe = os.path.join(pmu, "probe.txt")
    if os.path.exists(probe):
        with open(probe, errors="replace") as f, open(
            os.path.join(out, "pmu-arm64-probe.txt"), "w"
        ) as o:
            o.write(f.read())
    eng = os.path.join(pmu, "engine")
    if not os.path.isdir(eng):
        return

    def read_perf(path):
        vals = {}
        unsupported = set()
        if not os.path.exists(path):
            return vals, unsupported
        for line in open(path, errors="replace"):
            if not line.strip() or line.startswith("#"):
                continue
            toks = [t.strip() for t in line.split(",")]
            if len(toks) < 3:
                continue
            if toks[0] == "<not supported>":
                unsupported.add(toks[2])
                continue
            v = num(toks[0])
            if v is not None:
                vals[toks[2]] = v
        return vals, unsupported

    def read_out(path):
        if not os.path.exists(path):
            return {}
        line = open(path, errors="replace").read().strip().splitlines()[-1]
        res = {}
        for part in line.split(","):
            if "=" in part:
                k, v = part.split("=", 1)
                res[k] = v
        return res

    fields = [
        "cycles", "instructions", "cache-references", "cache-misses",
        "L1-dcache-loads", "L1-dcache-load-misses",
        "L1-icache-load-misses", "LLC-loads", "LLC-load-misses",
        "dTLB-loads", "dTLB-load-misses",
        "branch-instructions", "branch-misses",
    ]
    res = []
    unsupported_all = set()
    for fname in sorted(os.listdir(eng)):
        if not fname.startswith("perf-") or not fname.endswith(".csv"):
            continue
        stem = fname[len("perf-"):-len(".csv")]
        if "-n" not in stem:
            continue
        op, nstr = stem.rsplit("-n", 1)
        if not nstr.isdigit():
            continue
        n = int(nstr)
        outinfo = read_out(os.path.join(eng, f"out-{op}-n{n}.txt"))
        vals, uns = read_perf(os.path.join(eng, fname))
        unsupported_all |= uns
        # Subtract the build phase counted in the same process for op runs.
        bvals, buns = ({}, set())
        if op != "build":
            bvals, buns = read_perf(os.path.join(eng, f"perf-build-n{n}.csv"))
            unsupported_all |= buns
        try:
            ops = float(outinfo.get("ops", n))
            ns_total = float(outinfo.get("ns", 0))
        except ValueError:
            continue
        if ops <= 0:
            continue
        row = {
            "n": n,
            "dirs": int(outinfo.get("dirs", 0) or 0),
            "op": op,
            "ops": int(ops),
            "ns_per_op": round(ns_total / ops, 3),
        }
        for ev in fields:
            if ev not in vals:
                continue
            v = vals[ev]
            if op != "build" and ev in bvals:
                v -= bvals[ev]
            row[ev.replace("-", "_") + "_per_op"] = round(v / ops, 3)
        if outinfo.get("mem_bytes"):
            row["mem_bytes"] = int(float(outinfo["mem_bytes"]))
        l1loads = row.get("L1_dcache_loads_per_op")
        l1miss = row.get("L1_dcache_load_misses_per_op")
        if l1loads:
            row["l1_load_miss_pct"] = round(100.0 * l1miss / l1loads, 2)
        llc = row.get("LLC_loads_per_op")
        llcm = row.get("LLC_load_misses_per_op")
        if llc and llcm is not None and llc >= 0.01 and llcm >= 0:
            row["LLC_load_miss_pct"] = round(100.0 * llcm / llc, 2)
        dtlb = row.get("dTLB_loads_per_op")
        dtlbm = row.get("dTLB_load_misses_per_op")
        if dtlb and dtlbm is not None:
            row["dTLB_load_miss_pct"] = round(100.0 * dtlbm / dtlb, 2)
        br = row.get("branch_instructions_per_op")
        brmiss = row.get("branch_misses_per_op")
        if br:
            row["branch_miss_pct"] = round(100.0 * brmiss / br, 2)
        res.append(row)
    cols = [
        "n", "dirs", "op", "ops", "ns_per_op", "cycles_per_op",
        "instructions_per_op", "cache_references_per_op",
        "cache_misses_per_op", "L1_dcache_loads_per_op",
        "L1_dcache_load_misses_per_op", "L1_icache_load_misses_per_op",
        "LLC_loads_per_op", "LLC_load_misses_per_op", "LLC_load_miss_pct",
        "dTLB_loads_per_op", "dTLB_load_misses_per_op",
        "dTLB_load_miss_pct", "branch_instructions_per_op",
        "branch_misses_per_op", "l1_load_miss_pct", "branch_miss_pct",
        "mem_bytes",
    ]
    res.sort(key=lambda r: (r["n"], ("build", "lookup", "readdir",
                                      "readdir_nodes").index(r["op"])
                            if r["op"] in ("build", "lookup", "readdir",
                                           "readdir_nodes") else 99))
    write_csv(os.path.join(out, "pmu-arm64-engine.csv"), res, cols)
    with open(os.path.join(out, "pmu-arm64-unsupported.txt"), "w") as o:
        for ev in sorted(unsupported_all):
            o.write(ev + "\n")
    laydir = os.path.join(pmu, "layouts")
    if os.path.isdir(laydir):
        lres = []
        for fname in sorted(os.listdir(laydir)):
            if not fname.startswith("out-") or not fname.endswith(".txt"):
                continue
            stem = fname[len("out-"):-len(".txt")]
            if "-" not in stem:
                continue
            wk, lay = stem.rsplit("-", 1)
            lines = [l for l in open(os.path.join(laydir, fname),
                                     errors="replace").read().splitlines()
                     if l and not l.startswith("workload,")]
            if not lines:
                continue
            f = lines[-1].split(",")
            if len(f) < 10:
                continue
            vals, _uns = read_perf(os.path.join(laydir,
                                                 f"perf-{wk}-{lay}.csv"))
            ent = float(f[2] or 0)
            ops = ent * 10.0
            row = {
                "workload": wk, "layout": lay,
                "entries": int(ent),
                "dirs": int(float(f[3] or 0)),
                "table_bytes": int(float(f[5] or 0)),
                "name_bytes": int(float(f[6] or 0)),
                "total_bytes": int(float(f[7] or 0)),
                "lookup_ns": float(f[8] or 0),
                "probes_per_lookup": float(f[9] or 0),
            }
            for ev in ("cycles", "instructions", "L1-dcache-loads",
                       "L1-dcache-load-misses"):
                if ev in vals and ops:
                    row[ev.replace("-", "_") + "_per_lookup"] = round(
                        vals[ev] / ops, 3)
            l1 = row.get("L1_dcache_loads_per_lookup")
            lm = row.get("L1_dcache_load_misses_per_lookup")
            if l1 and lm is not None:
                row["l1_miss_pct"] = round(100.0 * lm / l1, 2)
            lres.append(row)
        if lres:
            write_csv(os.path.join(out, "arm64-layouts.csv"), lres,
                      ["workload", "layout", "entries", "dirs",
                       "table_bytes", "name_bytes", "total_bytes",
                       "lookup_ns", "probes_per_lookup",
                       "cycles_per_lookup", "instructions_per_lookup",
                       "L1_dcache_loads_per_lookup",
                       "L1_dcache_load_misses_per_lookup", "l1_miss_pct"])


def summarize_par(root, out):
    rows = parse_csv(os.path.join(root, "par", "results.csv"))
    if not rows:
        return
    res = []
    num_fields = ["mean_ns", "mb_per_s", "locks", "extents",
                  "backing_calls", "copy_events", "copy_bytes",
                  "bounce_bytes", "temp_alloc_bytes", "lock_contended",
                  "lock_wait_ns", "errors"]
    keys = sorted({(r["fs"], r["mode"], int(float(r["threads"])))
                   for r in rows})
    for fs, mode, threads in keys:
        g = [r for r in rows if r["fs"] == fs and r["mode"] == mode
             and int(float(r["threads"])) == threads]
        row = {"fs": fs, "mode": mode, "threads": threads,
               "reps": len(g)}
        for k in num_fields:
            if k == "mean_ns" or k == "mb_per_s":
                row[k] = round(med([num(r.get(k)) for r in g]), 3)
            elif k == "errors":
                row[k] = int(sum(int(float(r.get(k) or 0)) for r in g))
            else:
                vals = [num(r.get(k)) for r in g]
                vals = [v for v in vals if v is not None]
                row[k] = round(med(vals), 3) if vals else ""
        res.append(row)
    write_csv(os.path.join(out, "par.csv"), res,
              ["fs", "mode", "threads", "reps"] + num_fields)
    hrows = parse_csv(os.path.join(root, "par", "host-inode.csv"))
    if hrows:
        hres = []
        keys = sorted({(r["mode"], int(float(r["threads"])))
                       for r in hrows})
        for mode, threads in keys:
            g = [r for r in hrows if r["mode"] == mode
                 and int(float(r["threads"])) == threads]
            hres.append({
                "mode": mode, "threads": threads, "reps": len(g),
                "ops": int(float(g[0].get("ops") or 0)),
                "size": int(float(g[0].get("size") or 0)),
                "mean_ns": round(med([num(r.get("mean_ns")) for r in g]), 3),
                "mb_per_s": round(med([num(r.get("mb_per_s")) for r in g]), 3),
                "errors": sum(int(float(r.get("errors") or 0)) for r in g),
            })
        write_csv(os.path.join(out, "host-inode.csv"), hres,
                  ["mode", "threads", "reps", "ops", "size", "mean_ns",
                   "mb_per_s", "errors"])


def summarize_mmap(root, out):
    rows = parse_csv(os.path.join(root, "mmap", "results.csv"))
    if not rows:
        return
    res = []
    keys = sorted({(r["fs"], r["label"], r["op"]) for r in rows})
    for fs, label, op in keys:
        g = [r for r in rows if r["fs"] == fs and r["label"] == label
             and r["op"] == op]
        errs = sum(int(float(r.get("errors") or 0)) for r in g)
        res.append({
            "fs": fs, "label": label, "op": op, "reps": len(g),
            "files": int(float(g[0].get("files") or 0)),
            "size": int(float(g[0].get("size") or 0)),
            "pages": int(float(g[0].get("pages") or 0)),
            "bytes": int(float(g[0].get("bytes") or 0)),
            "ns": round(med([num(r.get("ns")) for r in g]), 1),
            "ns_per_page": round(med([num(r.get("ns_per_page")) for r in g]), 2),
            "errors": errs,
        })
    write_csv(os.path.join(out, "mmap.csv"), res,
              ["fs", "label", "op", "reps", "files", "size", "pages",
               "bytes", "ns", "ns_per_page", "errors"])



def summarize_backend(root, out):
    bdir = os.path.join(root, "backend")
    if not os.path.isdir(bdir):
        return
    rows = parse_series(os.path.join(bdir, "ops.csv"))
    if rows:
        res = []
        keys = sorted({(r["fs"], r.get("label", ""), r["op"]) for r in rows})
        for cfg, label, op in keys:
            g = [r for r in rows if r["fs"] == cfg
                 and r.get("label", "") == label and r["op"] == op]
            res.append({
                "cfg": cfg, "label": label, "op": op, "reps": len(g),
                "mean_ns": round(med([r.get("mean_ns") for r in g]), 1),
                "p50_ns": round(med([r.get("p50_ns") for r in g]), 1),
                "p95_ns": round(med([r.get("p95_ns") for r in g]), 1),
                "p99_ns": round(med([r.get("p99_ns") for r in g]), 1),
            })
        write_csv(os.path.join(out, "backend-ops.csv"), res,
                  ["cfg", "label", "op", "reps", "mean_ns", "p50_ns",
                   "p95_ns", "p99_ns"])

    rows = parse_series(os.path.join(bdir, "scale.csv"))
    if rows:
        res = []
        keys = sorted({(r["fs"], r.get("label", ""), r["op"]) for r in rows})
        for cfg, label, op in keys:
            g = [r for r in rows if r["fs"] == cfg
                 and r.get("label", "") == label and r["op"] == op]
            res.append({
                "cfg": cfg, "label": label, "op": op, "reps": len(g),
                "mean_ns": round(med([r.get("mean_ns") for r in g]), 1),
                "p50_ns": round(med([r.get("p50_ns") for r in g]), 1),
                "p95_ns": round(med([r.get("p95_ns") for r in g]), 1),
                "p99_ns": round(med([r.get("p99_ns") for r in g]), 1),
            })
        write_csv(os.path.join(out, "backend-scale.csv"), res,
                  ["cfg", "label", "op", "reps", "mean_ns", "p50_ns",
                   "p95_ns", "p99_ns"])

    rows = parse_csv(os.path.join(bdir, "par.csv"))
    if rows:
        fields = ["mean_ns", "mb_per_s", "locks", "extents",
                  "backing_calls", "copy_events", "copy_bytes",
                  "bounce_bytes", "temp_alloc_bytes", "lock_contended",
                  "lock_wait_ns"]
        res = []
        keys = sorted({(r["cfg"], r["mode"], int(float(r["threads"])))
                       for r in rows})
        for cfg, mode, threads in keys:
            g = [r for r in rows if r["cfg"] == cfg and r["mode"] == mode
                 and int(float(r["threads"])) == threads]
            row = {"cfg": cfg, "mode": mode, "threads": threads,
                   "reps": len(g),
                   "errors": sum(int(float(r.get("errors") or 0)) for r in g)}
            for k in fields:
                row[k] = round(med([num(r.get(k)) for r in g]), 3)
            res.append(row)
        write_csv(os.path.join(out, "backend-par.csv"), res,
                  ["cfg", "mode", "threads", "reps", "mean_ns", "mb_per_s",
                   "errors"] + fields[2:])

    rows = parse_csv(os.path.join(bdir, "mmap.csv"))
    if rows:
        res = []
        keys = sorted({(r["cfg"], r["label"], r["op"]) for r in rows})
        for cfg, label, op in keys:
            g = [r for r in rows if r["cfg"] == cfg
                 and r["label"] == label and r["op"] == op]
            res.append({
                "cfg": cfg, "label": label, "op": op, "reps": len(g),
                "files": int(float(g[0].get("files") or 0)),
                "size": int(float(g[0].get("size") or 0)),
                "pages": int(float(g[0].get("pages") or 0)),
                "ns_per_page": round(med([num(r.get("ns_per_page"))
                                          for r in g]), 2),
                "errors": sum(int(float(r.get("errors") or 0)) for r in g),
            })
        write_csv(os.path.join(out, "backend-mmap.csv"), res,
                  ["cfg", "label", "op", "reps", "files", "size", "pages",
                   "ns_per_page", "errors"])

    rows = parse_csv(os.path.join(bdir, "io.csv"))
    if rows:
        res = []
        keys = sorted({(r["cfg"], r["workload"]) for r in rows})
        for cfg, workload in keys:
            g = [r for r in rows if r["cfg"] == cfg
                 and r["workload"] == workload]
            res.append({
                "cfg": cfg, "workload": workload, "reps": len(g),
                "logical_bytes": int(float(g[0].get("logical_bytes") or 0)),
                "fs_alloc_bytes": round(med([num(r.get("fs_alloc_bytes"))
                                             for r in g]), 0),
                "disk_write_bytes": round(med([num(r.get("disk_write_bytes"))
                                               for r in g]), 0),
                "dev": g[0].get("dev", ""),
            })
        write_csv(os.path.join(out, "backend-io.csv"), res,
                  ["cfg", "workload", "reps", "logical_bytes",
                   "fs_alloc_bytes", "disk_write_bytes", "dev"])


    memdir = os.path.join(bdir, "memory")
    if os.path.isdir(memdir):
        recs = {}
        for p in sorted(glob.glob(os.path.join(memdir, "be-*", "*.series"))):
            label = os.path.basename(p)[:-len(".series")]
            if not label.startswith("be-"):
                continue
            try:
                cfg, rep = label[3:].rsplit("-r", 1)
            except ValueError:
                continue
            vals, peak = _parse_series_max(p)
            memp = os.path.join(os.path.dirname(p), label + ".mem")
            sec = _parse_mem_sections(memp)
            tpath = os.path.join(os.path.dirname(p), label + ".time")
            exact_peak = None
            if os.path.exists(tpath):
                for line in open(tpath, errors="replace"):
                    if line.startswith("peak_kb="):
                        try:
                            exact_peak = float(line.split("=", 1)[1].strip())
                        except ValueError:
                            pass
            recs.setdefault(cfg, []).append({
                "peak": exact_peak if exact_peak is not None else peak / 1024.0,
                "sample_peak": peak / 1024.0,
                "file": vals.get("file", 0) / 1024.0,
                "kernel": vals.get("kernel", 0) / 1024.0,
                "slab": vals.get("slab", 0) / 1024.0,
                "anon": vals.get("anon", 0) / 1024.0,
                "shmem": vals.get("shmem", 0) / 1024.0,
                "dirty": vals.get("file_dirty", 0) / 1024.0,
                "cg_before": sec.get("cgroup memory.current before", 0) / 1024.0,
            })
        res = []
        for cfg in sorted(recs):
            g = recs[cfg]
            row = {"cfg": cfg, "reps": len(g)}
            for k in ("peak", "sample_peak", "file", "kernel", "slab",
                      "anon", "shmem", "dirty", "cg_before"):
                row[k + "_kb"] = round(med([r[k] for r in g]), 0)
            res.append(row)
        write_csv(os.path.join(out, "backend-memory.csv"), res,
                  ["cfg", "reps", "peak_kb", "sample_peak_kb", "file_kb",
                   "kernel_kb", "slab_kb", "anon_kb", "shmem_kb",
                   "dirty_kb", "cg_before_kb"])


def summarize_pnpm_ab(root, out):
    rows = parse_csv(os.path.join(root, "pnpm-ab", "runs.csv"))
    if not rows:
        return
    res = []
    cfgs = sorted({r.get("cfg") for r in rows if r.get("cfg")})
    for cfg in cfgs:
        g = [r for r in rows if r.get("cfg") == cfg and r.get("rc") == "0"]
        allg = [r for r in rows if r.get("cfg") == cfg]
        if not allg:
            continue
        el = [num(r.get("elapsed_s")) for r in g if num(r.get("elapsed_s")) is not None]
        us = [num(r.get("user_s")) for r in g if num(r.get("user_s")) is not None]
        sy = [num(r.get("sys_s")) for r in g if num(r.get("sys_s")) is not None]
        rss = [num(r.get("maxrss_kb")) for r in g if num(r.get("maxrss_kb")) is not None]
        res.append({
            "cfg": cfg, "runs": len(allg), "success": len(g),
            "elapsed_s_median": round(med(el), 3) if el else "",
            "elapsed_s_min": round(min(el), 3) if el else "",
            "elapsed_s_max": round(max(el), 3) if el else "",
            "user_s_median": round(med(us), 3) if us else "",
            "sys_s_median": round(med(sy), 3) if sy else "",
            "maxrss_kb_median": round(med(rss), 0) if rss else "",
        })
    write_csv(os.path.join(out, "pnpm-ab.csv"), res,
              ["cfg", "runs", "success", "elapsed_s_median", "elapsed_s_min",
               "elapsed_s_max", "user_s_median", "sys_s_median",
               "maxrss_kb_median"])
    crows = parse_csv(os.path.join(root, "pnpm-ab", "counters.csv"))
    if crows:
        fields = ["locks", "extents", "backing_calls", "copy_events",
                  "copy_bytes", "bounce_bytes", "temp_alloc_bytes",
                  "lock_contended", "lock_wait_ns"]
        res = []
        for cfg in sorted({r.get("cfg") for r in crows if r.get("cfg")}):
            g = [r for r in crows if r.get("cfg") == cfg]
            row = {"cfg": cfg, "runs": len(g)}
            for k in fields:
                row[k] = int(med([num(r.get(k)) for r in g]) or 0)
            res.append(row)
        write_csv(os.path.join(out, "pnpm-ab-counters.csv"), res,
                  ["cfg", "runs"] + fields)




def summarize_engine_layouts(root, out):
    """Real Core Engine layout benchmark output (ns_engine), x86 and arm64."""
    dirs = [
        ("x86_64", os.path.join(root, "engine")),
        ("x86_64-old", os.path.join(root, "engine-old")),
        ("arm64", os.path.join(root, "arm64-pmu", "engine-layouts")),
        ("arm64-old", os.path.join(root, "arm64-pmu", "engine-layouts-old")),
    ]
    rows = []
    pmu_fields = [
        "cycles", "instructions", "cache-references", "cache-misses",
        "L1-dcache-loads", "L1-dcache-load-misses",
        "L1-icache-load-misses", "LLC-loads", "LLC-load-misses",
        "dTLB-loads", "dTLB-load-misses",
        "branch-instructions", "branch-misses",
    ]

    def read_out(path):
        if not os.path.exists(path):
            return {}
        lines = [l.strip() for l in open(path, errors="replace") if l.strip()]
        if not lines:
            return {}
        res = {}
        for part in lines[-1].split(","):
            if "=" in part:
                k, v = part.split("=", 1)
                res[k] = v
        return res

    def read_perf(path):
        vals = {}
        if not os.path.exists(path):
            return vals
        for line in open(path, errors="replace"):
            if not line.strip() or line.startswith("#"):
                continue
            toks = [t.strip() for t in line.split(",")]
            if len(toks) < 3 or toks[0] == "<not supported>":
                continue
            v = num(toks[0])
            if v is not None:
                vals[toks[2]] = v
        return vals

    for runner, d in dirs:
        if not os.path.isdir(d):
            continue
        perf_cache = {}
        for fname in sorted(os.listdir(d)):
            if not fname.startswith("out-") or not fname.endswith(".txt"):
                continue
            stem = fname[len("out-"):-len(".txt")]
            parts = stem.split("-")
            if len(parts) != 3:
                continue
            wk, lay, mode = parts
            info = read_out(os.path.join(d, fname))
            if not info:
                continue
            n = int(float(info.get("n", 0) or 0))
            ops = float(info.get("ops", 0) or 0)
            if ops <= 0:
                continue
            row = {
                "runner": runner, "workload": wk, "layout": lay,
                "mode": mode, "n": n,
                "dirs": int(float(info.get("dirs", 0) or 0)),
                "ops": int(ops),
                "ns_per_op": round(float(info.get("ns_per_op", 0) or 0), 3),
                "build_ns": int(float(info.get("build_ns", 0) or 0)),
                "mem_bytes": int(float(info.get("mem_bytes", 0) or 0)),
                "struct_bytes": int(float(info.get("struct_bytes", 0) or 0)),
                "table_slots": int(float(info.get("table_slots", 0) or 0)),
                "record_live_bytes": int(float(info.get("record_live_bytes", 0) or 0)),
                "record_arena_bytes": int(float(info.get("record_arena_bytes", 0) or 0)),
                "record_free_bytes": int(float(info.get("record_free_bytes", 0) or 0)),
                "record_reuses": int(float(info.get("record_reuses", 0) or 0)),
                "record_frees": int(float(info.get("record_frees", 0) or 0)),
                "name_arena_bytes": int(float(info.get("name_arena_bytes", 0) or 0)),
                "name_free_blocks": int(float(info.get("name_free_blocks", 0) or 0)),
                "name_free_bytes": int(float(info.get("name_free_bytes", 0) or 0)),
                "probes_per_op": round(
                    float(info.get("probes", 0) or 0) / ops, 3),
            }
            if runner.startswith("arm64"):
                pf = os.path.join(d, f"perf-{stem}.csv")
                if os.path.exists(pf):
                    vals = read_perf(pf)
                    perf_cache[(wk, lay, mode)] = (ops, vals)
                    bkey = (wk, lay, "build")
                    bops, bvals = perf_cache.get(bkey, (0, {}))
                    b_info = read_out(os.path.join(d, f"out-{wk}-{lay}-build.txt"))
                    bscale_ops = float(b_info.get("n", 0) or 0) if b_info else 0
                    for ev in pmu_fields:
                        if ev not in vals:
                            continue
                        v = vals[ev]
                        if mode != "build" and ev in bvals and bscale_ops:
                            # Build process has the same n build entries; its
                            # per-op baseline is subtracted from the op run.
                            v -= bvals[ev] * (n / bscale_ops) if bscale_ops else 0
                        row[ev.replace("-", "_") + "_per_op"] = round(v / ops, 3)
                    l1l = row.get("L1_dcache_loads_per_op")
                    l1m = row.get("L1_dcache_load_misses_per_op")
                    if l1l and l1m is not None:
                        row["l1_miss_pct"] = round(100.0 * l1m / l1l, 2)
            rows.append(row)
    if not rows:
        return
    cols = [
        "runner", "workload", "layout", "mode", "n", "dirs", "ops",
        "ns_per_op", "build_ns", "mem_bytes", "struct_bytes", "table_slots",
        "record_live_bytes", "record_arena_bytes", "record_free_bytes",
        "record_reuses", "record_frees", "name_arena_bytes",
        "name_free_blocks", "name_free_bytes", "probes_per_op",
    ]
    for ev in pmu_fields:
        cols.append(ev.replace("-", "_") + "_per_op")
    cols.append("l1_miss_pct")
    write_csv(os.path.join(out, "engine-layouts.csv"), rows, cols)


def main():
    if len(sys.argv) != 3:
        sys.exit("usage: fs_body_summary.py <artifact-root> <outdir>")
    root, out = sys.argv[1], sys.argv[2]
    os.makedirs(out, exist_ok=True)
    if os.path.isdir(os.path.join(root, "micro")):
        summarize_micro(root, out)
    if os.path.isdir(os.path.join(root, "read")):
        summarize_read(root, out)
    if os.path.isdir(os.path.join(root, "counters")):
        summarize_counters(root, out)
        summarize_path_ops(root, out)
    if os.path.isdir(os.path.join(root, "perf")):
        summarize_perf(root, out)
    if os.path.isdir(os.path.join(root, "scale")):
        summarize_scale(root, out)
    if os.path.isdir(os.path.join(root, "memory")):
        summarize_memory(root, out)
        summarize_memory_breakdown(root, out)
    if os.path.isdir(os.path.join(root, "disk")):
        summarize_disk(root, out)
    if os.path.isdir(os.path.join(root, "lifecycle")):
        summarize_lifecycle(root, out)
    if os.path.isdir(os.path.join(root, "longrun")):
        summarize_longrun(root, out)
    if os.path.isdir(os.path.join(root, "workloads")):
        summarize_workloads(root, out)
    if os.path.isdir(os.path.join(root, "pnpmprobe")):
        summarize_pnpmprobe(root, out)
    if os.path.isdir(os.path.join(root, "arm64-pmu")):
        summarize_arm64_pmu(root, out)
    if os.path.isdir(os.path.join(root, "par")):
        summarize_par(root, out)
    if os.path.isdir(os.path.join(root, "mmap")):
        summarize_mmap(root, out)
    if os.path.isdir(os.path.join(root, "backend")):
        summarize_backend(root, out)
    if os.path.isdir(os.path.join(root, "pnpm-ab")):
        summarize_pnpm_ab(root, out)
    summarize_engine_layouts(root, out)
    print(f"wrote summaries to {out}")


if __name__ == "__main__":
    main()
