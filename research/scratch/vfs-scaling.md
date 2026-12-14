# VFS and filesystem metadata scalability: primary-source notes

Prepared 2026-12-15 for the ci-os project. Scope: where the Linux metadata path
serializes, what the literature actually measured, and which parts matter for a
CI / coding-agent filesystem (many small files, parallel workspaces, one shared
superblock, ephemeral data).

This file only records research. It does not change DESIGN.md or any other file.

## Evidence labels

| Label | Meaning |
|---|---|
| `[M]` | Measured in a peer-reviewed paper or in a source with a described method and numbers |
| `[A]` | Author/developer-measured: patch-series or mailing-list benchmark, method usually described, not peer reviewed |
| `[C]` | Claim or design goal, not independently measured |
| `[F]` | Fact from a primary source: kernel source/docs (checked in this session against `torvalds/linux` master) or a paper's own description of its mechanism; never a performance number |
| `[O]` | Our own measurement, from `BENCHMARKS.md` in this repo |
| `[D]` | Derived arithmetic from a measured number |
| `[H]` | My inference or hypothesis for ci-os, not measured |

`[A]` numbers are not weaker than `[M]` because the person is dishonest; they are
weaker because they are usually one machine, one workload, one run, and no review.

## Snapshot of the current kernel (checked 2026-12-15)

These facts matter because several famous scalability patches are still not merged.

- `[F]` Directory create/unlink still take `i_rwsem` **exclusively**:
  `__start_dirop()` calls `inode_lock_nested(dir, I_MUTEX_PARENT)`.
  The 2024-2025 "concurrent directory operations" series has landed helper
  refactoring (`start_creating()`, `start_removing()`, ...), not shared locking.
  <https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/fs/namei.c>
- `[F]` `inode_hash_lock` is still a single global spinlock in `fs/inode.c`;
  `sb->s_inode_list_lock` is per-superblock.
  <https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/fs/inode.c>
- `[F]` `rename_lock` is still a global seqlock in `fs/dcache.c`, while dentry hash
  buckets have their own bit locks (`hlist_bl_lock`).
  <https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/fs/dcache.c>
- `[F]` `s_vfs_rename_mutex` is per-superblock and is taken for every
  cross-directory rename.
  <https://docs.kernel.org/filesystems/directory-locking.html>

## Corrections to the brief

- **SpanFS is USENIX ATC '15, not FAST '15.** The USENIX page and the paper
  itself say ATC '15. I read the author copy of the PDF.
  <https://www.usenix.org/conference/atc15/technical-session/presentation/kang>
- **There is no FlatFS paper in the FAST '18 program.** I checked the FAST '18
  technical-sessions page. The FlatFS I can verify is
  "FlatFS: Flatten Hierarchical File System Namespace on Non-volatile Memories",
  USENIX ATC '22 (Cai et al.), followed by FlatFS+ in ACM TOS 2024.
  <https://www.usenix.org/conference/fast18/technical-sessions>
  <https://www.usenix.org/conference/atc22/presentation/cai>
- ScaleFS is correctly SOSP '17: "Scaling a file system to many cores using an
  operation log" (Bhat, Eqbal, Clements, Kaashoek, Zeldovich).

## Bottom line for ci-os

1. `[F]` The VFS has **two different locks** for a directory: `i_rwsem` protects
   all names in the directory for modifications, and `d_lock` protects one
   dentry/name. Create, unlink and rename take the directory `i_rwsem`
   exclusively. This is the first-order limit for "many files in one directory".
2. `[O]` Our own `meta_bench` sees a tail problem even with **private
   directories per thread**: create mean latency is 25.7 us at 1 thread,
   100.3 us at 4 threads (3.9x), 180.3 us at 8 threads (7.0x), while p50 stays
   at 12.3 us. `[H]` Because the directories are private, this points to a
   superblock-wide resource (journal, inode allocation/hash, block allocation)
   rather than only the per-directory lock; the benchmark alone does not prove
   which lock it is.
3. `[M]` FxMark measured operations on a *shared* directory as sequential in
   2016, and `rename()` as "system-wide sequential": 84.7% of rename time was
   spent waiting for the global `rename_lock`. Rename is still globally
   seqlocked today `[F]`.
4. `[M]` ScaleFS is the cleanest evidence that same-directory creates can scale
   if the on-disk representation is decoupled with per-core, per-mnode logs:
   ~40x at 80 cores versus ext4's <=13x (RAM disk), and 99.2% conflict-free
   Commuter cases versus 65% for ext4. It did not reach 80x.
5. `[M]` FUSE is expensive for metadata: throughput from -83.1% to +6.2% across
   45 workloads, latency up to +604% for file creates, CPU cycles per operation
   1.2x-10x. It is not the place for the hot create/lookup/unlink path.
6. `[M]` ext4's journal and inode/block-group allocators are real bottlenecks:
   FxMark names `j_state_lock`, `t_handle_count`, the orphan list and block-group
   locks; a 2017 inode-allocation patch reports 79-81k -> 691-814k creates/s
   `[A]`; a jbd2 redesign reports 2.2x over ext4 `[M]`.
7. `[M]` tmpfs removes the journal but not the locks: FxMark found tmpfs's
   superblock inode list lock collapsing after 10 cores; the same paper lists
   tmpfs's per-CPU block counter and inode lock as bottlenecks.
8. `[H]` The design consequence is to shard or remove the *superblock-wide*
   serialization, not merely to pick a "faster filesystem": per-workspace
   journals/logs, per-name locks, per-CPU inode allocation, and no FUSE on the
   hot metadata path.

---

## 1. SpanFS (USENIX ATC '15)

