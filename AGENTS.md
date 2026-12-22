# Project Research and Design Rules

This repository develops a CI / Coding Agent filesystem: minimal, fast, low-memory,
disk-backed. Do not compete with general-purpose filesystems; beat existing FS by
doing less unnecessary work.

## Baseline and research scope

- Freeze the current release candidate (`v0.1.0-rc3`, sparse linear direct
  mapping; historical `v0.1.0-rc2` product code `86a0bc8`) as the baseline.
  Research and improve only these three areas:
  1. L1/L2 locality and instruction-count reduction
  2. Extent-management minimization
  3. Removal of unnecessary serialization in parallel writes
- Do not optimize existing code for its own sake. Designs without the existing
  structure are valid comparison targets.
- Do not stop at listing candidates or writing documents. Implement, verify, and
  compare promising candidates with independent A/B runs.

## Mandatory design principles (priority order)

1. Delete work.
2. Delete state.
3. Remove shared state.
4. Remove indirection.
5. Batch individual work.
6. Improve memory layout.
7. Speed up the remaining work with SIMD or similar.

Do not treat locks, inodes, extents, hash tables, or allocators as inherently
necessary. Keep the Core Engine OS/CPU independent; isolate Linux-specific work in
the VFS Adapter. Preserve: disk-backed data, dense small-file layout, low DRAM use,
bump allocation plus bulk reclaim, preferably a single data owner, fast
Allocate/Clear, minimal VFS compatibility, and x86_64/arm64 correctness.

## Measurement and reporting rules

- Separate Core Engine and VFS paths for lookup/create/stat/read/write/rename/
  unlink/readdir. Measure cycles/op, instructions/op, L1D/L2/LLC/TLB misses/op,
  memory references, dependent-load depth, cache-line-straddling accesses, branches/
  misses, allocations, and metadata bytes actually referenced. Never report guessed
  PMU values when PMU is unavailable. Prefer misses/op and elapsed time over miss %.
- Classify every Node/Child/FileData/NameArena/Extent field as necessary for all
  operations, operation-specific, cheaply derivable, VFS-compatibility-only,
  checkpoint-only, or duplicate/unnecessary. Consider deleting information before
  compressing it.
- Compare layouts on real npm/pnpm/cargo name distributions and 10k/100k/1M/10M
  entries, skewed directory sizes, sequential/random/Zipf access, and churn. Measure
  L1/L2 working-set boundaries and degradation curves, not just struct sizes.
- Treat SIMD as a means, not a goal: compare against a scalar minimal implementation
  without adding unnecessary kernel SIMD state saving.
- For extents, distinguish empty, single-contiguous, append, few-discontiguous,
  sparse, massive out-of-order, truncate/overwrite, clone COW. Reduce extent creation
  before optimizing lookup. Benchmark 1/2/8/100/1k/25k/100k extents (including the
  25,400-extent arm64 linker case) for lookup/insert/overwrite/truncate: time,
  instructions, moved bytes, memory. Do not start with a B-tree, complex range tree,
  or generic extent allocator; keep complex-file handling as an exception path.
- For parallel writes, first separate Core shared state, allocation/extent commit,
  VFS Adapter, backing-inode contention, host page cache/writeback, and physical
  disk/IOPS. Do not add lock-free/fine-grained Core locking or revive multi4/CPU-shard
  backing without real CI/Agent evidence. Preserve atomicity, partial write, ENOSPC,
  allocation failure, and COW correctness. Evaluate 1/2/4/8/16/32 threads, same/diff
  files/dirs, sequential/random/append/mixed metadata, throughput, p50/p95/p99,
  CPU, lock wait, misses, disk I/O, memory, scaling efficiency, and real parallel
  builds/package installs/agent edits.
- A/B each change independently against current RC, improved tmpdskfs, ext4, and tmpfs
  in the same runner with randomized order and repetitions. Reproduce important
  changes on multiple independent runners. Never regress small-file disk efficiency,
  low-memory completion, normal I/O, integrity, initialization/destruction, or total
  memory. Reject complexity without clear workload value.
- Each round reports deleted work/state/fields/memory refs/instructions/locks/copies/
  allocations, memory/disk deltas, real-workload gains, and rejected designs.

## Out of scope

Do not start: additional GitHub Action optimization, Workspace-management features,
CAS, Lazy Restore, GC, generation/history management, new proprietary caches,
Windows/macOS Adapter, or general-purpose FS features.

The full Japanese specification and acceptance conditions are persisted in
`REQUIREMENTS.md` §13.
