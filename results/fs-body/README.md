# FS body evaluation results (2026-12-21, round 5)

Scope: normal writer mounts (no checkpoint / clone). See
`research/fs-body.md` (§1–§13 prior rounds, §14–§16 earlier rounds, §17 this
round) and `REQUIREMENTS.md` §12. Top-level CSV/txt files are the **final**
results from run `50661333066` (commit `ee64a38`) and this round's engine /
candidate extensions. Previous rounds are preserved in `baseline-56b2bfe/`
(the baseline for this round) and `baseline-f24fded/`, `baseline-fa3ea36/`,
`baseline/`.

## Runs

Final same-runner evaluation (`50661333066`, AMD EPYC 9V74, 4 vCPU, 15 GiB,
old `f24fded` vs latest `ee64a38` vs ext4 vs tmpfs, 2 reps; scale/memory/
backend 1 rep; 0 suite errors):

- `micro`, `read`, `scale`, `memory`, `disk`, `workloads`, `mmap`, `backend`
  and x86 `ns_engine` in one runner/job.

This-round candidates and validation:

- packed metadata engine tests (normal + miri): local/cargo tests pass;
  rust-engine miri job is still red only on the pre-existing `clone` test
  (`50657463590`); `namespace_packed` 10/10 passes in miri (8.45 s).
- real Core Engine fixed16 vs packed (x86_64 + arm64 PMU, `n=200k`/`100k`):
  `50656755732`; vfs-probe with mmap candidates, memvfs, fsync/clone/mmap
  tests: `50656582846` (success).
- backend/workload single vs multi4 vs ext4/tmpfs + mmap candidates:
  `50656758090` (2 reps, snapshotted in `backend-candidates/` and
  `workloads-single-multi4*.csv`).
- pnpm same-runner A/B post range-fsync (10 reps each): fast Xeon 6975P
  `50656801240` (`pnpm-ab-fast-host.csv`), slow AMD EPYC 9V45
  `50657020588` (`pnpm-ab.csv`; old 0.425 s vs new 0.10 s).
- workload mmap attribution: `50656758090`/`50661333066`;
  `workloads-mmap.csv`.

## Files

- `micro-ops.csv`, `micro-sizes.csv`, `micro-conc.csv`, `read.csv`,
  `scale.csv`: final same-runner normal operations, sizes, concurrency, read
  path and 1k–1M file scaling for `rustfs_old`, `rustfs`, `ext4`, `tmpfs`.
- `memory-runs.csv`, `memory-ops.csv`, `memory-breakdown.csv`: cgroup memory
  budget completion/time and breakdown; mount + backing pages in cgroup.
- `disk.csv`: filesystem allocation (`fs_alloc`) and physical writes
  (`disk_write`) with write/alloc amplification; ext4/tmpfs/old/new.
- `workloads.csv`, `workloads-steps.csv`, `workloads-names.csv`,
  `workloads-extents.csv`, `workloads-mmap.csv`:
  final npm/pnpm/cargo workload cells (old/new/ext4/tmpfs), step timings,
  distributions and mmap folio stats. pnpm old 0.56 s vs new 0.15 s (range
  fsync); cargo peak 1.285 GB vs tmpfs 0.907 GB.
- `mmap.csv`: final mmap cold/warm read, write touch and msync for old/new/
  ext4/tmpfs (128×64 KiB, 2 reps).
- `backend-ops.csv`, `backend-par.csv`, `backend-mmap.csv`, `backend-io.csv`,
  `backend-memory.csv`, `backend-scale.csv`: final backend comparison
  (`single`, `multi4`, `mmapdirect`, `memvfs`, `direct`, ext4, tmpfs; 1 rep).
  `mmapdirect` = `backend=single,mmap_direct=1` read-only backing-page direct
  fault mapping (large allocations page-aligned; small files stay dense);
  `memvfs` = `backend=mem,mem_storage=pagecache` VFS-page-cache-only memory
  backend (evaluation prototype); `direct` = O_DIRECT backing with 32 KiB
  batched windows; `multi4` = 4-way 64 KiB stripe; `single` = normal mount.
  `*-mmapread` rows in `backend-memory.csv` are the read-only mmap cgroup
  cell; `-mmap` write rows are the normal writable mmap cell.
