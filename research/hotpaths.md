# Hot-path research (baseline `v0.1.0-rc2`, product code `86a0bc8`)

Scope is persisted in `REQUIREMENTS.md` §13 and `AGENTS.md`. The RC tag is
unchanged; candidates are evaluated on the research branch and are promoted only
after real-workload A/B and regression checks.

## Round 1 (2026-12-22): fused Core metadata hot paths

### Deleted work

The VFS Adapter previously performed multiple sequential Core calls on the same
node and re-probed the directory table on create:

- `tmpdskfs_ns_lookup_iget`: `ns.lookup` + `ns.stat` + `ns.aux` + `ns.open`
  performed one directory probe and three Node-store accesses.
- `tmpdskfs_ns_iget`: `stat` + `aux` + `open` performed three Node-store accesses.
- `tmpdskfs_ns_lookup_or_create_file` existing path: `lookup` + `stat` + `aux` +
  `open` = one directory probe + three Node accesses. Missing path:
  `lookup` (miss) + `create` (duplicate `find_with_hash` + `child_insert`) =
  two hash computations / three table probes.
- `tmpdskfs_write_commit`: `ns.stat` followed by `ns.set_size` = two Node accesses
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

Benchmark: `experiments/rust-fs/crates/tmpdskfs-engine-kernel/examples/ns_hotpaths.rs`,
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

Real cargo `strace -c -w` run `50880945952` (tmpdskfs, clean/incremental/test)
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

Existing baseline data (`results/fs-body/par.csv`, `host-inode.csv`): tmpdskfs
`diff_inode_write` T1 2.04 µs; T2 3.33; T4 7.25; T8 7.25; T16 6.94 µs, while host
ext4 diff-inode T16 is 2.47 µs and same-inode 6.84 µs. Core lock wait total was
1.7 µs over 1600 ops (Core mutex is not the bottleneck); same-file write is
serialized by backing inode (~19.9 µs T16). There is no 32-thread or p95/p99
data yet, and real parallel-build/agent update frequency is not quantified.
Next: measure 1/2/4/8/16/32 threads (same/diff file/dir, sequential/random/append,
mixed metadata) with p50/p95/p99 plus a parallel cargo/build/install workload,
separate backing-inode vs Core lock vs page-cache costs, and only then consider a
minimal backing split/reservation; no Core mutex rework.

## Round 3 (2026-12-22): extent creation trace, exception representations, direct sparse linear mapping, parallel tails

Scope unchanged: baseline `v0.1.0-rc2` / product code `86a0bc8` stays frozen.
Raw artifacts are in `results/hotpath/`; workflow run IDs are recorded below.

### 1. Why real linker outputs generate thousands of extents

Evaluation-only build (`make ... EXTENT_TRACE=1`, compiles out in the normal
module; FileData stays 40 B). `extent-trace.yml` runs a clean Cargo build and
`cargo test --no-run` for ripgrep pinned at commit `3e85c6c` inside tmpdskfs on
x86_64 and arm64. Trace resets after source copy, so only writes after reset
are counted. Raw: `results/hotpath/extent-trace-baseline-{arm64,x86_64}.txt`.

| metric (baseline `86a0bc8`, build / test) | arm64 | x86_64 |
|---|---:|---:|
| traced files | 1,449 / 388 | 1,452 / 402 |
| write events | 51,028 / 35,726 | 5,408 / 16,750 |
| write bytes | 400.7 / 171.8 MB | 284.2 / 148.1 MB |
| overwrite bytes | 1,120 / 128 | 1,152 / 128 |
| files pre-sized by ftruncate before first write | 0 | 15 (120.9 MB pre-truncate sum) |
| total extents (all traced files) | 36,401 / 31,076 | 3,932 / 1,335 |
| max extents in one file | 18,954 / 13,480 | 298 / 246 |
| physical discontinuities (`prev.end == next.foff` but doff gap) | 34,824 / 30,639 | 2,450 / 923 |
| logical discontinuities (foff gaps) | 128 / 49 | 30 / 10 |
| interleave events / intervening allocations (top file) | 0 / 0 | 53 / 627 |

