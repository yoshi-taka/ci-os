# FS body evaluation results (2026-12-21, round 7)

Scope: normal writer mounts and checkpoint clones; product data path is
single backing file + clone private backing, with direct mmap as the default.
See `research/fs-body.md` §19 and `REQUIREMENTS.md` §12. Top-level CSV/txt
files are this round's merged results; the previous round's files are
archived in `baseline-584559b/` (earlier baselines in `baseline-ee64a38/`,
`baseline-56b2bfe/`, `baseline-f24fded/`, `baseline-fa3ea36/`, `baseline/`).
`backend-candidates/` and `pnpm-ab-*.csv` are retained snapshots from earlier
rounds and were not rerun.

## Runs

- final `50710060366` (Xeon Platinum 8573C, 4 vCPU, seed 81, old `f24fded`
  vs current `83b1477`, commit `daf4ba0` default-direct path; memory_fs =
  rustfs ext4 tmpfs, 5 reps/cell, backend cfgs = single ext4 tmpfs): micro,
  read, scale, memory, disk, workloads, mmap, backend, x86 Core Engine
  standalone old/new (`ns_engine`, `n=200k`). All steps completed; `errors.log`
  is empty. One earlier artifact classification labeled tmpfs 128M OOM kills
  as timeouts (see below), fixed after the run.
- counters `50710321570` (Xeon 6975P-C, 2 reps): `counters.csv`, `path-ops.csv`
  from `path_probe.py` (create/lookup/read/write/write_new/rename/unlink).
- dedicated memory: new rustfs 128M 10 reps `50709740373` (Xeon 6975P-C,
  10/10); old 128M 10 reps `50710324405` (EPYC 9V74, 10/10); old 256M/512M
  5 reps `50710063301` (EPYC 9V74, 5/5 each). Earlier mixed case `50709743081`
  had old 128M r5 timeout under concurrent jobs and subsequent cells failed
  with `insmod: File exists`; the harness was then changed to per-cell
  mountpoints/images, no unbounded wait on timeout, bounded stack dump, and
  module-stuck skipping.
- validation: vfs-probe `50709737480` and final `50712066525` success (default direct mmap neighbor
  isolation, truncate/unlink mapping lifetime, concurrent write+mmap read,
  writable mmap visibility, COW clone isolation/base sha256 unchanged,
  allocation failure); normal/Miri/Z3/TLA+/fuzz tests continued green in the
  preceding commits.

## Files

- `micro-ops.csv`, `micro-sizes.csv`, `micro-conc.csv`, `read.csv`,
  `scale.csv`: final Xeon 8573C normal operations (2 reps; scale 1 rep).
  4 KiB micro: rustfs create 5.29 us (ext4 12.11, tmpfs 4.56), rename 2.73 us
  (ext4 14.58, tmpfs 2.77), unlink 2.15 us (ext4 6.82, tmpfs 3.22), readdir
  16.8 us (ext4 42.0, tmpfs 48.4), read 1.08 us, write 1.48 us. Scale 1M:
  create 3.76 us (old 4.04, ext4 40.34, tmpfs 4.73), readdir 89.4 ns/entry
  (old 130.1, ext4 219.5, tmpfs 322.5).
- `memory-runs.csv`, `memory-ops.csv`, `memory-breakdown.csv`: final Xeon
  8573C 5 reps/cell. RustFS 128M 5/5 2.29 s, 256M 5/5 1.72 s, 512M 5/5
  1.08 s; ext4 128/256/512M 11.29/11.41/6.56 s; tmpfs 128M OOM 5/5 (rc 137,
  signal 9 in cells; artifact timeouts.log was written before the OOM/timeout
  classification fix), 256/512M 0.40 s. 512M peak: rustfs 269 MB (file 200 +
  kernel 64), ext4 504 MB, tmpfs 255 MB. RustFS 128M matches old/new 10-rep
  isolated runs (new 10/10, old 10/10; EPYC/Xeon runners differ).
- `disk.csv`: final Xeon 8573C 2 reps. rustfs small64 alloc 1.001x/write
  1.191x, small4k 1.000x/1.002x, large64m 1.000x/1.002x; old ~same (small64
  write 1.036x); ext4 small64 alloc 64.4x; tmpfs has no backing writes.
  Write amplification varies with host writeback state; allocation ratio is
  the stable result.
