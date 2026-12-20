# FS body evaluation results (2026-12-21)

Scope: normal writer mounts (no checkpoint / clone), ext4 vs tmpfs vs RustFS.
See `research/fs-body.md` (§1–§12 baseline/prior round, §13 this round) and
`REQUIREMENTS.md` §12. Top-level CSV/txt files are the **final** results from
commit `f24fded`; previous rounds are preserved in `baseline-fa3ea36/`
(commit `fa3ea36`, the baseline for this round) and `baseline/` (older
pre-optimization baseline).

## Runs

Round baseline (`fa3ea36` / docs `651eb87`), preserved in `baseline-fa3ea36/`:

- micro, read, perf, counters, scale, memory, disk, workloads, pnpmprobe,
  arm64 PMU: `50633605467`
- vfs-probe regression: `50633602781`

Final (`f24fded`, one run for all suites):

- micro, read, perf, counters, scale, memory, disk, workloads, pnpmprobe
  (10 reps), arm64 PMU, par, mmap: `50641011374`
- vfs-probe regression: `50641008523` (module build, mount/I/O/clone/
  lifecycle/range/sendfile tests)
- earlier A/B baseline snapshots for the new suites (not committed):
  mmap run `50637046773`, par run `50637330521`

## Files

- `micro-*.csv`: operation means, size sweep, concurrency scaling
- `read.csv`: cold/warm, preopen vs path
- `perf-*.csv`, `perf-probe.txt`: x86_64 rdtsc cycles/op and software perf
  events (hardware PMU unavailable on x86_64 GitHub-hosted runners)
- `counters.csv`: 1 MiB read/write/create data-path counters (stats explicitly
  enabled for this suite; normal runs keep counters off)
- `scale.csv`: 1k / 10k / 100k / 1M files (including readdir cursor)
- `memory-runs.csv`, `memory-ops.csv`, `memory-breakdown.csv`: cgroup memory
  budget completion/time plus `memory.stat` breakdown; mount and backing page
  cache are inside the cgroup
- `disk.csv`: filesystem allocation (`fs_alloc_create`, image delta / df) and
  physical writes (`disk_write_*`, write amp) kept separate
- `workloads*.csv`: npm / pnpm / cargo cells and steps (workload counters are
  off by default; see `pnpmprobe-*` and `counters.csv` for data-path counters)
- `pnpmprobe-runs.csv`, `pnpmprobe-counters.csv`, `pnpmprobe-strace.csv`:
  pnpm clean/strace timing, data-path counters and syscall breakdown (stats
  enabled for this probe)
- `pnpm-stress.txt`: 10-rep pnpmprobe stress summary (60/60 runs rc=0)
- `pmu-arm64-engine.csv`: independent `KernelNamespace`/`ChunkedVec` PMU bench
  on arm64 (`ns_pmu`: build/lookup/readdir vs node-touching readdir), with
  `mem_bytes` allocated per case
- `pmu-arm64-probe.txt`, `pmu-arm64-unsupported.txt`: arm64 PMU availability
  (`armv8_pmuv3_0` as root) and unsupported generic events (LLC/dTLB/L1i)
- `par.csv`: same file / same dir / different dir / different inode parallel
  isolation, T=1..16, with RustFS lock contended/wait counters
- `mmap.csv`: mmap cold/warm read (page fault + read_folio), write touch and
  msync (writepages) on 128×64 KiB files
- `baseline-fa3ea36/`: copies of the prior round's summary files
- `baseline/`: older pre-optimization summary files

Regenerate summaries from downloaded artifacts:

```sh
python3 experiments/bench/fs_body_summary.py <artifact-root> results/fs-body
```

Notes:

- On x86_64, `perf stat` reports no hardware PMU. The final arm64 runner
  (Cobalt 200) exposed LLC/dTLB/L1-i as well, so `pmu-arm64-engine.csv`
  includes LLC/dTLB per-op columns for the final run (the baseline-fa3ea36
  runner had them unsupported, hence blank there). `cache-misses` matched
  `L1-dcache-load-misses`; L2 miss rate is not measured.
- `baseline-fa3ea36/pmu-arm64-engine.csv` predates the `mem_bytes` column;
  the same 12-byte Child memory footprint is reported by the final run and
  was confirmed locally on both code states (`999424 / 12156928 / 108802048`
  bytes at 10k / 100k / 1M entries).
- `baseline-fa3ea36/` memory numbers used the old wrapper that mounted outside
  the cgroup (only ~1.5 MB difference in recorded cgroup pre-mount state), and
  the old disk summary did not separate allocation from physical writes.
- Runner hosts differ across runs (CPU generation and host storage). Compare
  within-run ext4/tmpfs ratios rather than absolute times; pnpm wall time in
  particular moved between hosts with identical operation counters.