**Mechanism.** `[F]` SpanFS is ext4-based and runs a collection of independent
"domains", each with its own on-disk block range, in-memory structures, buffer
cache address space and JBD2 journal instance. A global hierarchical namespace is
kept above them: objects under a directory are distributed round-robin using a
per-directory counter, and each distributed object has a "shadow" dentry in the
parent's domain plus a "remote" dentry and inode in another domain, linked by a
bidirectional index. Crash consistency uses ordered multi-domain transaction
commits; rename is a multi-step, multi-journal protocol; a mount-time GC repairs
lost shadow/remote pairs. Span directories (128 per domain by default, spread over
CPUs) hold remote dentries.

**Evidence.**
- `[M]` Evaluation on 32-core Xeon E5-4650 (4 sockets), Fusion-IO SSD, Linux 3.18.
  16-domain SpanFS improved Sysbench throughput 4.29x over the ext4 baseline at
  32 cores (the paper calls it stock ext4, but both sides had their per-core
  inode-list patch; see the caveat below).
- `[M]` Metadata microbenchmarks (`catd`): at 32 cores, append 1.15x, truncate
  7.53x, delete 4.13x versus ext4. **Create got worse**: ext4 was 113% faster at
  1 core and 42% faster at 32 cores. Reason given by the authors: SpanFS creates
  two dentries for each distributed object.
- `[M]` Applications at 32 cores: Fileserver +51%, Varmail +73%, Varmail with
  data journaling +88.7%, Dbench +16%. At 1 core Dbench was 55% slower.
- `[M]` Lockstat: ext4's top wait was `j_wait_done_commit` (1293 s, 27% of
  execution time) and `j_list_lock` (154 s, 3.2%). SpanFS's top entries were
  `j_checkpoint_mutex` (15.1 s) and **`inode_hash_lock`** (8.1 s).
- `[F]` Important caveat: the authors patched the VFS superblock inode list to
  per-core lists and applied that patch to **both** ext4 and SpanFS. The ext4
  baseline in these runs is therefore not stock ext4.

**Measured vs claimed.** The design claim is "scales much better than ext4"
`[C]`. What is measured is a large win for append/truncate/delete and application
workloads, and a **loss** for create and single-core operations. The 1226%
microbenchmark and 73% application headline numbers are selected cases, not the
create case.

**Applicability.** `[H]` The domain idea maps directly onto "one journal per
workspace/subtree" and is the strongest argument against a single shared journal.
The namespace design is also a warning: two dentries per object is expensive in
the create-heavy phase of npm/git checkout. Borrow the sharded journal, not the
double-dentry namespace. SpanFS's own lockstat showing `inode_hash_lock` in the
top five is relevant to section 6.

---

## 2. FlatFS (USENIX ATC '22; the brief says FAST '18)

**Mechanism.** `[F]` FlatFS stores the namespace as a **flat key space** in an
NVM-friendly Br tree, keyed by full path, while presenting a compatible
hierarchical view. It uses a coordinated path-walk model (walk the full path in
one lookup), range queries for directory operations, a node cache, and a
write-optimized compressed key layout. It is implemented in Linux 4.15 on top of
PMFS and evaluated on Intel Optane DC persistent memory.

**Evidence.**
- `[M]` Headline: 4.02x over other filesystems for micro/macro benchmarks and up
  to 37.5% improvement for metadata-intensive applications.
- `[M]` Filebench Fileserver 1.79x over PMFS; Varmail 14.10%-3.97x; FxMark
  create/remove at most 2x; `git status` up to 2.21x; `git commit` 13.79%-37.50%;
  Hive `stat` 16.58%; node cache 2.01%-11.07%; write-optimized key 15.94% lower
  latency and 2.64x fewer writes.
- `[M]` VFS-opt (a dcache-optimized ext4) achieved 23% higher throughput than
  plain ext4, but still had low scalability because ext4 does the creates.
- `[M]` The authors explicitly concede: *"the inode lock is the major scalability
  bottleneck for file creation and removal. All in-kernel file systems including
  FlatFS adopt the same inode locking scheme."* In the Psearchy run they also note
  that "VFS inode hash table lock" prevents further scaling.
- `[M]` Rename needs range updates; the optimized rename of a Linux-4.4 source
  tree took 0.007 s (the naive version was 10x slower than conventional FS).

**Measured vs claimed.** FlatFS's own evaluation confirms that flattening the
namespace helps path walk and directory scans, but does **not** remove the VFS
inode/directory serialization. The "4.02x" is a best-case aggregate across
systems and benchmarks, not a create/unlink scaling result.

**Applicability.** `[H]` Deep paths are common in CI trees
(`node_modules/.pnpm/...`, Bazel/Cargo target dirs). A flat key with range scans
is attractive for readdir and for `git status`-style walks. But CI is create-heavy
as well, and FlatFS says it did not solve that. Also, the NVM premise is weaker on
a runner's virtual disk. Take the range-query key design, not the expectation
that it fixes metadata concurrency.

---

## 3. ScaleFS (SOSP '17)

**Mechanism.** `[F]` ScaleFS splits the filesystem into an in-memory part
(MemFS, on sv6) and an on-disk part (DiskFS, with per-core physical journals).
Every modification appends a logical entry to a **per-core, per-mnode operation
log** (oplog). Entries carry a timestamp from a synchronized CPU timestamp
counter taken at the linearization point, so `fsync` can merge per-core logs in
the true order without cache-line sharing on the common path. Directories are
concurrent hash tables with per-entry locks; `fsync` performs absorption of
related operations and tracks cross-operation dependencies before applying the
merged log to DiskFS.

