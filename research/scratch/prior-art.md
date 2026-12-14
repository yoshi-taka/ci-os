# Prior art survey: filesystems for CI and coding-agent workloads

Prepared 2026-12-14 for the ci-os project. Scope: many small files, heavy metadata operations, ephemeral workspaces, high duplication, POSIX tools (compilers, linkers, test runners, Git), and concurrent readers/writers.

Method: I read official kernel/project documentation and papers where available. Performance numbers are quoted from the cited source and were not re-measured. Claims I could not verify are marked **[unverified]**. One-line verdicts are mine.

---

## Bottom line

- **Closest prior art:** Google's ABFS/CASFS (2026) already combines a content-addressed kernel filesystem, lazy materialization, workspace sharing and a build-action cache. It is the system our design should be compared against first.
- **Best metadata ideas:** BetrFS, TABLEFS and IndexFS (write-optimized metadata indexes), plus CFFS and ScaleFS (packing many files per inode, per-core metadata logs).
- **Best immutability/distribution substrate:** EROFS (and SquashFS) for read-only artifacts, OverlayFS for layering, Nydus/eStargz/SOCI for metadata-first lazy pull.
- **Best cheap-copy primitives:** Btrfs snapshots/reflinks, APFS `clonefile`, ReFS block cloning, and BetrFS's copy-on-abundant-write clones.
- **Biggest traps:** FUSE on the hottest metadata path; virtualizing POSIX without perfect tool compatibility; ignoring compaction/GC tail latency; and one network fault per lazily loaded file.

---

## How to read the entries

Each entry has four fields:

- **Design** - 1-3 sentence summary of what the system is and how it works.
- **Contributes** - what we can reuse or learn.
- **Insufficient / dead end** - why it does not solve our workload as-is.
- **Source** - paper or official documentation URL.

---

## 1. Foundations: the Linux filesystem stack

### Linux VFS

**Design.** The Virtual File System is the kernel switch layer that exposes POSIX syscalls to filesystems through four object types: superblock, inode, dentry and file. It owns the dentry cache, inode cache and page cache, resolves paths component by component, and defines the operations (`struct inode_operations`, `struct file_operations`, `struct address_space_operations`) a filesystem must implement.

**Contributes.** Any CI filesystem must either plug in here or bypass it deliberately. The dcache/page cache is already a large shared cache for metadata and data, and the VFS object model tells us exactly which operations and locks (per-inode `i_rwsem`, rename locking, writeback) will serialize our workload.

**Insufficient / dead end.** It is generic by design: it has no notion of build phases, content identity, ephemerality or deduplication. Path lookup, per-inode locking and dcache memory dominate metadata-heavy workloads, and strict POSIX semantics constrain how lazily a file can be materialized. We can use it as a contract, not as a design.

**Source.** https://docs.kernel.org/filesystems/vfs.html

### ext4

**Design.** A block-group-based filesystem with extent trees, htree-indexed directories, delayed allocation, the jbd2 journal, and features such as fast commit, bigalloc and inline data. Inodes live in fixed tables per block group, and directory entries are variable-length records inside directory blocks.

**Contributes.** It is the default Linux workspace filesystem, so it is our baseline. Extents and htree show the minimum viable metadata layout; inline data shows the value of packing tiny file contents into the inode; fast commit is an explicit attempt to cut fsync cost.

**Insufficient / dead end.** Create/unlink/rename storms generate a journal transaction and inode-table work per operation, directory lookup remains per-directory, and there is no reflink or content addressing, so N workspaces cost N copies. Crash-consistency cost remains even with fast commit. It is a fine baseline, not a substrate for our optimizations.

**Source.** https://docs.kernel.org/filesystems/ext4/index.html

### XFS

**Design.** SGI's extent-based filesystem, organized into allocation groups that act as semi-independent sub-filesystems. It uses B+tree directories and free-space indexes, delayed logging, and optional reflink and online fsck/repair.