arm64 top file `target/debug/build/ripgrep/.../out/rg`: 52.14 MB final size,
18,954 extents, 25,400 writes, 0 overwrite bytes, 18,943 physical-gap merges,
10 logical gaps, 0 interleave allocations. Write sizes were dominated by
small writes: 17,518 events <= 4 KiB, 14,238 <= 64 B, 7,691 <= 256 B; only 55
> 16 MiB. Offset classes were: offset 0 = 1,666, append (`pos == max_end`) =
7,356, rewrite inside already-extended file = 42,123, forward gap = 216.
Thus 99.6% of final merge failures were not holes/sparse files: the linker
wrote logical pieces out of order (or page-alignment padding separated
allocations), while `dense_alloc` placed them in write-allocation order.
Unlinking the pre-size hypothesis: arm64 had **zero** ftruncate-before-write
files; x86_64 had 15 pre-sized files (mmap/work-output pattern), but the
dominant fragmentation there was also multi-write allocation/discontinuity
(298 extents on one incremental file; 2,450 physical vs 30 logical gaps).
Therefore a ftruncate-only direct map was rejected as insufficient.

### 2. Extent representation comparison (1 / 2 / 8 / 100 / 1k / 25k / 100k)

`extent-variants.rs` implements identical overwrite/split/merge semantics for:
`array` (current dense sorted Vec), `sparse` (dense Vec + 32-entry sparse
first-offset index), and independent sorted chunks (`chunked16/32/64`, split
at half, directory of chunk pointers). `extent_variants check` performs 8,000
randomized differential operations against `ExtentMap` before every run.
Benchmark is randomized order x 2 reps for n <= 1,000 and 1 rep for
n = 25k/100k; moved bytes count actual shifts/splits/index writes, allocations
count map growth/chunk allocations (userspace Box model; shared-arena kernel
allocations are not identical). Arm64 PMU is setup-subtracted; x86 PMU is
unavailable and reported blank. Raw:
`results/hotpath/extent-variants-{arm64,x86_64}.csv`, run `50885880080`.

arm64 ns/op (all 7 sizes; full 5 variants and instructions/cycles in CSV):

| n | lookup array / sparse / c16 / c32 / c64 | insert_random array / sparse / c32 | overwrite array / sparse / c32 | truncate array / sparse / c32 |
|---:|---|---|---|---|
| 1 | 2.1 / 3.2 / 2.6 / 2.6 / 2.7 | 182 / 364 / 1552 | 7.3 / 13.7 / 23.9 | 1.8 / 1.6 / 3.1 |
| 2 | 6.1 / 8.7 / 8.0 / 7.9 / 7.8 | 107 / 199 / 659 | 15.4 / 21.7 / 22.8 | 1.8 / 1.6 / 3.2 |
| 8 | 13.6 / 17.6 / 16.7 / 16.7 / 16.9 | 88 / 139 / 238 | 28.8 / 35.0 / 37.4 | 3.1 / 2.4 / 4.3 |
| 100 | 30.7 / 34.8 / 33.4 / 32.4 / 32.7 | 94 / 106 / 96 | 74.7 / 90.6 / 86.5 | 7.2 / 5.1 / 6.9 |
| 1,000 | 44.3 / 41.3 / 48.3 / 47.4 / 47.5 | 185 / 200 / 117 | 334 / 373 / 131 | 11.2 / 6.9 / 6.9 |
| 25,000 | 70.6 / 60.5 / 77.3 / 76.4 / 76.3 | 2,276 / 2,415 / 180 | 8,883 / 9,431 / 205 | 17.9 / 11.6 / 7.0 |
| 100,000 | 87.2 / 72.3 / 98.8 / 94.7 / 92.4 | 9,138 / 9,694 / 218 | 37,097 / 39,683 / 250 | 20.1 / 13.8 / 7.2 |