**Evidence.**
- `[M]` 80-core Intel E7-8870 (2.4 GHz), 256 GB DRAM, ext4 4.9.21 comparison.
- `[M]` Commuter: 31,317 of 31,551 generated commutative-operation pairs
  (99.2%) were conflict-free in ScaleFS; Linux ext4 was 20,394/31,551 (65%).
- `[M]` RAM-disk workloads (Figure 9): ScaleFS reached roughly 40x at 80 cores;
  ext4 never exceeded 13x and collapsed at 80 cores. The authors do **not**
  claim 80x: they attribute the gap to cross-socket costs and shared L3.
- `[M]` Disk performance with one core and one disk: ScaleFS was comparable or
  better, e.g. smallfile 7151 vs 3553 files/s (RAM disk), dbench 317 vs
  216 MB/s (RAM disk), dbench 47 vs 28 MB/s (SSD), smallfile 364 vs 277 files/s
  (SSD); largefile was slightly worse (331 vs 378 MB/s RAM disk, 83 vs 92 MB/s HDD).

**Measured vs claimed.** The claim is "scales well" / "perfectly for commutative
operations" `[C]`; the measurement is ~40x at 80 cores, not perfect, plus the
Commuter result and comparable disk throughput. Commuter's 99.2% is a
conflict-freedom property, not an application throughput number.

**Applicability.** `[H]` This is the closest design to the CI shape: creates in
the same directory are commutative, but ext4 serializes them on the in-memory
on-disk representation. If our filesystem owns its namespace, per-core logs plus
delayed materialization give concurrency without per-directory exclusion. For an
ephemeral CI filesystem, the merge/durability half can be much simpler: if
nothing must survive a crash, logs need only be ordered enough for readers, not
journaled to disk. The price is that we cannot just sit on ext4 or FUSE and get
this behavior.

---

## 4. dcache / dentry scalability work

**Mechanism.** `[F]` In current Linux the dentry hash is an array of
`hlist_bl_head` buckets, each with its own bit spinlock; `d_lock` protects a
dentry's name, parent, children, flags and reference count; `inode->i_lock`
protects the inode's alias list; the dentry LRU is per-superblock
(`s_dentry_lru_lock`); `rename_lock` is a global seqlock. Concurrent lookups of
the same name use `d_alloc_parallel()` and the `DCACHE_PAR_LOOKUP` bit. Path
lookup uses RCU-walk first (no refcount changes), falls back to ref-walk on a
miss, and uses the `rename_lock` seqlock to detect dentry moves; `mount_lock`
is another global seqlock for mount/umount changes.

**Evidence.**
- `[A]` Nick Piggin's 2009 LPC slides describe the work in progress: per-bucket
  hash locks, per-inode dentry lists, per-CPU statistics, RCU-walk. His own
  preliminary result: `creat(2)/unlink(2)` "seems perfectly scalable" in his
  tests, path lookup is less scalable with a common cwd because `d_lock` is
  taken for refcounts, and single-threaded performance was worse in some cases.
  He explicitly says the abstract's claim was overstated ("The abstract was a lie!").
- `[F]` LWN's 2010-2011 articles describe the split of the global `dcache_lock`
  and the RCU-walk design; the final patch set added per-dentry seqlocks to
  detect rename during a lockless lookup.
