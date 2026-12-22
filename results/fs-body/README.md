# FS body evaluation results (2026-12-21, round 10)

Scope: normal writer mounts and checkpoint clones; product data path stays
single backing file + clone private backing + direct mmap. The main FS-body
CSVs now come from the final post-fix clean body runs:

- x86_64: run `50771491717` (commit `86a0bc8`, AMD EPYC 9V45 96-Core @ 2.6 GHz,
  4 vCPU, seed 1, 2 reps, errors empty), artifact `fs-body-x86`.
- arm64: run `50772625791` (commit `86a0bc8`, Neoverse-V3 Cobalt 200 @ 2.0 GHz,
  4 vCPU, seed 1, 2 reps, errors empty), artifact `fs-body-arm64`.

Round 10 product change is the FileExtents bulk shift (`8bfb76f`) that resolves
the arm64 cargo residual, plus the many-extents regression (`86a0bc8`); it adds
no cache, GC, shard, or new filesystem mechanism. The full analysis and final
tables are in `research/fs-body.md` §22 and `REQUIREMENTS.md` round 10.
Earlier baseline directories (`baseline-d6ecc94/` for round 7 and older
`baseline-*`) remain; round 9 raw numbers are in git history and run artifacts.

## Runs

- Final x86_64 body `50771491717` (artifact `fs-body-x86`): micro, read,
  memory (128M/256M/512M/1G/4G, 2 reps), disk, workloads (2 reps), lifecycle
  (2 reps), all completed, artifact `errors.log` empty.
- Final arm64 body `50772625791` (artifact `fs-body-arm64`): same suites and
  reps, all completed, artifact `errors.log` empty.
- arm64 cargo decomposition / mmap `50769649328` (artifact
  `fs-body-cargo-diag-arm64` and `fs-body-mmap-arm64`, Neoverse-N2, 3 timing
  reps): `cargo-diag-arm64.csv`, `mmap-arm64.csv`.
- vfs-probe matrix `50771127996` on `86a0bc8`: x86_64 and arm64 success,
  including the many-extents regression, x18 static guard, and ENOSPC/bulk
  reclaim tests.
- Core Engine workflow `50769638594` on `8bfb76f`: test / formal (z3, TLA+) /
  miri / fuzz plus the new bare-target and OS/CPU-independence grep guard all
  success.
- Release/action verification: `module-release` `50773383092`, `rustfs-action`
  self-test `50773764777` (7/7), third-party `ci-os-action-test` `50773977510`
  (15/15, x86_64/arm64 prebuilt without rustc/headers).

## Final table data (same-runner comparisons only)

Runners differ between architectures; do not compare absolute values across
x86_64 and arm64.

### 4 KiB ops (mean ns/op, 2 reps)

| fs | x86 create | x86 rename | x86 unlink | x86 readdir | x86 read | x86 write | arm64 create | arm64 rename | arm64 unlink | arm64 readdir | arm64 read | arm64 write |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| RustFS | 8,495 | 4,411 | 3,344 | 17,835 | 1,034 | 1,351 | 4,206 | 2,205 | 1,591 | 8,795 | 964 | 966 |
| ext4 | 19,805 | 23,011 | 12,511 | 49,873 | 1,729 | 1,935 | 8,096 | 7,766 | 5,496 | 30,825 | 1,210 | 1,215 |
| tmpfs | 7,637 | 4,936 | 5,637 | 56,641 | 838 | 774 | 3,451 | 2,325 | 2,457 | 26,160 | 950 | 825 |

Files: `micro-ops.csv`, `micro-ops-arm64.csv`; size/T1–T16 tables are
`micro-sizes*.csv`, `micro-conc*.csv`. `cycles_per_op` is 0 on arm64 because the
bench uses x86 TSC only; CPU time is in the memory/workloads tables.

### Real CI workloads (2 reps median)