Key 100k arm64 deltas (array -> chunked32): insert_random moved bytes
59.8 GB -> 70.1 MB (854x less), instructions/op 85,072 -> 1,189 (71.5x),
cycles/op 29,266 -> 754; overwrite moved 239.9 GB -> 87.9 MB (2,730x),
instructions 319,705 -> 1,331, cycles 118,586 -> 799; truncate memory
2.40 MB -> 1.25 MB after truncation. Costs: lookup is 8-14% slower than array
at 25k/100k (94.7 vs 87.2 ns at 100k; instructions similar 241 vs 243, cycles
303 vs 278); random-build memory is ~1.3-1.5x (3.54 MB vs 2.40 MB at 100k),
and userspace allocations are 4,484 vs 1. At 1/2/8 extents chunked costs
424-1,576 B and 2-100k allocations (including overwrite chunk churn at n=1),
so it must remain an exception-only path; normal 0/1 files stay inline.
`chunked16` trades slightly more allocations/memory for similar latency;
`chunked64` has more moved bytes per split. Sparse index improves arm64 lookup
by 14-18% (60.5 vs 70.6 ns at 25k; 72.3 vs 87.2 at 100k; 217 vs 243 instr),
but adds 1-2% memory, extra index state, and is 3-7% slower for overwrite with
slightly more moved bytes; rejected as a standalone representation. x86 shows
the same shape (25k insert 2,540 ns array vs 204 ns chunked32, overwrite
82,769 vs 237 ns; lookup 83.9 vs 86.8 ns).

**Decision:** keep inline 0/1 fast path unchanged. The dense array remains the
baseline for now; chunked32 is the best exception candidate if a future
workload still creates many extents, but after direct mapping below, the real
linker trace has max 48 extents (arm) / 9 (x86), so adding chunk metadata now
would add state/memory without real-workload value. Rejected for production
this round; benchmark and differential check retained as a research harness.

### 3. Sparse linear direct mapping for multi-write files (candidate)

Implemented on the research branch (not promoted; baseline RC unchanged):
for a non-clone file that already has >= 4 KiB mapped, a write into an
uncovered gap maps the gap linearly to a freshly reserved page-aligned sparse
backing span (`base + (foff - start)`). Reservation grows geometrically from
4 KiB up to 16 MiB, is capped at the next existing extent, and maps holes in
the logical range without touching backing blocks. Small files (< 4 KiB
mapped) continue through dense pack allocation; clone, base-limit failure and
allocation failure fall back to the old extent path. Truncate trims the
reserved extent so regrow cannot resurrect old bytes. `Extent`/`FileData`
layout is unchanged (24 B / 40 B, no new per-file state), `direct_reserve`
only advances the existing `data_next` cursor. The C write path updates the
namespace size via `tmpdskfs_write_set_size` when a direct-mapped write extends
i_size without a normal extent commit. A direct-mmap dirty-folio coherence
bug was exposed on x86_64 (`ld.so` assertion on a freshly built binary); the
fix makes direct faults fall back to `filemap_fault` while the inode has dirty
or writeback folios, and a new mmap coherence regression test covers it.

Trace after candidate (`extent-trace.yml` run `50888201466`, final 4 KiB
mapped threshold rule; raw `results/hotpath/extent-trace-direct-{arm64,x86_64}.txt`):

| metric | arm64 build / test | x86_64 build / test |
|---|---:|---:|
| total extents | 2,253 / 658 (from 36,401 / 31,076) | 1,745 / 455 (from 3,932 / 1,335) |
| max extents/file | 48 / 55 (from 18,954 / 13,480) | 9 / 8 (from 298 / 246) |
| physical-gap pairs | 781 / 262 (from 34,824 / 30,639) | 263 / 52 (from 2,450 / 923) |
| logical-gap pairs | 23 / 8 (from 128 / 49) | 30 / 12 (from 30 / 10) |
| virtual mapped bytes | 646.7 MB / 242.4 MB | 501.3 MB / 137.3 MB |
| trace wall build/test | 6.68 s / 4.00 s (baseline trace 12.23 / 6.85) | 10.71 s / 4.57 s (baseline 11.85 / 6.37) |

Virtual extent bytes grew (sparse reservations cover holes; +~60% in build),
but disk `st_blocks`/image allocation was unchanged in the disk suite below;
DRAM metadata did not grow and extent count fell by 16-19x in total / 395x in
the worst file. Trace wall numbers are single-run and include runner noise;
they identify work deleted, not an adoption wall claim.

