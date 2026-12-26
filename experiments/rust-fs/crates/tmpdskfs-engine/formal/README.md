# Formal checks

Run with `bash formal/check.sh` (Z3) and
`TLA2TOOLS=/path/to/tla2tools.jar bash formal/tla/run.sh` (TLC). CI runs
both in `.github/workflows/rust-engine.yml`.

## Models and what they check

- `extent_lemmas.smt2` — 8 QF_LIA lemmas for extent split/merge/truncate/punch
  arithmetic: no overflow, tail data-offset continuity, total length preserved.
- `backing_contract.smt2` — two backend kinds (regular file, raw block device)
  and two mapping selectors (`file_inode(f)->i_mapping`, `f->f_mapping`).
  Proves that `f->f_mapping` always reaches the active mapping with
  `read_folio` / `writepages` / `dirty_folio`. `backing_old_counterexample.smt2`
  must be `sat`: selector 0 on a block device reaches an empty-Aops mapping
  (the 2026-12-26 mmap Oops). `check.sh` also runs a source guard on
  `vfs_probe_main.c` so backing page-cache accesses cannot regress to
  `file_inode(...)->i_mapping`.
- `tla/Extent.tla` — exhaustive TLC model of insert, truncate and punch with a
  byte-level mapping abstraction and allocation-failure modes. `FailMode="old"`
  (allocate split tail after trimming) must violate `ModelOK`; `"new"` must pass.
- `tla/Alloc.tla` — exhaustive TLC model of the `SharedExtents` order-class
  free-list allocator (exact power-of-two blocks, pop/push per order, bump only
  when the class is empty). Invariants: no slot is covered by two live
  allocations, live count matches, all live/free ranges stay below the bump,
  every free-list chain is duplicate-free and matches the free set, and free
  ranges never overlap live or each other. `Mode="dup"` forgets to advance the
  head and must violate `NoDouble`.

## Scope and limits

The SMT/TLA results are within the modeled domains and small constants
(`MaxOff=4`, `MaxOrder=1`, `MaxSlots=4`); they are not proofs of the Rust/C
implementation. Correspondence with code is through the differential/property
tests (`extent_model.rs`, `namespace_props.rs`, `vfs_probe/run.sh`) and the
source guard above. The C kernel adapter is not model-checked end to end;
kernel VFS interactions remain covered by the vfs-probe and KASAN/lockdep runs.