**Contributes.** Allocation groups are a proven way to spread allocation and metadata across CPUs; delayed logging batches metadata; reflink provides COW clones; online repair is a model for operability at scale.

**Insufficient / dead end.** It is tuned for large files and parallel allocation rather than millions of tiny files. Journaling and per-inode work still dominate, reflink is a per-file operation without content addressing, and cheap snapshot-per-build is not a first-class primitive. Online repair is also very complex to imitate.

**Source.** https://docs.kernel.org/filesystems/xfs/index.html

### tmpfs / ramfs

**Design.** tmpfs keeps files in the page cache and can swap them out; ramfs is a simpler in-memory filesystem with no swap and no size limit. Both support POSIX operations and grow dynamically.

**Contributes.** They are the baseline for ephemeral workspaces: `/tmp` and `/dev/shm` are where many CI jobs already put build directories, with zero seek cost and cgroup memory limits available as a bound.

**Insufficient / dead end.** Capacity is RAM. Small files cost inode plus page overhead, swap can turn the fast path into a slow one, there is no persistence across a job, and there is no deduplication, so N parallel workspaces cost N copies. OOM is a real failure mode. Good for scratch, not a durable substrate.

**Source.** https://docs.kernel.org/filesystems/tmpfs.html

### F2FS

**Design.** A log-structured filesystem for NAND flash: 2 MB segments, a node address table (NAT) to break the "wandering tree", hot/warm/cold logs, checkpoints and background garbage collection. Inline data and inline dentries pack small files and directory entries into inode blocks.

**Contributes.** Flash-aware layout and multi-head logging are directly relevant to SSD-backed CI runners, and inline data/dentry is exactly the small-file optimization we care about. NAT is a clean answer to update propagation.

**Insufficient / dead end.** Garbage collection causes latency spikes and write amplification, checkpointing is a global sync point, and the design is shaped by mobile flash characteristics. It has no content addressing, dedup, clone or build-cache semantics, and random metadata churn from compilers is not its sweet spot.

**Source.** https://docs.kernel.org/filesystems/f2fs.html

### Btrfs

**Design.** A copy-on-write B-tree filesystem with an extent tree, checksums, subvolumes and writable snapshots, reflinks, compression, send/receive and multi-device support. Snapshot creation shares the root block and bumps its reference count.

**Contributes.** Snapshot-per-workspace and reflink-per-file are exactly the cheap-copy primitives a CI system wants; checksums give integrity; send/receive can move workspaces between machines; Docker's btrfs driver demonstrates layer snapshots in production.

**Insufficient / dead end.** COW write amplification and fragmentation hurt metadata churn, balance and subvolume deletion are expensive, fsync latency can be high, and RAID5/6 is officially experimental/not production-ready. Deduplication is out-of-band, not part of the VFS path. It is a useful building block for artifact/workspace snapshots, not a whole answer.

**Source.** https://docs.kernel.org/filesystems/btrfs.html

### bcachefs

**Design.** A copy-on-write B-tree filesystem built on btrees and buckets, with a journal, checksums, compression, encryption, multi-device RAID/erasure coding, tiering, snapshots and reflink. It descends from bcache and has been in mainline Linux since 6.7.

**Contributes.** Tiering (fast device for hot metadata, slow device for cold artifacts) is attractive for CI; snapshots and reflink cover workspace isolation; checksums and compression are built in. It is one of the few mainline filesystems explicitly designed around caching across devices.

**Insufficient / dead end.** It is comparatively young and less battle-tested than ext4/XFS, COW B-tree overhead applies to metadata churn, failure modes are complex, and there is no content addressing. Its behavior with millions of small files is not well characterized in what I read.

**Source.** https://bcachefs.org/

---

## 2. Read-only, layered and image filesystems

### EROFS

**Design.** A read-only, block-aligned image filesystem with compact 32/64-byte inodes, inline data, inline/shared xattrs, fixed-output compression, chunk-based files for deduplication, and file-backed mounts. It is used for Android system images and, via Nydus RAFS v6, container images.

