# FS body evaluation results (2026-12-21, round 6)

Scope: normal writer mounts (no checkpoint / clone). See
`research/fs-body.md` (§1–§17 prior rounds, §18 this round) and
`REQUIREMENTS.md` §12. Top-level CSV/txt files are this round's merged
same-runner-per-suite results; the previous round's top-level files are
archived in `baseline-ee64a38/` (earlier baselines in `baseline-56b2bfe/`,
`baseline-f24fded/`, `baseline-fa3ea36/`, `baseline/`).

## Runs

- final `50668702815` (AMD EPYC 7763, 4 vCPU): micro, read, scale, x86
  Core Engine old/new (`n=200k`), and memory (54/60 runs completed before the
  20-minute step timeout; every fs×limit has 3–5 reps). The memory timeout left
  a mount behind and poisoned the later disk/workloads/mmap/backend steps, so
  those steps are not used. Workflow `d8f5008` extended the final step
  timeouts and added old-module build/inputs to standalone suite jobs.
- dedicated disk `50673709251` and mmap `50673715144` (AMD EPYC 9V74, 2 reps,
  complete).
- dedicated workloads `50674286338` (AMD EPYC 9V74, 2 reps, 24/24 success).
- dedicated backend `50673717989` (Xeon 6975P-C, 2 reps, all 7 cfgs complete,
  0 errors).
- real Core Engine arm64 PMU old/new `50668527453` (Neoverse-N2 Cobalt 100,
  old `4875b2e` vs new `584559b`, `n=100k`, 4-event PMU). x86 old/new engine
  is in final `50668702815` (1 run each, no HW PMU).
- validation: vfs-probe `50668530370` success (includes `mmap_direct`
  writable mmap engine-write visibility, truncate while mapped, COW clone
  isolation, base backing sha256 unchanged, COW allocation failure);
  `rust-engine` `50668528224` success (normal tests, Z3, TLA+, Miri, fuzz
  smoke). Local full normal tests and Miri also passed.
- memory retry jobs (`50673706138` 5 reps, `50677774356` 3 reps) were canceled
  after the suite remained long-running; the completed 54 runs from the final
  runner are used. `rustfs_old` 128M had one 15+ minute stalled attempt (the
  other 3 completed in 1.2–1.4 s); new rustfs completed 128M 5/5.

## Files

- `micro-ops.csv`, `micro-sizes.csv`, `micro-conc.csv`, `read.csv`, `scale.csv`:
  final EPYC 7763 normal operations, size/read/concurrency, and 1k–1M scale
  for `rustfs_old`, `rustfs`, `ext4`, `tmpfs` (2 reps; scale 1 rep).
- `memory-runs.csv`, `memory-ops.csv`, `memory-breakdown.csv`: 128M/256M/512M
  cgroup budget results from completed final runs (3–5 reps/cell; tmpfs 128M
  OOM 5/5; rustfs 128M 5/5 1.28 s). 512M peak: rustfs 262 MB, old 264,
  ext4 428, tmpfs 247 MB.
- `disk.csv`: dedicated EPYC 9V74 2-rep allocation/physical writes
  (`fs_alloc`, `disk_write`, amplification); RustFS old/new identical
  (small64 1.001× alloc, 3.67–3.69× writes; small4k 1.0×/1.104×; large 1.0×/
  1.065–1.068×). ext4 small64 64.4×/86.4×.
- `workloads.csv`, `workloads-steps.csv`, `workloads-names.csv`,
  `workloads-extents.csv`, `workloads-mmap.csv`: dedicated EPYC 9V74 2-rep
  npm/pnpm/cargo cells (old/new/ext4/tmpfs, 24/24 success): npm 1.15/1.16/
  1.12/1.13 s, pnpm 0.55/0.17/0.17/0.11 s, cargo 15.57/15.53/15.50/15.32 s;
  cargo peak 1.293/1.282/1.176/0.910 GB.
