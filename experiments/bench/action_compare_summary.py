#!/usr/bin/env python3
"""Summarize action_compare.sh results.

Reads runs/<label>/result.csv and the memrun timing file runs/<label>/<label>.time,
writes summary.csv (one row per cycle, including cgroup peak/OOM and memrun
user/sys) and aggregate.csv (per workload and filesystem), then prints a
tmpdskfs/EXT4 comparison with ratios.

Timing/disk/IO medians use successful cycles only (success_rate shows failures);
if a group has no successful cycle those metric cells stay empty. Medians are
statistics.median. Missing files or failed cycles never abort the summary.
"""
import csv
import glob
import os
import statistics
import sys

OUT = sys.argv[1] if len(sys.argv) > 1 else "."


def num(value):
    if value is None:
        return None
    s = str(value).strip()
    if s == "" or s == "-":
        return None
    try:
        return float(s)
    except ValueError:
        return None


def read_result(path):
    try:
        with open(path, newline="") as f:
            rows = list(csv.DictReader(f))
    except (OSError, csv.Error):
        return None
    return rows[0] if rows else None


def parse_memrun(path):
    out = {}
    try:
        with open(path, errors="replace") as f:
            lines = f.read().splitlines()
    except OSError:
        return out
    for line in lines:
        line = line.strip()
        if not line:
            continue
        if "=" in line and "," not in line:
            k, v = line.split("=", 1)
            out[k.strip()] = v.strip()
            continue
        if "," in line:
            parts = line.split(",")
            if len(parts) >= 5:
                # label,elapsed,user,sys,maxrss
                try:
                    for p in parts[1:5]:
                        float(p)
                except ValueError:
                    continue
                out["elapsed_s"] = parts[1]
                out["user_s"] = parts[2]
                out["sys_s"] = parts[3]
                out["maxrss_kb"] = parts[4]
    return out


def parse_timings(text):
    out = {}
    if not text:
        return out
    for part in str(text).split(";"):
        if "=" not in part:
            continue
        k, v = part.split("=", 1)
        k = k.strip()
        if k.endswith("_ms"):
            k = k[:-3]
        val = num(v)
        if val is not None:
            out[k] = val
    return out


TIMING_COLUMNS = {
    "download": "action_download_ms",
    "verify": "action_verify_ms",
    "build": "action_build_ms",
    "insmod": "action_insmod_ms",
    "mount": "action_mount_ms",
    "total": "action_total_ms",
}

rows = []
for run_dir in sorted(glob.glob(os.path.join(OUT, "runs", "*"))):
    if not os.path.isdir(run_dir):
        continue
    label = os.path.basename(run_dir)
    r = read_result(os.path.join(run_dir, "result.csv"))
    if not r:
        continue
    mr = parse_memrun(os.path.join(run_dir, label + ".time"))
    timings = parse_timings(r.get("action_timings", ""))

    row = {k: ("" if v is None else v) for k, v in r.items()}
    row["label"] = label
    row["success_num"] = 1 if str(r.get("success", "")).strip() == "1" else 0
    row["peak_kb"] = mr.get("peak_kb", "")
    row["oom_kill"] = mr.get("oom_kill", "")
    row["user_s"] = mr.get("user_s", "")
    row["sys_s"] = mr.get("sys_s", "")
    row["memrun_elapsed_s"] = mr.get("elapsed_s", "")
    row["memrun_maxrss_kb"] = mr.get("maxrss_kb", "")
    row["memrun_exit"] = mr.get("exit", "")
    for short, col in TIMING_COLUMNS.items():
        val = timings.get(short)
        row[col] = "" if val is None else val
    rows.append(row)


def sort_key(r):
    oi = r.get("order_index", "")
    try:
        return (0, int(oi), r.get("label", ""))
    except (TypeError, ValueError):
        return (1, 0, r.get("label", ""))


rows.sort(key=sort_key)

SUMMARY_COLS = [
    "label", "fs", "workload", "rep", "order_index", "success",
    "setup_ms", "restore_ms", "work_ms", "cleanup_ms", "total_ms",
    "module_source", "action_timings",
    "action_download_ms", "action_verify_ms", "action_build_ms",
    "action_insmod_ms", "action_mount_ms", "action_total_ms",
    "image_bytes", "workspace_disk_bytes",
    "io_read_bytes", "io_write_bytes",
    "peak_kb", "oom_kill", "user_s", "sys_s",
    "memrun_elapsed_s", "memrun_maxrss_kb", "memrun_exit",
    "cgroup_out", "setup_rc", "work_rc", "cleanup_rc",
]

with open(os.path.join(OUT, "summary.csv"), "w", newline="") as f:
    w = csv.DictWriter(f, fieldnames=SUMMARY_COLS, extrasaction="ignore")
    w.writeheader()
    for r in rows:
        w.writerow({c: r.get(c, "") for c in SUMMARY_COLS})

PHASE_METRICS = ["total_ms", "setup_ms", "restore_ms", "work_ms", "cleanup_ms"]
P50_METRICS = [
    "peak_kb", "io_read_bytes", "io_write_bytes",
    "image_bytes", "workspace_disk_bytes",
    "user_s", "sys_s",
    "action_download_ms", "action_verify_ms", "action_build_ms",
    "action_insmod_ms", "action_mount_ms", "action_total_ms",
]


def metric_values(group_rows, metric):
    vals = []
    for r in group_rows:
        v = num(r.get(metric))
        if v is not None:
            vals.append(v)
    return vals


def rounded(v):
    if v is None:
        return ""
    if isinstance(v, float):
        return round(v, 3)
    return v


groups = {}
for r in rows:
    groups.setdefault((r.get("workload", ""), r.get("fs", "")), []).append(r)