### 4. Direct candidate A/B against RC baseline (`86a0bc8`), ext4 and tmpfs

`extent-direct-eval.yml` run `50888191234` (x86_64 and arm64, same runner,
randomized filesystem order, 2 reps; raw `results/hotpath/extent-direct-*`).
Micro 4 KiB/10k (median ns/op, candidate/baseline): x86 create 0.956, stat
0.985, open 0.995, read 0.982, read_path 0.979, write 0.919, readdir 0.975,
rename 0.947, unlink 1.002; arm create 0.966, stat 0.971, open 0.983, read
0.948, read_path 0.977, write 0.970, readdir 1.017, rename 1.017, unlink
0.983. Size cells were mostly within noise (x86 1 MiB create/write 1.05/1.05
and arm 16 MiB create/write 1.027/1.045 are the largest regressions; 64 B/4
KiB were ~1.0). Concurrent micro cells were noisy in both directions (T4
write 1.28x on both runners; T16 write 0.66x arm/0.97x x86); the direct path
is not exercised by these single-write 4 KiB fixtures, so this is
unexplained variance and a promotion blocker until repeated. Disk suite was
unchanged: small64 image 3,203,072 B, small4k 81,920,000 B, large64m
67,108,864 B on both candidate/baseline, create/unlink ms within noise.
Real workloads (2 reps median elapsed s candidate vs baseline): arm npm
1.245 vs 1.270, pnpm 0.150 vs 0.145, cargo 18.79 vs 19.16; x86 npm 0.870 vs
0.895, pnpm 0.130 vs 0.130, cargo 13.56 vs 13.59; all within a few percent
and generally at or better than ext4/tmpfs (ext4 cargo arm 19.50, tmpfs 18.23;
x86 14.00 / 13.33). One arm cargo rep peaked at 1.655 GB vs baseline 1.600 GB
(one rep; x86 was lower, 1.19 vs 1.25 GB), so total memory needs more reps.
**Verdict:** the mechanism deletes substantial extent work with no measured
disk/real-workload regression, but it is not promoted to the RC yet: the
research branch also carries the rejected fused candidate, micro noise/size
regressions need a clean baseline extraction and repeat, and total-memory
peaks need confirmation.

### 5. Parallel write at 1..32 threads, p50/p95/p99, real build / Agent edits

`parallel-write-eval.yml` run `50888944709` (x86_64/arm64, 2 reps,
randomized order; raw `results/hotpath/parallel-*`). Host same-inode vs
different inode pwrite (isolating single backing inode, 64 KiB):
arm64 T16/T32 same mean 9.0/10.1 us, p95 ~9.6 us, p99 34.6/32.4 us vs diff
inode mean 2.49/2.51 us, p95 ~2.47 us, p99 5.8/6.3 us; x86 T16/T32 same mean
10.1/11.3 us, p95 10.1/10.6 us, p99 38.3/34.7 us vs diff mean 3.67/3.60 us,
p95 4.07/4.11 us, p99 8.5/8.3 us. The host inode lock is real and tail-heavy.
tmpdskfs `diff_inode_write` T32 (mean/p95/p99): arm 10,974/9,780/14,516 ns vs
ext4 3,181/2,488/7,272 and tmpfs 3,659/3,416/7,708; x86 12,413/11,351/25,212
vs ext4 3,977/4,238/8,802 and tmpfs 7,643/7,865/12,724. Core lock wait total
in these runs was <= 6.6 us over 3,200 ops (e.g. arm same_file_write T16
1,000 ns total, diff_inode_write T32 588 ns), so the Core mutex is not the
bottleneck; append and mixed metadata cells have much larger p99 tails on
tmpdskfs (both baseline and candidate) than ext4/tmpfs, but this is single
backing growth behavior and does not by itself justify sharding.
Real workloads (median elapsed s, 2 reps): Cargo build -j1 -> -j4 scales
arm tmpdskfs 27.32 -> 9.65 (baseline 27.75 -> 9.78; ext4 27.15 -> 9.49; tmpfs
27.12 -> 9.55) and x86 tmpdskfs 25.04 -> 11.62 (baseline 25.18 -> 11.63; ext4
24.96 -> 11.59; tmpfs 24.86 -> 11.57). Parallel Agent edits (1 -> 8 processes)
arm tmpdskfs 0.081 -> 0.041 s (baseline 0.080 -> 0.040; tmpfs 0.076 -> 0.037;
ext4 0.188 -> 0.084), x86 tmpdskfs 0.157 -> 0.074 (baseline 0.155 -> 0.074;
tmpfs 0.164 -> 0.075; ext4 0.361 -> 0.155). tmpdskfs is within ~1-2% of
ext4/tmpfs on parallel Cargo and comparable on Agent edits; backing-inode
contention does not dominate real parallel wall time. **Decision:** do not add
backing sharding or range reservation; it would add management state, fsync
and space complexity without measured real-workload value. Core mutex left
unchanged.

