# Feasibility: filesystem research on GitHub-hosted Actions runners

Research note, 2026-12-14. Target labels: `ubuntu-latest` / `ubuntu-24.04` (x86-64) and
`ubuntu-24.04-arm` (arm64).

Nothing in this note was measured on a runner from this session. It is assembled from
GitHub documentation, the public `actions/runner-images` build code and image manifests,
runner-images / actions-runner issues, kernel documentation, Ubuntu package indexes and
third-party benchmarks. Every claim is tagged with how it is known:

- **[Documented]** GitHub or kernel documentation.
- **[Observed]** a public issue, workflow or benchmark actually showed it.
- **[Inferred]** follows from build code or packaging, but no runtime measurement.
- **[Unverified]** no public evidence; a probe is required.

The short version: **a standard Linux runner is a full, root-capable VM, so most
filesystem experiments are possible. The fragile parts are the kernel-module path
(headers, signing, Secure Boot), PMU counters and nested KVM. In 2026 the runner is also
multi-cloud, so the kernel, CPU and disk differ from job to job. Probes must identify the
cloud and record `uname -r` at runtime rather than assuming a version.**

---

## TL;DR capability matrix

| Capability | x64 `ubuntu-24.04` | arm64 `ubuntu-24.04-arm` | Verdict |
|---|---|---|---|
| Load an in-tree kernel module (`sudo modprobe`) | Yes | Yes (same sudo model) | Works; your own module is the hard part |
| Build + load a *custom* module | Conditional | Conditional | Headers not guaranteed; signing/SB unverified |
| Loop device + `mkfs` + `mount` a file-backed FS | Yes with `sudo` | Yes with `sudo` | Robust; partition nodes need `kpartx` |
| Mount a custom kernel filesystem | Depends on module path | Depends on module path | Or implement it in FUSE |
| FUSE mount | Yes (root; unprivileged has had regressions) | Likely yes | Probe `fusermount3` and `/dev/fuse` |
| FUSE passthrough | Conditional | Conditional | Kernel 7.0 supports it; needs config + libfuse ≥ 3.17.1 + `CAP_SYS_ADMIN` |
| Bind mount / overlayfs | Yes with `sudo` | Yes with `sudo` | Root operations are easy |
| Unprivileged user namespaces | Restricted by AppArmor, can be disabled | Same | `sudo sysctl kernel.apparmor_restrict_unprivileged_userns=0` |
| `io_uring` | Yes on VM runners | Yes on VM runners | Fails on `ubuntu-slim` / container jobs |
| `O_DIRECT` | Yes on ext4 workspace | Yes | Alignment matters; not on overlayfs |
| Hardware PMU / cache / TLB counters | Partial at best | No hardware samples | Software events work; probe PMUs |
| Nested KVM | Technically yes, unsupported, flaky | No `/dev/kvm` | Do not depend on it; TCG fallback |
| 6 h job / 14 GB SSD / 4 vCPU / 16 GB RAM | Yes (public repos) | Yes (public repos) | Plan around it |

---

## What "GitHub-hosted runner" means in December 2026

Several 2025-era assumptions are now wrong. Check these before designing anything:

1. **`ubuntu-latest` is Ubuntu 26.04, not 24.04.** The move happened in November 2026
   ([runner-images #14748](https://github.com/actions/runner-images/issues/14748)).
   Pin `ubuntu-24.04` for reproducibility.
2. **GitHub-hosted Linux jobs are multi-cloud.** Since 2026-10-28, eligible 2-/4-core
   Linux jobs may land on **AWS** or **Azure** under the same label
   ([docs](https://docs.github.com/en/actions/concepts/runners/github-hosted-runners#cloud-hosts-used-by-github-hosted-runners),
   [changelog](https://github.blog/changelog/2026-10-28-github-actions-adds-multi-cloud-compute-to-improve-reliability/)).
   The kernel and hardware are different on the two clouds.
3. **The kernel is a vendor cloud kernel, not a generic kernel**, and it changes weekly.
   Current image manifests (fetched 2026-12-14 from the `main` branch) say:

   | Image | Kernel |
   |---|---|
   | `ubuntu-24.04` x64 | `7.0.0-1020-azure` (AWS: `7.0.0-1018-aws`) |
   | `ubuntu-24.04-arm` | `7.0.0-1020-azure` |
   | `ubuntu-26.04` x64 (`ubuntu-latest`) | `7.0.0-1020-azure` (AWS: `7.0.0-1018-aws`) |
   | `ubuntu-26.04-arm` | `7.0.0-1024-azure` |
   | `ubuntu-22.04` x64 | `6.8.0-1073-azure` |

   Sources: [Ubuntu2404-Readme.md](https://github.com/actions/runner-images/blob/main/images/ubuntu/Ubuntu2404-Readme.md),
   [Ubuntu2404-Arm64-Readme.md](https://github.com/actions/runner-images/blob/main/images/ubuntu/Ubuntu2404-Arm64-Readme.md),
   [Ubuntu2604-Readme.md](https://github.com/actions/runner-images/blob/main/images/ubuntu/Ubuntu2604-Readme.md).
   The arm64 manifests list only the Azure kernel, which suggests arm64 jobs are not
   part of the AWS pool (not documented; record the DMI vendor in the probe).

   The kernel comes from the cloud provider's base image and **cannot be pinned**. A
   runner-images maintainer: "We can't pin an older kernel in the image"
   ([#15197](https://github.com/actions/runner-images/issues/15197)).
   It is not rebooted or upgraded during a job; a new image simply boots a different kernel.

The VM has **passwordless `sudo`** on Linux ([docs](https://docs.github.com/en/actions/reference/runners/github-hosted-runners#administrative-privileges)).
That is the single most important fact for this project: mounting, module loading, loop
devices and sysctl changes are all possible as root. The exception is `ubuntu-slim`,
which is an unprivileged container, not a VM, and explicitly does not support mounting
filesystems or low-level kernel features ([docs](https://docs.github.com/en/actions/reference/runners/github-hosted-runners#single-cpu-runners)).
Do not use `ubuntu-slim` or `container:` jobs for this project.

---

## 1. Custom kernel modules, headers, signing, Secure Boot, lockdown

### Can a workflow load a module?

**In-tree modules: yes.** `sudo modprobe <module>` works. In
[runner-images #8623](https://github.com/actions/runner-images/issues/8623) the reporter
got `Operation not permitted` without `sudo`; a maintainer replied "modprobe needs root.
Try `sudo modprobe openvswitch`", and the reporter confirmed it worked. The issue was
closed as user error. This also proves that the kernel is not in a lockdown mode that
blanket-blocks module loading, at least on that 2023 image.

**Out-of-tree module: plausible but not currently proven.** The known public example is
`datenlord/async-rdma`, which downloads kernel source, builds `rdma_rxe.ko` and `siw.ko`
against `/lib/modules/$(uname -r)/build`, and does `sudo insmod` in its `ubuntu-latest`
CI ([setup.sh](https://github.com/datenlord/rdma-env-setup/blob/main/scripts/setup.sh),
[ci.yml](https://github.com/datenlord/async-rdma/blob/master/.github/workflows/ci.yml)).
However, as of 2026-12-14 that workflow's recent runs are red and the soft-RoCE job was
cancelled, so it is not a green reference today. Treat "build and load a custom module"
as **achievable in principle, must be probed**.

### Are matching kernel headers available?

Not guaranteed. The image manifests do not list `linux-headers-*`, and the kernel is a
cloud kernel that changes weekly. Package-index checks on 2026-12-14:

- `linux-headers-7.0.0-1020-azure` exists, but only in `resolute-updates` (Ubuntu 26.10
  development), not in `noble-updates`:
  [packages.ubuntu.com search](https://packages.ubuntu.com/search?keywords=linux-headers-7.0.0-1020-azure&searchon=names&suite=all&section=all).
- `linux-headers-7.0.0-1018-aws` and `linux-headers-7.0.0-1024-azure`: no results.
- `linux-modules-extra-7.0.0-1020-azure`: no results. Canonical has deprecated
  `linux-modules-extra`; modules moved into `linux-modules` for kernels ≥ 7.0
  ([runner-images #15026](https://github.com/actions/runner-images/issues/15026)).

So `sudo apt-get install linux-headers-$(uname -r)` may fail on a given day, especially
on 24.04 where the runner kernel is newer than the suite's archive. Workarounds:
install the exact-version headers `.deb` from another suite (risky), or build inside a
nested VM with your own kernel (recommended, see below). Probe:

```bash
uname -r
test -d /lib/modules/$(uname -r)/build && readlink -f /lib/modules/$(uname -r)/build
apt-cache policy linux-headers-$(uname -r)
ls /boot/config-$(uname -r)
```

`/boot/config-$(uname -r)` is present on runners; runner-images issues routinely quote
kernel configs from it ([#14783](https://github.com/actions/runner-images/issues/14783),
[#11789](https://github.com/actions/runner-images/issues/11789)).

### Signing / Secure Boot / lockdown

Mechanics:

- Ubuntu signs its in-tree modules. A custom unsigned module loads only if the kernel is
  not enforcing signatures.
- UEFI Secure Boot activates kernel lockdown (`integrity`), which rejects unsigned
  modules with `EKEYREJECTED` even when `CONFIG_MODULE_SIG_FORCE` is not set.
- Enrolling a MOK key needs an interactive reboot and console, which a hosted job cannot
  do. So if Secure Boot is on, an unsigned custom module is effectively out of reach.

What is known about the runner:

- No public documentation states the Secure Boot state. A probe is required.
- The public image build code has **no Secure Boot / vTPM / Trusted Launch settings**.
  In [locals.ubuntu.pkr.hcl](https://github.com/actions/runner-images/blob/main/images/ubuntu/templates/locals.ubuntu.pkr.hcl)
  `ubuntu-24.04` is sourced from `canonical:ubuntu-24_04-lts:server` (the plain server
  offer), while `ubuntu-22.04` uses an explicit `-gen2` SKU. A community PR to add Gen2
  Azure images was closed unmerged in November 2025 with "Migration to Gen2 will be done
  later by runner images team"
  ([#13258](https://github.com/actions/runner-images/pull/13258)).
- AWS instances are UEFI-capable but Secure Boot is normally disabled for Linux AMIs.
- **Conclusion [Inferred]:** Secure Boot is probably off, but this is not documented and
  must not be assumed. Probe `mokutil --sb-state`, `cat /sys/kernel/security/lockdown`,
  `dmesg | grep -i -E 'secure boot|lockdown'`, and finally build and `insmod` a trivial
  `hello.ko`. The `insmod` result is the only definitive answer.

### Recommendation

For a filesystem research project, **do not make module loading the primary path**.
Build your filesystem into a kernel and boot that kernel in a nested VM (Section 7) where
KVM is available; otherwise use FUSE (Section 3). Keep the module route as a secondary
experiment behind a probe gate.

---

## 2. Mounting a custom filesystem, loop devices, file-backed block devices

**Yes, with `sudo`.** The runner VM has root, the loop driver, and ext4 on the root disk.

Evidence:

- [community discussion #147314](https://github.com/orgs/community/discussions/147314)
  shows a workflow doing `dd` → `sudo losetup /dev/loop3 disk.img` → `parted` → `lsblk`.
  The loop device and its partitions appear in `lsblk`, but udev does not create
  `/dev/loop3p1` etc. in `/dev`. The workaround is `sudo kpartx -av disk.img`, which maps
  partitions under `/dev/mapper`. For a whole-device filesystem (no partition table) this
  is a non-issue: `mkfs.ext4 /dev/loopN && sudo mount /dev/loopN /mnt`.
- `/dev/loop0` … `/dev/loop7` exist at minimum; `losetup -f` finds a free one.
- The root filesystem is ext4; the image build script refuses to continue otherwise
  ([configure-environment.sh](https://github.com/actions/runner-images/blob/main/images/ubuntu/scripts/build/configure-environment.sh)).
  `btrfs`, `xfs`, `f2fs` etc. are available as modules in `linux-modules`; probe
  `modprobe`/`mkfs.<fs>` if you need them.
- Docker is preinstalled and works, which implies overlayfs, cgroups and namespaces are
  enabled in the kernel.

**Custom filesystem:** two routes. (a) Kernel implementation → module or custom kernel
(Section 1). (b) Userspace implementation → FUSE (Section 3), which is the lower-risk
route on a hosted runner. A file-backed block device is also a good way to test a FS
without touching the runner's root filesystem.

Caveat: the job's root filesystem is mounted with deliberately weakened durability
options (Section 5), so do not use it for crash-consistency conclusions. Mount your own
image if you need controlled semantics.

---

## 3. FUSE: `/dev/fuse`, `fusermount3`, `user_allow_other`, passthrough

**FUSE is available.** The runner image's own test suite requires the distro
`fusermount3` helper:

> "fusermount3 resolves to the setuid distro helper, not the podman bundle shadow"
> ([Tools.Tests.ps1](https://github.com/actions/runner-images/blob/main/images/ubuntu/scripts/tests/Tools.Tests.ps1))

There is a long history of packaging regressions, which is also evidence that FUSE is
supported and tested:

- [runner-images #14516](https://github.com/actions/runner-images/issues/14516): a stray
  non-setuid, world-writable `/usr/local/bin/fusermount3` from the Podman bundle shadowed
  the setuid helper and broke unprivileged FUSE mounts. Fixed by
  [PR #14517](https://github.com/actions/runner-images/pull/14517) (merged 2026-08-10).
- [gke-labs/in-cluster-storage #360](https://github.com/gke-labs/in-cluster-storage/issues/360):
  after `ubuntu-latest` moved to 26.04, the setuid `fusermount3` helper was refused
  `mount(2)` for non-root runs. So unprivileged FUSE on 26.04 is currently shaky.
- Running the FUSE daemon under `sudo` avoids the setuid-helper path entirely: root can
  call `mount(2)` directly. That is the robust option for research.

Other details:

- `/dev/fuse` is present (the helper and container tooling need it). Probe
  `ls -l /dev/fuse` and `stat -c '%a' /dev/fuse`.
- `user_allow_other` lives in `/etc/fuse.conf` and is normally commented out on Ubuntu.
  With `sudo`, edit it if you need `-o allow_other`. Probe `grep -n . /etc/fuse.conf`.
- Ubuntu 24.04 ships libfuse3 **3.14.0**
  ([Launchpad](https://launchpad.net/ubuntu/noble/+package/libfuse3-dev)).

**FUSE passthrough:**

- Introduced in Linux 6.9 ([Phoronix](https://www.phoronix.com/news/FUSE-Passthrough-In-6.9-Next));
  the runner kernel is 7.0, so the kernel is new enough.
- Requires `CONFIG_FUSE_PASSTHROUGH` in the runner kernel
  ([kernel docs](https://docs.kernel.org/6.17/filesystems/fuse-passthrough.html)).
  Whether Canonical's Azure kernel enables it is **[Unverified]**; check
  `/boot/config-$(uname -r)`.
- The daemon must negotiate `FUSE_PASSTHROUGH` and must have `CAP_SYS_ADMIN` (root via
  `sudo` is fine). It registers a backing fd with `FUSE_DEV_IOC_BACKING_OPEN` and sets
  `FOPEN_PASSTHROUGH`.
- Userspace API support arrived in libfuse **3.17.1** (March 2025), with
  `fuse_passthrough_open()` / `fuse_passthrough_close()`
  ([libfuse releases](https://github.com/libfuse/libfuse/releases/tag/fuse-3.17.1)).
  Ubuntu 24.04's 3.14.0 is too old: build libfuse from source or speak the ioctl directly.

---

## 4. Bind mounts, overlayfs, user namespaces, `unshare`

**Root operations: yes.** With passwordless sudo you can:

```bash
sudo mount --bind "$GITHUB_WORKSPACE" /mnt/ws
sudo mount -t overlay overlay \
  -o lowerdir=/lower,upperdir=/upper,workdir=/work /merged
sudo unshare -m --propagation private bash -c 'mount ...'
```

Docker's own storage and the Podman/Buildah tooling on the image exercise overlayfs and
namespaces. Probe `findmnt -t overlay` and `docker info | grep -i storage`.

**Unprivileged user namespaces: restricted on 24.04.** Ubuntu 24.04 sets
`kernel.apparmor_restrict_unprivileged_userns=1`, and the runner keeps it. A recent
community thread documents both the restriction and the workaround
([community #213269](https://github.com/orgs/community/discussions/213269)):

```bash
sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0
```

A narrower option is an AppArmor profile granting `userns` to one binary. Neither is an
official GitHub statement of support, but both are possible because of sudo. Root
`unshare -m` works regardless; `unshare -Ur` (unprivileged mapping) is what may fail
until the sysctl is changed. Probe both and record the sysctl value.

---

## 5. io_uring, O_DIRECT, and the disk

### io_uring

**Works on standard VM runners; fails in container jobs and on `ubuntu-slim`.** In
[runner-images #13602](https://github.com/actions/runner-images/issues/13602) the reporter
says io_uring fails on `ubuntu-slim` and asks for parity with `ubuntu-latest`, "that
works". GitHub replied that `ubuntu-slim` containers run unprivileged and this will not
change. Docker's default seccomp profile also blocks io_uring, so a `container:` job or
Docker-based action is the wrong place for it. Probe:

```bash
cat /proc/sys/kernel/io_uring_disabled 2>/dev/null || echo no-sysctl
# then a tiny liburing probe: io_uring_queue_init, write/read, queue_exit
```

### O_DIRECT

**Works on the workspace fileystem.** The public disk benchmarks run `fio --direct=1`
inside `GITHUB_WORKSPACE` ([RunsOn](https://runs-on.com/benchmarks/github-actions-disk-performance/),
[Hatena](https://developer.hatenastaff.com/entry/2025/12/22/123543)), which requires
`O_DIRECT` support. The workspace is on ext4, which supports it. Caveats: alignment is
enforced (512/4096-byte buffers and offsets), and `O_DIRECT` on overlayfs or some
filesystems will fail with `EINVAL`. Probe with an aligned `dd`:

```bash
dd if=/dev/zero of=direct.bin bs=4096 count=1024 oflag=direct
dd if=direct.bin of=/dev/null bs=4096 iflag=direct
```

### Disk device and measured characteristics

- Root is **ext4 on a virtual disk**. `findmnt -no SOURCE,FSTYPE,OPTIONS /` on a runner
  typically shows a `sd*` or `nvme*n*` device. The image code handles both SCSI and NVMe
  Azure disks. `/mnt` is a second disk when the Azure resource disk is present
  (`/dev/sdb1`, e.g. [actions/runner #3968](https://github.com/actions/runner/issues/3968)),
  but newer "ephemeral-OS" VMs have no resource disk, so `/mnt` may be absent
  ([configure-environment.sh](https://github.com/actions/runner-images/blob/main/images/ubuntu/scripts/build/configure-environment.sh)).
  Never assume `/mnt`.
- **Root mount options are deliberately relaxed**:
  `rootflags=nobarrier,data=writeback,journal_async_commit,commit=30`, plus
  `read_ahead_kb=128` forced by udev. This is explicit in the image code and its tests
  ([configure-environment.sh](https://github.com/actions/runner-images/blob/main/images/ubuntu/scripts/build/configure-environment.sh),
  [System.Tests.ps1](https://github.com/actions/runner-images/blob/main/images/ubuntu/scripts/tests/System.Tests.ps1)).
  It makes the runner fast for CI, but it weakens crash/durability semantics. For
  filesystem research, mount your own image or boot your own VM disk instead.
- The exact Azure/AWS disk tier is not published. Benchmarks classify GitHub's disk as
  network-like based on latency.

Measured reports (4 vCPU x64 unless noted):

| Source | Sequential 1M | 4k QD1 random read | 4k sync write | Notes |
|---|---|---|---|---|
| [RunsOn, Nov–Dec 2026](https://runs-on.com/benchmarks/github-actions-disk-performance/) | 394 MiB/s read, 391 MiB/s write | 7,196 IOPS, p99 235 µs | 3,774 IOPS | fio in workspace |
| RunsOn, 8 vCPU | 783 / 535 MiB/s | 7,557 IOPS | 4,312 IOPS | |
| [Depot, 2024](https://depot.dev/blog/uncovering-disk-io-bottlenecks-github-actions-ci) | ~209 MB/s read/write | ~9,370 IOPS random read | ~3,290 IOPS random write | ubuntu-22.04, private |
| [TechCompare](https://www.techcompare.app/data/runner-benchmarks/github.txt) | 204 MiB/s read, 101 MiB/s write | 7,443 IOPS | 8,592 IOPS | different harness |
| [Hatena, 2025](https://developer.hatenastaff.com/entry/2025/12/22/123543) | comparable arm/x64 | | | GitHub-hosted ≈ EBS-like, far slower than local SSD |

Take the order of magnitude, not the exact numbers: a few hundred MB/s and roughly
4k–10k random 4k IOPS, with hundreds of microseconds of latency. Multi-cloud means the
AWS and Azure disks may differ; measure per job.

---

## 6. perf / PMU counters

- **`perf_event_paranoid` is reported as 4** by default on Ubuntu runners
  ([runner-images #4974](https://github.com/actions/runner-images/issues/4974)). Upstream's
  usual default is 2, so 4 is a hardening choice. With `sudo` you can lower it
  (`sudo sysctl kernel.perf_event_paranoid=1` or `-1`), but that only removes permission
  checks; it does not create a PMU. Probe the current value; it may differ by image.
- **Hardware counters are unreliable.**
  - [runner-images #4974](https://github.com/actions/runner-images/issues/4974):
    `perf_event_open` returned `EPERM` even as root after lowering paranoid. GitHub
    replied that the image is built on the Azure Marketplace Ubuntu image and that perf
    is unmodified kernel behaviour, so the limitation is the Azure VM, not the image.
  - [runner-images #11789](https://github.com/actions/runner-images/issues/11789):
    the `power/energy-*` PMU does not exist in the VM. A runner-images maintainer
    confirmed the Azure kernel and closed it.
  - [runner-images #11689](https://github.com/actions/runner-images/issues/11689):
    on **arm64**, `perf record -e cycles` collects no samples, while software
    `cpu-clock` works. On **x64** the same command reportedly worked. Hardware events
    such as `instructions` and `cache-misses` also produced no samples on arm64.
- **Software events work**: `task-clock`, `cpu-clock`, `page-faults`,
  `context-switches`, `minor/major-faults`. These are useful for wall-clock and scheduling
  measurements but not for cache/TLB research.
- **Cache/TLB counters** depend on the PMU being exposed. They are **[Unverified]** on
  both architectures; on arm64 the evidence points to no. Probe with:

  ```bash
  ls /sys/bus/event_source/devices/
  perf list | grep -iE 'cache|tlb|branch|cycles|instructions'
  sudo perf stat -e cycles,instructions,cache-references,cache-misses,\
  LLC-loads,LLC-load-misses,dTLB-loads,dTLB-load-misses -- true
  grep -m1 -oE 'pmu|arch_perfmon' /proc/cpuinfo
  dmesg | grep -i -E 'pmu|perf'
  ```

  `<not supported>` / `<not counted>` in the output is the answer. Alternatives if the
  PMU is absent: `valgrind --tool=cachegrind` (deterministic, very slow), software events,
  or instrumentation/BPF tracepoints.
- **BPF caveat:** BPF LSM is compiled in but not active
  ([#14783](https://github.com/actions/runner-images/issues/14783)), and a kernel 7.0
  BPF bug on syscall-enter tracepoints was open as of 2026-12-11
  ([#15003](https://github.com/actions/runner-images/issues/15003)). Basic BPF may work;
  do not assume tracepoint coverage.

---

## 7. Nested KVM / virtualization

The situation changed in 2026 and is contradictory across sources:

- **Current docs [Documented]:** "While nested virtualization is technically possible
  while using runners, it is not officially supported. Any use of nested VMs is
  experimental and done at your own risk"
  ([GitHub-hosted runners](https://docs.github.com/en/actions/concepts/runners/github-hosted-runners)).
- **x64 [Observed, Dec 2026]:** [runner-images #15441](https://github.com/actions/runner-images/issues/15441)
  shows `qemu-system-x86_64` with KVM guests booting on standard `ubuntu-24.04`
  runners on both AWS and Azure. On AWS (`m8id.xlarge`, Intel Xeon 6975P-C, kernel
  `7.0.0-1018-aws`, hypervisor KVM, `kvm_intel nested=Y`) guests failed VM entry under
  load with hardware error 0x7; on Azure (AMD EPYC 7763/9V45/9V74 or Xeon 8573C,
  `7.0.0-1020-azure`, hypervisor Microsoft) all guests ran. So `/dev/kvm` exists and
  works on x64, but stability depends on the cloud/host.
- **Older x64 reports said no:** [runner-images #12933](https://github.com/actions/runner-images/issues/12933)
  and [#183](https://github.com/actions/runner-images/issues/183) ("vmx/svm count 0",
  `modprobe kvm` succeeds but no `/dev/kvm`). Those are 2020–2025 observations; something
  changed by late 2026.
- **arm64 [Observed, Aug 2026]:** [runner-images #14062](https://github.com/actions/runner-images/issues/14062)
  quotes a GitHub contributor: the ARM64 hosted fleet "doesn't surface a nested KVM
  device", so `/dev/kvm` never appears, in the VM or a container. This is a
  host/hypervisor limitation.

**Implication:** KVM is a bonus, not a foundation. Design the workflow to use KVM when
`/dev/kvm` opens, and fall back to QEMU TCG otherwise. On x64 you can realistically boot
a custom kernel for filesystem tests; on arm64 TCG will be much slower, which matters
against the 6 h limit. Probe `ls -l /dev/kvm`, a `KVM_GET_API_VERSION` ioctl, CPU flags,
`/sys/module/kvm_intel/parameters/nested`, and the DMI cloud vendor.

---

## 8. Workflow limits and distribution as a GitHub Action

### Limits ([docs](https://docs.github.com/en/actions/reference/limits))

| Limit | Value |
|---|---|
| Job execution time (hosted) | **6 hours** (terminated and failed) |
| Workflow run | 35 days, including waiting/approval |
| Job matrix | 256 jobs per workflow run |
| Concurrent jobs (Free plan) | 20 total |
| Re-runs | 50 |
| Workflow file | 500 KB |
| Artifact storage | 500 MB (Free), 1 GB (Pro), 2 GB (Team), 50 GB (GHE Cloud) |
| Cache storage | 10 GB per repository |
| Runner storage | **14 GB SSD** documented; 4 vCPU / 16 GB RAM public, 2 vCPU / 8 GB RAM private |

Storage limits cannot be raised by support; concurrency can. Each job gets a fresh VM, so
state must move through artifacts or cache. The 6-hour job limit is the real budget for a
long filesystem test; split into a matrix rather than one huge job.

The documented "14 GB" is usable space, not the whole virtual disk: the image is built on
a 75 GB OS disk ([locals.ubuntu.pkr.hcl](https://github.com/actions/runner-images/blob/main/images/ubuntu/templates/locals.ubuntu.pkr.hcl)),
most of which is consumed by preinstalled toolchains. Check `df -h` in the job.

### Distribution

A filesystem-research toolkit fits GitHub Actions well if it is packaged as a
**composite action** plus a **reusable workflow**, not as a Docker action:

- **Composite action** (`action.yml`, `runs.using: composite`): installs/builds the probe
  binary and runs it. It executes directly in the runner VM, so `sudo`, `/dev/fuse`,
  mounts and loop devices are available.
- **Reusable workflow** (`on: workflow_call`): owns the `runs-on` matrix
  (`ubuntu-24.04`, `ubuntu-24.04-arm`, repeats), uploads artifacts, and renders the
  summary. A composite action cannot change the caller's runner label.
- **Do not ship a Docker/container action.** Container actions run unprivileged inside a
  container on the VM: no `sudo`, no mount, often no `/dev/fuse`, and io_uring may be
  blocked by seccomp. The same applies to `container:` jobs.
- Publish results as JSON artifacts (small, well under 500 MB) and as
  `$GITHUB_STEP_SUMMARY`. Add a `--check` mode that fails only on explicit assertions
  (e.g., "loop mount must work") so the action is usable both as research and regression.
- Pin runner labels (`ubuntu-24.04`, not `ubuntu-latest`), pin third-party actions by
  commit SHA, set `permissions: contents: read`, and never use `pull_request_target`.
- Marketplace requires `action.yml` at the repository root and a release tag; users pin
  `owner/repo@v0.1.0` or a SHA.

---

## 9. What differs on arm64 hosted runners

- **Label/spec:** `ubuntu-24.04-arm` (also `-22.04-arm`, `-26.04-arm`). Public repos get
  4 vCPU / 16 GB / 14 GB; private repos 2 vCPU / 8 GB
  ([docs](https://docs.github.com/en/actions/reference/runners/github-hosted-runners#standard-github-hosted-runners-for-public-repositories)).
  `ubuntu-slim` is x64 only.
- **Kernel:** `7.0.0-1020-azure` on 24.04-arm and `7.0.0-1024-azure` on 26.04-arm
  (Dec 2026 manifests). The arm64 manifests list only an Azure kernel, while x64 lists
  Azure + AWS, suggesting arm64 is Azure-only; verify with DMI.
- **Ownership:** GitHub now maintains the arm64 images; they were previously maintained by
  Arm ([#14100](https://github.com/actions/runner-images/issues/14100), July 2026).
- **Perf:** hardware PMU events collect no samples on arm64
  ([#11689](https://github.com/actions/runner-images/issues/11689)); software events such
  as `cpu-clock` work.
- **KVM:** no `/dev/kvm` on the ARM fleet
  ([#14062](https://github.com/actions/runner-images/issues/14062)).
- **Tooling:** the arm64 24.04 manifest shows Firefox but empty `CHROMEWEBDRIVER` /
  `EDGEWEBDRIVER` (no Chrome/Edge), and the Java env vars are still named `_X64`
  (cosmetic). Package availability can lag x64; check `apt-cache policy` for
  `linux-headers-$(uname -r)`, `fuse3`, `liburing-dev`, `fio`, `qemu-system-arm`.
- **Architecture-sensitive details to record:** `uname -m`, `getconf PAGESIZE`
  (4K vs 64K pages), `lscpu`, cache line size, and `CONFIG_ARM64_*` from
  `/boot/config-$(uname -r)`. These directly affect filesystem experiments.

---

## Recommended experimental architecture

Ordered by robustness for a filesystem research project:

1. **Nested VM with your own kernel (best).** Build the kernel with your filesystem
   (built-in or module inside the guest), boot it under QEMU with a small initramfs and a
   file/qcow2 disk. This sidesteps runner headers, module signing and Secure Boot, gives
   you a controlled disk and mount options, and allows crash/power-loss tests by killing
   QEMU. On x64 KVM is often available (unsupported, flaky on AWS); fall back to TCG.
   A runner-images contributor explicitly recommends this nested-VM approach for kernel
   features that the runner kernel does not expose
   ([#14783](https://github.com/actions/runner-images/issues/14783)).
   Inside a 6-hour job, a kernel build plus a short test suite is feasible on 4 vCPU;
   cache build outputs with `actions/cache`.
2. **FUSE filesystem (best for userspace prototypes).** No signing, no headers, no
   reboot. Run the daemon under `sudo` for reliable mounts; use passthrough only after
   probing kernel config and building libfuse ≥ 3.17.1.
3. **Loop-mounted image + in-tree filesystem (good for block-layer work).** ext4/xfs/
   btrfs on a file-backed loop device, with `sudo`. Fine for I/O, space accounting,
   fragmentation, fsck; not for crash consistency on the runner root.
4. **Custom module in the runner kernel (secondary).** Only if headers for the exact
   `uname -r` are available and the `insmod` probe succeeds. Never rely on it for the
   main result.

For benchmarking, always record the cloud/host, kernel, CPU model, disk model and mount
options next to the numbers. Run the same probe several times and on both clouds if
possible; the matrix is the sampling mechanism.

---

## Feasibility workflow (sketch)

`research/ci/feasibility.yml`:

```yaml
name: fs-feasibility

on:
  workflow_dispatch:
  pull_request:
  schedule:
    - cron: "0 3 * * 1"

permissions:
  contents: read

concurrency:
  group: fs-feasibility-${{ github.ref }}
  cancel-in-progress: true

jobs:
  probe:
    name: probe ${{ matrix.os }} #${{ matrix.repeat }}
    runs-on: ${{ matrix.os }}
    timeout-minutes: 45
    strategy:
      fail-fast: false
      max-parallel: 8
      matrix:
        os: [ubuntu-24.04, ubuntu-24.04-arm]
        repeat: [1, 2, 3]          # sample host/cloud variability
    steps:
      - uses: actions/checkout@v4  # pin by SHA in real use
      - name: Inventory (kernel, cloud, CPU, disk)
        run: probes/00-inventory.sh
      - name: Kernel, headers, module load
        run: probes/10-kernel-module.sh
      - name: Loop, mount, bind, overlay, userns
        run: probes/20-mount-loop.sh
      - name: FUSE and passthrough
        run: probes/30-fuse.sh
      - name: io_uring, O_DIRECT, disk
        run: probes/40-io.sh
      - name: perf / PMU
        run: probes/50-perf.sh
      - name: KVM
        run: probes/60-kvm.sh
      - name: Upload evidence
        if: always()
        uses: actions/upload-artifact@v4
        with:
          name: probe-${{ matrix.os }}-${{ matrix.repeat }}
          path: out/
          retention-days: 14
      - name: Summary
        if: always()
        run: probes/summarize.sh out/ >> "$GITHUB_STEP_SUMMARY"

  unprivileged:
    name: what a normal action can do
    runs-on: ubuntu-24.04
    timeout-minutes: 20
    steps:
      - uses: actions/checkout@v4
      - run: probes/run-all.sh --no-sudo --only fuse,userns,io_uring,o_direct

  container:
    name: what breaks in a container job
    runs-on: ubuntu-24.04
    timeout-minutes: 20
    container: ubuntu:24.04
    steps:
      - uses: actions/checkout@v4
      - run: probes/run-all.sh --expect-failures   # documents the negative control

  benchmark:
    name: fio benchmark
    runs-on: ubuntu-24.04
    timeout-minutes: 30
    strategy:
      matrix:
        repeat: [1, 2, 3]
    steps:
      - uses: actions/checkout@v4
      - run: sudo apt-get update && sudo apt-get install -y fio
      - run: probes/bench-fio.sh --out out/fio-${{ matrix.repeat }}.json
      - uses: actions/upload-artifact@v4
        with:
          name: fio-${{ matrix.repeat }}
          path: out/

  report:
    needs: [probe, benchmark]
    if: always()
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/download-artifact@v4
        with:
          path: artifacts
      - run: probes/render-report.py artifacts > report.md
      - run: cat report.md >> "$GITHUB_STEP_SUMMARY"
      - uses: actions/upload-artifact@v4
        with:
          name: feasibility-report
          path: report.md
```

Why these jobs:

- `probe` runs privileged operations and repeats each OS three times, because a single job
  may land on Azure or AWS and on different CPU/disk models.
- `unprivileged` is the control: it shows what a distributed action can do without sudo.
- `container` is the negative control: it documents that container jobs cannot mount,
  load modules, or (often) use io_uring/FUSE.
- `benchmark` is separate so disk numbers are not polluted by kernel builds or mounts.
- `report` aggregates JSON into a human-readable table.

---

## Probe script structure

```
probes/
├── run-all.sh              # --only, --no-sudo, --expect-failures, --out DIR
├── lib.sh                  # jsonl emitter, run(), skip(), cleanup stack, timeouts
├── 00-inventory.sh
├── 10-kernel-module.sh
├── 20-mount-loop.sh
├── 30-fuse.sh
├── 40-io.sh
├── 50-perf.sh
├── 60-kvm.sh
├── bench-fio.sh
├── summarize.sh
├── render-report.py
└── helpers/
    ├── hello_module/{Makefile,hello.c}
    ├── fuse_hello.c
    ├── uring_probe.c
    └── kvm_probe.c
```

Design rules:

- **Never `set -e` inside a probe.** One failure must not hide the rest. `lib.sh` provides
  `run <probe-name> <cmd...>`, which records exit code, stdout, stderr and duration, and
  always returns 0.
- **Every destructive probe registers cleanup.** `track_cleanup 'umount /tmp/x'`; an
  `EXIT` trap runs the stack in reverse. Loop devices are detached, mounts unmounted,
  modules removed, sysctls restored.
- **Record before changing.** Save `perf_event_paranoid`,
  `apparmor_restrict_unprivileged_userns`, `io_uring_disabled`; restore in the trap.
- **Identify the host first.** DMI vendor (`/sys/class/dmi/id/sys_vendor`), product name,
  `/proc/cpuinfo`, and optionally Azure/AWS IMDS. The same label can be Azure or AWS.
- **Timeout everything** (`timeout 60 ...`), especially FUSE mounts and KVM boots.
- **Skip loudly.** `{"status":"skip","reason":"no /dev/kvm"}` is a result; never silently
  omit a probe.
- **Small artifacts.** JSONL plus a few raw logs; no disk images.

Example JSONL record:

```json
{"schema":1,
 "run":{"id":"2026-12-14T12:00:00Z-ubuntu-24.04-2","os":"ubuntu-24.04","arch":"x86_64",
        "cloud":"aws","image_version":"20261129.29.1","kernel":"7.0.0-1018-aws",
        "cpu":"Intel Xeon 6975P-C","sudo":true},
 "probe":"module.load_hello","status":"ok","duration_ms":412,
 "evidence":{"cmd":"sudo insmod hello.ko","exit_code":0,"stderr":"",
             "dmesg":"hello: loaded","taint":"OE","headers":"/usr/src/linux-headers-7.0.0-1018-aws"}}
```

What each probe records:

| Probe | Records |
|---|---|
| `00-inventory` | `uname -a`, `/etc/os-release`, `ImageOS`/`ImageVersion`, DMI vendor/product, `lscpu`, `nproc`, memory, `df -h`/`df -i`, `lsblk -o NAME,ROTA,SIZE,MODEL`, `findmnt`, `/proc/cmdline`, ulimits, `sudo -n true`, cloud via DMI/IMDS |
| `10-kernel-module` | `/boot/config-$(uname -r)` excerpts (`MODULE_SIG*`, `LOCK_DOWN*`, `FUSE*`, `IO_URING`, `KVM*`, `PERF*`), `/lib/modules/.../build`, `apt-cache policy linux-headers-$(uname -r)`, `mokutil --sb-state`, `/sys/kernel/security/lockdown`, `modprobe` of `fuse`, `loop`, `overlay`, `btrfs`, build+`insmod`+`rmmod` of `hello.ko`, `dmesg` tail, taint flags |
| `20-mount-loop` | `losetup -f`, `dd` 256 MiB image, `mkfs.ext4`, `mount`, write/fsync/read, `umount`, `kpartx` partition mapping, `mount --bind`, overlay mount, `unshare -m`, `unshare -Ur` with and without the AppArmor sysctl, `findmnt -t overlay` |
| `30-fuse` | `ls -l /dev/fuse`, `/etc/fuse.conf`, `command -v fusermount3` + mode/owner, `dpkg -l fuse3`, libfuse version, unprivileged FUSE hello mount, `sudo` FUSE mount, `CONFIG_FUSE_PASSTHROUGH`, passthrough negotiation/backing-open ioctl if libfuse ≥ 3.17.1 |
| `40-io` | `io_uring_disabled`, liburing init/read/write, aligned `O_DIRECT` dd on workspace and on a loop-mounted ext4 image, `fio` QD1 4k read / sync write / 1M sequential, device model/rotational, root mount options |
| `50-perf` | `perf_event_paranoid`, `kptr_restrict`, `/sys/bus/event_source/devices/*`, `perf list`, `perf stat` for hardware + software events as user and root, CPU flags, `dmesg` PMU lines, BPF LSM state |
| `60-kvm` | `/dev/kvm` existence/mode, `KVM_GET_API_VERSION` ioctl, `vmx`/`svm` flags, `kvm_intel.nested`, `qemu-system-x86_64 -accel kvm` micro-boot if installed, DMI cloud |

This structure is deliberately boring: each probe is independent, evidence is appended
even on failure, and the report can be regenerated from artifacts without a runner.

---

## Open questions and the probes that settle them

| Question | Probe | Likely answer |
|---|---|---|
| Secure Boot / lockdown active? | `mokutil --sb-state`, `/sys/kernel/security/lockdown`, `insmod hello.ko` | Probably off; unverified |
| Matching headers for `uname -r`? | `apt-cache policy linux-headers-$(uname -r)`, `test -d /lib/modules/.../build` | Often missing on 24.04 |
| Can an unsigned custom module load? | build `hello.ko`, `sudo insmod`, check `dmesg` | Uncertain |
| Is FUSE passthrough compiled in? | `/boot/config-$(uname -r)`, `fuse_passthrough_open()` after building libfuse ≥ 3.17.1 | Likely yes on kernel 7.0, unverified |
| Unprivileged FUSE? | `fusermount3 -V`, mount as user, then with sudo | Regressions on 26.04; sudo reliable |
| Unprivileged userns? | `sysctl kernel.apparmor_restrict_unprivileged_userns`, `unshare -Ur true` | Blocked until sysctl is 0 |
| io_uring? | `io_uring_queue_init` in a liburing probe | Works on VM, fails in containers |
| O_DIRECT? | aligned `dd` with `iflag/oflag=direct` | Works on ext4 |
| Hardware PMU? | `perf stat -e cycles,instructions,cache-misses,...` | Partial x64, none on arm64 |
| Cache/TLB counters? | `perf list`, `LLC-loads`, `dTLB-loads` | Unverified, likely no |
| Nested KVM? | `/dev/kvm` + ioctl + micro-boot | x64 sometimes, arm64 no |
| Disk performance? | fio per job | ~200–400 MB/s, ~4–10k IOPS |

---

## Sources

Primary documentation:

- GitHub-hosted runners reference: <https://docs.github.com/en/actions/reference/runners/github-hosted-runners>
- GitHub-hosted runners concepts (multi-cloud, nested virtualization note): <https://docs.github.com/en/actions/concepts/runners/github-hosted-runners>
- Multi-cloud changelog: <https://github.blog/changelog/2026-10-28-github-actions-adds-multi-cloud-compute-to-improve-reliability/>
- Actions limits: <https://docs.github.com/en/actions/reference/limits>
- FUSE passthrough: <https://docs.kernel.org/6.17/filesystems/fuse-passthrough.html>
- libfuse 3.17.1 release: <https://github.com/libfuse/libfuse/releases/tag/fuse-3.17.1>

Runner images and build code:

- <https://github.com/actions/runner-images/blob/main/images/ubuntu/Ubuntu2404-Readme.md>
- <https://github.com/actions/runner-images/blob/main/images/ubuntu/Ubuntu2404-Arm64-Readme.md>
- <https://github.com/actions/runner-images/blob/main/images/ubuntu/Ubuntu2604-Readme.md>
- <https://github.com/actions/runner-images/blob/main/images/ubuntu/scripts/build/configure-environment.sh>
- <https://github.com/actions/runner-images/blob/main/images/ubuntu/scripts/tests/System.Tests.ps1>
- <https://github.com/actions/runner-images/blob/main/images/ubuntu/scripts/tests/Tools.Tests.ps1>
- <https://github.com/actions/runner-images/blob/main/images/ubuntu/templates/locals.ubuntu.pkr.hcl>

Issues and discussions:

- Kernel cannot be pinned: <https://github.com/actions/runner-images/issues/15197>
- `ubuntu-latest` moves to 26.04: <https://github.com/actions/runner-images/issues/14748>
- Module loading with sudo: <https://github.com/actions/runner-images/issues/8623>
- `linux-modules-extra` deprecated: <https://github.com/actions/runner-images/issues/15026>
- perf_event_open EPERM: <https://github.com/actions/runner-images/issues/4974>
- power PMU missing: <https://github.com/actions/runner-images/issues/11789>
- ARM hardware perf events empty: <https://github.com/actions/runner-images/issues/11689>
- io_uring on ubuntu-slim: <https://github.com/actions/runner-images/issues/13602>
- FUSE helper regression: <https://github.com/actions/runner-images/issues/14516>, fix <https://github.com/actions/runner-images/pull/14517>
- fusermount3 on 26.04: <https://github.com/gke-labs/in-cluster-storage/issues/360>
- Unprivileged userns: <https://github.com/orgs/community/discussions/213269>
- Loop partitions: <https://github.com/orgs/community/discussions/147314>
- Nested KVM x64 (2026): <https://github.com/actions/runner-images/issues/15441>
- Nested KVM arm64: <https://github.com/actions/runner-images/issues/14062>
- Older no-KVM reports: <https://github.com/actions/runner-images/issues/12933>, <https://github.com/actions/runner-images/issues/183>
- BPF LSM inactive: <https://github.com/actions/runner-images/issues/14783>
- BPF tracepoint bug on kernel 7.0: <https://github.com/actions/runner-images/issues/15003>
- arm64 images now GitHub-maintained: <https://github.com/actions/runner-images/issues/14100>
- Gen2/Secure Boot PR (closed): <https://github.com/actions/runner-images/pull/13258>

Benchmarks:

- RunsOn disk benchmark: <https://runs-on.com/benchmarks/github-actions-disk-performance/>
- Depot disk I/O analysis: <https://depot.dev/blog/uncovering-disk-io-bottlenecks-github-actions-ci>
- Hatena runner comparison: <https://developer.hatenastaff.com/entry/2025/12/22/123543>
- TechCompare raw data: <https://www.techcompare.app/data/runner-benchmarks/github.txt>
- RunsOn disk-space guide: <https://runs-on.com/github-actions/no-space-left-on-device/>
