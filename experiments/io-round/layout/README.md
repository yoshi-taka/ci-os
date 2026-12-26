# io-round/layout — page-layout A/B prototype (standalone, no FS changes)

Status: standalone prototype. Everything here lives under
`experiments/io-round/layout/`.

## Question

For 4 KiB page data on an append-only backing store, compare:

1. **Allocation policy**: append physical pages in **write order** (`WO`) vs
   append in **writeback order** (`WB`, dirty pages buffered and flushed in
   ascending logical page order, 256-page / 1 MiB batches).
2. **Representation**: pure **sorted extents** (`E`, 24 B/entry, merged when
   logical+physical contiguous) vs a **conditional 32-bit page table** (`C`,
   4 B/page + modeled 24 B header, selected only when `4*span + 24 < 24*extents`
   and all physical page numbers fit below the `u32::MAX` hole sentinel,
   otherwise extents or automatic demotion/promotion).

2x2 variants: `E-WO`, `E-WB`, `C-WO`, `C-WB`.

## What is measured / verified

- Run: `cargo run --release --offline --manifest-path experiments/io-round/layout/Cargo.toml`
- Workloads (deterministic seeds, 9 randomized-order repetitions, medians):
  - `seq4k_32M`: 8192 sequential 4 KiB page writes (32 MiB).
  - `ooo4k_32M`: 8192 random-order 4 KiB page writes over 32 MiB (linker-like
    out-of-order dirty set).
  - `sparse4k_25pct`: 8192 random 4 KiB pages over a 128 MiB logical span
    (25% density, holes).
  - `small10k`: 10,000 small files (80% 1 page, 20% 4 pages sequential).
- Metadata memory is measured with a counting global allocator (current/peak
  heap bytes, allocations), excluding 8 B/page tag array. Disk bytes =
  physical pages * 4 KiB. Payload bytes are not copied; 8-byte per-page tags
  model data identity so timing isolates Core metadata.
- Correctness: differential test for all 4 variants (4000 random ops with
  writes/overwrites/holes/truncate shrink+extend/flush) checked against a
  reference byte-equivalent page table, plus explicit truncate-then-rewrite
  (old data must not reappear) and sparse hole checks. Also tests near-`u32::MAX`
  physical base: conditional page table declines/demotes to 64-bit extents and
  remains correct. Direct condition checks: 1-page file stays extent; 6 sparse
  pages promote to pt32; near-limit disk demotes to extents.

## Results (local release run on this host, 9 reps, results.txt)

Medians over 9 randomized runs:

| variant | seq ns/op | ooo ns/op | sparse ns/op | small10k ns/op | seq/ooo/sparse meta_cur B | small10k meta_cur B |
|---|---:|---:|---:|---:|---:|---:|
| E-WO | 6.4 | 794.2 | 836.8 | 16.3 | 448 / 196,960 / 196,960 | 1,840,000 |
| E-WB | 25.4 | 766.8 | 821.6 | 26.8 | 448 / 196,960 / 196,960 | 1,840,000 |
| C-WO | 7.2 | 41.2 | 361.1 | 16.3 | 448 / 65,848 / 131,392 | 1,840,000 |
| C-WB | 27.9 | 90.2 | 406.5 | 27.8 | 448 / 65,848 / 131,392 | 1,840,000 |

All runs verified `ok`; all correctness differential and condition checks PASS.

Separated effects (median ns/op, % vs E-WO):

- **Allocation policy alone (E-WO -> E-WB)**: ooo -3.4%, sparse -1.8% (256-page
  sorted writeback batches rarely coalesce random pages across batches), seq
  +295% and small10k +64% (BTreeMap dirty buffering + flush overhead modeled;
  production page cache already tracks dirty pages, so this cost is partly an
  existing-state assumption). Peak metadata rises (e.g. seq 448 B -> 8,736 B
  due to dirty map). Writeback-order only wins if dirty batches contain dense
  logical runs (full-file sorted flush is not modeled here).
- **Representation alone (E-WO -> C-WO)**: ooo **-94.8%** (794 -> 41 ns/op,
  meta 196,960 -> 65,848 B, 3 promotions / 2 demotions), sparse **-56.8%**
  (837 -> 361 ns/op, meta 196,960 -> 131,392 B), seq +11.7% (6.4 -> 7.2 ns/op,
  no promotion, metadata unchanged), small10k unchanged (16.3 ns/op, no
  promotion, metadata unchanged; condition correctly keeps extents). Peak
  memory during promotion is higher (temporary conversion copy; e.g. 131,032 B
  for ooo) — next candidate should build in place or bound conversion.
- **Combined (E-WO -> C-WB)**: ooo -88.6%, sparse -51.4%, seq/small slip due to
  writeback buffering overhead. No benefit from WB on top of C for random OOO;
  C-WO leads on fragmented files, E-WO leads on sequential files, and
  both have the same rounded small-file median.

Rejected / caution:
- Sorted extent insertion for 8192 random extents is O(n*memmove), dominating
  E-WO/E-WB OOO/sparse time; C avoids both insertion shifts and 24 B/extent
  footprint for fragmented/sparse files.
- Promotion/demotion thrash observed on C-WO OOO (3/2 conversions) because the
  condition uses actual Vec capacity (doubling). Capacity-aware hysteresis can
  remove this state/alloc/copy cost.
- Page table only covers < 2^32 physical pages; out-of-range disks stay on
  extents (verified via high physical base tests).
- `results.txt` is one host/run; absolute ns/op and small deltas (seq, small10k)
  are microbenchmark-scale and host sensitive. No PMU counts were collected.

## Files

- `Cargo.toml`, `src/main.rs`, `results.txt`, `README.md`
- Build output in `target/` is disposable (`cargo clean` or delete; not tracked).