### 6. Lookup locality and fused cleanup decision

Child-only `lookup` already avoids Node fetch; local arm64 `ns_ws ino` vs
`lookup_open` (300k ops, random, 10-byte names; `results/hotpath/local-locality-ino.txt`):
n=64 43.0 vs 91.3 ns, n=8k 41.7 vs 70.2, n=128k 36.8 vs 62.7, n=1M 69.0 vs
131.7 ns. Node fetch is a large share of stat/open lookup, but it cannot be
deleted: stat/iget require Node fields, hard links share one Node across
Child entries, and merging FileData into Node would add 40 B to every node
including dirs/symlinks and create duplicate/stale lifecycle state. Child-only
operations already stop at Child. Directory-local layout and Node/FileData
merging would add state or large layout changes without measured L2/LLC
evidence; PMU for L2/LLC/TLB remains unavailable on the runners and is not
guessed. VFS metadata ceiling remains ~3.1% (stat) / ~0.3-0.5% traced time;
no further VFS metadata digging.

Fused candidate review: old `stat` (immutable read, no open), `lookup`
(ino-only), `create` (duplicate -> Exists), `set_size` (exact set) all have
different semantics required by FUSE/tests/adapters, so the four fused APIs
cannot replace them. Factoring the two open helpers would save only a few
lines; the candidate would still add ~65+ Core lines and four public methods
with no workload win. **Rejected; baseline RC stays unchanged.**

### 7. Workflow commands and rejected designs

Added/updated and run:
`gh workflow run extent-trace.yml --ref instant-clone-kernel` (`50888201466`),
`gh workflow run extent-eval.yml --ref instant-clone-kernel` (`50885880080`),
`gh workflow run extent-direct-eval.yml --ref instant-clone-kernel`
(`50888191234`), `gh workflow run parallel-write-eval.yml --ref
instant-clone-kernel` (`50888944709`), `gh workflow run vfs-probe.yml --ref
instant-clone-kernel` (`50888196013`, both arch success including pre-sized
sparse, mmap dirty coherence, ENOSPC and COW tests).

Rejected: ftruncate-only direct map (wrong cause; arm had 0 pre-sized
files); production chunked split map this round (memory/alloc/lookup cost, no
remaining real-workload extents after direct); standalone sparse index;
backing sharding/range reservation (no real-workload wall gap); fused API
cleanup (cannot delete old semantics without net code growth); Node+FileData
merge / duplicated locality cache (duplicate state, no L2/LLC measurements).
Out-of-scope areas (Action, Workspace, CAS, Lazy Restore, GC, generations,
custom caches, Windows/macOS adapters, generic FS) were not touched.

## Round 4 (2026-12-22): clean-baseline final A/B, direct mapping adoption, locality check

Branch `extent-direct-clean` starts at product baseline `86a0bc8` and contains
only the sparse linear direct mapping (plus evaluation-only trace/benchmark
harnesses). Fused, chunked32, sparse index, Node/FileData merge and backing
sharding are absent from the product diff. `vfs-probe` run `50894668091`
passed on x86_64 and arm64 with the new sparse/offset/interleaved tests;
`direct-final-eval` run `50894662573` passed all jobs; baseline trace modules
used the same source with `EXTENT_DIRECT=0`. Raw data:
`results/hotpath/direct-final-*`, `results/hotpath/namespace-fingerprint-*`.