**Contributes.** An excellent substrate for immutable artifacts and base images: verifiable, compressible, deduplicable, mountable without a loop device, and with a chunk-based layout that is essentially content addressing. It shows how much can be done with a deliberately simple on-disk format.

**Insufficient / dead end.** It is read-only by design; all writes need an overlay or upper layer. Decompression costs CPU, there is no writable namespace or per-build mutation, and it says nothing about workspace semantics. It is a distribution format, not a workspace.

**Source.** https://docs.kernel.org/filesystems/erofs.html

### SquashFS

**Design.** A compressed read-only filesystem that packs inodes, directories and data into compressed metadata blocks with fragment/tail packing; supports zlib, lz4, lzo, xz and zstd and block sizes up to 1 MB.

**Contributes.** The simplest way to ship a large immutable toolchain or rootfs as one file, with strong small-file packing (fragments) and universal support (snap, AppImage, initramfs). Its metadata cache shows the locality tradeoff of compressing metadata.

**Insufficient / dead end.** Read-only, with per-lookup decompression of 8 KB metadata blocks and no cross-image dedup (mksquashfs dedups identical file data within an image). No writes, no clones, no build awareness.

**Source.** https://docs.kernel.org/filesystems/squashfs.html

### OverlayFS

**Design.** A union mount that merges a writable upper tree over one or more lower trees. Lookups merge directories; non-directories come from the upper if present; the first write triggers copy-up; whiteouts and opaque directories encode deletion; `metacopy`, `index`, `xino` and `redirect_dir` address the resulting POSIX/inode problems.

**Contributes.** It is the standard container/CI base-image pattern: one immutable toolchain image shared by many jobs, each with a private writable layer. Metacopy delays data copy-up, and `xino` documents the inode-identity trap we will face with any layered design.

**Insufficient / dead end.** Copy-up on first write (including directory copy-up) is expensive for large trees, path lookup consults multiple layers, and the documentation lists non-POSIX behavior for atime, shared mmap and `ETXTBSY`. Hardlink copy-up breaks links without `index`. The upper layer is still an ordinary filesystem, so it inherits all of that filesystem's metadata costs.

**Source.** https://docs.kernel.org/filesystems/overlayfs.html

---

## 3. Metadata- and small-file-specialized research filesystems

### BetrFS

