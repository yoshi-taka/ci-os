#!/usr/bin/env python3
"""Pivot a clone_matrix.sh summary into comparison tables.

Usage: clone_matrix_summary.py <summary.csv> [files] [pct] [pattern]

Prints one markdown table per metric with methods as rows and workspace
counts as columns, plus the tmpdskfs ratio against each other method.
"""
import csv
import sys
from collections import defaultdict

METRICS = [
    ("gen_ms", "workspace generation (ms)", 1),
    ("agent_ms", "parallel agent wall time (ms)", 1),
    ("teardown_ms", "teardown (ms)", 1),
    ("peak_kb", "cgroup peak memory (MiB)", 1 / 1024),
    ("disk_bytes", "extra disk (MiB)", 1 / (1024 * 1024)),
    ("cow_bytes", "COW bytes (MiB)", 1 / (1024 * 1024)),
    ("changed_bytes", "changed bytes (MiB)", 1 / (1024 * 1024)),
    ("io_read_bytes", "physical read (MiB)", 1 / (1024 * 1024)),
    ("io_write_bytes", "physical write (MiB)", 1 / (1024 * 1024)),
]


def load(path):
    data = defaultdict(lambda: defaultdict(list))
    with open(path, newline="") as f:
        for row in csv.DictReader(f):
            key = (
                row["method"],
                int(row["files"]),
                int(row["workspaces"]),
                int(row["pct"]),
                row["pattern"],
            )
            data[key][row["metric"]].append(float(row["value"]))
    return data


def value(data, key, metric):
    """Median over repetitions (one value when there is a single run)."""
    vals = sorted(data.get(key, {}).get(metric, []))
    if not vals:
        return None
    mid = len(vals) // 2
    if len(vals) % 2:
        return vals[mid]
    return (vals[mid - 1] + vals[mid]) / 2


def fmt(v, scale):
    if v is None:
        return "-"
    v *= scale
    if v >= 1000:
        return f"{v:,.0f}"
    if v >= 10:
        return f"{v:.1f}"
    return f"{v:.2f}"


def main():
    if len(sys.argv) < 2:
        print(__doc__)
        return 2
    data = load(sys.argv[1])
    files = int(sys.argv[2]) if len(sys.argv) > 2 else None
    pct = int(sys.argv[3]) if len(sys.argv) > 3 else None
    pattern = sys.argv[4] if len(sys.argv) > 4 else None

    keys = [k for k in data if k[1] == files and k[3] == pct and k[4] == pattern]
    if not keys:
        print("no rows for that selection", file=sys.stderr)
        return 1
    methods = sorted({k[0] for k in keys})
    works = sorted({k[2] for k in keys})

    print(f"files={files} change={pct}% pattern={pattern}\n")
    for metric, title, scale in METRICS:
        print(f"### {title}\n")
        print("| method | " + " | ".join(f"w={w}" for w in works) + " |")
        print("|---" * (len(works) + 1) + "|")
        for m in methods:
            cells = []
            for w in works:
                v = value(data, (m, files, w, pct, pattern), metric)
                cells.append(fmt(v, scale))
            print(f"| {m} | " + " | ".join(cells) + " |")
        # Ratios: tmpdskfs / method for this metric.
        if "tmpdskfs" in methods:
            print()
            for m in methods:
                if m == "tmpdskfs":
                    continue
                ratios = []
                for w in works:
                    a = value(data, ("tmpdskfs", files, w, pct, pattern), metric)
                    b = value(data, (m, files, w, pct, pattern), metric)
                    if a is None or not b:
                        continue
                    ratios.append(f"w={w}: {a / b:.2f}x")
                if ratios:
                    print(f"- tmpdskfs / {m}: " + ", ".join(ratios))
        print()
    return 0


if __name__ == "__main__":
    sys.exit(main())
