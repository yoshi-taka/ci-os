# FS body evaluation results (2026-12-20)

Scope: normal writer mounts (no checkpoint / clone), ext4 vs tmpfs vs RustFS.
See `research/fs-body.md` and `REQUIREMENTS.md` §12. Top-level CSV/txt files
are the **optimized** results; the pre-optimization baseline is preserved in
`baseline/` (same file names).

## Runs

Baseline (before FS-body optimization):

- micro: `50624866626` (3 reps)
- read, perf, scale, memory, workloads: `50624633941`
- disk: `50625074101` (3 reps)

Optimized (final commit `fa3ea36`, one run for all suites):

- micro, read, perf, counters, scale, memory, disk, workloads, pnpmprobe
  (10 reps), arm64 PMU: `50633605467`
- vfs-probe regression: `50633602781` (module build, mount/I/O/clone/
  lifecycle/range/sendfile tests)

## Files

- `micro-*.csv`: operation means, size sweep, concurrency scaling
- `read.csv`: cold/warm, preopen vs path
- `perf-*.csv`, `perf-probe.txt`: x86_64 rdtsc cycles/op and software perf
  events (hardware PMU unavailable on x86_64 GitHub-hosted runners)
- `counters.csv`: 1 MiB read/write/create data-path counters (locks, extents,
  backing calls, copy events/bytes, bounce bytes, temp allocations)
- `scale.csv`: 1k / 10k / 100k / 1M files (including readdir cursor)
- `memory-runs.csv`, `memory-ops.csv`: cgroup memory budget completion/time
- `disk.csv`: usage, disk writes, write amplification
- `workloads*.csv`: npm / pnpm / cargo cells, steps and RustFS data counters
- `pnpmprobe-runs.csv`, `pnpmprobe-counters.csv`, `pnpmprobe-strace.csv`:
  pnpm clean/strace timing, data-path counters and syscall breakdown
- `pmu-arm64-engine.csv`: independent `KernelNamespace`/`ChunkedVec` PMU bench
  on arm64 (`ns_pmu`: build/lookup/readdir vs node-touching readdir)
- `pmu-arm64-probe.txt`, `pmu-arm64-unsupported.txt`: arm64 PMU availability
  (`armv8_pmuv3_0` as root) and unsupported generic events (LLC/dTLB/L1i)
- `pnpm-stress.txt`: 10-rep pnpmprobe stress summary (all 60 runs rc=0;
  stress exposed the same-directory rename-rehash bug fixed in `fa3ea36`)
- `baseline/`: pre-optimization copies of the summary files

Regenerate summaries from downloaded artifacts:

```sh
python3 experiments/bench/fs_body_summary.py <artifact-root> results/fs-body
```

Notes:

- On x86_64, `perf stat` reports no hardware PMU; arm64 root exposes
  `armv8_pmuv3_0`, but LLC/dTLB generic events are `<not supported>` there.
  `cache-misses` matched `L1-dcache-load-misses` on the arm64 PMU output.
- Disk physical write on shared runners can include background I/O; the final
  disk run had all three RustFS small64 reps at 3.3–3.4 MB. A previous rep
  showed a 15.9 MB outlier (not used in the committed summary).
