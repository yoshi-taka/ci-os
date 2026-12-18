#!/usr/bin/env python3
"""Aggregate one fs_matrix.sh output directory.

Reads runs/<label>/{phases.csv,work/steps.csv,work/*.time,<label>.time,
<label>.snap} and writes summary.csv (one row per cell) plus aggregate.csv
(median elapsed and success rate per fs, memory limit and step).
"""
import csv
import glob
import os
import re
import statistics
import sys

OUT = sys.argv[1] if len(sys.argv) > 1 else "."


def read_csv(path):
    if not os.path.exists(path):
        return []
    with open(path, newline="") as f:
        return list(csv.DictReader(f))


TIME_FIELDS = {
    "User time (seconds)": "user_s",
    "System time (seconds)": "sys_s",
    "Elapsed (wall clock) time (h:mm:ss or m:ss)": "wall_s",
    "Maximum resident set size (kbytes)": "maxrss_kb",
    "File system inputs": "fs_in_blocks",
    "File system outputs": "fs_out_blocks",
}


def hms(s):
    parts = [float(p) for p in s.strip().split(":")]
    total = 0.0
    for p in parts:
        total = total * 60 + p
    return total


def parse_time(path):
    out = {}
    if not os.path.exists(path):
        return out
    for line in open(path, errors="replace"):
        for key, name in TIME_FIELDS.items():
            m = re.match(r"\s*" + re.escape(key) + r":\s*(.*)$", line)
            if m:
                val = m.group(1).strip()
                out[name] = hms(val) if name == "wall_s" else float(val)
    return out


def parse_memrun(path):
    out = {}
    if not os.path.exists(path):
        return out
    lines = open(path, errors="replace").read().splitlines()
    if lines and lines[0].count(",") >= 4:
        parts = lines[0].split(",")
        out["wall_s"] = float(parts[1])
        out["user_s"] = float(parts[2])
        out["sys_s"] = float(parts[3])
        out["maxrss_kb"] = float(parts[4])
    for line in lines:
        if "=" in line and "," not in line:
            k, v = line.split("=", 1)
            out[k.strip()] = v.strip()
    return out


PSI_RE = re.compile(r"^(some|full)\s+.*total=(\d+)")


def parse_pressure(path):
    """Return {(before|after, resource, kind): total_us}."""
    out = {}
    if not os.path.exists(path):
        return out
    when = None
    res = None
    for line in open(path, errors="replace"):
        line = line.rstrip()
        if line.startswith("# "):
            parts = line[2:].split()
            when = parts[0] if parts else None
            res = parts[2] if len(parts) > 2 and parts[1] == "pressure" else None
            continue
        if when and res:
            m = PSI_RE.match(line)
            if m:
                out[(when, res, m.group(1))] = int(m.group(2))
    return out


def parse_diskstats(path):
    """Return {(before|after): {device: (sectors_read, sectors_written)}}."""
    out = {}
    if not os.path.exists(path):
        return out
    when = None
    for line in open(path, errors="replace"):
        line = line.rstrip()
        if line.startswith("# "):
            parts = line[2:].split()
            when = parts[0] if parts and parts[1:2] == ["diskstats"] else None
            out.setdefault(when, {})
            continue
        if when:
            t = line.split()
            if len(t) >= 10:
                out[when][t[2]] = (int(t[5]), int(t[9]))
    return out


def disk_delta(before, after):
    """Deltas for the busiest device (whole-disk stats double count otherwise)."""
    devs = {}
    for name, (r, w) in after.items():
        br, bw = before.get(name, (0, 0))
        devs[name] = (r - br, w - bw)
    if not devs:
        return 0, 0, ""
    name = max(devs, key=lambda n: devs[n][0] + devs[n][1])
    return devs[name][0], devs[name][1], name


