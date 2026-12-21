# FS body evaluation results (2026-12-21, round 8; baseline = round 7 `d6ecc94`)

Scope: normal writer mounts and checkpoint clones; product data path stays
single backing file + clone private backing + direct mmap. The round-7 reduced
implementation (`d6ecc94`) is the new baseline; previous round files are in
`baseline-d6ecc94/` (earlier baselines in `baseline-584559b/`,
`baseline-ee64a38/`, `baseline-56b2bfe/`, `baseline-f24fded/`,
`baseline-fa3ea36/`, `baseline/`). See `research/fs-body.md` §20 and
`REQUIREMENTS.md` §12.

Round-8 product changes are only: VFS `atomic_open` + Core
`rustfs_ns_lookup_or_create_file` (lookup-or-create in one lock), skipping
`unmap_mapping_range` when the RustFS inode folio mapping is empty, and lazy
creation of the deferred-release kthread. No cache, GC, shard, or new
filesystem mechanism was added.

## Runs

- final `50731095168` (Intel Xeon 6975P-C, 4 vCPU, seed 101, old `f24fded`
  vs current `b5a405a`): micro, read, scale, memory (128M/256M/512M/4G, 3
  reps), disk, workloads (2 reps), mmap, backend (single/ext4/tmpfs, 1 rep),
  par + host-inode, lifecycle (2 reps), longrun (2 reps, npm cycles), and x86
  Core Engine standalone old/new (`ns_engine`, `n=200k`). `errors.log` empty,
  all suites completed. The later lazy-kthread change (`82c6f23`) was
  validated by x86 vfs-probe `50734378581` but not re-benchmarked; it removes
  one idle kthread creation at module init only.
- counters `50730606663` (AMD EPYC 9V74, 2 reps): `counters.csv`,
  `path-ops.csv`.
- x86 vfs-probe `50734378581` success on `82c6f23` (includes the new
  `atomic_open` O_EXCL/no-trunc/O_TRUNC tests, default direct mmap neighbor /
  truncate / unlink / concurrent / COW tests, lazy deferred-release
  lifecycle cycles). Instruction audit is in `insn-audit.txt`.
- arm64 workloads `50743850455` (Neoverse-N2, ext4/tmpfs only): 12/12 success;
  see arm64 files. arm64 RustFS real workloads are blocked by a pre-existing
  arm64 kernel hang in the write syscall (see §20.4); insmod, mount,
  mkdir/rmdir, lookup, create-only/touch, truncate and open+O_TRUNC work there.
  The arm64 diagnostics are recorded in `research/fs-body.md` §20.4; arm64
  vfs-probe remains parked, x86_64 passes.

## Files

- `micro-ops.csv`, `micro-sizes.csv`, `micro-conc.csv`, `read.csv`,
  `scale.csv`: final Xeon 6975P-C 2 reps (scale 1 rep), old/new/ext4/tmpfs.
  4 KiB RustFS: create 3.73 us (ext4 8.69, tmpfs 3.08), rename 1.90 us (ext4
  10.98, tmpfs 1.78), unlink 1.64 us (ext4 4.83, tmpfs 2.15), readdir
  11.6 us (ext4 29.4, tmpfs 38.1), read 880 ns, write 1.10 us, stat 806 ns;
  cycles/op create 9,984, readdir 31,225, rename 5,040, write 2,891.
  Scale 1M: create 2.68 us (ext4 27.8, tmpfs 3.19), read 423 ns (2,610 /
  561), rename 2.48 us (27.4 / 2.31), unlink 2.00 us (15.7 / 2.46), readdir
  58.2 ns/entry (143.7 / 335.4).
- `memory-runs.csv`, `memory-ops.csv`, `memory-breakdown.csv`: final
  Xeon 6975P-C 3 reps/cell. RustFS 128/256/512M 3/3 each, 0.72/0.73/0.62 s;
  4G 0.44 s, peak 268.3 MB (file 200.0 + kernel 62.9 + slab 62.6). ext4
  128/256/512M 5.35/10.17/5.74 s, 4G 0.86 s, peak 295.7 MB; tmpfs 128M OOM
  3/3, 256/512/4G 0.30 s, peak 253.6 MB. At 512M RustFS peak is 42% below
  ext4; at 4G 9% below ext4 and 6% above tmpfs.
- `disk.csv`: final 2 reps. rustfs small64 alloc 1.001x/write 1.048x,
  small4k/large64m alloc 1.000x/write 1.002x; old 1.052/1.003/1.002x write;
  ext4 small64 alloc 64.4x; tmpfs backing-free. Write amplification depends
  on host writeback state.
- `workloads.csv`, `workloads-steps.csv`, `workloads-names.csv`,
  `workloads-extents.csv`, `workloads-mmap.csv`: final Xeon 6975P-C 2 reps,
  24/24 success. pnpm rustfs 0.14 s (old 0.20, ext4 0.18, tmpfs 0.10), npm
  0.91 (old 0.88, ext4 0.96, tmpfs 0.88), cargo 14.29 (old 14.32, ext4 14.94,
  tmpfs 13.97). CPU user/s: pnpm 0.08/0.20 (ext4 0.07/0.18), npm 1.14/0.34
  (ext4 1.12/0.40), cargo 33.50/4.89 (ext4 33.68/4.74). Cargo peak 1.262 GB
  vs ext4 1.188, tmpfs 0.902.