### 1. Clean trace A/B (2 randomized reps, medians)

ripgrep pinned `3e85c6c`, clean Cargo build and `cargo test --no-run` inside
tmpdskfs. Metadata memory is the module's live chunk bytes (`ctx_size` stayed
5,136 B on both).

| metric (build / test) | arm64 base -> direct | x86_64 base -> direct |
|---|---|---|
| total extents | 35,528 -> 2,263 / 25,621 -> 654 | 3,956 -> 1,791 / 1,274 -> 457 |
| max extents/file | 18,960 -> 48 / 10,676 -> 55 | 298 -> 9 / 246 -> 9 |
| files with >1 extent | 188 / 186 of 1,449 | 185 / 177 of 1,452 |
| extent inserts | 48,408 -> 2,490 / 34,706 -> 726 | 33,584 -> 2,116 / 22,426 -> 564 |
| extent removes | 12,652 -> 5 / 9,012 -> 1 | 29,399 -> 93 / 21,078 -> 34 |
| moved bytes (extent map) | 2.63 GB -> 114.6 KB / 922 MB -> 54 KB | 2.76 MB -> 10.4 KB / 1.99 MB -> 3.8 KB |
| live metadata chunk bytes | 2.95 MB -> 0.88 MB / 3.24 MB -> 1.01 MB | 940 KB -> 858 KB / 1.09 MB -> 0.98 MB |
| logical bytes after phase | 459.42 MB -> 459.43 MB / 631.37 MB -> 631.38 MB | 464.71 MB -> 464.73 MB / 637.27 MB -> 637.29 MB |
| backing apparent bytes | 4 GiB -> 4 GiB | 4 GiB -> 4 GiB |
| backing allocated bytes | 506.4 MB -> 499.6 MB / 696.1 MB -> 684.7 MB | 509.5 MB -> 505.6 MB / 696.5 MB -> 690.8 MB |
| physical write bytes (diskstats) | 503.9 MB -> 497.2 MB / 190.1 MB -> 185.4 MB | 702.0 MB -> 713.6 MB / 237.8 MB -> 288.4 MB (noisy runner I/O) |
| trace wall build / test | 9.82 -> 9.70 s / 6.28 -> 6.23 s | 8.07 -> 8.75 s (one 9.9 s outlier) / 4.06 -> 4.20 s |

Direct mapping removed 95% of extent inserts and >99.99% of moved bytes on
arm64 (84-99.9% x86), cut metadata chunk memory by 70% arm64 / 9% x86, kept
logical file size and backing apparent size unchanged, and reduced actual
backing allocation 0.8-1.5% (the traced single build's diskstats count is
noisy; the controlled disk suite below is the physical-allocation authority:
small64 3,203,072 B both, small4k 81,920,000 B both, large64m 67,108,864 B
both). Trace wall is neutral/noisy; real workloads below are the wall check.

### 2. Micro, mmap, memory limits and real workloads

`direct-final-eval` `50894662573`, x86_64/arm64 same-runner randomized reps=2.

- **Micro ops (direct/base median)**: arm create 0.945, stat 0.961, open
  0.978, read 0.955, read_path 0.987, write 0.975, readdir 0.997, rename
  1.001, unlink 0.984; x86 create 0.989, stat 1.016, open 1.049, read 1.014,
  read_path 1.038, write 0.993, readdir 1.031, rename 1.027, unlink 1.037.
  Size cells were mostly within ±5% (arm 16MiB read 0.98; x86 4KiB write
  0.99; all errors 0). No systematic regression; x86 open/read_path are the
  largest ~4-5% cells and are within the run-to-run noise seen in earlier A/B.
- **mmap (ns/page, direct/base)**: arm cold 386.1 -> 346.9, warm 327.2 ->
  362.5, write 10,286 -> 8,380 (-19%); x86 cold 148.5 -> 155.7, warm 145.5
  -> 148.5, write 6,349 -> 4,939 (-22%). Writable mmap writeback improved
  consistently; read faults are mixed/noise.