aggregates = {}
agg_rows = []
for (workload, fs), group in sorted(groups.items()):
    ok = [r for r in group if r.get("success_num") == 1]
    n = len(group)
    n_ok = len(ok)
    entry = {
        "workload": workload,
        "fs": fs,
        "n": n,
        "n_success": n_ok,
        "success_rate": round(n_ok / n, 3) if n else "",
        "oom_kills_total": int(sum(num(r.get("oom_kill")) or 0 for r in group)),
    }
    for m in PHASE_METRICS:
        vals = metric_values(ok, m)
        entry[m + "_p50"] = rounded(statistics.median(vals)) if vals else ""
        entry[m + "_min"] = rounded(min(vals)) if vals else ""
        entry[m + "_max"] = rounded(max(vals)) if vals else ""
    for m in P50_METRICS:
        vals = metric_values(ok, m)
        entry[m + "_p50"] = rounded(statistics.median(vals)) if vals else ""
    aggregates[(workload, fs)] = entry
    agg_rows.append(entry)

AGG_COLS = ["workload", "fs", "n", "n_success", "success_rate", "oom_kills_total"]
for m in PHASE_METRICS:
    AGG_COLS += [m + "_p50", m + "_min", m + "_max"]
for m in P50_METRICS:
    AGG_COLS.append(m + "_p50")

with open(os.path.join(OUT, "aggregate.csv"), "w", newline="") as f:
    w = csv.DictWriter(f, fieldnames=AGG_COLS, extrasaction="ignore")
    w.writeheader()
    for entry in agg_rows:
        w.writerow({c: entry.get(c, "") for c in AGG_COLS})

print(f"{len(rows)} cycles -> {os.path.join(OUT, 'summary.csv')}, {os.path.join(OUT, 'aggregate.csv')}")


def display(v, key=""):
    if v is None or v == "":
        return "-"
    if key == "success_rate":
        try:
            return f"{float(v):.3f}"
        except (TypeError, ValueError):
            return str(v)
    try:
        fv = float(v)
    except (TypeError, ValueError):
        return str(v)
    if key in ("n", "n_success", "oom_kills_total") or fv.is_integer() and abs(fv) >= 1000:
        return f"{fv:,.0f}"
    if abs(fv) >= 1000:
        return f"{fv:,.1f}"
    if fv.is_integer():
        return f"{fv:.0f}"
    return f"{fv:.2f}"


PRINT_ITEMS = [
    ("n", "n"),
    ("n_success", "n_success"),
    ("success_rate", "success_rate"),
    ("total_ms p50", "total_ms_p50"),
    ("setup_ms p50", "setup_ms_p50"),
    ("restore_ms p50", "restore_ms_p50"),
    ("work_ms p50", "work_ms_p50"),
    ("cleanup_ms p50", "cleanup_ms_p50"),
    ("peak_kb p50", "peak_kb_p50"),
    ("io_read_bytes p50", "io_read_bytes_p50"),
    ("io_write_bytes p50", "io_write_bytes_p50"),
    ("image_bytes p50", "image_bytes_p50"),
    ("workspace_disk_bytes p50", "workspace_disk_bytes_p50"),
    ("user_s p50", "user_s_p50"),
    ("sys_s p50", "sys_s_p50"),
    ("action download_ms p50", "action_download_ms_p50"),
    ("action verify_ms p50", "action_verify_ms_p50"),
    ("action build_ms p50", "action_build_ms_p50"),
    ("action insmod_ms p50", "action_insmod_ms_p50"),
    ("action mount_ms p50", "action_mount_ms_p50"),
    ("action total_ms p50", "action_total_ms_p50"),
]

workloads = sorted({w for (w, _fs) in aggregates})
for workload in workloads:
    ext = aggregates.get((workload, "ext4"))
    rus = aggregates.get((workload, "tmpdskfs"))
    if not ext and not rus:
        continue
    print(f"\n== workload: {workload} ==")
    print(f"{'metric':<28} {'ext4':>14} {'tmpdskfs':>14} {'tmpdskfs/ext4':>14}")
    for label, key in PRINT_ITEMS:
        ev = ext.get(key) if ext else None
        rv = rus.get(key) if rus else None
        ef = num(ev)
        rf = num(rv)
        if ef is not None and rf is not None:
            if ef == 0:
                ratio = "1.00x" if rf == 0 else "n/a"
            else:
                ratio = f"{rf / ef:.2f}x"
        else:
            ratio = "-"
        key_for_display = "success_rate" if key == "success_rate" else (
            "n" if key in ("n", "n_success") else "")
        print(f"{label:<28} {display(ev, key_for_display):>14} "
              f"{display(rv, key_for_display):>14} {ratio:>14}")

failed = [r for r in rows if r.get("success_num") != 1]
if failed:
    print(f"\nfailed cycles ({len(failed)}):")
    for r in failed:
        print(
            "  {label} fs={fs} workload={workload} rep={rep} "
            "setup_rc={setup_rc} work_rc={work_rc} cleanup_rc={cleanup_rc} "
            "module_source={module_source}".format(
                label=r.get("label", ""),
                fs=r.get("fs", ""),
                workload=r.get("workload", ""),
                rep=r.get("rep", ""),
                setup_rc=r.get("setup_rc", ""),
                work_rc=r.get("work_rc", ""),
                cleanup_rc=r.get("cleanup_rc", ""),
                module_source=r.get("module_source", ""),
            )
        )

bad_module = [
    r for r in rows
    if r.get("fs") == "tmpdskfs" and r.get("module_source") != "prebuilt"
]
if bad_module:
    print(f"\ntmpdskfs cycles not using module-source=prebuilt ({len(bad_module)}):")
    for r in bad_module:
        print(f"  {r.get('label', '')} module_source={r.get('module_source', '')!r}")