- `workloads-arm64.csv`, `workloads-steps-arm64.csv`: arm64 Neoverse-N2
  2-rep ext4/tmpfs (12/12 success): npm 1.56/1.26 s, pnpm 0.48/0.11 s, cargo
  20.20/18.52 s. RustFS arm64 blocked by write-syscall kernel hang (§20.4).
- `mmap.csv`: final 2 reps. rustfs cold 164.6 ns/page (old 1,498.7, ext4
  101.9, tmpfs 165.0), warm 156.4 (117.6 / 76.7 / 133.1), write_msync 8,132
  (6,371 / 26,494 / 11.8), write_touch 894 (779 / 303 / 639).
- `par.csv`, `host-inode.csv`, `lifecycle.csv`, `longrun-churn.csv`,
  `longrun-npm.csv`: new round-8 evaluation outputs. `host-inode.csv`
  T16 same-inode pwrite 6.84 us vs diff-inode 2.47 us; RustFS
  diff_inode_write T16 6.94 us with Core lock wait only 1.7 us total over
  1,600 ops (Core lock is not the bottleneck; host backing inode is).
  `par.csv` diff_dir_create T16 rustfs 3.63 us vs ext4 9.32 / tmpfs 3.58.
  `lifecycle.csv` total ms rustfs 38.0 (image 1.0, mount 1.5, populate 24.0,
  export 4.0, destroy 6.0) vs ext4 86.5 / tmpfs 37.5.
  `longrun-churn.csv`: RustFS backing +20.48 MB per 5,000x4 KiB
  create/unlink cycle (live 0); ext4 internal used returns to 0.16 MB.
  `longrun-npm.csv`: RustFS +83.3 MB per npm-ci cycle while live workspace is
  77.36 MB constant; ext4 internal used 89.25 MB constant, tmpfs 0 backing.
  No individual data reclamation/GC was added; long-lived agents use
  workspace destroy/recreate (bulk reclaim), CI job lifetime bounds growth.
- `path-ops.csv`, `counters.csv`: atomic_open cuts create to locks=1
  (round 7: 2). Latest: create locks 1/alloc 1; lookup 1; read/write 1 lock,
  extent 1, backing 1, copy 4096 B; write_new 2/2/1/4096; rename 1; unlink
  2/frees 2. `counters.csv` is the 1 MiB path (create 13 locks/extents 2/
  backing 1/copy 1 MiB; read/write locks 1).
- `insn-audit.txt`: static `.ko` instruction/memory/stack audit on
  `82c6f23` (includes `rustfs_atomic_open` 191/43/23,
  `rustfs_ns_lookup_or_create_file` 280/68/36).
- `engine-layouts.csv`: final x86 Core Engine standalone (`ns_engine`, no
  VFS, n=200k, old `4875b2e` vs current). fixed16 lookup npm 110 ns (old
  131), pnpm 115 (135), cargo 132 (157); packed 175/164/177 (old 192/189/205);
  fixed16 rename 284-285 ns (old 8.9-17.1 us); churn 122-125 ns (old
  102.7-103.7 us); packed churn 130-131 ns (old 157-164). fixed16 memory
  +1.9-3.6% vs old (npm 18.73 MB), packed unchanged (14.80/14.83/17.16 MB).
- `backend-io.csv`, `backend-mmap.csv`, `backend-memory.csv`,
  `backend-ops.csv`, `backend-par.csv`, `backend-scale.csv`: final
  single/ext4/tmpfs (1 rep). single peak write 74.7 MB (ext4 143.0, tmpfs
  72.8); 8 MiB mmap write disk write 11.69 MB (ext4 17.56, tmpfs 4 KiB);
  T16 diff_inode_write single 6.94 us (ext4 3.20, tmpfs 3.63).
- `baseline-d6ecc94/`: archived round-7 reduced baseline results/README
  (`d6ecc94`). `backend-candidates/` is a retained earlier candidate snapshot.

Regenerate summaries from a downloaded artifact root:

```sh
python3 experiments/bench/fs_body_summary.py <artifact-root> results/fs-body
```

Notes:

- Runners differ across suites/runs (final Xeon 6975P-C; counters EPYC 9V74;
  arm64 workloads Neoverse-N2). Compare within-run ratios; no cross-runner
  absolute comparisons. x86 has no HW PMU; arm64 PMU covers only
  L1D/cycles/instructions in earlier rounds. Loop block is not a physical
  device.
- Core global lock is not the parallel-write bottleneck on independent files;
  single backing inode serialization (host ext4 inode lock) is. Multi-shard
  backing (old multi4) was not re-added.
- arm64 RustFS write syscall hangs the arm64 runner (pre-existing blocker;
  insmod/mount/mkdir/lookup/create-only/truncate/open+O_TRUNC work). arm64 real
  workloads therefore cover ext4/tmpfs; x86_64 covers all four filesystems.