- **128/256/512 MiB limits (2/2 successful on both arch)**: all tmpdskfs cells
  completed without OOM (ext4/tmpfs comparison recorded in raw CSV; tmpfs
  128M OOMs as expected). Tight-limit elapsed had slow outliers (arm 128M
  direct 2.29/1.36 s vs base 1.29/1.39; arm 256M 2.58/1.21 vs 1.12/0.98; x86
  128M 2.69/1.68 vs 1.83/1.58), but the single-write 4 KiB fixture does not
  exercise direct spans after the empty-map early return; no metadata memory
  increase and all cells completed. The earlier candidate without that early
  return had one arm 128M OOM; moving the small-map early return fixed it.
- **Real workloads (median elapsed s, base -> direct)**: arm npm 1.225 ->
  1.240, pnpm 0.150 -> 0.150, cargo 19.225 -> 18.550 (-3.5%); x86 npm 0.885
  -> 0.880, pnpm 0.130 -> 0.130, cargo 13.785 -> 13.830 (+0.3%). tmpdskfs
  remains at or better than ext4/tmpfs within noise (arm ext4 npm 1.535 /
  cargo 19.595, tmpfs 1.210 / 18.375; x86 ext4 0.970 / 13.865, tmpfs 0.870 /
  13.375).
- **Agent workloads (median seconds)**: arm read 0.0222 -> 0.0223, edit p1
  0.0804 -> 0.0813, parallel p8 0.0442 -> 0.0457; x86 read 0.0138 -> 0.0136,
  p1 0.0493 -> 0.0487, p8 0.0334 -> 0.0342. tmpdskfs matches tmpfs and is
  substantially faster than ext4 for edit p1/p8 (arm ext4 0.185/0.096 s; x86
  0.091/0.058 s).

**Adoption:** direct mapping is adopted for the clean research branch/RC
candidate. The mechanism has no new persistent fields or locks (Node 40 B,
Child 16 B, FileData 40 B, Extent 24 B unchanged), removes large extent/move/
metadata work, preserves disk allocation and tight-memory completion, and
does not regress real workloads. `v0.1.0-rc2` remains the historical baseline;
`v0.1.0-rc3` marks this clean adoption.

### 3. Further extent-map omission

After direct mapping, 86-87% of traced files have one extent and >99% of
mapped files have <=8. The current inline representation already stores one
extent in FileData without arena allocation; removing the generic map would
require a new exception table/flag to hold the remaining 12-13% multi-extent
files, adding lookup/management state while saving at most the compact
metadata header on normal files. This is more state/management than the
current direct map and is **not adopted**. Re-open only if a future workload
creates many multi-extent files after direct mapping (current max 48/9).

### 4. Locality: long-name fingerprint reference deletion

A minimal reference-deletion candidate stored a 32-bit hash fingerprint in
the four already-unused bytes of `Child.name[4..8]` for long names (Child
stays 16 B, no extra memory) so collision probes reject mismatches before
touching NameArena. `namespace-fingerprint-eval` run `50895628063` on real
npm/pnpm/cargo name distributions (10k/100k/1M entries, random/sequential/
local/ino, 2 arch; raw `results/hotpath/namespace-fingerprint-*.csv`) showed
no reproducible gain: arm64 cargo random 572 -> 549 ns, npm random 393 -> 478
ns, pnpm 100k 422 -> 381 ns; x86 mixed signs; instructions/op changed by
~0-1% and memory was byte-identical. Fingerprint checking adds work on every
long-name compare and saves an arena dereference only on rare mismatch
probes, so it was **rejected** (no code change to baseline layout). Child-only
lookup remains ~half of full lookup+stat; Node fetch cannot be deleted for
stat/open, and directory-local Node duplication would add state/duplication
without measured L2/LLC evidence. No Node/FileData or directory-layout change
was adopted.

### 5. Completion

Extent management research: direct mapping adopted; residual exception map
cost and further map omission do not justify added state. Parallel-write
research: single backing inode contention is real in host microbenchmarks but
does not dominate real parallel builds/Agent edits (tmpdskfs within 1-2% of
ext4/tmpfs), so sharding/range reservation remains rejected. Locality:
fingerprint/no-duplication candidates rejected; existing layout retained.
No new stateful mechanism or out-of-scope feature was added.
