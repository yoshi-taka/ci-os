# Hot-path research (baseline `v0.1.0-rc2`, product code `86a0bc8`)

Scope is persisted in `REQUIREMENTS.md` §13 and `AGENTS.md`. The RC tag is
unchanged; candidates are evaluated on the research branch and are promoted only
after real-workload A/B and regression checks.

## Round 1 (2026-12-22): fused Core metadata hot paths

### Deleted work

The VFS Adapter previously performed multiple sequential Core calls on the same
node and re-probed the directory table on create:

- `rustfs_ns_lookup_iget`: `ns.lookup` + `ns.stat` + `ns.aux` + `ns.open`
  performed one directory probe and three Node-store accesses.
- `rustfs_ns_iget`: `stat` + `aux` + `open` performed three Node-store accesses.
- `rustfs_ns_lookup_or_create_file` existing path: `lookup` + `stat` + `aux` +
  `open` = one directory probe + three Node accesses. Missing path:
  `lookup` (miss) + `create` (duplicate `find_with_hash` + `child_insert`) =
  two hash computations / three table probes.
- `rustfs_write_commit`: `ns.stat` followed by `ns.set_size` = two Node accesses
  per write; now `ns.set_size_if_larger` = one Node access.

Core now exposes fused operations while keeping the old APIs for tests and other
callers:

- `lookup_open(dir, name)`: one directory probe, one mutable Node access,
  returns `Stat` and increments `opens`.
- `open_stat(ino)`: one mutable Node access, returns `Stat` and increments
  `opens`.
- `lookup_or_create(dir, name, kind)`: hits return after one directory probe
  (name validation moved after a miss, so existing-file opens do not scan the
  name); misses call `insert_child_with_hash` using the already-computed hash
  and skip the duplicate existence probe.
- `set_size_if_larger(ino, size)`: one mutable Node access.
- `Stat` now carries `aux` in the returned copy (no stored-field growth; Node
  remains 40 B).

### Field audit (information before compression)

| object.field | size | classification / finding |
|---|---:|---|
| `Node.size` | 8 B | needed by stat/read/write/truncate and checkpoint |
| `Node.table` | 8 B | only directories; table token, needed for lookup/create/readdir |
| `Node.parent` | 4 B | stat parent, rename cycle check, checkpoint; deriving from dir table is not cheap |
| `Node.nlink` | 4 B | link/unlink/stat lifetime; needed |
| `Node.opens` | 4 B | open/release lifetime for unlinked nodes; VFS compatibility; candidate for sparse representation only if real workload shows open-unlinked pressure |
| `Node.children_len` | 4 B | directories only; needed for O(1) empty check and load-factor reserve; could move to table metadata later |
| `Node.aux` | 4 B | caller file-data handle; needed by VFS re-iget and checkpoint |
| `Node.mode` | 2 B | VFS compatibility/stat/chmod and checkpoint; needed |
| `Node.kind` | 1 B | all node operations; also cached in Child for readdir |
| `Node._pad` | 1 B | checkpoint determinism only (explicit padding); trailing padding would otherwise exist; keep until image serializer masks it |
| `Child.ino` | 4 B | all directory entry operations; needed |
| `Child.meta` | 2 B | length + kind cache + long-name flag; kind duplicates Node.kind but avoids Node fetch in readdir |
| `Child.name[10]` | 10 B | inline short name; for long names 4 bytes hold arena offset and 6 bytes are unused in the slot; fixed16 layout remains baseline |
| `FileData.map` / `FileExtents` | 40 B | allocated for every regular file even when empty; contains `len/off/cap` (12 B + 4 B alignment) + one inline `Extent` (24 B). Candidates: lazy allocation for empty files, direct single-extent representation, exception representation above threshold |
| `NameArena.store` + `free_head[32]` | store + 128 B | long-name bytes and fixed-class free lists; only long/non-inline names touch arena; no field deleted yet |
| `Extent.{foff,doff,len}` | 24 B | required mapping fields; no redundant field; exception-path representation is next extent experiment |

No stored field was deleted in round 1. The measured gain came from deleting
repeated node/table accesses and instructions, not from changing the layout.

### Core Engine measurements

Benchmark: `experiments/rust-fs/crates/kfs-engine-kernel/examples/ns_hotpaths.rs`,
`n=100000`, `dirs=128`, `ops=2000000`. PMU values are `perf stat` deltas after
subtracting an identical `setup` run (supported arm64 events only). PMU events
not supported on the runner (`L2/LLC/dTLB`, dependent-load depth, cache-line
straddling) are not guessed; they remain unmeasured.

