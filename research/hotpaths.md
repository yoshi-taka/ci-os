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
