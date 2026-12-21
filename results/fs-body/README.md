# FS body evaluation results (2026-12-21, round 9; x86 baseline = round 7 `d6ecc94`)

Scope: normal writer mounts and checkpoint clones; product data path stays
single backing file + clone private backing + direct mmap. The round-7 reduced
implementation (`d6ecc94`) is the x86 baseline; previous round files are in
`baseline-d6ecc94/` (earlier baselines in `baseline-584559b/`,
`baseline-ee64a38/`, `baseline-56b2bfe/`, `baseline-f24fded/`,
`baseline-fa3ea36/`, `baseline/`). See `research/fs-body.md` §20–§21 and
`REQUIREMENTS.md` §12.

Round-8 product changes were only: VFS `atomic_open` + Core
`rustfs_ns_lookup_or_create_file` (lookup-or-create in one lock), skipping
`unmap_mapping_range` when the RustFS inode folio mapping is empty, and lazy
creation of the deferred-release kthread. Round 9 adds only the arm64 C/Rust
ABI fix: reserve x18 (`-Z fixed-x18`) because kernel C may use it for the
shadow call stack; this resolves the arm64 write(2) hang and also makes the
arm64 full body evaluation and vfs-probe regression run possible. No cache,
GC, shard, or new filesystem mechanism was added.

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
- arm64 body `50755319812` (Neoverse-N2, 4 vCPU, seed 1, 2 reps, commit
  `eff4c89`): micro, read, memory (128M/256M/512M/1G/4G, 2 reps), disk,
  workloads (2 reps), and lifecycle on ext4/tmpfs/RustFS. All suites completed
  and the artifact `errors.log` was empty; `fs-body-arm64-*.csv` are the
  summaries. The arm64 RustFS write hang was fixed by reserving x18 in the
  Rust object (`research/fs-body.md` §21.1); the old ext4/tmpfs-only arm64
  workload run `50743850455` is superseded by this 3-filesystem run.
- x86_64/arm64 vfs-probe `50756322705` on `c07c694`: both jobs success,
  including the full VFS/mmap/COW/clone/lifecycle matrix, the arm64 x18
  instruction guard, and the new normal-writer ENOSPC integrity + bulk
  reclaim test. Earlier arm64 matrix verification `50754978324` also passed.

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
- `micro-ops-arm64.csv`, `micro-sizes-arm64.csv`, `micro-conc-arm64.csv`,
  `read-arm64.csv`, `memory-runs-arm64.csv`, `memory-ops-arm64.csv`,
  `memory-breakdown-arm64.csv`, `disk-arm64.csv`, `lifecycle-arm64.csv`:
  arm64 Neoverse-N2 body `50755319812` (commit `eff4c89`, 2 reps, seed 1,
  ext4/tmpfs/RustFS). 4 KiB ns/op: RustFS create 5,858 / rename 2,858 /
  unlink 2,067 / readdir 10,899 / read 1,435 / write 1,448 / stat 1,023;
  ext4 10,962 / 10,323 / 7,045 / 33,814 / 1,565 / 1,646 / 1,054; tmpfs
  4,929 / 3,079 / 3,104 / 47,729 / 1,226 / 1,068 / 1,044. Large cold read
  34.5/1.8/69.4 ms and large warm 1.07/1.74/0.64 ms (ext4/tmpfs/RustFS).
  Memory (2 reps): RustFS 128/256/512M/1G/4G all 2/2, 3.01/2.48/0.96/0.68/
  0.52 s, 4G peak 268.5 MB (ext4 0.90 s / 298.8 MB; tmpfs 0.33 s / 253.3 MB,
  128M OOM 2/2); CPU user/sys RustFS 0.12 s / 1.35–1.79 s (ext4 0.12 /
  2.37–3.40, tmpfs 0.11 / 0.95–0.98). Disk: RustFS small64 alloc 1.001x /
  write 1.046x, small4k/large64m alloc 1.000x / write 1.003x/1.002x; ext4
  small64 alloc 64.4x / write 76.5x; tmpfs backing-free. Lifecycle total
  129.5 ms RustFS (image 2.0/mount 4.0/populate 43.5/export 6.0/destroy 71.5)
  vs ext4 170.0, tmpfs 65.0. `cycles_per_op` is 0 on arm64 because the bench
  uses x86 TSC only; CPU time is recorded in the memory/workload tables.
- `workloads-arm64.csv`, `workloads-steps-arm64.csv`: arm64 body
  `50755319812` 2 reps, 18/18 success. RustFS npm 1.29 s (ext4 1.60, tmpfs
  1.27), pnpm 0.16 s (0.50/0.11), cargo 25.17 s (20.38/18.97); user/sys npm
  1.33/0.52 s (1.29/0.56, 1.32/0.48), pnpm 0.07/0.23 s (0.05/0.22, 0.06/0.15),
  cargo 37.02/14.81 s (36.89/7.51, 37.08/7.42). Cargo peak 1.707 GB RustFS
  vs 1.480 ext4 / 1.227 tmpfs; clean 13.22 vs 10.50/10.41 s, incremental
  4.02 vs 1.50/1.65 s, test 7.70 vs 6.72/6.68 s. arm64 RustFS is faster for
  metadata ops/pnpm, comparable for npm, and higher sys time/peak for cargo;
  no new mechanism was added to chase this residual.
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

- Runners differ across suites/runs (final x86 Xeon 6975P-C; counters EPYC
  9V74; arm64 body Neoverse-N2). Compare within-run ratios; no cross-runner
  absolute comparisons. x86 has no HW PMU; arm64 PMU covers only
  L1D/cycles/instructions in earlier rounds. Loop block is not a physical
  device. x86 Rust/C build flags are unchanged by the arm64 x18 fix, so the
  x86 final run remains valid.
- Core global lock is not the parallel-write bottleneck on independent files;
  single backing inode serialization (host ext4 inode lock) is. Multi-shard
  backing (old multi4) was not re-added.
- arm64 RustFS write(2) is no longer blocked: the cause was Rust's default
  aarch64-unknown-none use of x18 conflicting with kernel C's shadow call
  stack pointer (CONFIG_SHADOW_CALL_STACK); `-Z fixed-x18` in the vfs-probe
  Makefile fixes it (details and ABI/stack/atomic comparison in
  `research/fs-body.md` §21).
- Disk upper limit is the host filesystem's free space/quota (or VM disk),
  not a RustFS-internal quota: the single backing file extends with cumulative
  writes and `truncate -s` in the harness is not a hard cap. On host ENOSPC,
  committed files remain intact, failed writes/append return ENOSPC or a
  partial byte count and never report a zero-length success, and workspace
  destroy/recreate (unmount + remove backing/private files) reclaims all
  backing space; this is covered by vfs-probe `50756322705` on both
  architectures. Long-lived agents may reset only workspaces whose
  irreplaceable data is saved externally and can be regenerated from preserved
  sources/lockfiles/caches, with post-reset verification; details in §21.4.