Run `50874263140` (arm64 Neoverse-N2, name length 10):

| operation | path | ns/op | cycles/op | instr/op | L1D load/op | L1D miss/op | branch/op |
|---|---|---:|---:|---:|---:|---:|---:|
| lookup | old | 102.01 | 324.95 | 507.28 | 121.31 | 2.744 | 85.45 |
| lookup | fused | **98.78** | **314.12** | **414.33** | **110.17** | **2.671** | **69.66** |
| open existing | old | 102.06 | 324.45 | 508.09 | 120.85 | 2.749 | 85.62 |
| open existing | fused | **99.43** | **315.68** | **462.96** | **117.99** | **2.664** | **73.44** |
| stat/iget | old | 46.62 | 148.20 | 135.87 | 32.34 | 2.482 | 32.66 |
| stat/iget | fused | **14.74** | **46.97** | **88.26** | **23.43** | **2.473** | **20.39** |
| create+unlink cycle | old | 102.93 | 327.91 | 1642.19 | 436.07 | 0.007 | 332.67 |
| create+unlink cycle | fused | **89.97** | **286.26** | **1443.15** | **389.18** | **0.006** | **299.69** |
| write size update | old | 17.40 | 55.06 | 114.79 | 27.38 | 2.213 | 28.41 |
| write size update | fused | **15.04** | **47.34** | **86.90** | **22.42** | **2.226** | **22.41** |

Run `50874763777` (second runner) reproduced the instruction-count reductions
(lookup 507→414, stat 136→87, create 1643→1443, write-size 114→86) and
create/write/stat timing gains; lookup/open ns timing was noisier there because
the runner had a lower effective clock / load. Name length 16 showed the same
instruction reductions (lookup 533→445, stat 138→88, write-size 116→87).

The old/new L1D miss count per op is essentially unchanged (the repeated Node
accesses were already L1 hits); the reduction is in instructions, branches,
dependent Node accesses and elapsed time. L2/LLC/TLB misses, dependent-load
depth and cache-line-straddling accesses are explicitly **not measured** on
this runner.

### VFS path A/B

Same runner, baseline module `86a0bc8` vs candidate module `3c483c5`, 2 reps
(configuration/logic otherwise identical). Micro `fs_body_bench` (4 KiB, 10k
files, 64 dirs): ratios candidate/baseline across two runs:

| op | x86_64 run1 / run2 | arm64 run1 / run2 |
|---|---:|---:|
| create | 1.031 / 0.989 | 1.012 / 0.997 |
| stat | 1.001 / 0.973 | 1.005 / 1.034 |
| open | 1.004 / 0.933 | 0.948 / 1.029 |
| read | 1.013 / 1.139 | 0.973 / 0.963 |
| read_path | 0.991 / 0.974 | 0.997 / 0.979 |
| write | 0.989 / 0.990 | 1.006 / 1.043 |
| readdir | 1.012 / 1.023 | 0.984 / 1.067 |
| rename | 1.008 / 0.994 | 1.012 / 1.011 |
| unlink | 0.973 / 0.997 | 1.031 / 1.043 |

Real workload cells (1 rep per run; noisy): cargo candidate/baseline was
0.988 and 0.991 on x86_64, 0.971 and 0.992 on arm64; npm was 1.024/0.993 and
0.977/1.049; pnpm 1.059/1.056 and 1.143/1.000. There is no clear VFS/workload
win outside noise, and no clear regression beyond noise. The Core Engine
instruction/time reduction is clear, but the candidate is **not promoted to the
RC** yet; repeated real-workload runs and an extent/layout round are required
before adoption. Raw CSVs are in `results/hotpath/`.

### Rejected / deferred in this round

- Checking/changing the name validation order inside `lookup_or_create` on the
  existing-file path was rejected: moving `check_name` after the lookup hit
  removes a name scan from existing-file opens and preserves the old error
  precedence; the first version was reverted/refined before the second run.
- No B-tree, range tree, generic extent allocator, cache, or new shared-state
  mechanism was introduced.
- No PMU values are reported for unsupported L2/LLC/TLB events or for x86_64
  (GitHub-hosted x86 runner exposes no PMU).
- Next round: single-extent direct path / lazy empty-file data, extent count
  benchmark at 1/2/8/100/1k/25k/100k, and parallel-write scaling with separated
  Core lock, allocation, backing inode, and host I/O measurements.

## Round 2 (2026-12-22): fused review, working set, VFS ceiling, extent baseline

### 1. Fused implementation vs baseline: code, state, paths, correctness