**Design.** An in-kernel filesystem that stores both metadata (full paths to `struct stat`) and file data blocks in Bε-trees, a write-optimized B-tree variant. Later work adds "nimble clones" using copy-on-abundant-write, which breaks sharing only when a clone has been modified enough to justify a copy (FAST '20).

**Contributes.** The strongest evidence that a write-optimized index beats conventional filesystem layout for metadata-heavy workloads. Full-path indexing avoids scattering directory entries across many blocks, and the clone work shows that COW granularity can be decoupled from logical write granularity.

**Insufficient / dead end.** It is a research filesystem with a limited ecosystem. The FAST '16 paper itself reports slow deletes, renames and sequential writes in early BetrFS, and Bε-tree tuning is complex. It has no content addressing or build-cache semantics.

**Source.** https://www.betrfs.org/ (clone paper: https://www.usenix.org/system/files/fast20-zhan.pdf)

### TABLEFS

**Design.** A stacked filesystem that stores all metadata and tiny files as key-value pairs in a LevelDB LSM-tree on top of an object-store filesystem; a POSIX layer translates namespace operations into KV operations.

**Contributes.** A clean demonstration that an LSM is a viable metadata index: the paper reports 50% to 1000% improvement over conventional filesystems for metadata-intensive workloads. It informs our metadata/index split and gives a warning about readdir.

**Insufficient / dead end.** Directory scans and large-file I/O suffer, there is double caching (LSM plus underlying FS), LevelDB compaction competes with foreground operations, and it is not maintained. It is a concept proof, not an operational filesystem.

**Source.** https://www.usenix.org/conference/atc13/technical-sessions/presentation/ren

### IndexFS

**Design.** Distributed metadata middleware over PVFS, Lustre or HDFS, using per-directory partitioning, stateless caching, bulk insertion and compound operations to scale to 128 metadata servers in the paper.

**Contributes.** Evidence that a metadata service can scale horizontally, and a toolbox of techniques (bulk insertion, compound RPCs, hot-directory caching) that apply locally as batching strategies.

**Insufficient / dead end.** It is cluster/HPC oriented, adds a network hop, and is complex. It does not address local CI workspace semantics, content deduplication or build caching, and its per-machine throughput (3,000-10,000 ops/s) is modest by modern NVMe standards.

**Source.** https://dl.acm.org/doi/10.1109/SC.2014.25

### CFFS (Composite-File File System)

**Design.** Maps many logical small files into a single physical inode ("composite file") with extra per-file information, so files accessed together share the inode, indirect blocks and allocation. FAST '16.

**Contributes.** It attacks per-inode overhead directly, and its access-pattern grouping lens is useful for build outputs (e.g. `.o`, `.d` and generated headers). It quantifies how much of small-file cost is redundant metadata.

**Insufficient / dead end.** It violates per-file identity expectations (hardlinks, permissions, independent truncation) unless carefully emulated; choosing groups is hard; there is no dedup or writable-workspace story. Research prototype.

**Source.** https://www.usenix.org/conference/fast16/technical-sessions/presentation/zhang-shuanglong

### ScaleFS

**Design.** Decouples the in-memory filesystem from its on-disk representation using per-core operation logs; commutative operations do not conflict, and logs are checkpointed into the disk image. SOSP '17.

**Contributes.** A concrete design for multicore metadata scalability: per-core logs are a promising structure for a build farm with many parallel writers, and it shows that cache-line conflicts, not just I/O, can be the bottleneck.

**Insufficient / dead end.** It focuses on metadata scalability, not the data path or CI semantics; recovery/checkpointing is complex; it was evaluated on an 80-core machine, not a typical CI runner. No content addressing or dedup.

**Source.** https://dl.acm.org/doi/10.1145/3132747.3132779

### SplitFS

**Design.** Splits a persistent-memory filesystem into a user-space library filesystem that handles data operations (mmap, loads/stores) and a kernel filesystem (ext4) that handles metadata. SOSP '19.

**Contributes.** The "split responsibilities" idea maps directly onto our design space: metadata in the kernel, bulk data on a fast path (FUSE passthrough, direct I/O, or a DAX-like mapping), with the metadata path kept efficient.

**Insufficient / dead end.** It is persistent-memory specific, ext4 metadata remains a bottleneck, and it does not address content dedup or namespace semantics. The split helps data throughput more than metadata churn.

**Source.** https://www.cs.utexas.edu/~vijay/papers/sosp19-splitfs.pdf

---

## 4. Content-addressed and clone-based filesystems

### ABFS / CASFS (Google)

**Design.** CASFS is a Linux kernel module presenting a POSIX filesystem whose files and directory trees are addressed by Git SHA content hashes exposed through extended attributes; content is lazy-loaded from a local cache or a remote CAS server through a user-space `Cacheman`. ABFS layers a build service on top: "tapping" records the true files read, written or deleted by a process tree, two-phase build caching validates a candidate's recorded read patch against the current mount before replaying its write patch, and workspaces share one content-addressed object store.

**Contributes.** This is the closest system to our thesis: content-addressed VFS + lazy materialization + build-action cache + CI, all sharing one object model. It demonstrates metadata-only checkouts, hidden/over-declared dependency discovery at the filesystem level, and cross-workspace blob sharing. Its 2024 defensive publication also lays out the Merkle Tree File System design.

**Insufficient / dead end.** It is bound to Git's object model and SHA hashes, needs a server plus local cache daemon, is a Linux kernel module, and puts network latency on the read-fault path. I found architecture documentation but no independent performance evaluation **[unverified]**, and it is very new (open-sourced 2026). It also does not publish a design for high-contention parallel metadata operations beyond tap tracking.

**Source.** https://github.com/google/abfs (architecture: https://github.com/google/abfs/blob/main/doc/ARCHITECTURE.md; CASFS: https://github.com/google/abfs-casfs; earlier disclosure: https://www.tdcommons.org/dpubs_series/7097)

### VFS for Git / Scalar / GVFS

**Design.** VFS for Git virtualizes the working tree of a huge Git repository so files appear on demand while Git and tools see a normal directory. Scalar later dropped the virtualization layer and relies on sparse-checkout, FSMonitor and repository maintenance instead.

**Contributes.** Proof that on-demand projection works at enormous repository scale, and a cautionary tale: tool compatibility and cache invalidation are the hard parts, not the concept. The eventual solution changed Git's own workflow rather than interposing a filesystem.

**Insufficient / dead end.** VFS for Git has been superseded by Scalar, and the virtualization architecture was abandoned in favor of sparse checkout. It originated on Windows around ProjFS, breaks IDEs/build tools that do not tolerate unmaterialized files, and has no CI/build-cache story. The architectural retreat is the lesson.

**Source.** https://github.com/microsoft/VFSForGit and https://github.com/microsoft/scalar

### APFS `clonefile`

**Design.** APFS supports copy-on-write clones: `clonefile()`, `clonefileat()` and `fclonefileat()` create a file sharing extents with a source on the same volume; writes to either side are private COW. Apple documents clones as copies of a file or directory that occupy no additional space until modified.

**Contributes.** Near-zero-cost workspace and artifact copies, exposed as a normal OS primitive (also behind `cp -c`). It is the clearest demonstration that per-file extent sharing is practical deduplication if you accept per-file metadata.

**Insufficient / dead end.** Each clone still has its own inode and metadata, there is no global content-addressed dedup (two identical files are only shared if cloned from the same source), it is same-volume only, and it is APFS/macOS-specific. It has no build semantics.

**Source.** https://developer.apple.com/documentation/foundation/about-apple-file-system

### ReFS block cloning

**Design.** ReFS block cloning (`FSCTL_DUPLICATE_EXTENTS_TO_FILE`) makes a destination file share clusters with a source range without copying data. It is used by Dev Drive and Windows copy tools.

**Contributes.** The same COW-extent idea as APFS, and evidence that OS vendors now expose clones explicitly for developer workloads (Dev Drive targets source code and builds).

**Insufficient / dead end.** It is a per-file extent operation, same-volume, Windows-only, with no CAS and full per-clone metadata. It is a primitive, not a filesystem design for CI.

**Source.** https://learn.microsoft.com/en-us/windows-server/storage/refs/block-cloning

---

## 5. User-space and interposition

### FUSE

**Design.** A kernel module plus user-space library that let an ordinary process implement a filesystem; the kernel forwards VFS requests to the daemon and the daemon replies.

**Contributes.** The fastest way to prototype CI semantics (lazy files, CAS, tracing) without kernel work. GVFS, stargz, Nydus's FUSE mode and SOCI all use it, which makes it the de facto control plane for lazy filesystems.

**Insufficient / dead end.** Context switches and data copies are expensive: "To FUSE or Not to FUSE" (FAST '17) measured degradation up to 83% even when optimized, depending on workload and hardware. mmap and page-cache interactions are tricky, and a daemon crash can hang the mount. It is fine for the control plane, not for the hottest metadata path.

**Source.** https://docs.kernel.org/filesystems/fuse.html and https://www.usenix.org/conference/fast17/technical-sessions/presentation/vangoor

### FUSE passthrough

**Design.** Lets a FUSE daemon register a backing file; subsequent read, write and mmap operations on the FUSE file are executed by the kernel directly against that backing file, bypassing the daemon. Merged in Linux 6.9.

**Contributes.** Exactly the hybrid we may want: FUSE handles namespace and lazy policy, while hot file I/O goes native. It preserves user-space flexibility without paying the data-copy tax.

**Insufficient / dead end.** Only regular-file I/O is bypassed; metadata operations still pay the FUSE cost, and the design needs a backing file plus setup. It does not solve dentry/inode scalability or build-cache semantics.

**Source.** https://docs.kernel.org/next/filesystems/fuse-passthrough.html

---

## 6. Lazy-loading container filesystems

### eStargz / Stargz

**Design.** A backward-compatible extension of OCI gzip layers into seekable tar.gz files with a TOC JSON as the last tar entry and a footer pointing to it. Per-file/chunk digests allow lazy pull and independent verification, and landmark entries encode prefetch priority.

**Contributes.** It demonstrates metadata-first materialization (fetch TOC, mount, then fetch chunks), per-chunk verification, and workload-based prefetch. The TOC is effectively a readdir index for a read-only tree.

**Insufficient / dead end.** It is a read-only image format with per-file/chunk network faults, FUSE overhead, and no writable workspace or build cache. Dedup is chunk-level inside the image, not across workspaces or jobs.

**Source.** https://github.com/containerd/stargz-snapshotter/blob/main/docs/estargz.md

### Nydus

**Design.** Container image acceleration built on RAFS: metadata (a bootstrap Merkle tree of inodes) is separated from data blobs split into 1 MB content-addressed chunks. It supports chunk deduplication, compression, prefetch hints, FUSE/virtiofs, and (RAFS v6) EROFS-compatible in-kernel mounts.

**Contributes.** A clean metadata/data split, cross-layer chunk dedup, a prefetch table, and an evolution path from user-space FUSE to in-kernel EROFS for speed. It is the best public example of a filesystem-shaped image format.

**Insufficient / dead end.** It is a read-only container image service with a daemon and a conversion step; chunk size is a fixed tradeoff; there is no mutable build workspace and no design for metadata write churn.

**Source.** https://nydus.dev/ and https://github.com/dragonflyoss/nydus/blob/master/docs/nydus-design.md

### SOCI (Seekable OCI)

**Design.** Builds a SOCI index (manifest plus per-layer zTOCs) beside an unmodified OCI image; a containerd snapshotter lazily loads image content using the index, with optional prefetch. Index Manifest v2 does use a build-time conversion step.

**Contributes.** Decoupling the index from the image preserves signatures and avoids conversion in v1; the zTOC maps compressed offsets; it shows lazy loading can be deployed without changing the image format.

**Insufficient / dead end.** It is read-only, FUSE-based, with index build cost and no metadata writes; it only targets container startup. The v2 move back to conversion illustrates the tension between compatibility and optimal layout.

**Source.** https://github.com/awslabs/soci-snapshotter and https://aws.amazon.com/about-aws/whats-new/2022/09/introducing-seekable-oci-lazy-loading-container-images

---

## 7. Storage engines

### LSM-tree family (RocksDB, LevelDB)

**Design.** LSM-trees buffer writes in memory, flush sorted runs, and compact them in the background; RocksDB is an embeddable LSM key-value store with a WAL, memtables, SST files, Bloom filters, column families and leveled/tiered compaction.

**Contributes.** The canonical write-optimized index for metadata. TABLEFS used LevelDB, and compaction policy (leveled vs tiered) can be tuned for a build farm's read/write mix; Bloom filters help negative lookups in a namespace.

**Insufficient / dead end.** Compaction causes write and space amplification plus tail-latency spikes; there is no namespace or POSIX semantics; it needs a separate data store; and garbage collection of old versions is non-trivial. A KV store alone does not answer inode/dentry lifetime questions.

**Source.** https://rocksdb.org/ and https://github.com/facebook/rocksdb/wiki/Compaction

### WiredTiger

**Design.** MongoDB's storage engine: a B+tree with copy-on-write checkpoints, row and column stores, block compression, and transactions with hazard pointers.

**Contributes.** A mature general-purpose engine showing that COW checkpoints and compression can coexist with transactional metadata. It is a useful B-tree counterpoint to the LSM family.

**Insufficient / dead end.** B-tree random writes are not write-optimized for metadata bursts, checkpoint and page reconciliation cost real time, and there is no namespace semantics. It is an engine, not a filesystem.

**Source.** https://source.wiredtiger.com/mongodb-8.0/arch-btree.html

### Bw-tree

**Design.** A latch-free B-tree in which updates are delta records prepended to logical pages; an in-memory mapping table maps logical page IDs to physical locations, and consolidation/GC happen in the background.

**Contributes.** A design for high-concurrency metadata updates without lock contention, aligned with ScaleFS's finding that cache-line conflicts matter. Delta records are effectively a per-page log.

**Insufficient / dead end.** The SIGMOD '18 evaluation found that a well-implemented Bw-tree does not automatically beat a simple B+tree, and GC/consolidation plus memory overhead are serious. It has no filesystem semantics.

**Source.** https://hyeontaek.com/papers/openbwtree-sigmod2018.pdf

---

## 8. Workload evidence and adjacent build/CI systems

### A Five-Year Study of File-System Metadata

**Design.** Longitudinal snapshots of 63,398 Windows PC file systems from 2000-2004, analyzing file size, age, type, directory size and namespace structure.

**Contributes.** Most files are 4 KB or smaller, directories are small (median 2 files; 90% have 20 or fewer entries), and the fraction of locally modified content declines. That supports packing small files, colocating data with metadata, and deduplicating across machines.

**Insufficient / dead end.** It is desktop Windows data from 2000-2004, not CI or server workloads, with no build traces. Modern repositories and build trees are much larger. It is motivation, not direct evidence about CI.

**Source.** https://www.usenix.org/conference/fast-07/five-year-study-file-system-metadata

### Riker

**Design.** A forward build system that traces a build's syscalls, records a TraceIR transcript of full POSIX filesystem state (files, directories, pipes, symlinks, metadata, absence), and replays/emulates commands for incremental builds. ATC '22.

**Contributes.** It makes the case that the filesystem interface is the true dependency surface: content and metadata versions both matter, and directories plus the absence of files are dependencies. That is a strong argument for filesystem-level build caching and for modeling metadata in any CI FS.

**Insufficient / dead end.** It is a build system, not a filesystem, with tracing overhead (median 8.8% on full builds per the paper) and no storage-level dedup or lazy materialization. Correctness depends on complete syscall modeling.

**Source.** https://www.usenix.org/conference/atc22/presentation/curtsinger

### Kotinos (CI build acceleration)

**Design.** Language-agnostic CI acceleration that infers build dependencies and caches build environments from prior CI runs, skipping unaffected steps without a declared build graph. IEEE TSE 48(6), 2022.

**Contributes.** Empirical evidence from 14,364 CI records: 87.9% of builds activate at least one acceleration and 74% of accelerated builds are at least 2x faster. It validates that undeclared dependencies and environment reuse are the real CI pain.

**Insufficient / dead end.** It is a CI service, not a filesystem; it does not address storage layout or metadata, environment-level caching misses file-level sharing, and it is not something we can build on directly.

**Source.** https://ieeexplore.ieee.org/document/9311876

### Resource Usage and Optimization Opportunities in Workflows of GitHub Actions

**Design.** An empirical study of resource usage and optimization opportunities in GitHub Actions workflows. ICSE 2024.

**Contributes.** CI cost is significant (about $504/year for an average paid-tier repository), 91.2% of resources go to testing and building, and caching is adopted by only 32.9% of paid-tier repositories. That is direct motivation for build-aware storage.

**Insufficient / dead end.** It is not a filesystem paper, has no storage-level traces, and is platform-specific. It tells us the workload matters, not how to store it.

**Source.** https://dl.acm.org/doi/10.1145/3597503.3623303

---

## 9. Cross-cutting lessons

1. **Metadata is the workload.** Builds and checkouts are dominated by namespace operations (create, stat, readdir, rename, unlink, xattr) on small files, not streaming bandwidth. Every metadata system that worked here used a purpose-built index (Bε-tree, LSM, bulk-insert B-tree) or packed many files per inode. A CI filesystem should treat the metadata index as the core and data as an attachment.

2. **Content addressing buys dedup, caching and isolation, but you still need a writable POSIX view.** CASFS, Nydus, eStargz, SOCI, GVFS and clone-based filesystems all exploit shared immutable content; none replaces the writable workspace. The hard parts are hash verification, reference counting/GC, and stable inode semantics over shared content.

3. **Lazy materialization must be metadata-first and prefetch-aware.** Stargz fetches the TOC before file data, Nydus has a prefetch table, and GVFS materializes per access. Per-file faults during a build are disastrous (serialized network round trips). Expose readdir/stat from the index, prefetch by workload phase, and use passthrough or native I/O for data.

4. **POSIX/tool compatibility is the adoption gate.** OverlayFS documents non-POSIX corners, VFS for Git's virtualization was abandoned, and build tools depend on mmap, hardlinks, `d_type`, inode stability, `O_TMPFILE`, `ETXTBSY` and timestamps. A specialized filesystem must be a correct-enough POSIX filesystem, or be confined to a sandbox with explicit semantics.

5. **Write optimization moves cost; it does not remove it.** Bε-trees and LSMs win on ingest but pay compaction, GC and read amplification; COW filesystems win on clones but pay fragmentation and fsync latency; F2FS wins on flash locality but pays GC. Pick based on the read/write ratio and tail-latency SLO, and instrument GC separately.

6. **Copy granularity is the central space/locality tradeoff.** APFS, ReFS and Btrfs clones share at extent granularity; OverlayFS copies whole files; CFFS groups files; BetrFS's copy-on-abundant-write decouples logical updates from physical copies. For CI the right unit may be a project subtree or a set of build outputs, not a single file, and the filesystem should let policy choose.

---

## 10. Open questions for our design

- What is the actual read/write/metadata mix of a CI job? Public traces are scarce; we should instrument our own runners before fixing a design.
- Can we get clone semantics at subtree granularity while keeping stable POSIX inode numbers (`st_ino`, `d_ino`, `st_dev`)?
- How do we garbage-collect content-addressed data across ephemeral workspaces without global pauses or leaks?
- Is a kernel filesystem required, or is FUSE plus passthrough enough for a first prototype? The FAST '17 numbers suggest the answer depends on how much metadata traffic stays in user space.
- How do we expose build-action fingerprints to unmodified build tools: xattrs (CASFS's approach), a daemon, or a wrapper?

---

## 11. Confidence notes

- **ABFS/CASFS:** design claims come from the project's architecture document and repository READMEs. I found no independent performance evaluation; treat speed claims as **[unverified]**.
- **APFS `clonefile`:** Apple's high-level documentation describes clones for files or directories. I did not verify the exact `clonefile(2)` directory semantics or error behavior **[unverified]**; the per-file extent-sharing description is the safe part.
- **Nydus and eStargz:** I found no peer-reviewed papers for either; their descriptions come from official project documentation (and for eStargz, the format spec document). SOCI has an arXiv paper listed in search results, but I did not fetch it.
- **bcachefs:** its mainline status and current maintenance situation change quickly; I only assert that it entered mainline in 6.7 and describe its documented feature set.
- **Version-specific claims:** FUSE passthrough in Linux 6.9 is corroborated by kernelnewbies/Phoronix; other kernel feature dates are deliberately avoided.
- **BetrFS FAST '16 critique:** the "slow deletes, renames, sequential writes" line is from the FAST '16 paper's discussion of related work/TokuFS and BetrFS; I read it in the paper excerpt, not in a full re-evaluation.
