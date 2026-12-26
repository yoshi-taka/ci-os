# Single-round page-cache bypass experiment

Compares **buffered** `pwritev` against **aligned `O_DIRECT` `pwritev`** from
memory to disposable regular files on Linux, and observes page-cache residency
with `mincore(2)`.

## Run

Requires Linux, a C compiler, and an **empty** scratch directory on local ext4
(no root, no mount options, no `drop_caches`, no block-device access):

```sh
bash experiments/io-round/single/run.sh /path/to/empty/ext4-scratch-dir
```

The script refuses non-Linux hosts and non-empty directories. It compiles into a
temporary build directory outside `DIR`, creates only
`DIR/cache-bypass-<pid>-{buffered,direct}.bin` with
`O_CREAT|O_EXCL|O_NOFOLLOW`, verifies each is a regular file on `DIR`'s device,
and unlinks both files on completion or handled error.

## What is measured

For each mode, on a fresh sparse 64 MiB file (`ftruncate`, then full-block
writes; no preallocation):

- 4096-byte blocks, 32 iovecs per `pwritev` (128 KiB per syscall);
- 4 KiB-aligned source/readback buffers and position-dependent contents;
- write time (syscall completion only, per chunk; buffer fill excluded), then
  `fsync` time; throughput is reported both for write-only and write+fsync;
- `mincore` resident pages over the whole file before writing, after writing and
  after `fsync`;
- full readback comparison (aligned `preadv`, so `O_DIRECT` verification does
  not need to populate the page cache).

Sample output line:

```text
mode=direct file_bytes=67108864 block_bytes=4096 iov_count=32 write_s=... write_mib_s=... fsync_s=... total_mib_s=... cache_before=0/16384 cache_after_write=0/16384 cache_after_fsync=0/16384 verified=yes
```

## Limits and interpretation

- This is **page-cache bypass through a filesystem**, not raw `bio` submission.
  `O_DIRECT` still goes through the VFS: inode lookup, ext4 extent allocation,
  journaling/metadata, block-layer merging and I/O scheduling. It only avoids
  buffering the data pages in the page cache (for aligned full-block writes).
- It does not measure or control raw device queues, bio splitting/merging,
  completion latency, DMA pinning cost, or CPU copies. It also does not prove
  zero-copy: user pages are still pinned/handled by the direct-I/O path.
- `mincore` only reports whether mapped file pages are resident in the page
  cache. It does not report dirty/writeback state, durability, reclaim behavior,
  or storage-device caches. `fsync` is measured separately and executed before
  the final residency sample.
- Throughput includes ext4 allocation and journal overhead and is sensitive to
  storage, mount options, CPU, writeback, and background load. A single run is
  not an A/B result: repeat on independent isolated runners with randomized
  mode order.
- Buffered data is dirty after `pwritev` and remains resident after `fsync`;
  `O_DIRECT` being non-resident only shows this kernel/filesystem did not insert
  data pages into the page cache for this aligned pattern. Filesystems may
  legitimately fall back or use page cache for edge/partial blocks; this test
  deliberately excludes those cases.

## Production prerequisites (for a CI filesystem)

- A VFS adapter/kernel path implementing explicit direct-I/O semantics
  (kernel direct-I/O iterator or equivalent), with alignment/segment validation
  and an explicit error or documented fallback for unsupported writes.
- Correct handling of page pinning, partial/vectored writes, short writes,
  `EINTR`, `ENOSPC`, allocation failure, and concurrent buffered readers/writers.
- Coherence between direct and buffered paths, correct `fsync` durability and
  crash consistency, and preservation of atomicity/partial-write semantics.
- Memory safety: user-buffer validation, no access to block devices, bounded
  in-flight I/O and pinned memory, and backpressure under parallel writers.
- If raw `bio` submission is considered later: exclusive ownership of block
  ranges, its own block mapping/allocation and crash-integrity design, alignment
  and queue limits, and interaction with the block layer and device lifetime.
  Raw bio bypasses the VFS/ext4 overhead above, so this experiment cannot
  establish its safety or end-to-end gain.