- `workloads.csv`, `workloads-steps.csv`, `workloads-names.csv`,
  `workloads-extents.csv`, `workloads-mmap.csv`: final Xeon 8573C 2 reps,
  24/24 success. pnpm rustfs 0.18 s (old 0.48, ext4 0.60, tmpfs 0.14); npm
  1.33 (old 1.32, ext4 1.77, tmpfs 1.31); cargo 18.76 (old 19.12, ext4 20.26,
  tmpfs 18.43). Cargo peak 1.261 GB (old 1.284, ext4 1.231, tmpfs 0.915).
- `mmap.csv`: final Xeon 8573C 2 reps default direct mmap (64 KiB files):
  rustfs cold 252.6 ns/page (old 2095.7, ext4 122.8, tmpfs 246.5), warm 231.5
  (old 277.4, ext4 126.5, tmpfs 219.8), write_msync 25.2 us/page (old 36.0,
  ext4 68.4, tmpfs 0.023), write_touch 1.41 us/page (old 1.42, ext4 0.42,
  tmpfs 1.02).
- `backend-io.csv`, `backend-mmap.csv`, `backend-memory.csv`, `backend-ops.csv`,
  `backend-par.csv`, `backend-scale.csv`: final Xeon 8573C single/ext4/tmpfs
  (1 rep; single is default direct mmap). single 64 KiB mmap cold 246.2 vs
  ext4 121.6 / tmpfs 256.8 ns/page; peak write 75.2 MB vs 145.0 / 73.4;
  peak mmap-read 76.5 vs 144.8 / 75.7; 8 MiB mmap write disk write 11.08 MB
  vs 16.39 MB / 4 KiB. T16 diff_inode_write single 11.5 us vs ext4 3.7 /
  tmpfs 6.9 (single global lock trade-off).
- `engine-layouts.csv`: final x86 Core Engine standalone (`ns_engine`, no VFS,
  n=200k, old `4875b2e` vs current). fixed16 lookup npm 179.3 ns (old 208.8),
  pnpm 176.4 (203.6), cargo 220.2 (285.5); rename 369-375 ns (old
  11,400-20,377); churn 162-170 ns (old 127,804-128,928); fixed16 memory
  npm 18.74 MB (old 20.94), pnpm 18.80 (20.99), cargo 21.64 (23.45); packed
  memory unchanged (14.80/14.83/17.16 MB).
- `path-ops.csv`, `counters.csv`: per-op counters at `50710321570`. Latest:
  create locks 2/alloc 1; lookup locks 1; read write locks 1/extent 1/backing
  1/copy 4096 B; write_new locks 2/extents 2/backing 1/copy 4096 B; rename
  locks 1; unlink locks 2/frees 2. `counters.csv` is the 1 MiB workloads code
  path (create 13 locks/extents 2/backing 1/copy 1 MiB; read/write locks 1).
- `insn-audit.txt`: static `.ko` instruction/memory/stack operand audit from
  vfs-probe `50712066525` (final `374ff7f`; includes `rustfs_ns_lookup_iget`
  181 instructions / 39 memory / 14 stack).

Regenerate summaries from a downloaded artifact root:

```sh
python3 experiments/bench/fs_body_summary.py <artifact-root> results/fs-body
```

Notes:

- Runners differ across suites/runs (final Xeon 8573C; counters and new
  memory Xeon 6975P-C; old memory EPYC 9V74). Compare within-run ratios, not
  absolute values across runners. x86 has no HW PMU; arm64 PMU (prior round)
  covers only L1D/cycles/instructions. Loop block is not a physical device.
- The memory harness now uses a per-cell mountpoint/image, bounded timeout
  return, bounded stack dump, timeout/OOM classification, and skips rustfs
  cells if the module remains loaded after a timeout instead of poisoning
  later cells with `File exists`. The old 128M timeout observed once under
  concurrent jobs (`50709743081`) did not reproduce in isolated 10/10 runs and
  remains open. The harness/sampler now stay outside the cgroup so OOM kills
  only the workload; the classification fix and timeout logging were verified
  in `50712594583` (tmpfs 128M oom_kill=3 -> `memory cell oom-killed`, rustfs
  128M success). Final memory peaks were measured with the earlier harness
  inside the cgroup, so they may be a few MB high (conservative for RustFS).
- Create retains one lock for the VFS negative lookup (no `atomic_open`);
  write_new retains two locks for lock-free backing I/O; unlink retains two
  locks for VFS inode eviction. Dense data allocation is bump-only.
- Partial/unaligned/multi-extent/hole and clone shared-writable mappings use
  the folio fallback; partial last pages do not use direct mapping.