| arch | fs | npm s | pnpm s | cargo s | cargo user/sys s | cargo peak GB |
|---|---|---:|---:|---:|---:|---:|
| x86_64 | RustFS | 0.94 | 0.15 | 14.43 | 31.59 / 6.88 | 1.252 |
| x86_64 | ext4 | 1.44 | 0.68 | 15.38 | 29.86 / 6.29 | 1.186 |
| x86_64 | tmpfs | 0.94 | 0.13 | 13.80 | 30.52 / 6.37 | 0.909 |
| arm64 | RustFS | 0.72 | 0.11 | 12.03 | 22.54 / 4.73 | 1.725 |
| arm64 | ext4 | 1.08 | 0.50 | 12.77 | 22.35 / 4.45 | 1.732 |
| arm64 | tmpfs | 0.72 | 0.08 | 11.59 | 22.34 / 4.18 | 1.400 |

Files: `workloads.csv`, `workloads-arm64.csv`, `workloads-steps*.csv`,
`workloads-names*.csv`. arm64 cargo clean/incremental/test steps are
6.60/1.24/4.03 s RustFS vs 6.49/1.08/3.93 s ext4 and 6.37/1.14/3.91 s tmpfs;
x86 cargo is 14.43 s RustFS vs 15.38 s ext4 / 13.80 s tmpfs. The previous arm64
cargo residual (RustFS 1.23× slower than ext4, sys 2×) is gone.

### Memory budgets and disk usage (2 reps)

| arch | fs | 4G elapsed s | 4G user/sys s | 4G peak MB | small64 alloc×/write× | small4k alloc×/write× | large64m alloc×/write× |
|---|---|---:|---:|---:|---:|---:|---:|
| x86_64 | RustFS | 0.56 | 0.12 / 1.56 | 267.9 | 1.001 / 1.051 | 1.000 / 1.002 | 1.000 / 1.002 |
| x86_64 | ext4 | 1.50 | 0.14 / 4.61 | 295.8 | 64.419 / 72.585 | 1.010 / 1.076 | 1.000 / 1.003 |
| x86_64 | tmpfs | 0.46 | 0.11 / 1.43 | 252.1 | 64.000 / 0.040 | 1.000 / 0.001 | 1.000 / 0.002 |
| arm64 | RustFS | 0.41 | 0.08 / 1.11 | 269.9 | 1.001 / 1.044 | 1.000 / 1.002 | 1.000 / 1.002 |
| arm64 | ext4 | 0.70 | 0.09 / 1.91 | 296.4 | 64.419 / 72.592 | 1.010 / 1.076 | 1.000 / 1.004 |
| arm64 | tmpfs | 0.27 | 0.09 / 0.77 | 254.6 | 64.000 / 0.035 | 1.000 / 0.001 | 1.000 / 0.002 |

Files: `memory-runs*.csv`, `memory-ops*.csv`, `memory-breakdown*.csv`,
`disk*.csv`. RustFS completes 128/256/512M/1G/4G (2/2 each); tmpfs 128M OOM 2/2.
At 4G RustFS peak is 267.9/269.9 MB (file 200 MB + kernel/slab about 63 MB),
below ext4 (295.8/296.4 MB) and above tmpfs (252.1/254.6 MB). RustFS small64
disk allocation is 1.001× and physical writes 1.044–1.051×; ext4 small64
allocation is 64.4× and writes about 72.6×; tmpfs has no backing writes.
For x86/arm64 breakdown see `memory-breakdown.csv` / `memory-breakdown-arm64.csv`.

### Initialize / destroy lifecycle (2 reps, ms)