Baseline: `86a0bc8` (RC `v0.1.0-rc2`); candidate: `69b0507` + `3c483c5` +
`9e8d7b9` (fused adapter + `open` routed through `open_stat`).

| dimension | baseline | fused candidate |
|---|---:|---:|
| production diff (Core `namespace.rs` + Adapter `vfs_probe_rust.rs`) | — | **+137 / -59 lines (net +78)** |
| Core test diff | — | +32 lines (one semantics test) |
| stored fields / state / locks added | — | **0** (Node 40 B, Child 16 B, FileData 40 B, Extent 24 B unchanged) |
| returned `Stat` copy | 5 fields | 6 fields (`aux` copy; no stored growth) |
| VFS `lookup_iget` Core calls | lookup + stat + aux + open (4) | lookup_open (1) |
| VFS `iget` Core calls | stat + aux + open (3) | open_stat (1) |
| VFS `lookup_or_create_file` existing | lookup + stat + aux + open (4) | lookup_or_create + open_stat (2) |
| create miss directory probes | lookup miss + duplicate find + insert (3) | find miss + insert (2), hash reused |
| `write_commit` size update | stat + set_size (2) | set_size_if_larger (1) |
| new public Core methods | — | 4 (`open_stat`, `lookup_open`, `lookup_or_create`, `set_size_if_larger`) |
| correctness | baseline tests | 19 namespace tests + extent tests + full VFS probe matrix `50879882891` x86_64/arm64 success |

Verdict: **process paths are shorter and stored state is unchanged; performance
has no measured VFS regression; nevertheless total code/API grew (+78 production
lines, +4 public methods). It is not adopted into the RC yet.** Keep it as a
research candidate until either the old duplicate API surface is removed/simplified
or repeated VFS/workload runs show a clear gain. Real CI wall time alone is not the
adoption criterion.

### 2. Working-set / L1-L2 locality curve

`ws-eval.yml` run `50880554734` (arm64 Neoverse-N2: L1D 64 KiB/core, L2 1 MiB/core,
L3 128 MiB; x86 Xeon 8573C: L1D 48 KiB/core, L2 2 MiB/core, L3 260 MiB). Lookup
uses the fused `lookup_open`; `n` files, `ops=1,000,000`, name_len=10, dirs =
`min(128, n/100)`. `mem_bytes` is actual allocated chunk memory, not just raw
records. Raw: `results/hotpath/working-set-*.csv`.

arm64 (ns/op):

| n | mem bytes | random | sequential | local (90% hot n/16 + 10% random) |
|---:|---:|---:|---:|---:|
| 64 | 8,192 | 42.4 | 41.2 | 39.5 |
| 512 | 57,344 | 43.0 | 42.3 | 39.7 |
| 1,000 | 114,688 | 50.0 | 46.3 | 45.1 |
| 8,000 | 860,160 | 54.0 | 49.5 | 47.2 |
| 16,000 | 1,708,032 | 68.3 | 52.5 | 53.6 |
| 32,000 | 3,395,584 | 92.7 | 58.0 | 58.9 |
| 64,000 | 6,787,072 | 107.8 | 71.7 | 63.2 |
| 128,000 | 13,565,952 | 129.0 | 79.6 | 83.0 |
| 256,000 | 27,119,616 | 224.5 | 107.7 | 111.5 |
| 512,000 | 54,226,944 | 278.6 | 162.3 | 148.1 |
| 1,000,000 | 107,487,232 | 331.1 | 170.0 | 185.9 |

x86_64 random/sequential/local at 512/8k/128k/1M: 62.0/59.2/61.5,
79.8/71.6/69.7, 111.7/85.3/95.0, 292.5/162.9/148.6 (the full CSV is in
`results/hotpath/working-set-*.csv`). The random curve is flat while the working
set fits L1/core (≤ ~57 KiB), rises modestly around L1→L2 (1.7–3.4 MB), and rises
sharply once it exceeds L2 (6.8 MB → 13.6 MB → 27 MB: 108→129→225 ns on arm64;
x86 102→112→199→238→293 ns). Sequential and local access are markedly cheaper
than random beyond L2 (arm64 170/186 vs 331 ns at 1M). These are latency curves;
**no L2/LLC miss count is inferred** because the runner's PMU did not expose
those events.

### 3. Why Core stat 3.17× does not show through VFS