- `[M]` FxMark (ATC '16) measured the dentry `d_lockref` as a path-resolution
  bottleneck, and shared-parent lookups as much less scalable than private ones
  (e.g. MRPM peaked around 20 cores on ext4/XFS/tmpfs, while MRPL scaled to 80).

**Measured vs claimed.** Per-bucket hashing and RCU-walk are real, merged
`[F]`. "The dcache scales" is only partly measured: private-directory lookup
scales, shared-parent lookup does not, and rename remains globally serialized.

**Applicability.** `[H]` CI processes all start in the same workspace root and
walk the same parent dentries; the shared-parent result is our common case.
Negative lookups (missing `node_modules/.bin/foo`) are also dcache-heavy. For our
own namespace we should keep per-bucket/per-name locks and lockless reads, but not
assume the VFS dcache gives us scalability for a single hot parent. Mounting and
unmounting a workspace also touches the global `mount_lock`; per-workspace
mounts are another shared cacheline to avoid if we can manage workspaces inside
one mount.

---

## 5. Per-CPU inode and dentry caches: what actually exists

**Correction.** `[F]` Linux has no per-CPU dentry cache or per-CPU inode cache.
The dcache and icache indexes are per-superblock hash tables and LRUs. The
per-CPU pieces are:
- per-CPU `nr_dentry`, `nr_dentry_unused`, `nr_dentry_negative` counters
  (`fs/dcache.c`);
- per-CPU `nr_inodes` / `nr_unused` counters and a per-CPU inode-number
  allocator (`fs/inode.c`, merged around 2.6.37);
- the slab allocator's per-CPU freelists for the dentry/inode slabs;
- in NOVA, genuinely per-CPU **inode tables, journals and NVM free-page lists**
  (filesystem-level, not VFS-level).

**Evidence.**
- `[F]` Kernel 2.6.37 release notes list "convert nr_inodes and nr_unused to
  per-cpu counters", "lazy LRU updates for inodes", "per-cpu last_ino allocator",
  "percpu counter for nr_dentry".
- `[A]` Nick Piggin's slides: "per-cpu, per-sb inode lists", "per-cpu inode
  counter", "per-cpu inode number allocator (Eric Dumazet)", "dcache stats
  counters made per-CPU".
- `[M]` NOVA (FAST '16) uses per-CPU inode tables, per-CPU journals and per-CPU
  NVM free-page lists to avoid global locking; it reports 22% to 216x throughput
  improvement over state-of-the-art filesystems on write-intensive workloads
  and a 1.2 ms remount of a clean 50 GB filesystem.
- `[A]` Dave Chinner's 2023 inode-cache series says the per-superblock
  `s_inode_list_lock` becomes a single contention point at ~16 threads: 600-700k
  inodes/s ceiling on XFS, doubled by a per-CPU dlist. That series is **not in
  master** as of the snapshot above (the global inode hash lock and per-sb list
  lock are still present).

**Measured vs claimed.** Per-CPU counters and inode-number allocation are merged
and low-risk `[F]`. Per-CPU filesystem structures (NOVA) are measured `[M]`.
Per-CPU superblock inode lists are a measured prototype `[A]`; they are not in
current master, and the 2023 series re-proposes them.

**Applicability.** `[H]` Per-CPU allocation and logging are appropriate for our
own metadata structures. A per-CPU *cache* of dentries/inodes is a different
proposal and would need memory budgeting: 16 GB host RAM and a 14 GB disk make
duplicating caches across CPUs unattractive. NOVA's per-CPU inode tables are
cheap because each entry is small and the table is the index, not a duplicate.

---

## 6. Inode hash and superblock locking

**Mechanism.** `[F]` `inode_hash_lock` protects the global inode hash table and
`inode->i_hash`; `sb->s_inode_list_lock` protects the superblock's inode list;
`i_lock` protects inode state. Lock order is
`s_inode_list_lock -> i_lock` and `inode_hash_lock -> i_lock`. `s_umount`
(`rw_semaphore`) protects mount/umount/remount/freeze state; the global `sb_lock`
protects the list of superblocks.

**Evidence.**
- `[M]` FxMark (2016): tmpfs's superblock inode list was protected by a
  *system-wide* spinlock at that time; it collapsed after 10 cores and CPI rose
  from 20 to 50 at 20 cores. (It is per-superblock today `[F]`.)
- `[A]` Dave Chinner 2023: "once at ~16 threads trying to instantiate or tear
  down inodes at the same time ... `sb->s_inode_list_lock` becomes a single point
  of contention"; XFS 12.8M inodes took ~20 s at 32 threads (~600k/s) and ~10 s
  after the per-CPU list change; ext4 and bcachefs hit `inode_hash_lock` at
  8 threads. The cover letter's raw table shows XFS walk time 20.5 s -> 10.3 s
  at 32 threads, and ext4 walk improvements at 8+ threads.
- `[A]` Dave Chinner 2010 inode-cache series: per-bucket inode hash, per-sb inode
  list, per-CPU counters; "lock traffic and contention is down by an order of
  magnitude on an 8-way box" for parallel create/unlink.

**Measured vs claimed.** The 2010 per-CPU counter/LRU pieces are merged `[F]`.
The per-bucket inode hash and per-CPU superblock list are measured prototypes
`[A]`, not merged. The current global `inode_hash_lock` `[F]` is the honest
baseline for our design.

**Applicability.** `[H]` A CI filesystem that recycles millions of inodes
(npm installs 77-86k files; git checkouts ~95k; repeated workspaces) will hit a
global inode hash lock long before it hits a disk limit. Design the inode index
as sharded (per bucket or per workspace) from the start. Superblock-level locks
are also why "one superblock for all workspaces" (our memory-sharing choice)
must not mean "one lock for all workspaces".

---

## 7. ext4 journal (jbd2) contention

**Mechanism.** `[F]` ext4 wraps each metadata update in a jbd2 handle attached to
the single running transaction of the filesystem's journal. `j_state_lock`,
`t_handle_lock`, `j_list_lock` and the checkpoint lists serialize transaction
start/stop, commit and checkpointing; the commit thread is largely single
threaded. FxMark's table lists ext4's `j_state_lock`, `t_handle_count`, orphan
inode list and block-group locks as scalability bottlenecks.

**Evidence.**
- `[M]` SpanFS lockstat on 32 cores: `j_wait_done_commit` 1293 s wait (27% of
  execution time), `j_list_lock` 154 s (3.2%), plus `j_state_lock` read/write.
- `[M]` Son et al., FAST '18, "High-Performance Transaction Processing in
  Journaling File Systems": concurrent updates to jbd2 data structures and
  parallel checkpoint I/O, implemented in EXT4/JBD2 on a 72-core machine with
  NVMe; up to ~2.2x over ext4 and ~1.5x over a state-of-the-art scalable FS.
- `[A]` Theodore Ts'o's 2010 jbd2 series removed exclusive `t_handle_lock` from
  handle start/stop and changed `j_state_lock` to a rwlock; Eric Whitney's
  48-core results were cited in the thread.
- `[A]` Yuanhan Liu 2014: checkpoint-list scanning in `jbd2_journal_commit_transaction`
  grew linearly with the transaction list; removing it raised fsmark from
  9,000 to 16,000 files/s (+80%), with Jan Kara's caveats that this is a
  pathological tiny-transaction workload.

**Measured vs claimed.** The jbd2 redesign is peer-reviewed `[M]` but is a
research prototype, not upstream ext4. The 2010/2014 patches are author-run
`[A]`. The lockstat profile is `[M]` on the ext4 of 2015.

**Applicability.** `[H]` A shared ext4 journal serializes all workspaces on
fsync/commit, which is exactly the npm/git/cache-save pattern. Ephemeral
semantics let us skip the journal entirely; if we keep one, it must be per
workspace or per domain, as SpanFS does. A fast disk does not remove this
CPU-side serialization.

---

## 8. ext4 inode allocation and block-group contention

**Mechanism.** `[F]` Inode allocation is per block group: a group spinlock protects
the inode bitmap and group descriptor. The allocator scans for a free bit, may
start a journal handle, then takes the group lock to test-and-set. The locality
policy puts files from the same directory in the same group, which reduces
concurrency. Deletion also touches the superblock orphan inode list. Block
allocation (mballoc) uses group locks and `s_md_lock`.

**Evidence.**
- `[A]` Wang Shilong, 2017 ext4 patch "reduce lock contention in
  `__ext4_new_inode`": 48 processes, mdtest, 1.44M files. Creates improved from
  ~79-81k/s to ~691-814k/s (>8-10x) with a large journal; removals were roughly
  unchanged (~285-301k/s). The lockstat profile showed `_raw_spin_lock` as the
  dominant cost.
- `[M]` FxMark: ext4's maximum create concurrency is the number of block groups
  (256 in their setup), but locality limits it; the orphan list serializes
  deletes.
- `[A]` 2025 ext4 block-allocation series: `will-it-scale/fallocate2` average
  ops per container fell from 295k at 1 container to 3.6k at 64; patched runs
  reported large gains (e.g. 52k at 96 containers on a 2-socket AMD server).
  This is block allocation, not inode allocation, but it is the same
  per-group-lock pattern.

**Measured vs claimed.** All large create speedups are author measurements
`[A]`; the FxMark locality/concurrency finding is peer-reviewed `[M]`. The
2017 patch's improvement is real in that setup but is not a fix for the
journal or the VFS directory lock.

**Applicability.** `[H]` Our npm workload averages ~2.9k creates/s over a 29 s
install `[D]` (83,831 files / 29.3 s), with much higher bursts, so ext4's
80k/s ceiling is not obviously the limit on average. But independent workspaces
and parallel extraction multiply the burst, and the tail is what hurts CI
latency. Per-CPU or per-workspace inode allocation avoids the group-lock and
orphan-list fight.

---

## 9. tmpfs / ramfs locking

**Mechanism.** `[F]` tmpfs (`shmem`) still uses the VFS directory `i_rwsem` for
create/unlink/rename. Inside shmem, `shmem_inode_info->lock` protects inode and
page state, page-cache entries use the xarray lock, `sbinfo->used_blocks` is a
`percpu_counter` (with `stat_lock` for inode limits and remount), and
`inode->i_lock` protects block accounting. ramfs is much simpler: simple inode
operations, page cache, `i_rwsem`, no journal and no backing store.

**Evidence.**
- `[A]` Tim Chen, 2010: AIM7 fserver on a 4-socket 32-core Nehalem-EX improved
  270% by making tmpfs block accounting a per-CPU counter; with 128 threads,
  ~75% of CPU time was spent on `stat_lock`.
- `[A]` Shaohua Li, 2010: shmem page-fault test on 64 CPUs went from ~20 s to
  ~12 s (40%) by removing one `shmem_inode_info->lock` acquisition; with all
  threads touching the whole area the results were unstable (14.6-76 s).
- `[M]` FxMark: tmpfs bottlenecks include the cgroup page refcount on truncate,
  the per-CPU `used_blocks` capacity check near a limit, and the inode lock on
  file writes. Its shared-directory create peaked at 4 cores and shared unlink
  at 30 cores.
- `[A]` LWN 2026 on lockless page-cache reads: tmpfs at 64 threads did
  1.5-1.9M 16-byte preads/s before and 68.3-70.5M/s after removing the folio
  lock from the read path; the base tmpfs read as fast as one thread because it
  took the folio lock every time.

**Measured vs claimed.** The per-CPU block counter is merged and measured `[A]`.
FxMark is peer-reviewed `[M]` and shows that tmpfs is not a metadata-scalability
panacea. The 2026 read numbers are author measurements `[A]` and concern data
reads, not directory ops.

**Applicability.** `[H]` tmpfs is the right in-memory baseline for our
benchmarks, not the target design: it has no journal, but shared-directory
creates still take the directory `i_rwsem`, and its inode/page locks matter.
ramfs is too minimal to model CI. The useful lesson is that one superblock-wide
counter (`used_blocks`) was worth 270% on AIM7; removing locks in our metadata
path can pay similarly.

---

## 10. Concurrent create/unlink in the same directory

**Mechanism.** `[F]` `vfs_create()`, `vfs_unlink()` and friends take the parent
directory's `i_rwsem` exclusively before calling the filesystem. `d_lock` only
serializes the specific dentry/name. The filesystem then adds its own locks
(ext4 group lock + journal, tmpfs inode lock, ScaleFS per-entry hash lock).

**Evidence.**
- `[M]` FxMark: "all operations ... on a shared directory are serialized through
  a per-directory mutex"; in the 80-core summary, shared-directory create peak
  core counts were ext4 2, XFS 2, btrfs 4, F2FS 10, tmpfs 4; shared-directory
  unlink peaked at ext4 40, tmpfs 30, XFS 4, btrfs 4, F2FS 4.
- `[M]` ScaleFS: same-directory creates in 100 shared directories scaled ~40x
  at 80 cores versus ext4's <=13x (RAM disk).
- `[O]` Our `meta_bench` (independent directory per thread, so this is *not* the
  same-directory lock): create+4K write+close mean 25.7 us at 1 thread,
  100.3 us at 4 threads (3.9x), 180.3 us at 8 threads (7.0x); p50 stayed 12.3 us;
  8-thread p99 was 1.57 ms. `[H]` The repo's interpretation is that the tail,
  not the median, is dominated by journal/inode-allocation/directory locking;
  that is an inference from the latency shape, not a lock profile. A
  `--shared` mode exists, but I found no shared-directory result table in
  BENCHMARKS.md yet.
- `[A]/[C]` NeilBrown's 2024-2025 series would let create/remove take the
  directory `i_rwsem` shared and an exclusive per-dentry "update" lock instead.
  LWN reports Jeff Layton found `i_rwsem` serializing in testing and that the
  O_CREAT fast path (do not take the exclusive lock when the file already
  exists) gave "a substantial improvement" for some workloads `[C]`. The series is
  explicitly lightly tested; no filesystem had opted in at the time of the
  postings. As of the snapshot above, `namei.c` still takes the exclusive lock.

**Measured vs claimed.** The serialization is measured `[M]` and present in
source `[F]`. The proposed fix is a claim plus author testing `[C]/[A]`, with no
peer-reviewed throughput result and no merged user. Our 4-thread slowdown `[O]`
is consistent but does not isolate which lock is responsible.

**Applicability.** `[H]` This is the core of our workload: npm extraction,
`git checkout`, `untar`, and parallel builds all create/remove many names in
shared directories. If we stay on the VFS, we inherit the per-directory
exclusive lock. Options: (a) own filesystem with per-name locking; (b) shard
directories across workspaces/domains; (c) reduce the number of syscalls by
materializing whole trees from CAS instead of per-file create. FUSE does not
remove this by itself: the kernel still issues the VFS operations, and the
daemon round trip is added on top.

---

## 11. Rename locking

**Mechanism.** `[F]` Same-directory rename takes the parent `i_rwsem`
exclusively and locks the source/target non-directory inodes if needed.
Cross-directory rename first takes the per-superblock `s_vfs_rename_mutex`, then
the two parent `i_rwsem`s in ancestor order (or pointer order if unrelated), then
subdirectories and non-directories. `d_move()` takes the global `rename_lock`
write seqlock; lockless path lookup detects concurrent renames with its read
side. `RENAME_EXCHANGE` and `RENAME_NOREPLACE` add target/source cases.

**Evidence.**
- `[M]` FxMark: "rename is a system-wide sequential operation regardless of the
  sharing level"; in the private-directory rename benchmark, 84.7% of execution
  time was spent waiting for `rename_lock`. Peak core counts for private rename
  were 1 (btrfs), 10 (ext4, tmpfs, XFS, F2FS); shared-directory rename peaked at
  30-80 for most except tmpfs at 2.
- `[F]` Current source still has the global `rename_lock` and per-superblock
  `s_vfs_rename_mutex`.
- `[M]` FlatFS reports rename latency 0.007 s for a Linux-4.4 source tree with
  range updates; the naive version was 10x slower than conventional filesystems.

**Measured vs claimed.** The global serialization is measured `[M]` and still in
the source `[F]`. The parallel-rename patches are claims/prototypes `[C]/[A]`.

**Applicability.** `[H]` Package managers and git use rename for atomic
replacement; npm/pnpm installs and workspace moves are rename-heavy. One
superblock shared by all workspaces means one `s_vfs_rename_mutex` for all
cross-directory renames, and one global `rename_lock` for every dentry move in
the system. Avoid cross-directory rename in the hot path, shard by workspace, or
own the namespace so the VFS seqlock is not involved.

---

## 12. Linux patch series: parallel directory operations / per-directory `i_rwsem`

Terminology first: `i_rwsem` is already per-inode, hence per-directory for
directory operations. The problem is not a global lock; it is that every
directory modification takes **that directory's** lock exclusively.

Chronology (all links are primary postings or LWN's summary of them):

| Date | Series | State / substance |
|---|---|---|
| 2010-2011 | Nick Piggin VFS scalability; RCU-walk | Split dcache/inode locks, merged in pieces; `[F]` |
| 2010-10 | Dave Chinner inode-cache scalability V2 | Per-bucket inode hash, per-sb inode list; prototypes `[A]` <https://lwn.net/Articles/409209/> |
| 2022-08 | NeilBrown "VFS: support concurrent renames" (PATCH 06/10) | Shared directory locks for renames; RFC `[C]` <https://lists.openwall.net/linux-kernel/2022/08/26/83> |
| 2024-08 | Layton/Brauner O_CREAT fast path | Avoid exclusive dir lock when O_CREAT does not create; LWN reports a substantial improvement, no published table `[C]` <https://lwn.net/ml/all/20240807-openfast-v3-1-040d132d2559%40kernel.org/> |
| 2024-12-20 | NeilBrown 11-patch RFC "Allow concurrent changes in a directory" | Shared `i_rwsem` + exclusive dentry update lock; rename unchanged; no filesystem opt-in yet `[C]` <https://lwn.net/Articles/1003032/> |
| 2025-02-06 | v7 19-patch RFC | Adds async ops, rename, NFS conversion; "lightly tested" `[C]` <https://lists.openwall.net/linux-kernel/2025/02/06/194> |
| 2025-04 | LSFMM+BPF session | Brauner: hard part is proving correctness; local FS expect modest gains, NFS/Lustre more; filesystems would opt in `[F]` <https://lwn.net/Articles/1017477/> |
| 2025 | v4 14-patch series centralizing locking helpers | `start_creating()`/`start_removing()` helpers; these are now in master `[F]` <https://www.spinics.net/lists/linux-fsdevel/msg317481.html> |
| 2025 | 53-patch RFC "lift lookup out of exclusive lock for dir ops" | Bigger rework; RFC `[C]` <https://www.spinics.net/lists/linux-fsdevel/msg331417.html> |
| 2026-12-15 | Current master check | `__start_dirop()` still `inode_lock_nested()`; no `_shared` directory ops in use `[F]` |

**Measured vs claimed.** There is no peer-reviewed throughput number for the
full parallel-directory design that I could find. LWN's report of the O_CREAT
fast path is the strongest practical signal, and it is still anecdotal `[C]`;
the rest is design and "lightly tested" claims `[C]`. The correctness risk (deadlock between shared
directory lock and exclusive dentry locks) is the stated stumbling block, not a
proof that it is the only reason it is unmerged.

**Applicability.** `[H]` We should not wait for this. If we build our own
filesystem, we can implement per-name exclusion directly (ScaleFS's per-entry
hash lock plus oplog is a proven model). If we use FUSE, the daemon can be
parallel, but the kernel's VFS locking still applies to the operations it
forwards, and FUSE's own request handling adds serialization. The dentry-update
lock idea is worth copying; the full VFS protocol is not something we need to
reproduce.

---

## 13. FUSE metadata overhead (measured)

**Mechanism.** `[F]` The FUSE kernel driver turns VFS requests into messages on
a queue to a userspace daemon and waits for replies. A single high-level operation
can become several round trips: the FAST '17 paper's create trace shows
GETATTR, LOOKUP, CREATE, WRITE, FLUSH and later FORGET. Context switches, data
copies, per-connection queue locking and the daemon's thread limit all add cost.
Passthrough/splice help data transfer, not the metadata round trips.

**Evidence.**
- `[M]` Vangoor et al., FAST '17 / ACM TOS 2019. 45 Filebench workloads, HDD
  and SSD, 4-core Xeon E5530, 4 GB RAM, Linux 4.1.13, libfuse commit 386b1b,
  Stackfs over ext4. Throughput ranged from **-83.1% to +6.2%**; latency from
  **+604% to -3.8%**; CPU cycles per operation increased **1.2x-10x**; relative
  CPU utilization increased **0.13%-31.2%**. Both file-create workloads were in
  the worst class (>50% degradation) even in the best FUSE configuration.
  Ext4 itself creates 30-46k files/s in their setup. Reading 1M preallocated
  4KB files degraded ~25% on SSD (basic config), and delete degradation was
  25-50% higher on SSD than on HDD; the TOS version reports operation latencies
  up to 4x ext4's.
- `[A]` ExtFUSE (ATC '19) measured a kernel-build workload on a 4-core i5:
  "optimized FUSE" had 28.57% overhead, ExtFUSE 2.16%, with ~50 MB worst-case
  cache. This is a prototype measurement, not a general FUSE result.

**Measured vs claimed.** FUSE's metadata cost is measured `[M]` across many
workloads. The claim that FUSE is production-usable is qualified by the same
paper: it depends on workload and hardware. ExtFUSE's improvement is a prototype
`[A]`.

**Applicability.** `[H]` Avoid FUSE for hot create/lookup/unlink/rename. Use it
for cold, lazy materialization or for management operations, and keep the hot
namespace in a kernel filesystem if possible. If FUSE is unavoidable,
aggressive attribute/entry caching and batching are required, and the daemon
must be multi-threaded. Our repo's feasibility work already noted FUSE works on
the runner but passthrough is unavailable with libfuse 3.14; this is another
reason not to put the metadata path there.

---

## 14. Cross-cutting view: the serialization layers

| Layer | Lock / structure | Scope | Current status | Evidence |
|---|---|---|---|---|
| Per-name lookup | dentry hash bucket bit lock, `d_lock`, RCU | one dentry | Lockless fast path, per-bucket locks | `[F]`, `[A]`, `[M]` FxMark |
| Per-directory modify | `inode->i_rwsem` exclusive | one directory | Still exclusive in master | `[F]`, `[M]` FxMark |
| Directory read | `i_rwsem` shared + fs `iterate_shared`/mutex | one directory | Shared lock; shared-dir readdir still measured poorly | `[F]`, `[M]` FxMark |
| Rename | `s_vfs_rename_mutex` (cross-dir) + `rename_lock` seqlock | superblock / system | Still global seqlock | `[F]`, `[M]` FxMark 84.7% |
| Inode hash | `inode_hash_lock` | system-wide | Still global | `[F]`, `[A]` Chinner 2023 |
| SB inode list | `s_inode_list_lock` | superblock | Per-sb; per-CPU list proposed | `[F]`, `[M]` FxMark, `[A]` Chinner |
| Journal commit | jbd2 `j_state_lock`, `t_handle_lock`, checkpoint list | superblock | Single running transaction | `[M]` FAST '18, SpanFS |
| Inode allocation | block-group spinlock, orphan list | block group / sb | Per-group | `[A]` 2017 patch, `[M]` FxMark |
| tmpfs accounting | `used_blocks` percpu counter, `stat_lock` | superblock | Per-CPU counter merged | `[A]` 2010, `[F]` source |
| FUSE request | queue / daemon threads | connection | Round trip per op | `[M]` FAST '17 |

The pattern: Linux has successfully decentralized the **read-only lookup** path
(per-bucket hash locks, RCU, per-dentry locks), but the **modification** path is
still largely per-directory or per-superblock. The literature's scalable designs
(ScaleFS, NOVA, SpanFS) all attack the modification path by sharding the mutable
representation, not by making lookup faster.

## 15. Implications and candidate experiments for ci-os

Design implications `[H]`:

1. **Shard the mutable metadata by workspace/subtree, not just by directory.**
   One superblock can still have many lock domains: per-workspace journals/logs,
   per-workspace inode ranges, per-name locks.
2. **Per-name exclusion is the right granularity for create/unlink/rename.**
   ScaleFS's per-entry hash lock + oplog is the proven model; the VFS's
   directory `i_rwsem` is not.
3. **Do not put the hot path in FUSE.** FAST '17's measured create penalty is
   >50% even optimized; our CI create burst is the worst case.
4. **Ephemerality is a scalability feature, not only a durability trade-off.**
   No fsync means no journal commit and no merge; ScaleFS's expensive half is
   the durability half. If data may vanish, per-core logs can be discarded or
   replayed lazily.
5. **Per-CPU allocation is useful; per-CPU caches are a memory question.**
   NOVA-style per-CPU inode tables/journals/free lists reduce locks. Full
   per-CPU dentry/inode caches duplicate memory and are not what Linux does.
6. **Rename deserves its own design.** Cross-directory rename is serialized by a
   per-superblock mutex and every dentry move takes the global `rename_lock`.
   Package installs and workspace setup are rename-heavy.

Experiments that would turn the open questions into `[M]`/`[O]` data:

- `meta_bench --shared` versus private directories on ext4, tmpfs and FUSE at
  1/4/8 threads; report p50, mean and p99 separately.
- `perf lock` / lockstat on the runner during npm install and `git checkout`,
  to attribute the tail to `i_rwsem`, `inode_hash_lock`, `j_state_lock` or
  block-group locks.
- A rename-only benchmark with one shared superblock and N workspaces; measure
  `s_vfs_rename_mutex` and `rename_lock` wait time.
- An inode-churn benchmark (create/unlink millions of files across directories)
  to find the inode-hash ceiling on the runner, mimicking Chinner's 600-700k/s
  measurement.
- A FUSE create/unlink trace with per-request latency, to compare with FAST '17's
  -83% worst case on our hardware.

## 16. Source list

Primary papers and documentation:

- SpanFS: <https://www.usenix.org/conference/atc15/technical-session/presentation/kang> (PDF read: <https://mashuai-ms.github.io/pubs/atc2015.pdf>)
- FlatFS: <https://www.usenix.org/conference/atc22/presentation/cai> (PDF: <https://www.usenix.org/system/files/atc22-cai.pdf>)
- FlatFS+: <https://dl.acm.org/doi/10.1145/3620673>
- ScaleFS: <https://dl.acm.org/doi/10.1145/3132747.3132779> (PDF read: <https://people.csail.mit.edu/nickolai/papers/bhat-scalefs.pdf>)
- FUSE performance: <https://www.usenix.org/conference/fast17/technical-sessions/presentation/vangoor> (PDF read: <https://files.usenix.org/s3fs-public/cdn/fast17-vangoor.pdf>; TOS: <https://dl.acm.org/doi/fullHtml/10.1145/3310148>)
- FxMark: <https://www.usenix.org/conference/atc16/technical-sessions/presentation/min> (PDF read: <https://usenix.org/system/files/conference/atc16/atc16_paper-min.pdf>)
- jbd2 redesign (Son et al.): <https://www.usenix.org/conference/fast18/presentation/son>
- NOVA: <https://www.usenix.org/conference/fast16/technical-sessions/presentation/xu>
- ExtFUSE: <https://www.usenix.org/conference/atc19/presentation/bijlani>

VFS documentation and articles:

- Directory locking: <https://docs.kernel.org/filesystems/directory-locking.html>
- Path lookup: <https://docs.kernel.org/filesystems/path-lookup.html>
- VFS locking rules: <https://docs.kernel.org/filesystems/locking.html>
- Dcache RCU-walk: <https://lwn.net/Articles/419811/>
- Dcache/inode lock splitting: <https://lwn.net/Articles/360199/>
- Nick Piggin, "Scaling the Linux VFS" (LPC 2009): <https://blog.linuxplumbersconf.org/2009/slides/Nick-Piggin-presentation.pdf>
- Inode cache scalability 2023: <https://lwn.net/Articles/953866/>
- Inode cache scalability 2010: <https://lwn.net/Articles/409209/>
- VFS scalability patches in 2.6.36: <https://lwn.net/Articles/401738/>
- 2.6.37 VFS changes: <https://kernelnewbies.org/Linux_2_6_37>

Patch threads and mailing lists:

- jbd2 scalability 2010: <https://lists.openwall.net/linux-ext4/2010/08/04/24>
- jbd2 checkpoint 2014: <https://lists.openwall.net/linux-ext4/2014/09/11/9>
- ext4 inode allocation 2017 v5: <https://lists.openwall.net/linux-ext4/2017/08/20/5>
- ext4 block allocation 2025: <https://lwn.net/Articles/1022377/> and <https://www.spinics.net/lists/linux-ext4/msg101727.html>
- tmpfs per-CPU blocks 2010: <https://lkml.indiana.edu/hypermail/linux/kernel/1006.2/00878.html> and <https://lkml.indiana.edu/hypermail/linux/kernel/1006.2/00877.html>
- shmem page-fault locking 2010: <https://lists.openwall.net/linux-kernel/2010/07/09/68>
- tmpfs reads 2026: <https://lwn.net/Articles/1105383/>
- NeilBrown 2024 RFC: <https://lwn.net/Articles/1003032/>
- NeilBrown 2025 v7: <https://lists.openwall.net/linux-kernel/2025/02/06/194>
- LSFMM 2025 discussion: <https://lwn.net/Articles/1017477/>
- 2025 v4 locking helpers: <https://www.spinics.net/lists/linux-fsdevel/msg317481.html>
- 2025 53-patch RFC: <https://www.spinics.net/lists/linux-fsdevel/msg331417.html>
- 2022 concurrent rename RFC: <https://lists.openwall.net/linux-kernel/2022/08/26/83>

Kernel source (checked 2026-12-15):

- <https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/fs/namei.c>
- <https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/fs/dcache.c>
- <https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/fs/inode.c>
- <https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/fs/super.c>
- <https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/mm/shmem.c>
- <https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/fs/ramfs/inode.c>

Internal sources:

- `BENCHMARKS.md` (meta_bench table), `RESEARCH.md`, `WORKLOADS.md`,
  `DESIGN.md` in this repository.
