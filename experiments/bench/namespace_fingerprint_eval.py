#!/usr/bin/env python3
import csv, os, subprocess, sys
base, cand, arch, dist = sys.argv[1:]
events = [("cycles", "cycles_per_op"), ("instructions", "instructions_per_op"),
          ("L1-dcache-loads", "L1_dcache_loads_per_op"),
          ("L1-dcache-load-misses", "L1_dcache_load_misses_per_op")]
cols = ["arch","variant","workload","mode","n","ops","ns_per_op","build_ns","mem_bytes"] + [c for _, c in events]
def parse(text):
    line = next((l for l in text.splitlines() if l.startswith("workload=")), None)
    if not line:
        raise RuntimeError(text[-300:])
    return dict(p.split("=", 1) for p in line.split(",") if "=" in p)
def parse_perf(path):
    vals = {}
    if not os.path.exists(path): return vals
    for line in open(path, errors="replace"):
        f = line.strip().split(",")
        if len(f) >= 3:
            try: vals[f[2]] = float(f[0])
            except ValueError: pass
    return vals
pmu = arch == "arm64"
if pmu:
    subprocess.run(["sudo","perf","stat","-x,","-e",",".join(e[0] for e in events),
                    "-o","/tmp/ns-pmu-probe.csv","--","true"], capture_output=True)
    pmu = bool(parse_perf("/tmp/ns-pmu-probe.csv"))
w = csv.DictWriter(sys.stdout, fieldnames=cols); w.writeheader()
for variant, bin_path in (("base", base), ("fingerprint", cand)):
    for workload in ("cargo", "npm", "pnpm"):
        for n in (10000, 100000, 1000000):
            for mode in ("random", "sequential", "local", "ino"):
                ops = 500000 if n >= 100000 else 200000
                cmd = [bin_path, workload, mode, str(n), str(ops), dist]
                out = subprocess.check_output(cmd, text=True)
                d = parse(out)
                row = {"arch": arch, "variant": variant, "workload": workload,
                       "mode": mode, "n": d["n"], "ops": d["ops"],
                       "ns_per_op": d["ns_per_op"], "build_ns": d["build_ns"],
                       "mem_bytes": d["mem_bytes"]}
                vals = {}
                if pmu:
                    subprocess.run(["sudo","perf","stat","-x,","-e",",".join(e[0] for e in events),
                                    "-o","/tmp/ns-pmu.csv","--"] + cmd,
                                   check=True, capture_output=True, text=True)
                    vals = parse_perf("/tmp/ns-pmu.csv")
                for ev, col in events:
                    row[col] = f"{vals[ev] / max(1, int(d['ops'])):.4f}" if pmu and ev in vals else ""
                w.writerow(row)