- `backend-candidates/`: 2-rep backend summary from `50656758090` including
  `mem` and the candidate cfgs; use these when 1-rep final backend msync
  varies.
- `engine-layouts.csv`: real Core Engine (`ns_engine`, no VFS) fixed16 vs
  packed records for npm/pnpm/cargo, x86_64 and arm64 PMU (build/lookup/
  readdir/rename/unlink/churn; memory/churn reuse/L1D/cycles/instructions).
  `engine-layouts-final-x86.csv`: x86 re-run in final `50661333066`.
- `arm64-layouts.csv`: layout model comparison (arena/fixed16/packed/split)
  from `50656755732`; `pmu-arm64-engine.csv`, `pmu-arm64-probe.txt`,
  `pmu-arm64-unsupported.txt`: independent `ns_pmu` engine PMU bench and
  supported-event probe (arm64 runner still has LLC/dTLB unsupported).
- `pnpm-ab.csv`, `pnpm-ab-counters.csv`: slow-host (AMD EPYC 9V45)
  same-runner 10-rep A/B: old `f24fded` 0.425 s vs new 0.10 s, multi4 0.09,
  ext4 0.13, tmpfs 0.08, mem 0.07; counters identical across configs.
  `pnpm-ab-fast-host.csv`: Xeon 6975P run (old 0.11 vs new 0.09 s).
- `workloads-single-multi4.csv`, `workloads-single-multi4-steps.csv`:
  real CI single vs multi4 vs ext4/tmpfs from `50656758090` (2 reps): npm
  0.90/0.88 s, pnpm 0.14/0.12 s, cargo 14.05/13.59 s.
- `baseline-56b2bfe/`: snapshot of prior round's top-level results (including
  retained perf/counters/pnpmprobe/par/perf-probe files not re-run in final).
- `baseline-f24fded/`, `baseline-fa3ea36/`, `baseline/`: earlier baselines.

Regenerate summaries from downloaded artifacts:

```sh
python3 experiments/bench/fs_body_summary.py <artifact-root> results/fs-body
```

Notes:

- packed record memory is `mem_bytes` from the leaking 4 KiB chunk source
  plus `struct_bytes`; total node/table/record chunks are counted. Fixed16
  table memory includes inline names; packed adds a variable record arena.
- `backend-memory.csv` peak_kb is the exact cgroup `memory.peak`; the write
  cell (`--backend-cell`) does 16×4 MiB writable mmap writes, the read cell
  (`--backend-mmap-read-cell`) prepares then drops caches and does 64 MiB
  read-only mmap reads. Writable mmap on `mmapdirect` falls back to the VFS
  folio copy path, so its write peak stays ~138 MB; read peak is ~76 MB.
- `memvfs` is an evaluation-only prototype: VFS page cache is the sole data
  storage (no backend pages), so inode eviction loses data and checkpoint/
  build ingest is rejected. It uses a non-writeback nodev bdi like ramfs.
- `mmapdirect` direct-maps only read-only, full, page-aligned single-extent
  pages; partial last pages, unaligned/multi-extent/holes and writable maps
  fall back to the normal folio path. Warm-read slowdown is due to missing
  fault-around/map_pages and is reported as a limitation.
- `direct` batched buffers are 32 KiB (8 page) aligned windows; dense 8-byte
  data placement is unchanged. It remains much slower than single/folio for
  regular operations despite the 2× mmap improvement.
- Final runner was AMD EPYC 9V74; scale/memory/backend are 1 rep and host
  writeback state affects cold read/msync. `rust-engine` miri continues to
  fail on pre-existing `clone` test; packed namespace tests pass under miri.
- Runner hosts differ across earlier runs; compare within-run ratios and
  same-runner A/Bs rather than absolute times.