- `mmap.csv`: dedicated EPYC 9V74 2-rep default mmap cold/warm/write/msync
  for the four filesystems (default folio path unchanged; msync absolute
  value is writeback-state dependent).
- `backend-io.csv`, `backend-par.csv`, `backend-mmap.csv`, `backend-memory.csv`,
  `backend-ops.csv`, `backend-scale.csv`: dedicated Xeon 6975P-C 2-rep
  comparison of `single`, `multi4`, `mmapdirect`, `memvfs`, `direct`, ext4,
  tmpfs. `mmapdirect` now includes read-only 16-page fault-around and writable
  backing-page direct mapping (partial/unaligned/multi-extent/hole fallback):
  cold 183.5 ns/page vs single 1,588 (-88%), warm 169 vs 172, peak write
  74.7 MB vs 137.6 (-46%), peak read 76.3 vs 140.8 MB (-46%);
  `memvfs` is evaluation-only VFS-page-cache storage; `direct` remains rejected
  (100k create 57 µs vs single 3.7 µs).
- `engine-layouts.csv`: real Core Engine (no VFS, `ns_engine`) old `4875b2e`
  vs new `584559b` for npm/pnpm/cargo and fixed16/packed. Runners:
  `x86_64-old`/`x86_64` (final EPYC 7763, n=200k, 1 run) and
  `arm64-old`/`arm64` (50668527453 Neoverse-N2, n=100k, 4-event PMU;
  build-run subtraction per layout/workload). Fixed-class name arena makes
  fixed16 rename/churn sub-µs, matches old packed on rewrite, keeps lookup
  ahead of packed, and costs +1.9–3.6% fixed16 memory; packed memory is
  unchanged (7.41–8.59 MB at 100k, 14.8–17.2 MB at 200k).
- `arm64-layouts.csv`, `pmu-arm64-engine.csv`, `pmu-arm64-probe.txt`,
  `pmu-arm64-unsupported.txt`: arm64 layout/PMU probe outputs from
  `50668527453` (same runner class as this round's arm64 PMU job; L2/LLC/dTLB
  still unsupported).
- `backend-candidates/`, `pnpm-ab*.csv`, `workloads-single-multi4*.csv`:
  retained earlier-round candidate snapshots (not rerun in this round).
- `baseline-ee64a38/`: snapshot of the previous round's top-level results
  (`50661333066`). `baseline-56b2bfe/`, `baseline-f24fded/`,
  `baseline-fa3ea36/`, `baseline/`: earlier baselines.

Regenerate summaries from a downloaded artifact root:

```sh
python3 experiments/bench/fs_body_summary.py <artifact-root> results/fs-body
```

Notes:

- Runners differ across suites (EPYC 7763, EPYC 9V74, Xeon 6975P-C,
  Neoverse-N2), so compare within-suite ratios rather than absolute values
  across suites. Cold read/msync still vary with host writeback state.
- arm64 PMU is limited to cycles/instructions/L1D events; x86 has no hardware
  PMU. `ns_engine` x86 is 1 run, arm64 PMU subtracts the matching build run.
- `mmap_direct=1` remains a mount-option candidate, not the default; memvfs is
  an evaluation prototype (data lost on inode eviction, checkpoint/build
  rejected); `direct` remains rejected; multi4 remains a candidate while single
  stays default.
- Fixed16 `NameArena` fixed 8-byte classes eliminate free-list scans and bound
  fragmentation to ≤7 B/name; the final hash has an fmix64 avalanche (a missing
  avalanche previously clustered shared-prefix short names and caused a 52×
  mkdir slowdown in the engine harness).
- Low-memory observation: final memory 128M–512M completed 54/60 runs (3–5
  reps/cell); `rustfs_old` 128M had one stalled attempt and step timeout; new
  rustfs passed 128M 5/5 and all cells. The stall cause (cgroup reclaim vs old
  module) is unresolved and left for the next round.
