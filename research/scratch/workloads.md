# CI and coding-agent workload characteristics

Research notes for the CI-OS filesystem design project. Compiled 2026-12-14.

Scope: git clone/checkout/worktree, package managers, compilation/linking, test execution,
archive extraction, CI cache save/restore, coding agents doing file search/read/edit, parallel
workspaces, and workspace create/destroy. It ends with GitHub-hosted runner specs and a synthesis
of the numbers relevant to filesystem design.

## Evidence labels

Numbers are separated by how they were obtained. Do not treat a `[V]` or `[C]` as an independent
measurement.

| Label | Meaning |
|---|---|
| `[M]` | Measured by an independent party, with a described method or raw data |
| `[V]` | Vendor-run benchmark: a company measured its own or a competitor's product. Method is usually documented, but there is an interest |
| `[C]` | Vendor claim or marketing number, without reproducible raw data |
| `[D]` | Derived: arithmetic that I did on top of a measured number (e.g. bytes / file count). Not itself measured |
| `[H]` | Hypothesis or estimate, not measured |
| `[G]` | Gap: no usable public data found |

Wall-clock numbers from different machines and years are not directly comparable. I keep the
source's own conditions next to each number.

---

## 1. GitHub-hosted runners (as of 2026-12-14)

Source: GitHub Docs, *GitHub-hosted runners reference*
(https://docs.github.com/en/actions/reference/runners/github-hosted-runners).

### 1.1 Standard runners, public repositories

| VM / container | CPU | RAM | Storage listed | Arch | Labels |
|---|---:|---:|---:|---|---|
| Linux | 4 | 16 GB | 14 GB SSD | x64 | `ubuntu-latest`, `ubuntu-24.04`, `ubuntu-22.04`, `ubuntu-26.04` |
| Linux | 4 | 16 GB | 14 GB SSD | arm64 | `ubuntu-24.04-arm`, `ubuntu-22.04-arm`, `ubuntu-26.04-arm` |
| Linux (`ubuntu-slim`) | 1 | 5 GB | 14 GB SSD | x64 | container on a shared VM, not a full VM |
| Windows | 4 | 16 GB | 14 GB SSD | x64 | `windows-latest`, `windows-2025`, `windows-2022` |
| Windows | 4 | 16 GB | 14 GB SSD | arm64 | `windows-11-arm` |
| macOS | 4 | 14 GB | 14 GB SSD | Intel | `macos-15-intel`, `macos-26-intel` |
| macOS | 3 (M1) | 7 GB | 14 GB SSD | arm64 | `macos-latest`, `macos-15`, `macos-26` |

### 1.2 Standard runners, private repositories

| VM | CPU | RAM | Storage listed | Arch |
|---|---:|---:|---:|---|
| Linux | 2 | 8 GB | 14 GB SSD | x64 |
| Linux | 2 | 8 GB | 14 GB SSD | arm64 |
| Windows | 2 | 8 GB | 14 GB SSD | x64 / arm64 |
| macOS | 4 Intel or 3 (M1) | 14 GB / 7 GB | 14 GB SSD | Intel / arm64 |

The docs state that, except for single-CPU runners, each runner is a **new VM**, and that Linux
standard runners may run on either AWS or Azure (multi-cloud pool). Windows and non-multicloud
Linux runners run on Azure VMs. The `14 GB SSD` figure is what the docs table lists as storage;
the underlying device model is not documented. `[M]` for the published specs, `[G]` for the
device model.

arm64: 4 vCPU in public repos and 2 vCPU in private repos. The public arm64 runners are
Cobalt 100-based (Arm) according to GitHub's 2025-01-16 changelog
(https://blog.github.com/changelog/2025-01-16-linux-arm64-hosted-runners-now-available-for-free-in-public-repositories-public-preview/).
Public arm64 went GA 2025-08-07; private-repo arm64 standard runners arrived 2026-01-29
(https://blog.github.com/changelog/2026-01-29-arm64-standard-runners-are-now-available-in-private-repositories/).

### 1.3 Measured disk behaviour of a hosted runner

Depot measured an `ubuntu-22.04` runner with `fio` `[V]` (2024-era, vendor blog with raw test
commands): https://depot.dev/blog/uncovering-disk-io-bottlenecks-github-actions-ci

| Metric | Value |
|---|---:|
| Sequential read, 1 MiB | ~209 MB/s |
| Sequential write, 1 MiB | ~209 MB/s |
| 4 KiB read IOPS | ~51 K |
| 4 KiB write IOPS | ~57 K |
| 4 KiB random read IOPS | ~9,370 |
| 4 KiB random write IOPS | ~3,290 |

Depot's interpretation is that the symmetric ~209 MB/s cap is an imposed VM bandwidth limit
rather than a physical disk limit `[V]`. Treat that as their inference, not a measurement.

### 1.4 Runner scheduling

CI Bench (maintained by Vitko, a runner vendor, with public raw data) measured GitHub's job queue
time in October 2026 `[V]`: median **3.0 s**, p95 **4.0 s** for `ubuntu-latest` (2 vCPU) and for
the 4 vCPU larger runner
(https://cibench.com/github-actions-runner-queue-and-start-time). Queue is `started_at - created_at`
from GitHub's jobs API; it does not decompose VM image preparation.

---

## 2. Git: clone, checkout, worktree

### 2.1 Repository shape

Linux kernel, `git-sizer --verbose` in 2018 `[M]` (GitHub blog, raw output shown):
https://github.blog/developer-skills/github/measuring-the-many-sizes-of-a-git-repository/

| Property | Value |
|---|---:|
| Commits | 723 K (525 MiB) |
| Trees | 3.40 M (9.00 GiB) |
| Tree entries | 264 M |
| Blobs | 1.65 M (55.8 GiB) |
| Largest blob | 13.5 MiB |
| Checkout: files | **62.3 K** |
| Checkout: total file size | **747 MiB** |
| Checkout: directories | 4.38 K |
| Max path depth | 14 |
| Max path length | 134 B |

Derived averages `[D]`: ~12 KiB per checked-out file; ~35 KiB per blob; the largest blob is
~400× the average blob. That is a heavy tail, not a uniform size distribution.

Other repo shapes:

| Repo | Facts | Source |
|---|---|---|
| Linux kernel | 2.17 M blobs, 4.62 M trees, 968.5 K commits, 4,000 MB packed | GitHub clone study, 2020 `[M]` (https://github.blog/open-source/git/git-clone-a-data-driven-study-on-cloning-behaviors/) |
| Linux kernel | 95,299 files, 2.0 GB working tree | git-sprout README, 2026 `[V]` (https://github.com/alltuner/git-sprout) |
| Linux kernel | ~4.6 GB full clone; blobless clone 1.4 GB + 243 MB checkout | GitButler, 2024 `[V]` (https://blog.gitbutler.com/git-tips-3-really-large-repositories) |
| Chromium | 493,140 tracked files; 445,491 indexable documents | FlashGrep benchmark, 2026 `[V]` (https://raw.githubusercontent.com/openBitFun/FlashGrep/main/docs/chromium_query_benchmark_2026-07-25.md) |
| Chromium | >20 GB repository; full clone "can easily take an hour"; checkout ~6.6 GB in a partial-clone example | GitButler `[V]`; Chromium partial-clone gist `[V]` (https://gist.github.com/realgenekim/196e68f37e5ebeebd056d1fce73af111) |
| Windows | 3.5 M files, 270–300 GB repo | Microsoft, 2017 `[M]` (https://devblogs.microsoft.com/devops/announcing-gvfs-git-virtual-file-system/) |

### 2.2 Clone duration

GitHub's 2020 controlled load test on GitHub Enterprise Server `[M]`, Linux repo:

| Clone type | Avg response time | Git CPU per clone |
|---|---:|---:|
| Full | **5 min** | 60 s |
| Shallow (`--depth=1`) | **1.2 min** (4× faster) | 40 s |
| Treeless (`--filter=tree:0`) | **2.4 min** | 120 s |
| Blobless (`--filter=blob:none`) | **3 min** | 130 s |

`jquery/jquery` full clone averaged 2,000 ms vs 300 ms shallow. `apple/swift` averaged 50 s full vs
8 s shallow. These are server-side load-test averages, not laptop wall time.

GitButler on a developer machine `[V]`: Linux full clone 4.6 GB / ~20 min; blobless 1.4 GB +
243 MB checkout / ~4.5 min. Chromium full clone "can easily take an hour" at >20 GB. The spread
between 5 min (server-side, 2020) and 20 min (laptop, 2024) is machine and network, not
incompatible facts.

CI systems usually clone shallow or partial. The checkout step is therefore often a pack read
plus a full working-tree write, not a full-history download.

### 2.3 Checkout and status

Microsoft, 2017, on the 3.5 M-file Windows repo `[M]`:

| Operation | Vanilla Git | With GVFS |
|---|---:|---:|
| Clone | 12+ hours | minutes |
| Checkout | up to 3 hours | 30 s |
| `git status` | ~10 min | 4–5 s |

A typical developer only hydrates 50–100 K of the 3.5 M files. This is the clearest public example
that metadata work (stat, index, path walk) can dominate a checkout as much as data copying does.

Chromium `[V]` (GitButler): `git status` 5.931 s on the full checkout; after
`git sparse-checkout set build base` (2% of tracked files) 0.386 s. Git's filesystem monitor made
status "20× faster" on Chromium. Commit-graph data on Linux: `git rev-list v5.19` 6.94 s → 0.98 s;
`git merge-base v5.0 v5.19` 2.59 s → 0.24 s.

### 2.4 Syscall mix of a clone

There is very little public syscall-level data. The best raw trace I found is a 2015 git mailing
list thread where a user ran `strace -cf` on `git clone https://github.com/git/git` to NFS,
with git 1.8.4.2 `[M]` (https://kernelthread.org/m/20150605122921.GA7586@peff.net). The clone had
185,964 objects and checked out 2,795 files. Top calls:

| Syscall | Calls | Per checkout file `[D]` | Per object `[D]` |
|---|---:|---:|---:|
| `futex` | 386,835 | 138 | 2.1 |
| `getdents` | 374,712 | 134 | 2.0 |
| `open` | 190,550 | 68 | 1.02 |
| `close` | 190,425 | 68 | 1.02 |
| `access` | 188,859 | 68 | 1.02 |
| `pread` | 141,390 | 51 | 0.76 |
| `read` | 37,450 | 13.4 | 0.20 |
| `write` | 37,313 | 13.3 | 0.20 |
| `lstat` | 4,067 | 1.45 | 0.02 |
| `fstat` | 2,975 | 1.06 | 0.02 |
| `mmap` | 298 | 0.11 | 0.002 |

Metadata calls (`open`+`close`+`access`+`getdents`+`lstat`+`fstat`) total 952,805 vs 216,153 data
calls (`pread`+`read`+`write`): **4.4:1 metadata:data by call count** `[D]`.

Caveats: this is an old git, over NFS, and it hit a known bug where the pack directory was
re-read for every object collision check. It is a worst case, not a modern baseline. The same
thread shows the practical cost: clone to local disk 8.2 s vs NFS 58.7 s; after the fix, NFS
12.3 s. The value of the trace is the shape it exposes: roughly one `open`/`access`/`close` set
per object, two `getdents` per object, and data I/O in ~13 chunks per checked-out file.

For a normal directory walk, a 2022 blog post measured a Go CLI over 30,600 files in 1,861
directories (224 MiB) with `strace -c` `[M]`
(https://segflow.github.io/post/strace-c-fast-cli/):

| Metric | Naive | Fixed |
|---|---:|---:|
| `newfstatat` | 216,061 (7.1/file) | 1 |
| `read` | 194,731 (6.4/file) | 61,203 (2.0/file) |
| `openat` / `close` | 32,462 / 32,462 (1.06/file) | same |
| Total syscalls | 664,447 | 217,161 |
| Wall time (warm cache) | ~320 ms | ~270 ms |

This is the useful baseline for "one open, one close, two reads per small file"; the 7 stats per
file were an application bug, not a filesystem requirement.

### 2.5 Worktrees

A worktree shares `.git/objects` but materializes a full working tree. N worktrees means N working
trees plus N indexes.

Zit benchmark `[V]` (https://getzit.org/benchmarks), 1,000/10,000/30,000 files, median of 3 rounds,
macOS APFS, 16 cores:

| Files | At once | Arm | Create all | Destroy all | Disk used |
|---:|---:|---|---:|---:|---:|
| 30,000 | 1 | `git worktree` | 2,612 ms | 1,868 ms | 133 MB |
| 30,000 | 1 | CoW clone | 394 ms | 1,113 ms | 10 MB |
| 30,000 | 10 | `git worktree` | 23,404 ms | 21,998 ms | 1,390 MB |
| 30,000 | 10 | CoW clone | 3,606 ms | 19,907 ms | 98 MB |
| 1,000 | 1 | `git worktree` | 412 ms | 134 ms | 4 MB |
| 1,000 | 1 | CoW clone | 64 ms | 39 ms | 0 MB |

Same benchmark on a GitHub Actions `ubuntu-latest` runner (2 cores), 10 workspaces of the
30,000-file repo `[V]`: ext4 worktree create 10.4 s / destroy 5.5 s / 1,265.6 MB; btrfs worktree
19.8 s / 13.0 s / 24.1 MB; CoW on ext4 10.5 s / 4.9 s (ext4 has no reflink, so it is a checkout).

Other worktree measurements:

- git-sprout `[V]`: Linux kernel worktree = **1,816 MB**, CoW clone = **36 MB** (95,299 files,
  2.0 GB tree). For a 250 MB / 2,000-file repo, 0.85 s vs 0.21 s. The author explicitly says the
  pitch is disk, not speed: on the kernel the two commands finish within 0.5 s of each other.
- Gitta `[V]`: 100 MB tree / 100 files, 16 agent workspaces: CoW **101 MB, 1.5 s**; git worktree
  **1,601 MB, 6.1 s**; full copy **3,214 MB, 11.6 s** (ext4 in a 2-CPU container, 8 GB RAM).
- Concurrency: Zit reports `git worktree add/remove` had to be retried **82 times** across a
  100-agent run because concurrent calls raced inside git; 0 retries at 10 agents `[V]`.

---

## 3. Package managers

### 3.1 npm, pnpm, Yarn, Bun on one project

The Stack Sentinel benchmark, 2026-12-05 `[M]` with a documented method
(https://thestacksentinel.com/lab/npm-vs-pnpm-vs-yarn-vs-bun). Large project: 1,628 packages,
63 direct dependencies, Next.js/NestJS/MUI/Apollo/etc., installed in a container with a local
registry mirror, 8 CPUs, tmpfs, lifecycle scripts off, medians of 11 rounds.

| Tool | CI install (lockfile, empty cache) | Clean install | Files written into project | Project+cache on disk | Peak RSS |
|---|---:|---:|---:|---:|---:|
| npm 12.2.3 | 29.3 s | 44.0 s | 83,831 | 1,447 MB | 1,532 MB |
| pnpm 12.26.0 | 2.91 s | 2.19 s | 77,812 | 1,616 MB | 2,115 MB |
| Yarn 4.19 PnP | 7.54 s | 16.8 s | **392** | 1,163 MB | 4,594 MB |
| Yarn 4.19 node_modules | 14.2 s | 23.7 s | 84,941 | 2,176 MB | 4,601 MB |
| Bun 1.4.5 | **881 ms** | **1.41 s** | 85,922 | **1,125 MB** | **640 MB** |

Caveats from the authors: one Windows/WSL2 machine, files in tmpfs, no lifecycle scripts, two
projects only. On a real SSD a tool that writes many files loses more time than here. The file
counts are the important shape: a ~1 GB dependency graph is **77–86 K files**, i.e. tens of
thousands of small files, regardless of manager. Yarn PnP is the outlier because it stores zips
instead of unpacking.

Derived average `[D]`: ~13–23 KiB per file across these trees. Small-file metadata dominates.

A separate Next.js measurement `[V]` (Wipzy, macOS APFS, 2026-12-02,
https://wipzy.app/blog/git-worktree-node-modules): 439 packages, **21,756 files**, 494 MB
`node_modules`. First `npm install` with empty cache: 137 s, 1.10 GB added including 570 MB of
npm cache. Warm `npm ci` in each new worktree: 4.7–5.2 s, 513–521 MB added. Five worktrees:
24.6 s and 2.59 GB.

### 3.2 pnpm's hardlink store

pnpm keeps a content-addressable store and imports packages into each project as hard links
(Linux/Windows), clones/reflinks (macOS, or btrfs on Linux), or copies as a fallback:
https://pnpm.io/motivation and https://pnpm.io/settings/node-modules. Hard links mean the same
inode is visible from every project; the data blocks are written once.

The pnpm docs include a measured overlayfs case `[V]`
(https://pnpm.io/settings/node-modules): a 13-project workspace, 2,074 packages, store fully
populated, 8 CPUs, rootless podman on btrfs with `metacopy` off.

| `packageImportMethod` | Link phase | System time | Written |
|---|---:|---:|---|
| `auto` (hardlink) | 2.1 s | 8.0 s | 36.7 K files copied up, 366 MB |
| `copy` | 1.5 s | 5.6 s | 874 MB |

69 K links were made. A hardlink to a lower overlay layer succeeds but copies the file up first;
the docs' point is that a "hardlink" install can quietly become a data copy on overlayfs. In the
ordinary same-filesystem case, linking is pure metadata: no file data is written.

pnpm's global virtual store (https://pnpm.io/global-virtual-store) is explicitly aimed at
multiple checkouts, including "git worktrees for multi-agent development": each project gets
symlinks into one shared virtual store instead of rebuilding a per-project `.pnpm` tree.

### 3.3 Cargo

Rust `target/` sizes, measured by Kobzol on `hyperqueue` with rustc 1.89 nightly `[M]`
(https://kobzol.github.io/rust/rustc/2025/06/02/reduce-cargo-target-dir-size-with-z-no-embed-metadata.html):

| Profile | Incremental | Debuginfo | `target` size |
|---|---|---:|---:|
| dev | no | no | 462 MiB |
| dev | yes | no | 677 MiB |
| dev | no | yes | 870 MiB |
| dev | yes | yes | 1,316 MiB |
| release | no | no | 396 MiB |

Metadata duplication alone accounted for 9.5–36.3% of that, depending on profile. The file
count is not reported, but the directory is hundreds of MB to >1 GB per project and is normally
kept across builds.

Crate downloads `[V]` (Zit): 220 locked dependencies plus one crate = 31.9 MB of `.crate` files
+ 763 KB. 300 concurrent `cargo install` containers downloaded 9.6 GB in 367 s (26.1 MB/s,
49 installers/min); the whole download median was 24.4 s under load vs 3.7 s alone. The compile
that follows, in a 4-CPU container with empty caches, took **33–34 s** for ~4 s of download: the
build, not the fetch, is the cost.

### 3.4 uv and pip

uv's own documentation claims "10-100× faster than pip"
(https://docs.astral.sh/uv/). Astral's blog states **8–10× faster than pip without caching** and
**80–115× with a warm cache** `[C]` (https://astral.sh/blog/uv). The benchmark methodology is
public (`hyperfine`, Trio's `docs-requirements.in`, macOS, Python 3.12.4 for non-uv tools:
https://github.com/astral-sh/uv/blob/main/BENCHMARKS.md), but the numbers are vendor-generated
and the docs warn they vary with filesystem: uv reflinks on macOS and hardlinks on Linux `[V]`.

pip's own install path unpacks wheels file-by-file into `site-packages`; uv's speed claim is
mostly about parallel resolution/download and a shared cache `[C]`. No independent syscall-level
comparison was found `[G]`.

---

## 4. Compilation and linking

### 4.1 Linker workload (mold, Chrome)

mold's design doc gives a rare hardware-level profile of linking Chrome `[M]`
(https://github.com/rui314/mold/blob/b018baec8a602cfc5b5d2c9bbe3898d33106fd94/docs/design.md):

| Quantity | Value |
|---|---:|
| Input bytes read | **3,430,966,844** (~3.43 GB) |
| Object files | **30,723** |
| Regular sections copied | 10,345,314 |
| Sections total | 27,543,225 |
| Symbols | 23,953,607 |
| Relocations | 62,024,719 |
| Relocations against allocated sections | 39,496,375 |
| Comdat groups | 9,914,510 |
| Public defined symbols | 10,512,135 |
| Public undefined symbols | 1,428,149 |
| Mergeable strings | 1,579,996 |
| Output executable | 2 GiB |

Derived `[D]`: ~109 KiB read per object file; read:output ≈ **1.6:1** by bytes. The linker is
read-dominated, but it also writes a multi-GB output.

mold `mmap`s input files and the output file. Two measured consequences:

- `_exit(2)` takes "a few hundred milliseconds" after mapping many files, because the kernel
  tears down the mappings. mold works around this by forking a worker and letting the parent exit
  early.
- Creating a fresh 2 GiB output and filling it via `mmap` is slower than overwriting an existing
  file: **~300 ms saved** by overwriting.

Chrome is at the extreme end, but the shape (many small object files, large aggregate read,
relocation-heavy CPU work, a large write-only output) applies to any C/C++/Rust link.

### 4.2 Build-directory footprint

The Cargo numbers in §3.3 are the other half: compilers write hundreds of MB of object files,
`.rmeta`, incremental caches and debuginfo per project. Incremental adds ~47%, debuginfo ~88%,
and together they take the target from 462 to 1,316 MiB (~2.85×). That directory is long-lived
across builds, unlike the CI workspace.

`[G]`: I found no public syscall-level profile of a C/C++ compiler itself (cc1/rustc), only the
linker profile above and general strace examples. Compiler behaviour is therefore inferred from
the linker and from the target-directory sizes.

---

## 5. Test execution

Real CI job durations from CI Bench v1, October 2026 `[V]` (raw data public;
https://cibench.com/workloads/). These are whole jobs from 11 open-source projects on
GitHub-hosted `ubuntu-latest` (2 vCPU in private repos), median seconds:

| Workload | Median |
|---|---:|
| flask | 23 s |
| fd | 92 s |
| vue | 121 s |
| pydantic | 179 s |
| container | 239 s |
| burst (20 jobs at once) | 259 s |
| cli | 368 s |
| monorepo | 384 s |
| vite | 603 s |
| ts | 784 s |
| codex-lint | 884 s |
| guava | **1,167 s** |

So a single job on a standard runner spans roughly **20 s to 20 min**, with the median project
well into the minutes. The same page lists no phase breakdown, so how much is test execution vs
build vs checkout is `[G]`.

Coding-agent traces show test commands as expensive tool calls `[M]`: in SyFI TraceLab,
`pytest` and `python-script` calls run in seconds, with whiskers to tens of seconds, while
`grep`/`ls`/`sed` are milliseconds (https://tracelab.cs.washington.edu/exp/tool_calls/bash_command_breakdown).

Scale context: the ICSE 2022 CircleCI study analyzed **22.2 million builds across 7,795
open-source projects** from 2012–2020 `[M]`
(https://lamothemax.github.io/assets/papers/kgallaba_icse_2022.pdf). I could not extract its
duration distribution (PDF fetch was unavailable), so I only record the dataset scale.

No public syscall-level profile of a test runner was found `[G]`. Based on the traces above,
tests are dominated by process creation, CPU, and network waits, with file I/O concentrated in
fixtures, temporary directories, and report writing `[H]`.

---

## 6. Archive extraction

### 6.1 Throughput

zstd's official benchmark on the Silesia corpus, Core i7-9700K `[M]`
(https://github.com/facebook/zstd): zstd 1.5.7 level 1 compresses at **510 MB/s** and
decompresses at **1,550 MB/s** (ratio 2.896). Decompression is ~3× compression speed and is not
the bottleneck for cache restores; writing the expanded tree is.

A user benchmark with `hyperfine` on a TypeScript dependency tree `[M]`
(https://github.com/yarnpkg/berry/discussions/4365):

| Operation | Time | Size |
|---|---:|---:|
| `zip -r -9` | 4.538 s | 11.4 MB |
| `zstd -9` on tar | 1.528 s | 9.45 MB |
| `unzip` (includes extraction) | 350.3 ms | — |
| `tar xf .tar.zst` (includes extraction) | **135.6 ms** | — |

The uncompressed tar was 64,993,280 B; the zst 9,453,575 B. Extraction is ~2.6× faster with
tar+zstd, but note this tree is only ~65 MB.

### 6.2 A real CI cache extraction

Depot measured a Next.js dependency cache restore `[V]`
(https://depot.dev/blog/uncovering-disk-io-bottlenecks-github-actions-ci):

- Compressed cache tarball: **328 MB** (343,934,082 B), downloaded at ~108.8 MB/s.
- Extracted tree written: **~1.6 GB** `[D]` ~4.9× write expansion.
- Whole `actions/cache` step: **12 s**; download ~3 s, untar **~9 s**.
- `iostat` showed write IOPS above read IOPS: the tar read is sequential, but each entry becomes
  a separate file create/write. Disk throughput hovered around ~220 MB/s, matching the fio cap.

This is the canonical CI archive shape: a sequential compressed read feeding a metadata-heavy,
random small-file write workload.

---

## 7. CI cache save/restore

### 7.1 GitHub Actions cache limits

Official: entries unused for **7 days** are removed; default repository limit **10 GB**, LRU
eviction when full; up to 10,000 GB configurable; up to 200 uploads/min and 1,500 downloads/min
per repo (https://docs.github.com/en/actions/reference/workflows-and-actions/dependency-caching,
https://github.com/actions/cache). Linux runners compress with zstd (the action picks zstd when
available; gzip otherwise). Segment size is 128 MB with a 10-minute per-segment timeout.

That means CI caches have a **short, access-based lifetime**: a cache survives only while a
branch keeps hitting it, and a 10 GB repo budget is often smaller than a single `node_modules`
plus Cargo target plus browser cache. Cache misses and thrash are structural, not exceptional.

### 7.2 Restore times

Avrea measured `actions/cache/restore` step duration, median of 50 runs, same client on
GitHub-hosted vs Avrea runners `[V]` (Avrea sells runners; method is documented:
https://avrea.com/blog/how-we-made-github-actions-cache-up-to-6x-faster):

| Cache size | GitHub-hosted | Throughput | Avrea | Throughput |
|---:|---:|---:|---:|---:|
| 1 MB | 1.19 s | 0.84 MB/s | 193 ms | 5.2 MB/s |
| 100 MB | 1.96 s | 51 MB/s | 508 ms | 197 MB/s |
| 500 MB | 5.29 s | 94 MB/s | 1.58 s | 316 MB/s |
| 1 GB | **14.10 s** | **73 MB/s** | 2.89 s | 354 MB/s |

RunsOn measured a **4 GB** restore `[V]`
(https://runs-on.com/benchmarks/github-actions-cache-performance): **33 s** on a GitHub 4-core
runner (the baseline) vs 5 s on its own 12 vCPU tmpfs runner. GitHub's arm64 4 vCPU restore
measured 41 s.

Depot's 328 MB restore above took 12 s including ~9 s of extraction `[V]`.

These are vendor benchmarks and disagree in absolute terms because cache size, compression,
runner size and what is included in the step differ. The consistent qualitative result: restore
is **network read + decompress + tree write**, and the tree write is a large fraction once the
payload is warm.

---

## 8. Coding agents: file search, read, edit

### 8.1 What agents actually call

SyFI TraceLab public pool `[M]`, collected from Claude Code and Codex, Sep 2025–Jul 2026
(https://tracelab.cs.washington.edu/): 8,058 sessions, 665,453 agent steps, 743,819 tool calls,
52 users, 114.2 B input tokens (109.2 B cached), 5.01 B append tokens, 391.8 M output tokens.
10.1 requests/session, 8.9 tool calls/request, 1.1 tool calls/step.

Tool-call shares by category (same pool):

| Category | Share of calls | Latency note |
|---|---:|---|
| Execute command | **73.4%** | ~1,826 h summed; p50 ~0.85 s, p99 ~235 s |
| File write/edit | 10.4% | — |
| File read/search | 9.3% | only ~17.8 h, ~0.93 s per valid call |
| Agent/task | 1.5% | ~43 s per call |
| Web/remote/lookup | 1.0% | ~16 s per call |
| Other | 4.3% | ~109 s per call |

Specific tool counts: Claude Code `Bash` 159 K, `Read` 64 K, `Edit` 37 K; Codex
`exec_command` 252 K, `write_stdin` 76 K, `exec` 47 K. The top three tools are 85.0% of Claude's
calls and 85.3% of Codex's.

Latency is extremely heavy-tailed: tool-call p50 115 ms (Claude) / 921 ms (Codex), p90 10.1 s /
16.7 s. Across all tools, calls <1 s are 61.3% of calls but 0.6% of latency; calls >1 min are
3.4% of calls but **83.6% of latency**.

### 8.2 Shell commands inside agents

423,280 shell-command calls; 1,295,797 executable occurrences `[M]`
(https://tracelab.cs.washington.edu/exp/tool_calls/bash_command_breakdown). Mean executables per
call: 5.62 (Claude) vs 1.53 (Codex); only 15.3% of Claude's calls are single-executable vs 71.2%
of Codex's. Most common executables across both: `echo` 18.1%, `grep` 10.1%, `sed` 9.1%,
`head` 6.4%, `tail` 4.2%, `rg` 3.0%, `python-script` 4.2%. Claude leans on `grep`+`head`/`tail`;
Codex on `sed`+`rg`+`nl`.

Implication for a filesystem: the dominant agent file workload is **many short-lived processes
doing readdir/open/read/close over many small files**, not large sequential transfers. Opening a
file is the hot path; process spawn is also hot (each utility is an `execve` plus dynamic-linker
loads).

### 8.3 Code search cost

FlashGrep's Chromium benchmark `[V]` (the author sells the index):
https://raw.githubusercontent.com/openBitFun/FlashGrep/main/docs/chromium_query_benchmark_2026-07-25.md

- Chromium checkout: 493,140 tracked files, 445,491 indexable documents.
- `ripgrep 15.1.0` per query: **2.3–8.8 s** (0.58 s for a path-scoped query); indexed queries
  0.13–0.84 s (broad alternation 4.89 s).
- Full index build: **130.31 s**; index directory **6.46 GiB**; peak daemon RSS **5.75 GiB**.
- Overlay refresh after edits: 7.91 s at 1,000 modified files, 16.29 s at 10,000,
  59.59 s at 50,000, 94.01 s at 68,044.

This is the tension for agent search: scanning the tree repeatedly burns seconds per query;
an index costs ~6.5 GB of disk and ~5.75 GiB of RAM on a 16 GB runner. Sparse checkout is the
other lever (Chromium `git status` 5.9 s → 0.39 s at 2% of files).

### 8.4 Agent trajectory shape

CodeTracer (arXiv:2604.11641) analyzed 3,326 filtered SWE-agent/MiniSWE/OpenHands/Terminus
trajectories across 5 models `[M]`: average steps per task 19.9 (MiniSWE) to 43.9 (OpenHands);
tokens 44.6 K to 91.4 K. Ineffective actions were **22% of steps in solved runs vs 40% in
unsolved runs**; correct state-changing actions fell from 30% to 21%. Effective-action ratio
averaged 73% (Claude-sonnet-4) and 71% (GPT-5), with a long left tail. The paper also notes
Claude Code exposes 40+ tools across 8 categories and does parallel tool execution.

So an agent session is a long sequence of heterogeneous operations with high redundancy:
search, read, small edit, run command, read output. The filesystem sees repeated metadata walks
over the same tree far more than it sees large writes.

---

## 9. Parallel workspaces and workspace create/destroy

### 9.1 Create/destroy cost

Already tabulated in §2.5 (Zit). The short version:

- A full worktree materialization at 30 K files costs **2.6 s** for one, **23.4 s** for ten
  concurrently, and takes **1.39 GB**; teardown costs about the same (**22.0 s** for ten) `[V]`.
- CoW/reflink clone cuts creation to **3.6 s** and disk to **98 MB** for the same ten; teardown
  is not much cheaper (19.9 s) because it still has to remove the directory tree `[V]`.
- On a 2-core GitHub runner with ext4, ten 30 K-file worktrees: 10.4 s create, 5.5 s destroy,
  1,265.6 MB `[V]`.
- With installed dependencies, five worktrees cost **1,619 MB and 10.2 s** vs **327 MB and 1.5 s**
  for a shared clone (Zit with `[prepare]`) `[V]`.
- Gitta's 16-agent test: CoW 101 MB/1.5 s vs worktree 1,601 MB/6.1 s vs full copy 3,214 MB/11.6 s
  `[V]`.

The asymmetry worth noting: **creation is dominated by file count and can be made O(1) with
cloning; deletion cannot and stays O(files)**. In Zit's data, CoW creation at 30 K×10 is 6.5×
faster than worktree, but destroy is within 10% (19.9 s vs 22.0 s).

### 9.2 Container/VM startup

A 2026 arXiv measurement study of Docker startup `[M]` (preprint, single author;
https://arxiv.org/html/2602.15214):

| Platform | alpine | nginx | python:3.11-slim |
|---|---:|---:|---:|
| Azure Premium SSD | 568 ± 5 ms | 564 ± 12 ms | 554 ± 6 ms |
| Azure Standard HDD | 1,157 ± 27 ms | 1,287 ± 36 ms | 1,334 ± 35 ms |
| macOS Docker Desktop | 1,528 ± 139 ms | 1,850 ± 155 ms | 1,859 ± 139 ms |

Image size from 5 to 155 MB changed startup by only 2.5% on SSD: runtime and storage tier dominate.
Linux namespace creation is ~8 ms, <1.5% of startup. OverlayFS sequential writes collapsed to a
median of 1.1 MB/s vs 194 MB/s for volume mounts on SSD (mean 21.4 MB/s, highly skewed), because
every write copy-ups; but 500-file creation was faster on OverlayFS (173 ms vs 834 ms on HDD).
Three identical nginx containers used 3× the memory (9.88 MB total vs 3.29 MB each): **page cache
is not shared across OverlayFS mounts**.

GitHub's standard runner queue median is 3 s (§1.4) `[V]`, on top of image/VM preparation that is
not decomposed publicly.

### 9.3 Concurrency observed

- Standard public runner: 4 vCPU / 16 GB; private: 2 vCPU / 8 GB (§1).
- Zit ran 100 agents concurrently; 82 worktree races `[V]`.
- Gitta tested 16 workspaces; Zit tested up to 1,000 speculative changes `[V]`.
- CI Bench burst: 20 jobs at once, median job 259 s `[V]`.
- Zit: 300 concurrent `cargo install` containers, 9.6 GB downloaded `[V]`.
- mold is multithreaded across many cores; pnpm links in parallel `[V]`.

---

## 10. Synthesis across the dimensions

### 10.1 File-size distribution

No public source gives a full histogram. Measured aggregates and derived averages:

| Corpus | Files | Bytes | Avg `[D]` | Source |
|---|---:|---:|---:|---|
| Linux checkout (2018) | 62.3 K | 747 MiB | ~12 KiB | GitHub git-sizer `[M]` |
| Linux blobs (2018) | 1.65 M | 55.8 GiB | ~35 KiB | GitHub git-sizer `[M]` |
| Linux checkout (2026) | 95,299 | 2.0 GB | ~21 KiB | git-sprout `[V]` |
| Next.js `node_modules` | 21,756 | 494 MB | ~23 KiB | Wipzy `[V]` |
| Large npm project (Bun) | 85,922 | ~1,125 MB | ~13 KiB | Stack Sentinel `[M]` |

The distribution is heavy-tailed: Linux's largest blob is 13.5 MiB against a 35 KiB average
`[M]`. The practical shape is **a huge population of small files plus a small tail of large
blobs/archives**. That is exactly the shape where per-file metadata cost, not bandwidth, limits
throughput.

### 10.2 Metadata vs data operations

| Workload | Metadata : data | Evidence |
|---|---|---|
| pnpm hardlink install | ~all metadata; 0 data writes unless copy-up | 69 K links, 36.7 K copy-ups on overlay `[V]` |
| git status, 493 K files | 1 stat per tracked file (unless fsmonitor) | 5.9 s `[V]` |
| Git clone, pathological NFS trace | **4.4:1 by syscall count** | 952,805 metadata vs 216,153 data `[D]` from `[M]` |
| Go tree walk, naive | 7 stat + 6.4 read per file | `[M]` |
| Go tree walk, fixed | ~1 open/close + 2 read per file | `[M]` |
| tar extraction | 1 create + ~1–2 writes per entry | inferred from write expansion `[D]` |

### 10.3 Read:write ratio

| Workload | Read | Write | Ratio |
|---|---:|---:|---|
| Cache restore (Depot) | 328 MB compressed | ~1.6 GB expanded | **1 : 4.9** `[D]` |
| Chrome link (mold) | 3.43 GB objects | 2 GiB output | **1.6 : 1** `[D]` |
| npm CI install (Stack Sentinel) | 216–552 MB registry | 1.1–2.2 GB project+cache | **1 : 2 to 1 : 10** `[D]` |
| git checkout | pack bytes ~= working tree | working tree | ~**1 : 1** `[D]` |

### 10.4 File lifetime

| Class | Lifetime | Source |
|---|---|---|
| CI workspace | one job, then VM destroyed | GitHub docs: new VM per job `[M]` |
| Actions cache entry | 7 days since last access; LRU at 10 GB | GitHub docs `[M]` |
| Agent worktree + `node_modules` | hours–days; removed with worktree or left behind | Wipzy, Zit `[V]` |
| pnpm store | shared across projects, months | pnpm docs `[V]` |
| Cargo `target/` | persisted across builds; 0.4–1.3 GB | Kobzol `[M]` |
| Chromium search index | rebuilt on change; 6.46 GiB | FlashGrep `[V]` |

### 10.5 Concurrency and locality

- Concurrency ranges from a 4-vCPU runner running one job, to matrix/burst 20 jobs, to 10–100
  agent workspaces on a developer machine `[V]`.
- Locality: git packs and linker objects are `mmap`ed; tar restores are sequential reads;
  package installs and checkouts are random small-file writes. Hardlinks, reflinks and CoW clones
  share data blocks; OverlayFS does **not** share page cache across containers `[M]`.

### 10.6 Memory and page-cache pressure

| Workload | Footprint | Source |
|---|---:|---|
| Public runner RAM | 16 GB (private 8 GB) | GitHub docs |
| npm / pnpm / Yarn / Bun peak RSS | 1.5 / 2.1 / 4.6 / 0.64 GB | Stack Sentinel `[M]` |
| Chromium search index | 5.75 GiB RSS + 6.46 GiB disk | FlashGrep `[V]` |
| Chrome link | 3.43 GB input + 2 GiB output | mold `[M]` |
| Cargo target dir | 0.4–1.3 GB | Kobzol `[M]` |
| 5 worktrees with `node_modules` | 2.59 GB | Wipzy `[V]` |

On an 8–16 GB runner, a 4.6 GB package-manager peak plus a multi-GB build output plus page cache
for source and object files is the real capacity constraint. The 14 GB SSD is smaller than a
Chromium checkout plus build tree, which is why sparse/partial checkouts exist.

### 10.7 Syscalls per operation (summary)

- Typical small-file open/read/close: 1 open, 1 close, 1–2 reads `[M]`.
- `git status`: 1 stat per tracked file, unless fsmonitor `[V]`.
- Worktree materialization: 1 create + 1 write + 1 utimes/chmod per file `[H]` from the file-count
  scaling; the benchmark reports time, not syscalls.
- Package link: 1 `link()` per file, no data write `[V]`.
- Tar restore: 1 create + writes per entry `[D]`.
- Pathological old git clone: ~1 open/access/close and 2 getdents per object `[M]`.

---

## 11. Gaps and what to measure next

`[G]` items:

1. **No end-to-end syscall traces of a real CI job** (checkout → install → build → test → cache).
   Most public evidence is vendor microbenchmarks or single-tool traces. A tracer on a GitHub runner
   would be the highest-value artifact.
2. **No full file-size histograms** for checkouts, `node_modules`, or build directories. Only
   counts, totals and maxima are public. The project's own workload collector should record
   size buckets.
3. **No syscall-level profile of test runners or compilers.** Linker data exists (mold); test and
   compiler data do not.
4. **Cache hit rates and working-set distributions** are not public. GitHub gives limits, not
   observed hit ratios.
5. **Agent file-operation byte counts** are not exposed by TraceLab (it records sizes as counts
   only). Tool-call counts and latencies exist.
6. **arm64 runner disk performance** is unmeasured publicly; the specs table only gives CPU/RAM/SSD
   capacity.
7. **Workspace benchmarks are mostly vendor-run, 3–5 rounds, one machine.** Zit, Gitta, git-sprout
   and Wipzy all sell something related. Their methods are documented and their numbers are
   internally consistent, but they are not independent.
8. **Disk device type behind the 14 GB SSD** is not documented by GitHub. Depot's fio numbers are
   the only public measurement.

---

## Source list

- GitHub Docs, GitHub-hosted runners reference: https://docs.github.com/en/actions/reference/runners/github-hosted-runners
- GitHub Docs, GitHub-hosted runners concept: https://docs.github.com/en/actions/concepts/runners/github-hosted-runners
- GitHub Docs, dependency caching: https://docs.github.com/en/actions/reference/workflows-and-actions/dependency-caching
- GitHub Changelog, arm64 public GA: https://blog.github.com/changelog/2025-08-07-arm64-hosted-runners-for-public-repositories-are-now-generally-available/
- GitHub Changelog, arm64 private repos: https://blog.github.com/changelog/2026-01-29-arm64-standard-runners-are-now-available-in-private-repositories/
- GitHub Blog, git-sizer / repository sizes: https://github.blog/developer-skills/github/measuring-the-many-sizes-of-a-git-repository/
- GitHub Blog, git clone study: https://github.blog/open-source/git/git-clone-a-data-driven-study-on-cloning-behaviors/
- Microsoft DevOps Blog, GVFS: https://devblogs.microsoft.com/devops/announcing-gvfs-git-virtual-file-system/
- GitButler, large repositories: https://blog.gitbutler.com/git-tips-3-really-large-repositories
- Kernel git mailing list, clone strace: https://kernelthread.org/m/20150605122921.GA7586@peff.net
- Segflow, strace of a directory walk: https://segflow.github.io/post/strace-c-fast-cli/
- FlashGrep Chromium benchmark: https://raw.githubusercontent.com/openBitFun/FlashGrep/main/docs/chromium_query_benchmark_2026-07-25.md
- git-sprout: https://github.com/alltuner/git-sprout
- Gitta workspace research: https://gitta.io/research/cases/workspace-disk
- Zit benchmarks: https://getzit.org/benchmarks
- Wipzy, worktrees and node_modules: https://wipzy.app/blog/git-worktree-node-modules
- pnpm motivation: https://pnpm.io/motivation
- pnpm node-modules settings: https://pnpm.io/settings/node-modules
- pnpm global virtual store: https://pnpm.io/global-virtual-store
- pnpm benchmarks: https://pnpm.io/benchmarks
- Stack Sentinel package-manager benchmark: https://thestacksentinel.com/lab/npm-vs-pnpm-vs-yarn-vs-bun
- Kobzol, Cargo target size: https://kobzol.github.io/rust/rustc/2025/06/02/reduce-cargo-target-dir-size-with-z-no-embed-metadata.html
- uv docs: https://docs.astral.sh/uv/
- uv announcement: https://astral.sh/blog/uv
- uv benchmarks: https://github.com/astral-sh/uv/blob/main/BENCHMARKS.md
- mold design doc: https://github.com/rui314/mold/blob/b018baec8a602cfc5b5d2c9bbe3898d33106fd94/docs/design.md
- zstd: https://github.com/facebook/zstd
- Yarn zstd discussion: https://github.com/yarnpkg/berry/discussions/4365
- Depot disk I/O: https://depot.dev/blog/uncovering-disk-io-bottlenecks-github-actions-ci
- Depot runner startup: https://depot.dev/blog/github-actions-breaking-five-second-barrier
- RunsOn cache benchmark: https://runs-on.com/benchmarks/github-actions-cache-performance
- Avrea cache benchmark: https://avrea.com/blog/how-we-made-github-actions-cache-up-to-6x-faster
- actions/cache: https://github.com/actions/cache
- CI Bench queue times: https://cibench.com/github-actions-runner-queue-and-start-time
- CI Bench workloads: https://cibench.com/workloads/
- SyFI TraceLab: https://tracelab.cs.washington.edu/
- TraceLab bash breakdown: https://tracelab.cs.washington.edu/exp/tool_calls/bash_command_breakdown
- TraceLab tool categories: https://tracelab.cs.washington.edu/exp/tool_calls/tool_category_distribution
- CodeTracer paper: https://arxiv.org/html/2604.11641v3
- CircleCI operational-data study: https://lamothemax.github.io/assets/papers/kgallaba_icse_2022.pdf
- Docker startup measurement study: https://arxiv.org/html/2602.15214