| arch | fs | total | image | mount | populate | export | destroy |
|---|---|---:|---:|---:|---:|---:|---:|
| x86_64 | RustFS | 115.0 | 2.0 | 4.0 | 58.5 | 7.0 | 42.5 |
| x86_64 | ext4 | 198.0 | 17.0 | 6.0 | 86.5 | 7.0 | 79.5 |
| x86_64 | tmpfs | 82.5 | 1.0 | 2.5 | 60.5 | 6.0 | 11.0 |
| arm64 | RustFS | 69.0 | 1.0 | 1.0 | 30.5 | 3.5 | 31.0 |
| arm64 | ext4 | 116.0 | 12.0 | 4.0 | 42.0 | 4.0 | 52.5 |
| arm64 | tmpfs | 43.0 | 0.0 | 1.0 | 31.0 | 3.0 | 5.5 |

Files: `lifecycle.csv`, `lifecycle-arm64.csv`. RustFS lifecycle total is 0.58×
ext4 on x86 and 0.59× ext4 on arm64; tmpfs remains lightest because it has no
backing image. `image_ms` = checkpoint creation, `mount_ms` = module/mount
setup, `populate_ms` = writing workspace files, `export_ms` = checkpoint export,
`destroy_ms` = unmount/clear/release.

### Cargo diagnostic and arm64 mmap

`cargo-diag-arm64.csv` (run `50769649328`, Neoverse-N2, 3 timing reps): total
19.22 s RustFS vs 19.26 s ext4 / 18.64 s tmpfs; clean 10.71/10.89/10.60,
incremental 1.74/1.53/1.48, test 6.83/6.84/6.58 s; user 35.95/37.01/36.16 s,
sys 8.16/7.43/7.21 s. strace detail: `out/rg` 25,401 writes, total write time
2.111→1.151 s and per-write quintiles 19/31/44/63/80→17/20/22/25/29 µs after
the FileExtents bulk shift. No reclaim or mmap fallback counters.

`mmap-arm64.csv` (run `50769649328`, 2 reps): cold/warm read RustFS about
378/372 ns/page vs ext4 75/74 and tmpfs 233/224; write_touch 1,305 vs ext4 538 /
tmpfs 623; write_msync 20,001 vs ext4 57,779 / tmpfs 24 ns/page.

## Supplemental / earlier result files

Other CSV files in this directory (`counters.csv`, `path-ops.csv`,
`engine-layouts.csv`, `par.csv`, `host-inode.csv`, `lifecycle*` for other suites,
`longrun-*.csv`, `backend-*.csv`, `pnpm-ab` etc if present, `mmap.csv`) are
retained from the earlier architecture rounds and were not all rerun in round
10. Use them only as the supplemental evidence described in
`research/fs-body.md` §19–§21; the round-10 body table above is authoritative
for the final normal-writer FS-body comparison. `mmap.csv` is the earlier
x86_64 mmap run; `mmap-arm64.csv` is the new arm64 run.

## Regenerate summaries

```sh
python3 experiments/bench/fs_body_summary.py <artifact-root> results/fs-body
```

## Notes and limits

- Runners differ across suites/runs (round 10 x86 AMD EPYC 9V45; arm64
  Neoverse-V3; cargo-diag/mmaps arm64 Neoverse-N2). Compare within-run ratios;
  no cross-runner or cross-arch absolute comparison.
- x86 has no hardware PMU; arm64 cycles columns are 0 because the bench uses
  x86 TSC. Physical block devices were not evaluated (loop/tmpfs backing only).
- Core global lock is not the parallel-write bottleneck on independent files;
  single backing inode serialization (host ext4 inode lock) is. No sharded
  backing was re-added.
- Integration fix for arm64 write(2): `-Z fixed-x18` in the vfs-probe Makefile
  reserves x18 used by kernel C shadow call stack; x86 flags unchanged. Details
  in `research/fs-body.md` §21.
- Disk upper limit is host filesystem free space/quota, not an internal
  RustFS cap. On host ENOSPC committed data stays intact, failed writes return
  ENOSPC/partial bytes and never fake success, and unmount + backing deletion
  reclaims all space (vfs-probe `50756322705`, `50771127996`). Long-lived
  agents may reset only workspaces whose irreplaceable data is saved externally
  and regenerable from preserved sources/lockfiles/caches; see §21.4.
