#!/usr/bin/env python3
"""Summarize an immich_eval.sh output directory.

Reads runs/r<rep>-<fs>/{phases.csv,stages.csv,swap.txt} and prints one row
per filesystem with the median of each stage and the maximum RSS. Usage:
  immich_summary.py OUTDIR
"""
import csv
import statistics
import sys
from collections import defaultdict
from pathlib import Path

out = Path(sys.argv[1])
cells = defaultdict(list)
for d in sorted((out / "runs").glob("r*-*")):
    fs = d.name.split("-", 1)[1]
    cell = {"dir": d, "stages": {}, "phases": {}, "swapout": 0}
    stages = d / "stages.csv"
    if stages.exists():
        for row in csv.DictReader(stages.open()):
            # GNU time appends "Command exited with non-zero status N" to
            # its output file when the command fails; it is not a CSV row.
            try:
                rc = int(row["rc"])
                secs = float(row["elapsed_s"])
                rss = int(row["maxrss_kb"])
            except (TypeError, ValueError):
                continue
            cell["stages"][row["stage"]] = {"rc": rc, "s": secs, "rss": rss}
    phases = d / "phases.csv"
    if phases.exists():
        with phases.open() as f:
            rows = list(csv.DictReader(f))
        if rows:
            cell["phases"] = {k: int(v) for k, v in rows[0].items() if v.isdigit()}
    swap = d / "swap.txt"
    if swap.exists():
        for tok in swap.read_text().split():
            if tok.startswith("swapout_pages="):
                cell["swapout"] = int(tok.split("=")[1])
    cells[fs].append(cell)

stage_names = []
for fs in cells:
    for c in cells[fs]:
        for s in c["stages"]:
            if s not in stage_names:
                stage_names.append(s)

print("fs,reps,rc_all0," + ",".join(f"{s}_s" for s in stage_names)
      + ",max_rss_kb,mount_ms,work_ms,export_ms,destroy_ms,total_ms,swapout_pages")
for fs in sorted(cells):
    cs = cells[fs]
    ok = all(s["rc"] == 0 for c in cs for s in c["stages"].values())
    med = []
    for s in stage_names:
        vals = [c["stages"][s]["s"] for c in cs if s in c["stages"]]
        med.append(f"{statistics.median(vals):.2f}" if vals else "")
    rss = max((s["rss"] for c in cs for s in c["stages"].values()), default=0)
    def pm(k):
        vals = [c["phases"].get(k, 0) for c in cs]
        return int(statistics.median(vals)) if vals else 0
    print(f"{fs},{len(cs)},{int(ok)}," + ",".join(med)
          + f",{rss},{pm('mount_ms')},{pm('work_ms')},{pm('export_ms')}"
          + f",{pm('destroy_ms')},{pm('total_ms')}"
          + f",{sum(c['swapout'] for c in cs)}")