rows = []
for run_dir in sorted(glob.glob(os.path.join(OUT, "runs", "*"))):
    label = os.path.basename(run_dir)
    m = re.match(r"r(\d+)-(.+)-([^-]+)$", label)
    if not m:
        continue
    rep, mem, fs = int(m.group(1)), m.group(2), m.group(3)
    phases = read_csv(os.path.join(run_dir, "phases.csv"))
    phase = phases[0] if phases else {}
    steps = {r["name"]: int(r["rc"]) for r in
             read_csv(os.path.join(run_dir, "work", "steps.csv"))}
    row = {
        "label": label,
        "fs": fs,
        "mem": mem,
        "rep": rep,
        "mount_ms": phase.get("mount_ms", ""),
        "work_rc": phase.get("work_rc", ""),
        "work_ms": phase.get("work_ms", ""),
        "export_rc": phase.get("export_rc", ""),
        "export_ms": phase.get("export_ms", ""),
        "destroy_ms": phase.get("destroy_ms", ""),
        "total_ms": phase.get("total_ms", ""),
    }
    for step in ("oss-clone", "oss-status", "oss-checkout", "oss-clean-build",
                 "oss-incremental-build", "oss-test"):
        t = parse_time(os.path.join(run_dir, "work", step + ".time"))
        row[step + "_rc"] = steps.get(step, "")
        row[step + "_s"] = t.get("wall_s", "")
        row[step + "_user_s"] = t.get("user_s", "")
        row[step + "_sys_s"] = t.get("sys_s", "")
        row[step + "_maxrss_kb"] = t.get("maxrss_kb", "")
        row[step + "_fs_in"] = t.get("fs_in_blocks", "")
        row[step + "_fs_out"] = t.get("fs_out_blocks", "")
    mr = parse_memrun(os.path.join(run_dir, label + ".time"))
    row["peak_kb"] = mr.get("peak_kb", "")
    row["oom_kill"] = mr.get("oom_kill", "")
    row["memrun_wall_s"] = mr.get("wall_s", "")
    row["memrun_user_s"] = mr.get("user_s", "")
    row["memrun_sys_s"] = mr.get("sys_s", "")
    row["memrun_maxrss_kb"] = mr.get("maxrss_kb", "")
    psi = parse_pressure(os.path.join(run_dir, label + ".snap"))
    for res in ("cpu", "memory", "io"):
        for kind in ("some", "full"):
            b = psi.get(("before", res, kind))
            a = psi.get(("after", res, kind))
            row[f"psi_{res}_{kind}_us"] = (a - b) if a is not None and b is not None else ""
    ds = parse_diskstats(os.path.join(run_dir, label + ".snap"))
    r, w, dev = disk_delta(ds.get("before", {}), ds.get("after", {}))
    row["disk_read_sectors"] = r
    row["disk_write_sectors"] = w
    row["disk_device"] = dev
    ok = phase.get("work_rc") == "0" and all(v == 0 for v in steps.values())
    row["success"] = int(ok)
    rows.append(row)

cols = ["label", "fs", "mem", "rep", "success", "mount_ms", "work_ms",
        "export_ms", "destroy_ms", "total_ms", "work_rc", "export_rc",
        "peak_kb", "oom_kill", "memrun_wall_s", "memrun_user_s",
        "memrun_sys_s", "memrun_maxrss_kb", "psi_cpu_some_us",
        "psi_cpu_full_us", "psi_memory_some_us", "psi_memory_full_us",
        "psi_io_some_us", "psi_io_full_us", "disk_device",
        "disk_read_sectors", "disk_write_sectors"]
for step in ("oss-clone", "oss-status", "oss-checkout", "oss-clean-build",
             "oss-incremental-build", "oss-test"):
    cols += [step + "_rc", step + "_s", step + "_user_s", step + "_sys_s",
             step + "_maxrss_kb", step + "_fs_in", step + "_fs_out"]

with open(os.path.join(OUT, "summary.csv"), "w", newline="") as f:
    wtr = csv.DictWriter(f, fieldnames=cols, extrasaction="ignore")
    wtr.writeheader()
    wtr.writerows(rows)

STEP_COLS = [c for c in cols if c.endswith("_s") and c not in
             ("mount_ms", "work_ms", "export_ms", "destroy_ms", "total_ms")]
STEP_COLS += ["total_ms", "peak_kb", "memrun_user_s", "memrun_sys_s",
              "psi_cpu_some_us", "psi_memory_some_us", "psi_io_some_us",
              "disk_read_sectors", "disk_write_sectors"]

groups = {}
for row in rows:
    groups.setdefault((row["fs"], row["mem"]), []).append(row)

with open(os.path.join(OUT, "aggregate.csv"), "w", newline="") as f:
    w = csv.writer(f)
    w.writerow(["fs", "mem", "n", "success_rate"] + STEP_COLS)
    for (fs, mem), rs in sorted(groups.items()):
        line = [fs, mem, len(rs), round(sum(r["success"] for r in rs) / len(rs), 3)]
        for c in STEP_COLS:
            vals = [float(r[c]) for r in rs
                    if r.get(c) not in ("", None)]
            line.append(round(statistics.median(vals), 3) if vals else "")
        w.writerow(line)

print(f"{len(rows)} cells -> {OUT}/summary.csv, {OUT}/aggregate.csv")
