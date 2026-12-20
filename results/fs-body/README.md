# FS body evaluation results (2026-12-21)

Scope: normal writer mounts (no checkpoint / clone), ext4 vs tmpfs vs RustFS.
See `research/fs-body.md` (§1–§13 prior rounds, §14 this round) and
`REQUIREMENTS.md` §12. Top-level CSV/txt files are the **final** results from
commit `1e5d2ec`; previous rounds are preserved in `baseline-f24fded/` (the
baseline for this round) and `baseline-fa3ea36/` / `baseline/`.

## Runs

This-round baseline (`f24fded` / `fbc7fdd`), preserved in `baseline-f24fded/`:

- all level-1 suites: `50641011374`, vfs-probe `50641008523`

Final core (`1e5d2ec`), one full run:

- micro, read, perf, counters, scale, memory, disk, workloads, pnpmprobe
  (10 reps), arm64 PMU, par, mmap, backend: `50644936053`
- vfs-probe regression (default + multi/cpu/mem/block smoke tests):
  `50644933226` (also `50644275195` on the parent vfs commit)
- extra arm64 PMU attempt: `50645356635` (landed on the same Neoverse-N2
  runner with LLC/dTLB unsupported)

Follow-up extension (final code `f46afcc`; default single path unchanged,
C backend adds opt-in `cache=evict`, extent histogram getter, backend
scale/1G loop, and pnpm A/B):

- backend (3 reps, includes `multi16`, `single_evict`, 10k/100k scale):
  `50647102275`
- workloads filename/extent distributions (2 reps): `50646538959`
- pnpm same-runner interleaved old/new/ext4 (10 reps each): `50646868889`
- vfs-probe with `cache=evict` + writable mmap/truncate smoke tests:
  `50646536512`

## Files

- `backend-ops.csv`, `backend-par.csv`, `backend-mmap.csv`, `backend-io.csv`,
  `backend-memory.csv`, `backend-scale.csv`: storage backend comparison
  (`single`, `multi4`, `multi16`, `cpu4`, `mem`, `block`, `single_evict`,
  plus ext4/tmpfs references). `single` is the normal one-file mount;
  `multi4`/`multi16` stripe 64 KiB regions across 4/16 files (inode sharding
  control); `cpu4` owns one 64 KiB shard per CPU (pinned setup/worker
  threads); `mem` stores pages in kernel memory; `block` is a dedicated
  `losetup` block device over a host file created only inside this evaluation
  (NOT a physical block device measurement); `single_evict` is the
  single-owner experiment that flushes+evicts backing pages after mmap
  read_folio/writepages so the VFS folio cache is the only retained copy.
- `pnpm-ab.csv`: same-runner random-order interleaved 10 reps each of old
  module (`f24fded`), new module, and ext4 for clean `pnpm install`.
- `workloads-names.csv`, `workloads-extents.csv`: actual CI workload name
  length and per-file extent-count distributions (non-empty files).
- `micro-*.csv`, `read.csv`, `perf-*.csv`, `perf-probe.txt`, `counters.csv`,
  `scale.csv`: operation means, size/concurrency sweeps, read path, software
  perf, 1 MiB data-path counters, 1k–1M files
- `memory-runs.csv`, `memory-ops.csv`, `memory-breakdown.csv`: cgroup memory
  budget completion/time, memory.stat breakdown; mount + backend pages are
  inside the cgroup
- `disk.csv`: filesystem allocation (`fs_alloc_create`, image delta / df) and
  physical writes (`disk_write_*`, write amp) kept separate
- `workloads*.csv`, `pnpmprobe-*.csv`, `pnpm-stress.txt`: workload cells,
  pnpm syscall/counter attribution (10 reps, 60/60 rc=0) and stress summary
- `par.csv`: same file / same dir / different dir / different inode isolation
  (T=1..16) with lock contended/wait counters for RustFS
- `mmap.csv`: mmap cold/warm read, write touch and msync (128×64 KiB files)
- `pmu-arm64-engine.csv`: independent `KernelNamespace`/`ChunkedVec` PMU bench
  (`ns_pmu`, includes `mem_bytes` and build/lookup/readdir/readdir_nodes).
  `pmu-arm64-probe.txt`, `pmu-arm64-unsupported.txt`: final runner is
  Neoverse-N2 (Cobalt 100), where LLC/dTLB/L1-i are `<not supported>`;
  `baseline-f24fded/` was measured on Neoverse-V3 (Cobalt 200) where LLC/dTLB
  were supported, so LLC/dTLB A/B is not available for this layout.
- `baseline-f24fded/`: previous round's summary files (the baseline here)
- `baseline-fa3ea36/`: the round-2 baseline snapshot
- `baseline/`: older pre-optimization summary files

Regenerate summaries from downloaded artifacts:

```sh
python3 experiments/bench/fs_body_summary.py <artifact-root> results/fs-body
```

Notes:

- Runner hosts differ across runs (CPU generation and host storage). Compare
  within-run ext4/tmpfs ratios and local same-host `ns_pmu` A/Bs rather than
  absolute times; pnpm wall time in particular moved between hosts with
  identical operation counters.
- `backend-par` runs with `--pin`: setup threads and workers are pinned to
  `tid % ncpu` so `cpu4` actually allocates and writes the same CPU-owned
  shard; without pinning the setup thread allocates all extents on one CPU.
- `backend-memory.csv` reports the exact cgroup peak from `memory.peak`
  (`peak_kb`) and the sampled breakdown (`sample_peak_kb`, sometimes lower
  because the workload is short). `mem` charges its pages as kernel memory;
  `single/multi4/cpu4/block` charge the backing page cache as file memory.
- x86 runners have no hardware PMU; arm64 runs are root-only `perf stat`.
  L2-specific events were not exposed by the final arm64 runner; no L2 miss
  numbers are claimed.
