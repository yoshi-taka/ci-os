# FUSE fast paths: passthrough, io_uring, splice, writeback, DAX and virtiofs

Research note, 2026-12-15. Scope: Linux FUSE on Ubuntu 24.04 (Noble), libfuse 3.x,
with notes on virtiofs as a comparison point. "Latest" means libfuse 3.18.3
(released 2026-09-08) and kernel documentation current through Linux 7.4-rc7
(December 2026). Anything marked *unverified* needs a probe on the actual machine.

How claims are tagged (same convention as the other notes in this directory):

- **[Doc]** kernel/libfuse/Ubuntu documentation or source code.
- **[Measured]** a number reported by a paper, patch cover letter or benchmark; it was
  *not* reproduced here and is not a promise for your hardware.
- **[Inferred]** follows from versions/config but was not measured.
- **[Unverified]** no direct evidence; check it yourself.

Qualifiers such as *pre-merge*, *secondary* or *weak* narrow a tag; they do not add a
new level of confidence.

---

## 0. Short version

- **Ubuntu 24.04 ships libfuse 3.14.0-5build1** **[Doc]**
  ([packages.ubuntu.com](https://packages.ubuntu.com/noble/libfuse3-3)). That is too old
  for either modern fast path: passthrough needs libfuse **3.17.1+**, FUSE-over-io_uring
  needs libfuse **3.18.0+**. Build libfuse from source if you want them.
- **Kernel:** passthrough is mainline since **6.9** (May 2024); FUSE-over-io_uring since
  **6.14** (March 2025). Ubuntu 24.04's GA kernel is 6.8, so neither is available there.
  The HWE kernels are 6.11 (24.04.2), 6.14 (24.04.3), 6.17 (24.04.4) and 7.0 (24.04.5)
  **[Doc]** ([Ubuntu HWE docs](https://documentation.ubuntu.com/kernel/reference/hwe-kernels)).
  Install `linux-generic-hwe-24.04` and check `uname -r`.
- **Passthrough is the big win for data I/O**, because read/write/splice/mmap stop going
  through your daemon. It does nothing for metadata: `open`, `stat`, `lookup`, `create`,
  `unlink` still round-trip. It also needs `CAP_SYS_ADMIN` and conflicts with the
  writeback cache **[Doc]**.
- **io_uring is a transport optimization, not a data bypass.** Requests still go to the
  daemon; the kernel/user exchange uses shared rings instead of `read()`/`write()` on
  `/dev/fuse`. It helps most when syscall/context-switch overhead and many small
  operations dominate. It composes with passthrough (passthrough handles the data,
  io_uring handles the remaining metadata traffic).
- **splice and writeback are incremental, low-risk knobs** on ordinary FUSE. They reduce
  copies and request counts, but never remove the daemon round trip.
- **DAX is a virtiofs path in current mainline** (`FUSE_VDAX`, guest maps host page cache
  through a shared-memory window). Do not confuse it with generic `FS_DAX` on a pmem
  device. A very new extent-map passthrough path for plain `/dev/fuse` is documented for
  7.4 **[Doc]**.
- **virtiofs is a different transport for the same FUSE protocol** (virtio queues instead
  of `/dev/fuse`). Its fast path is DAX, not FUSE passthrough: the kernel source says a
  virtiofs server has no way to issue `FUSE_DEV_IOC_BACKING_OPEN` **[Doc]**
  ([fs/fuse/inode.c](https://github.com/torvalds/linux/blob/master/fs/fuse/inode.c)).

---

## 1. Mental model: these are different layers

| Thing | What changes | Does the daemon still see the I/O? | Layer |
|---|---|---|---|
| Regular FUSE | baseline | yes, every request | protocol + `/dev/fuse` |
| splice | payload moves through pipe buffers instead of copies | yes, still a request | libfuse buffer transport |
| writeback cache | kernel page cache batches dirty writes | yes, but fewer/larger requests | kernel FUSE client + VFS cache |
| Passthrough | kernel performs file data I/O on a backing file | **no** for read/write/splice/mmap | kernel FUSE client |
| FUSE-over-io_uring | request/response exchange goes through io_uring rings | yes, just cheaper transport | kernel FUSE client + libfuse |
| DAX (virtiofs) | guest maps host page cache into its address space | **no** for mapped data | virtiofs + FUSE client |
| virtiofs | FUSE protocol over virtio queues instead of `/dev/fuse` | yes (daemon on host) | transport |

They are orthogonal. Passthrough and io_uring can be combined (passthrough handles the
data, io_uring the remaining daemon traffic). Writeback caching is a separate choice: the
kernel explicitly refuses passthrough together with `FUSE_WRITEBACK_CACHE` **[Doc]**
(comment in `fs/fuse/inode.c`), so enable writeback only when passthrough is off.

Three different "zero-copy" claims get conflated in practice:

1. **splice**: avoid copying payload between kernel and daemon address space; the daemon
   still runs.
2. **passthrough**: no daemon involvement for data at all; the kernel calls the backing
   file's `read_iter`/`write_iter`.
3. **io_uring zero-copy** (2026): the daemon accesses the client's pinned pages or page
   cache folios directly through registered buffers; still a daemon request **[Doc]**
   ([FUSE-over-io_uring design](https://docs.kernel.org/filesystems/fuse/fuse-io-uring.html)).

---

## 2. Regular FUSE: where the overhead is

A request such as `read()` normally takes this path:

```
app -> VFS -> fuse.ko -> /dev/fuse (copy to request buffer)
    -> daemon read() (copy to userspace) -> filesystem logic
    -> daemon write() (copy) -> fuse.ko -> VFS -> app
```

That is two kernel/user transitions per request and at least two payload copies, plus
scheduling and wakeups. Metadata requests pay the same round trip with tiny payloads,
which is why metadata-heavy workloads hurt disproportionately.

The standard reference is Vangoor, Tarasov and Zadok, *To FUSE or Not to FUSE*,
FAST '17: depending on workload and hardware, **performance degradation can be
imperceptible or as high as -83% even when optimized, and relative CPU utilization can
increase by 31%** **[Measured]** ([USENIX abstract](https://www.usenix.org/conference/fast17/technical-sessions/presentation/vangoor)).
That is a wide range on purpose: a well-tuned multithreaded daemon with caching can be
close to native, while a naive one can be several times slower.

Useful baseline knobs before reaching for passthrough:

- multithreaded loop (`fuse_session_loop_mt`),
- large `max_write` / `max_pages`,
- page cache and writeback cache where semantics allow,
- splice for large payloads,
- avoiding per-request allocations in the daemon.

---

## 3. FUSE passthrough

### 3.1 What it does

Per open file, the daemon can tell the kernel "for this file, do data I/O directly on
this backing file". The kernel then performs `read(2)`/`write(2)` (via
`read_iter`/`write_iter`), `splice(2)` and `mmap(2)` on the lower file without a
round trip to userspace **[Doc]**
([kernel FUSE passthrough docs](https://docs.kernel.org/filesystems/fuse/fuse-passthrough.html)).
Everything else (lookup, getattr, create, unlink, setattr, xattr, ...) still goes to the
daemon.

### 3.2 Kernel API and protocol details

- Protocol **7.40** added `FUSE_PASSTHROUGH`, `max_stack_depth` in `fuse_init_out`,
  `backing_id` in `fuse_open_out`, and `FOPEN_PASSTHROUGH` **[Doc]**
  ([include/uapi/linux/fuse.h](https://github.com/torvalds/linux/blob/v6.14/include/uapi/linux/fuse.h)).
- Init: kernel offers `FUSE_PASSTHROUGH` (`1ULL << 37`). The daemon replies with the
  flag and a non-zero `max_stack_depth` (bounded by `FILESYSTEM_MAX_STACK_DEPTH`).
- Open reply: `fuse_open_out.open_flags |= FOPEN_PASSTHROUGH` (`1 << 7`) and
  `fuse_open_out.backing_id = id`.
- Register a backing file with the FUSE device:

  ```c
  struct fuse_backing_map { int32_t fd; uint32_t flags; uint64_t padding; };

  #define FUSE_DEV_IOC_MAGIC       229
  #define FUSE_DEV_IOC_BACKING_OPEN  _IOW(229, 1, struct fuse_backing_map)
  #define FUSE_DEV_IOC_BACKING_CLOSE _IOW(229, 2, uint32_t)

  int backing_id = ioctl(fuse_dev_fd, FUSE_DEV_IOC_BACKING_OPEN, &map);
  /* ... later ... */
  ioctl(fuse_dev_fd, FUSE_DEV_IOC_BACKING_CLOSE, &backing_id);
  ```

  The open ioctl returns a positive `backing_id`; zero is not a valid id. The backing fd
  is the already-opened lower file (or a directory on recent kernels, per the libfuse
  header).
- `FUSE_PASSTHROUGH_V2` (newer kernels) adds a 64-bit `backing_id_64` and
  `FUSE_DEV_IOC_BACKING_CREATE` for extent maps over DAX devices **[Doc]**
  ([FUSE extent map passthrough](https://www.kernel.org/doc/html/next/filesystems/fuse/fuse-extent-map.html)).
  That is beyond the 6.9 interface described here.

### 3.3 libfuse API

libfuse 3.17.1 is the first *officially released* libfuse with passthrough (3.17 was never
officially released) **[Doc]**
([release notes](https://github.com/libfuse/libfuse/releases/tag/fuse-3.17.1)):

- `FUSE_CAP_PASSTHROUGH` (`1UL << 29`) in `fuse_common.h`;
- `fuse_passthrough_open(fuse_req_t req, int fd)` returns a positive backing id or 0;
- `fuse_passthrough_close(fuse_req_t req, int backing_id)`;
- `fuse_file_info.backing_id`;
- `fuse_conn_info.max_backing_stack_depth`, with `FUSE_BACKING_STACKED_UNDER` (0) and
  `FUSE_BACKING_STACKED_OVER` (1) **[Doc]**
  ([fuse_common.h](https://github.com/libfuse/libfuse/blob/fuse-3.18.3/include/fuse_common.h)).

The canonical example is `example/passthrough_hp.cc`:

```c
static void sfs_init(void *userdata, fuse_conn_info *conn) {
    if (!fuse_set_feature_flag(conn, FUSE_CAP_PASSTHROUGH))
        fs.passthrough = false;
    /* passthrough and writeback cache are conflicting modes */
    if (fs.timeout && !fs.passthrough)
        fuse_set_feature_flag(conn, FUSE_CAP_WRITEBACK_CACHE);
}

/* in open/create, after opening the backing file fd */
fi->backing_id = fuse_passthrough_open(req, fd);
/* in release, after the last close of the inode */
fuse_passthrough_close(req, backing_id);
```

`passthrough_hp` enables passthrough by default; `--nopassthrough` disables it, and
`--nosplice` disables the splice buffer path. The binary is built but *not installed*
(`example/meson.build`), so use `build/example/passthrough_hp`.

### 3.4 Requirements and restrictions

- Kernel `CONFIG_FUSE_PASSTHROUGH` (bool, default y, depends on `FUSE_FS`, selects
  `FS_STACK`) **[Doc]** ([fs/fuse/Kconfig](https://github.com/torvalds/linux/blob/master/fs/fuse/Kconfig)).
- Daemon needs **`CAP_SYS_ADMIN`** currently, because backing files are held by the
  kernel outside the daemon's fd table (and for stacking/shutdown-loop reasons)
  **[Doc]**. `sudo` works; so does a file capability such as
  `sudo setcap cap_sys_admin+ep ./myfs`.
- Incompatible with `FUSE_WRITEBACK_CACHE` in the kernel's current design **[Doc]**.
- `passthrough_hp` deliberately avoids `FOPEN_DIRECT_IO` when passthrough is active;
  passthrough already bypasses the page cache for data, and the two open modes conflict
  in the example's logic **[Doc]**.
- One backing id per node/backing file in the current libfuse API **[Doc]**.
- Not available on virtiofs: a virtiofs server has no `/dev/fuse` fd to issue the backing
  ioctl on **[Doc]** (kernel source comment). virtiofs's alternative is DAX.
- Backing files may themselves be on a stacked filesystem only if the daemon negotiated
  `max_backing_stack_depth = FUSE_BACKING_STACKED_OVER`; the kernel's overall stack
  depth limit is 2 **[Doc]**.

### 3.4.1 Enabling it in practice

```bash
# kernel 6.9+; check config
grep CONFIG_FUSE_PASSTHROUGH /boot/config-$(uname -r)

# libfuse 3.17.1+; passthrough_hp is in the build tree
sudo ./build/example/passthrough_hp /source /mnt

# watch backing ids being set up/closed
sudo ./build/example/passthrough_hp --debug /source /mnt
# ... then in another shell: cat /mnt/file, dd, mmap, etc.
sudo umount /mnt
```

If the kernel or libfuse lacks support, `passthrough_hp` prints a message and falls back
to normal FUSE operation; it does not fail the mount. Check with `--debug` or by reading
the backing-id messages.

### 3.5 Measured effect

These numbers predate the final mainline design (they come from the Android/LKML series
that was eventually reworked), so treat them as upper-bound evidence for "data path
matters", not as expected 6.9 results.

**[Measured]** Alessio Balsini's v12 cover letter, fio 3.24, 4 KiB, sync engine,
fsync_on_close, 35 GiB file, ext4 on SSD
([lore](https://lore.kernel.org/lkml/20210125153057.3623715-1-balsini@android.com/)):

| MiB/s | FUSE | passthrough | native |
|---|---:|---:|---:|
| read | 471 | 1791 | 1839 |
| write | 95 | 1068 | 1322 |
| randread | 25 | 860 | 1135 |
| randwrite | 76 | 813 | 1005 |

Kernel build (`make -j$(nproc)`, many small files and metadata ops) reported with the
series: FUSE 144.6 s, passthrough 133.8 s, raw filesystem 109.4 s **[Measured; the
build-time table is from the v6 posting and was described as comparable in later
postings]**. The
passthrough gain is only ~7.5% there, versus 3.8x on sequential read and ~11x on write:
**passthrough accelerates bulk data, not metadata**.

An earlier v6 posting (fio 3.21, 50 GiB file) gave read 468.9 -> 502.1 MB/s,
randread 15.8 -> 26.6 MB/s, write 58.2 -> 141.3 MB/s, randwrite 59.9 -> 75.2 MB/s,
versus bind mount 516.8/21.4/141.7/76.5 **[Measured]**
([LWN](https://lwn.net/Articles/832430)).

A practical mergerfs blog reports passthrough at "~95% native speed", 1.6 GB/s versus
800 MB/s for `cache.files=off` (single setup, vendor blog, no methodology detail)
**[Measured, weak]**
([mergerfs docs](https://trapexit.github.io/mergerfs/latest/config/passthrough)).

Recent kernel work on parallel direct writes shows the ceiling once contention is
removed: 4K `O_DIRECT` random writes on a passthrough mount went from ~423K to ~987K
IOPS at 4 jobs, and ~1.73M IOPS at 8 jobs versus ~1.69M raw XFS **[Measured]**
([LWN](https://lwn.net/Articles/1075332)). This is a niche fix, not a property of all
passthrough mounts.

---

## 4. FUSE-over-io_uring transport

### 4.1 What it does

Instead of the daemon doing `read()` and `write()` on `/dev/fuse`, it submits
`IORING_OP_URING_CMD` commands on an io_uring attached to the FUSE connection. The
kernel queues FUSE requests into per-CPU ring entries; the daemon consumes completion
queue entries (CQEs), processes the request, and replies with a
`FUSE_IO_URING_CMD_COMMIT_AND_FETCH` command that commits the old reply and fetches the
next request in one step **[Doc]**
([design docs](https://docs.kernel.org/filesystems/fuse/fuse-io-uring.html)).

What it buys: fewer syscalls, batched submission/completion, one queue per CPU core, and
CPU/NUMA affinity between the task issuing the FUSE request and the server thread. It
does **not** remove the daemon from the data path.

### 4.2 Versions, config and negotiation

- Kernel **6.14**: `CONFIG_FUSE_IO_URING` (bool, default y, depends on `FUSE_FS` and
  `IO_URING`) **[Doc]** ([fs/fuse/Kconfig](https://github.com/torvalds/linux/blob/master/fs/fuse/Kconfig)).
- Runtime module parameter `enable_uring` (bool, default **0**): the kernel code is
  `static bool __read_mostly enable_uring;` and refuses uring commands when it is 0
  **[Doc]** ([fs/fuse/dev_uring.c](https://github.com/torvalds/linux/blob/master/fs/fuse/dev_uring.c)).
  It must be set **before** mounting.
- Protocol **7.42** added `FUSE_OVER_IO_URING` (`1ULL << 41`) and the uring command
  structures **[Doc]** (`include/uapi/linux/fuse.h`).
- libfuse **3.18.0** (2025-12-18) added the userspace side; libfuse exposes
  `FUSE_CAP_OVER_IO_URING` (`1UL << 31`). Build with the meson option
  `-Denable-io-uring=true` (default true in current master) and liburing installed
  **[Doc]**. `lib/meson.build` also needs `libnuma` when uring is enabled.
- Mount options: `-o io_uring` enables it; `-o io_uring_q_depth=N` sets the queue depth
  (default 8) **[Doc]**
  ([README.fuse-io-uring](https://github.com/libfuse/libfuse/blob/master/doc/README.fuse-io-uring)).

### 4.3 Enabling it

```bash
# kernel 6.14+
grep CONFIG_FUSE_IO_URING /boot/config-$(uname -r)   # want =y
ls /sys/module/fuse/parameters/

echo 1 | sudo tee /sys/module/fuse/parameters/enable_uring
cat /sys/module/fuse/parameters/enable_uring         # Y

# libfuse 3.18+ built with uring support
sudo ./build/example/passthrough_hp -o io_uring -o io_uring_q_depth=16 /source /mnt
sudo umount /mnt
```

With `--debug-fuse`, uring-served requests are printed with a `cqe` prefix instead of
`dev` **[Doc]** (README and kernel design docs). If you see `dev`, the transport fell
back to `/dev/fuse`.

Optional persistence across boots (fuse is often built in):

```bash
# built as a module:
echo 'options fuse enable_uring=1' | sudo tee /etc/modprobe.d/fuse-uring.conf
# built-in: set the sysfs parameter from a systemd unit/tmpfiles rule at boot
```

### 4.4 Limitations and security notes

- Not all request types use io_uring: notifications (daemon-initiated) and interrupts
  still go through `/dev/fuse` **[Doc]**. The initial `FUSE_INIT` exchange also starts on
  `/dev/fuse`.
- One queue per CPU core; a reduced/customizable number is future work **[Doc]**.
- Zero-copy over io_uring is newer (Linux 7.3/7.4 era): it needs `CAP_SYS_ADMIN`, a
  buffer pool, and a per-open `FOPEN_IO_URING_ZERO_COPY` flag **[Doc]**
  ([uapi docs](https://docs.kernel.org/filesystems/fuse/uapi/fuse-uapi-io-uring.html)).
  It is not part of the 6.14 baseline.
- libfuse 3.18.0/3.18.1 had memory-safety bugs in the uring path: CVE-2026-33150
  (use-after-free, CVSS 7.8) and CVE-2026-33179 (NULL deref + leak, CVSS 5.5), fixed in
  **3.18.2** **[Doc]**
  ([advisory](https://seclists.org/fulldisclosure/2026/Mar/12)). Use 3.18.3 or newer,
  and note that the traditional `/dev/fuse` path was not affected.
- Container seccomp profiles may block `io_uring_setup`/`enter`/`register`; a public
  security writeup reports Docker 25 and containerd doing so by default
  **[Unverified here]** ([RingWraith writeup](https://abhinavagarwal07.github.io/posts/ringwraith)). Check
  your deployment if the mount silently stays on `/dev/fuse`.
- `enable_uring` is a global module parameter, not a per-mount option. On a shared
  machine, turning it on affects new FUSE mounts that request uring.

### 4.5 Measured effect

**[Measured]** Bernd Schubert's RFC v3 cover letter (pre-merge, 32-core Xeon E5-2650,
patched passthrough-hp that bypasses final reads/writes for some tests; throughput
units as reported) ([LWN archive](https://lwn.net/Articles/997400)):

| Workload | /dev/fuse | io_uring | gain |
|---|---:|---:|---:|
| paged reads, 128K, 1/8/16 jobs | 1117 / 6273 / 6373 | 1921 / 10855 / 11320 | 1.72x / 1.73x / 1.78x |
| paged reads, 1024K, 8/16 jobs | 7101 / 7660 | 10491 / 11419 | 1.48x / 1.49x |
| direct reads, 1024K, 1/4/16 jobs | 2023 / 3823 / 8520 | 3998 / 15022 / 27864 | 2.42x / 3.58x / 3.27x |
| mmap reads, 4K, 1/4/16 jobs | 130 / 503 / 2191 | 323 / 1040 / 3518 | 2.49x / 2.07x / 1.61x |
| creates/s, 1/2/4 threads | 3944 / 8580 / 16628 | 10121 / 24524 / 44426 | 2.57x / 2.86x / 2.67x |

The same cover letter notes Jens Axboe measured only ~25% improvement but half the CPU
time on a version that removed several optimizations **[Measured]**. Gains are real but
version- and workload-dependent; the final merged code is not identical to RFC v3.

For the later zero-copy work, fio `bs=1M`, 2 jobs on `passthrough_hp` showed
direct randread ~2100 -> ~2600 MB/s (+20%), buffered randread ~1900 -> ~2400 MB/s (+25%),
direct randwrite unchanged (~750 MB/s), buffered randwrite ~950 -> ~1050 MB/s (+10%)
**[Measured]** ([LWN](https://lwn.net/Articles/1054909/)).

Interpretation: io_uring does most for direct I/O and small/metadata operations; for
large buffered I/O the payload copies dominate and the transport is a smaller share.

---

## 5. splice / zero-copy buffer transfer

### 5.1 Mechanism

libfuse represents buffers as `fuse_bufvec`; entries can be memory or file descriptors
(`FUSE_BUF_IS_FD`). `fuse_buf_copy()` can use `splice()` to move payload between the
FUSE device and the daemon through a pipe instead of copying through a userspace
buffer. Relevant capabilities in `fuse_common.h`:

- `FUSE_CAP_SPLICE_WRITE` (`1 << 7`): use splice when writing to the FUSE device.
- `FUSE_CAP_SPLICE_MOVE` (`1 << 8`): try to move pages (`SPLICE_F_MOVE`) instead of copying.
- `FUSE_CAP_SPLICE_READ` (`1 << 9`): use splice when reading from the FUSE device;
  enabled by default when the kernel supports it and the filesystem implements
  `write_buf()` **[Doc]**.

`fuse_buf_copy` flags are `FUSE_BUF_NO_SPLICE`, `FUSE_BUF_FORCE_SPLICE`,
`FUSE_BUF_SPLICE_MOVE`, `FUSE_BUF_SPLICE_NONBLOCK` **[Doc]**
([fuse_common.h](https://github.com/libfuse/libfuse/blob/fuse-3.18.3/include/fuse_common.h)).
Mount options `-o splice_read`, `-o splice_write`, `-o splice_move` (and `no_` variants)
toggle the corresponding `conn->want` bits **[Doc]**.

### 5.2 What it can and cannot save

- It can avoid copying the payload into and out of the daemon's address space.
- The request header is still read normally and inspected; small requests are not worth
  splicing.
- The daemon still processes every request; there is no bypass.
- Payload size is bounded by the negotiated max pages: **32 pages default (128 KiB on
  4K pages), hard limit 256 pages (1 MiB)** in the 6.14 kernel
  (`fuse_max_pages_limit = 256` in `fs/fuse/inode.c`) **[Doc]**
  ([inode.c](https://github.com/torvalds/linux/blob/v6.14/fs/fuse/inode.c)).
  Increase `max_write`/`max_pages` in the INIT reply if your daemon wants larger transfers.

### 5.2.1 Enabling

```bash
# in the daemon's init callback: set FUSE_CAP_SPLICE_READ/WRITE/MOVE as needed
# or via libfuse mount options:
./myfs -o splice_read,splice_write,splice_move /source /mnt
# passthrough_hp: splice is on by default; disable with --nosplice
```

### 5.3 Measured effect

The FAST '17 study reports that combining the writeback cache, splice and a
multithreaded daemon improved a stackable FUSE filesystem by **25-40%** over the
unoptimized version, closing much of the gap to ext4; with writeback the kernel packed
dirty pages into up to 128 KiB WRITE requests and generated about **1/32 of the
requests** **[Measured]** ([paper PDF](https://www.fsl.cs.stonybrook.edu/docs/fuse/fuse-performance-fast17.pdf),
[ACM TOS version](https://dl.acm.org/doi/10.1145/3310148)). The abstract's worst case
remains -83%, so splice is not a cure-all.

A 2025 kernel change removed the temporary unmovable page that FUSE writeback used to
allocate and copy into; the developer reported **~45% write throughput improvement**
**[Measured]** ([LWN](https://lwn.net/Articles/1019522/)). That is a writeback-path
improvement, not the same thing as enabling `writeback_cache`, but it shows how much of
the old overhead was in the copy path.

---

## 6. Writeback cache

### 6.1 Mechanism and knobs

Normally FUSE writes go to the daemon more or less as the application issues them.
With `FUSE_WRITEBACK_CACHE` (`1 << 16`), the kernel's page cache owns dirty data and
writes it back later, batching sequential dirty pages into larger WRITE requests. The
kernel also takes over `O_APPEND` handling and may issue READ requests for files opened
write-only, so the daemon must be prepared for that **[Doc]**
([fuse_common.h](https://github.com/libfuse/libfuse/blob/fuse-3.18.3/include/fuse_common.h)).

Enable with `-o writeback_cache` or by setting `FUSE_CAP_WRITEBACK_CACHE` in
`conn->want`. **Do not combine with passthrough**: the kernel's init code explicitly
rejects the combination (`!(flags & FUSE_WRITEBACK_CACHE)` in the passthrough
negotiation) **[Doc]** ([inode.c](https://github.com/torvalds/linux/blob/master/fs/fuse/inode.c)).

### 6.2 Measured effect

- Dirty pages batched up to 128 KiB; about 1/32 of the WRITE requests; 25-40% overall
  improvement in the FAST '17 stacked-filesystem tests **[Measured]**
  ([paper](https://www.fsl.cs.stonybrook.edu/docs/fuse/fuse-performance-fast17.pdf)).
- The 2025 temporary-page removal in the writeback path gave ~45% write throughput
  **[Measured]** ([LWN](https://lwn.net/Articles/1019522/)).
- Writeback helps sequential writes most; random writes do not coalesce as well
  **[Measured]** (same FAST '17 analysis).

Trade-offs: cached dirty data can be lost if the daemon crashes before it is written
back (normal page-cache semantics), and `fsync`/close behavior must be tested. It is
usually the right default for read-write filesystems that do not need strict
write-through.

---

## 7. DAX

### 7.1 Two different DAX stories

**(a) virtiofs DAX (the mainline FUSE DAX path).** The guest maps a shared-memory
window into its address space; file data is served by mapping the host page cache
through that window, bypassing the guest page cache and avoiding copies. Kconfig is
`FUSE_VDAX` ("Virtio Filesystem Direct Host Memory Access support"), which depends on
`VIRTIO_FS`, `FS_DAX` and `DAX`; `FUSE_DAX` is a transitional symbol **[Doc]**
([fs/fuse/Kconfig](https://github.com/torvalds/linux/blob/master/fs/fuse/Kconfig)).
Mount options are `-o dax`, `-o dax=always|inode|never` (`dax` is legacy for
`dax=always`; `inode` is the default and follows per-inode `FUSE_ATTR_DAX`) **[Doc]**
([DAX docs](https://docs.kernel.org/filesystems/dax.html)). Per-inode DAX has existed
since 5.17 **[Doc]** ([LWN](https://lwn.net/Articles/877014)).

QEMU side: the DAX window is the `cache-size` parameter of the vhost-user-fs device
(e.g. `-device vhost-user-fs-pci,...,cache-size=2G`), and the guest mounts with `-o dax`
**[Doc]** ([virtiofs howto](https://virtio-fs.gitlab.io/howto-qemu.html)).

**(b) Generic DAX over a DAX-capable device.** This is the `FS_DAX`/pmem model used by
ext4/xfs. It is not the same as virtiofs DAX. In current mainline there is also an
extent-map passthrough for plain `/dev/fuse` that maps file ranges directly onto DAX
devices (`FUSE_PASSTHROUGH_V2`, `FUSE_DEV_IOC_BACKING_CREATE`, `CAP_SYS_RAWIO`), documented
for 7.4 **[Doc]**
([extent map docs](https://www.kernel.org/doc/html/next/filesystems/fuse/fuse-extent-map.html)).
It is very new; treat it as experimental.

DAX is not a general replacement for FUSE passthrough. Virtiofs DAX gives zero-copy
*data access* for mmap/read/write when the data is in the window; passthrough gives
kernel-side file I/O on a backing file for ordinary `/dev/fuse`, with full filesystem
semantics.

### 7.2 Measured effect

**[Measured]** virtiofs DAX patch numbers (fio, 4 KiB, iodepth 16, ramfs backing on the
host, cache=none): `seqwrite-libaio-multi` 320 -> 1255 MiB/s, `randwrite-psync`
32 -> 458 MiB/s, `randwrite-psync-multi` 213 -> 1343 MiB/s, `randwrite-mmap` 0 -> 663
MiB/s, `randwrite-mmap-multi` 0 -> 1820 MiB/s **[Measured]**
([LWN](https://lwn.net/Articles/813807)). The window was 64 GiB and the test data 32 GiB,
so no reclaim happened; the author explicitly warns that performance drops when the
working set exceeds the window.

A 2020 email benchmark on the same idea: `seqread-psync` 98.4 MiB/s without DAX versus
660.3 MiB/s with DAX; `seqread-psync-multi` 360.0 versus 2281.1 MiB/s **[Measured]**
([qemu-devel archive](https://lists.gnu.org/archive/html/qemu-devel/2020-12/msg03155.html)).

DAX window pressure is the catch. A secondary measurement of a kernel build reported
2m48s without DAX, 4m49s with a 64 MiB window (-70%), 3m14s with 1 GiB (-15%) and
2m41s with 4 GiB (parity) **[Measured, secondary]**
([Alibaba Cloud developer article](https://developer.aliyun.com/article/863752)).
Each 2 MiB DAX window also costs about 32 KiB of `struct page` descriptors in the
guest **[Doc]** ([LWN](https://lwn.net/Articles/877014)), so a huge window is not free.

Rule of thumb: size the DAX window to the hot working set, or per-inode DAX will not
save you from reclaim.

---

## 8. virtiofs as a comparison

virtiofs is a FUSE server on the host and a FUSE client in the guest, with the
`/dev/fuse` character device replaced by a virtio-fs device (virtqueues plus a shared
memory region). It has been in mainline since 5.4 and QEMU since 5.0 **[Doc]**
([virtiofs docs](https://docs.kernel.org/filesystems/virtiofs.html),
[virtio-fs.gitlab.io](https://virtio-fs.gitlab.io/)).

Comparison with `/dev/fuse` fast paths:

| Property | /dev/fuse + passthrough | virtiofs |
|---|---|---|
| Data bypass | kernel does I/O on a backing file | DAX window maps host page cache |
| Needs CAP_SYS_ADMIN | yes (passthrough) | no (DAX is a mount/QEMU config) |
| Metadata path | daemon | daemon on host |
| Works across VM boundary | no (same kernel) | yes |
| io_uring transport | yes (6.14+) | no: uring is a `/dev/fuse` transport |
| Writeback cache | yes, but not with passthrough | yes (virtiofs mount options) |
| Mainline since | 6.9 (passthrough), 6.14 (uring) | 5.4 |

The key architectural fact: **virtiofs cannot use FUSE passthrough**, because there is no
`/dev/fuse` connection fd on which to issue `FUSE_DEV_IOC_BACKING_OPEN` **[Doc]**
(kernel comment in `fs/fuse/inode.c`). Its data fast path is DAX instead. Conversely,
DAX's virtiofs window is not available on a plain `/dev/fuse` mount.

**[Measured]** early virtiofs numbers (fio, 4 KiB, ramfs on host, cache=none, 16 vCPUs)
show the shape: `seqread-psync` 9p 27, virtiofs 35, virtiofs+DAX 245 MiB/s;
`seqread-psync-multi` 117 / 162 / 894 MiB/s; `randread-psync` 29 / 34 / 256 MiB/s
([LWN](https://lwn.net/Articles/796887)). These are 2019 numbers on a RAM-backed host
directory - useful for relative comparison, not for absolute expectations.

---

## 9. Decision guide

| Workload / goal | First thing to try | Why |
|---|---|---|
| Large sequential read/write through a stackable FS | **passthrough** | removes daemon and copies from the data path |
| `mmap`-heavy data access | **passthrough** (or virtiofs DAX in a VM) | kernel maps/copies from the backing file directly |
| Many small metadata ops (`stat`, `open`, `create`, `unlink`) | **io_uring transport**, bigger caches, fewer requests | passthrough does nothing here; transport/locality helps |
| Small sequential writes | **writeback cache** (+ splice) | batches dirty pages into large WRITEs |
| Large payloads, no passthrough possible | **splice** + large `max_write` | avoids payload copies, still one round trip |
| Unprivileged daemon | regular FUSE + splice/writeback | passthrough needs CAP_SYS_ADMIN today |
| VM/guest sharing | **virtiofs** (with DAX if the working set fits the window) | designed for host/guest sharing |
| Strict write-through semantics | no writeback | page cache would buffer writes |
| Backing file is on a stacked FS | passthrough with `FUSE_BACKING_STACKED_OVER` | negotiate stack depth explicitly |

For a research prototype, a sensible progression is: baseline FUSE -> splice +
writeback + multithreading -> io_uring transport -> passthrough for data-heavy
workloads, measuring after each step with the same fio/xfstests workload.

---

## 10. Building newer libfuse on Ubuntu 24.04

### 10.1 Kernel first

Ubuntu 24.04's GA kernel is 6.8; that has neither passthrough nor FUSE-over-io_uring.

```bash
uname -r
sudo apt update
sudo apt install --install-recommends linux-generic-hwe-24.04
sudo reboot
uname -r                      # 6.14, 6.17 or 7.0 depending on point release
grep -E 'CONFIG_FUSE_(PASSTHROUGH|IO_URING)|CONFIG_VIRTIO_FS|CONFIG_FUSE_(VDAX|DAX)' \
     /boot/config-$(uname -r)
ls /sys/module/fuse/parameters/
```

Want `CONFIG_FUSE_PASSTHROUGH=y` and `CONFIG_FUSE_IO_URING=y` (upstream defaults are y,
but distro configs are the authority). If an option is missing, you need a different
kernel or a custom build. On a vendor kernel (cloud/CI runner), verify rather than
assume.

`enable_uring` defaults to 0. Enable it before mounting:

```bash
echo 1 | sudo tee /sys/module/fuse/parameters/enable_uring
```

### 10.2 Build dependencies

```bash
sudo apt install -y \
  build-essential git meson ninja-build pkg-config \
  liburing-dev libnuma-dev libudev-dev \
  python3 python3-pytest gdb
```

- `liburing-dev` and `libnuma-dev` are needed for the io_uring transport.
- `libudev-dev` is optional (udev rules); without it the build warns and skips them.
- `python3-pytest` and `gdb` are only for `-Dtests=true`; disable tests to avoid them.
- `build-essential` brings gcc, g++ and make (g++ is needed for `passthrough_hp`).

Noble ships meson 1.3.2, liburing 2.5 and libfuse 3.14.0 **[Doc]**. libfuse requires
meson >= 0.60, and liburing 2.5 already has `IORING_SETUP_SQE128`,
`IORING_URING_CMD_FIXED` and `sqe->uring_cmd_flags`, which is what libfuse's configure
probe checks. Still, if you hit uring runtime issues, building the latest liburing from
source is a reasonable next step (Ubuntu 24.04 is on 2.5; 26.04 has 2.14).

### 10.3 Get and build libfuse

At the time of writing the latest stable release is **3.18.3**; the `master` branch is
3.19.0-rc0 and has newer io_uring work (buffer pools, zero-copy). For a research setup,
pin a tag for reproducibility, and consider `master` only if you need the newest uring
features.

```bash
git clone --depth 1 --branch fuse-3.18.3 https://github.com/libfuse/libfuse.git
cd libfuse

meson setup build \
  --prefix=/usr/local \
  -Dutils=true \
  -Dexamples=true \
  -Dtests=false \
  -Denable-io-uring=true

meson compile -C build
sudo meson install -C build
sudo ldconfig
```

Notes:

- `-Dutils=true` builds/installs `fusermount3` (setuid root by default; required for
  unprivileged mounts) and `mount.fuse3`.
- `-Dexamples=true` builds `passthrough_hp` in `build/example/` but does not install it.
- Watch the meson summary; it must say `io_uring support: true`. If it says false,
  liburing was not found or the header probe failed.
- You can inspect the generated config: `grep HAVE_URING build/fuse_config.h`.

### 10.4 Verify and link against the new library

```bash
/usr/local/bin/fusermount3 --version
find /usr/local -name fuse3.pc
pkg-config --modversion fuse3          # may still show 3.14 from /usr/lib
```

On Ubuntu the pkg-config file may land in a multiarch directory. Set the path
explicitly:

```bash
export PKG_CONFIG_PATH=/usr/local/lib/x86_64-linux-gnu/pkgconfig:/usr/local/lib/pkgconfig
pkg-config --modversion fuse3          # expect 3.18.3
pkg-config --cflags --libs fuse3
```

At runtime, either add the directory to `/etc/ld.so.conf.d/libfuse.conf` and run
`sudo ldconfig`, or set:

```bash
export LD_LIBRARY_PATH=/usr/local/lib/x86_64-linux-gnu:/usr/local/lib:$LD_LIBRARY_PATH
```

Keep `libfuse3-dev` installed if other packages need it; your project just has to pick
the 3.18 headers/libs first via `PKG_CONFIG_PATH`.

### 10.5 Smoke test: passthrough

```bash
sudo mkdir -p /tmp/fuse-src /tmp/fuse-mnt
echo hello | sudo tee /tmp/fuse-src/a

# CAP_SYS_ADMIN is required; run as root for the test
sudo ./build/example/passthrough_hp --debug /tmp/fuse-src /tmp/fuse-mnt

# in another shell
cat /tmp/fuse-mnt/a
dd if=/dev/zero of=/tmp/fuse-mnt/big bs=1M count=256 oflag=direct
sudo umount /tmp/fuse-mnt
```

Look for backing-id setup/close messages in the debug output. If passthrough is
unavailable, the example prints a message and continues without it.

### 10.6 Smoke test: io_uring

```bash
echo 1 | sudo tee /sys/module/fuse/parameters/enable_uring
sudo ./build/example/passthrough_hp --debug-fuse \
     -o io_uring -o io_uring_q_depth=16 /tmp/fuse-src /tmp/fuse-mnt
# in the log, requests served over the ring show 'cqe' rather than 'dev'
sudo umount /tmp/fuse-mnt
```

If the log shows `dev`, the transport did not switch: check `enable_uring`, the kernel
config, and whether libfuse was built with uring support.

### 10.7 Troubleshooting

| Symptom | Likely cause | Check / fix |
|---|---|---|
| `io_uring support: false` in meson summary | liburing missing/too old | install `liburing-dev`; `grep HAVE_URING build/fuse_config.h` |
| `-o io_uring` ignored | libfuse old or built without uring | `pkg-config --modversion fuse3`; rebuild with `-Denable-io-uring=true` |
| Passthrough silently off | kernel < 6.9, `CONFIG_FUSE_PASSTHROUGH` off, or writeback cache negotiated | `uname -r`, `/boot/config-*`, test without `-o writeback_cache` |
| `fuse_passthrough_open failed: EPERM` | daemon lacks CAP_SYS_ADMIN | run as root or `setcap cap_sys_admin+ep` |
| uring mount still uses `/dev/fuse` | `enable_uring` set after mount, or config off | set sysfs param first, remount; `grep CONFIG_FUSE_IO_URING /boot/config-*` |
| `error while loading shared libraries: libfuse3.so.4` | runtime loader finds the wrong lib | `ldd ./myfs`; set `LD_LIBRARY_PATH` or `ldconfig` |
| Mount works as root, not as user | `fusermount3` not setuid or missing | check `/usr/local/bin/fusermount3` ownership/mode |
| io_uring setup fails in a container | seccomp blocks io_uring | allow `io_uring_setup/enter/register` or use `/dev/fuse` | 

### 10.8 If this is a CI runner

Vendor kernels vary and may change weekly. Record `uname -r` and the `CONFIG_FUSE_*`
lines in the job log, and skip (rather than fail) tests when a fast path is unavailable.
`sudo` is normally available on GitHub-hosted Linux runners, and the kernel is typically
much newer than 24.04 GA - but the config and `enable_uring` default still have to be
probed. Do not assume passthrough or uring just because the kernel version is >= 6.14.

---

## 11. Consolidated measured numbers (with caveats)

| Source | Setup | Result |
|---|---|---|
| FAST '17 (USENIX) | regular FUSE, broad workload matrix | up to -83% performance even optimized; +31% relative CPU **[Measured]** |
| FAST '17 | writeback + splice + MT stackable FS | 25-40% improvement; ~1/32 of WRITE requests; 128 KiB batches **[Measured]** |
| Balsini v6, 2020 | fio 4K sync, 50 GiB, ext4/SSD | read 468.9 -> 502.1 MB/s; randread 15.8 -> 26.6; write 58.2 -> 141.3; randwrite 59.9 -> 75.2 **[Measured]** |
| Balsini v12, 2021 | fio 4K sync, 35 GiB, ext4/SSD | read 471 -> 1791 MiB/s; write 95 -> 1068; randread 25 -> 860; randwrite 76 -> 813; native 1839/1322/1135/1005 **[Measured]** |
| Passthrough series (v6 table, carried into v12) | kernel build | 144.6 s FUSE, 133.8 s passthrough, 109.4 s native **[Measured]** |
| mergerfs blog | passthrough vs direct-io | ~1.6 GB/s vs 800 MB/s; "~95% native" **[Measured, weak]** |
| FUSE-uring RFC v3, 2024 | 32-core Xeon, fio | direct 1M reads 1.55-3.58x; creates 1.2-2.9x; paged 128K 1.2-1.8x **[Measured, pre-merge]** |
| FUSE-uring zero-copy, 2026 | fio 1M, 2 jobs | reads +20-25%; buffered writes +10%; direct writes unchanged **[Measured]** |
| virtiofs v3, 2019 | fio 4K, ramfs, 16 vCPU | seqread psync 27 (9p) / 35 (vfs) / 245 (vfs+DAX) MiB/s **[Measured]** |
| virtiofs DAX, 2020 | fio 4K, 64 GiB window, 32 GiB data | seqread psync 98.4 -> 660.3 MiB/s; multi 360.0 -> 2281.1 **[Measured]** |
| virtiofs window pressure | kernel build | 64M window -70%, 1G -15%, 4G parity vs no DAX **[Measured, secondary]** |
| writeback temp-page removal, 2025 | kernel patch | ~45% write throughput **[Measured]** |
| passthrough parallel writes, 2026 | fio 4K O_DIRECT randwrite, XFS/null_blk | 423K -> 987K IOPS at 4 jobs; ~1.73M at 8 jobs vs ~1.69M raw XFS **[Measured]** |

Do not compare rows directly: different kernels, storage, CPUs and fio settings. The
numbers are useful for orders of magnitude and for understanding which layer each
optimization touches.

---

## 12. Sources

Kernel and protocol:

- FUSE overview: https://docs.kernel.org/filesystems/fuse/fuse.html
- FUSE passthrough: https://docs.kernel.org/filesystems/fuse/fuse-passthrough.html
- FUSE-over-io_uring design: https://docs.kernel.org/filesystems/fuse/fuse-io-uring.html
- FUSE-over-io_uring uapi: https://docs.kernel.org/filesystems/fuse/uapi/fuse-uapi-io-uring.html
- FUSE extent map passthrough: https://www.kernel.org/doc/html/next/filesystems/fuse/fuse-extent-map.html
- FUSE protocol header: https://github.com/torvalds/linux/blob/master/include/uapi/linux/fuse.h
- FUSE Kconfig: https://github.com/torvalds/linux/blob/master/fs/fuse/Kconfig
- FUSE inode/init code: https://github.com/torvalds/linux/blob/master/fs/fuse/inode.c
- FUSE uring device code: https://github.com/torvalds/linux/blob/master/fs/fuse/dev_uring.c
- DAX documentation: https://docs.kernel.org/filesystems/dax.html
- virtiofs documentation: https://docs.kernel.org/filesystems/virtiofs.html

libfuse:

- Releases: https://github.com/libfuse/libfuse/releases
- 3.17.1 release: https://github.com/libfuse/libfuse/releases/tag/fuse-3.17.1
- ChangeLog: https://github.com/libfuse/libfuse/blob/master/ChangeLog.rst
- io_uring README: https://github.com/libfuse/libfuse/blob/master/doc/README.fuse-io-uring
- passthrough example: https://github.com/libfuse/libfuse/blob/master/example/passthrough_hp.cc
- headers: https://github.com/libfuse/libfuse/blob/master/include/fuse_common.h and `fuse_lowlevel.h`
- meson options: https://github.com/libfuse/libfuse/blob/master/meson_options.txt

Ubuntu:

- Noble libfuse3: https://packages.ubuntu.com/noble/libfuse3-3
- Noble liburing: https://packages.ubuntu.com/noble/liburing-dev
- HWE kernels: https://documentation.ubuntu.com/kernel/reference/hwe-kernels

Papers and benchmark posts:

- Vangoor et al., FAST '17: https://www.usenix.org/conference/fast17/technical-sessions/presentation/vangoor
- PDF: https://www.fsl.cs.stonybrook.edu/docs/fuse/fuse-performance-fast17.pdf
- Balsini passthrough v12: https://lore.kernel.org/lkml/20210125153057.3623715-1-balsini@android.com/
- Passthrough v6 benchmark: https://lwn.net/Articles/832430
- FUSE-uring RFC v3 benchmarks: https://lwn.net/Articles/997400
- FUSE-uring zero-copy: https://lwn.net/Articles/1054909/
- Writeback temp-page work: https://lwn.net/Articles/1019522/
- Parallel passthrough writes: https://lwn.net/Articles/1075332
- virtiofs early numbers: https://lwn.net/Articles/796887
- virtiofs DAX numbers: https://lwn.net/Articles/813807
- virtiofs DAX window pressure (secondary): https://developer.aliyun.com/article/863752
- Per-inode DAX: https://lwn.net/Articles/877014
- Mergerfs passthrough: https://trapexit.github.io/mergerfs/latest/config/passthrough
- libfuse uring CVEs: https://seclists.org/fulldisclosure/2026/Mar/12