Core stat/iget `46.6→14.7 ns` saves ~31.9 ns per Core call. VFS `fstatat` micro is
~1,036 ns on arm64 (~980 ns x86); even if every VFS stat invoked that Core path
(an upper bound, since warm dentry/inode lookups can be served from VFS caches),
the ceiling is 31.9/1036 ≈ **3.1%**. Core lookup saves 3–19 ns depending runner,
against ~1.5–1.8 µs open; create saves ~13 ns against ~5–6 µs create; write-size
update saves ~2–10 ns against ~1.4 µs write. The measured VFS ±3–5% noise is
therefore consistent with a <1% true Core contribution; further VFS work from
this frozen metadata change is capped at low single-digit percent.

Real cargo `strace -c -w` run `50880945952` (RustFS, clean/incremental/test)
gave target-operation frequency and time share: clean build `openat` 13,952
calls 0.448s (0.18% of traced time), `statx` 11,678 / 0.274s (0.11%), `fstat`
10,110 / 0.294s (0.12%), `newfstatat` 4,770 / 0.091s (0.04%), `unlinkat`
1,499 / 0.045s (0.02%), `mkdirat` 602 / 0.019s (0.01%), `getdents64` 834 /
0.018s (0.01%), `renameat` 91 / 0.008s (<0.01%); incremental and test showed
the same pattern (metadata ~0.3–0.5%; read/lseek/write dominate; futex/ppoll/
wait4 are process/wait time). Even the sum of all metadata target syscalls is
below the ~3% single-op ceiling; do not deepen Core metadata work for VFS wall
time.

### 4. Extent management baseline and first fast paths

Implemented (candidate branch, tests passed): `ExtentMap::lookup_ctx` direct
single-extent check (one store get instead of binary search + second get), and
`insert_ctx` direct empty-map insert (no searches/merge; removes redundant
`n>0` wrapper). Unit test asserts empty insert performs 0 gets and single lookup
1 get; Node/FileData layout unchanged. This deletes work for the common 0/1-extent
files without adding state.

`extent-eval.yml` run `50880559978` (arm64 Neoverse-N2, PMU rows are setup-subtracted
for lookup/overwrite/truncate; insert_random includes process/build total). Raw:
`results/hotpath/extent-arm64.csv`, `-x86_64.csv`.

| n | lookup ns/op | insert_random avg ns | insert moved bytes | overwrite ns/op | truncate ns/op | map memory |
|---:|---:|---:|---:|---:|---:|---:|
| 1 | 1.9 | — (startup) | 0 | 9.7 | 1.8 | 24 B |
| 2 | 6.6 | — | 0 | 17.3 | 1.9 | 48 B |
| 8 | 13.2 | 189 | 240 | 28.2 | 2.7 | 192 B |
| 100 | 29.3 | 121 | 60 KB | 81.2 | 5.9 | 2.4 KB |
| 1,000 | 40.8 | 210 | 6.1 MB | 433.6 | 8.9 | 24 KB |
| 25,000 | 67.1 | 3,488 | 3.75 GB | 13,233 | 15.0 | 600 KB |
| 100,000 | 128.2 | 14,757 | 59.8 GB | 56,426 | 17.8 | 2.4 MB |

The sorted-array + bulk-shift design is still O(n) per out-of-order insert and
overwrite: at 25k/100k the moved bytes are GB-scale and overwrite shifts hundreds
of GB over 100k ops. Lookup scales modestly (1.9→128 ns) with L1D misses rising
from ~0 to ~19.7/op at 100k. Also observed: `insert_ctx` calls `try_reserve(1)`
before trimming overlapping extents, so overwriting a full map can double Vec
capacity (48 KB for n=1000) — a potential small-state deletion candidate. Next
extent step: compare a small-array fast path + exception representation (fixed
chunks / sparse index) at these sizes without complicating 0/1-extent files; and
reduce extent creation (allocation placement/merge conditions) before optimizing
the exception lookup.

### 5. Parallel write: current boundary and next measurement

Existing baseline data (`results/fs-body/par.csv`, `host-inode.csv`): RustFS
`diff_inode_write` T1 2.04 µs; T2 3.33; T4 7.25; T8 7.25; T16 6.94 µs, while host
ext4 diff-inode T16 is 2.47 µs and same-inode 6.84 µs. Core lock wait total was
1.7 µs over 1600 ops (Core mutex is not the bottleneck); same-file write is
serialized by backing inode (~19.9 µs T16). There is no 32-thread or p95/p99
data yet, and real parallel-build/agent update frequency is not quantified.
Next: measure 1/2/4/8/16/32 threads (same/diff file/dir, sequential/random/append,
mixed metadata) with p50/p95/p99 plus a parallel cargo/build/install workload,
separate backing-inode vs Core lock vs page-cache costs, and only then consider a
minimal backing split/reservation; no Core mutex rework.
