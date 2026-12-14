#!/usr/bin/env bash
# CI-OS feasibility probe.
# Records what a GitHub-hosted Linux runner actually allows:
# kernel module build/load, FUSE, loop devices, mounts, io_uring, O_DIRECT,
# perf/PMU, KVM, disk characteristics, namespaces.
# Never exits non-zero because of a failed probe: failures are data.
set -u

OUT="${1:-probe-$(uname -m).log}"
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
exec > >(tee "$OUT") 2>&1

WORK="$(mktemp -d)"
MNT="$WORK/mnt"
LOOP=""
FUSE_PID=""

section() { printf '\n\n===== %s =====\n' "$*"; }
cmd() { printf '\n$ %s\n' "$*"; "$@" 2>&1; printf '[exit %s]\n' "$?"; }
note() { printf '\n# %s\n' "$*"; }
cleanup() {
  [ -n "$FUSE_PID" ] && kill "$FUSE_PID" 2>/dev/null
  mountpoint -q "$MNT" 2>/dev/null && { fusermount3 -u "$MNT" 2>/dev/null || umount -l "$MNT" 2>/dev/null; }
  mountpoint -q "$WORK/loopmnt" 2>/dev/null && sudo umount -l "$WORK/loopmnt" 2>/dev/null
  [ -n "$LOOP" ] && sudo losetup -d "$LOOP" 2>/dev/null
  rm -rf "$WORK"
}
trap cleanup EXIT

section "0. identity"
cmd date -u
cmd uname -a
cmd uname -m
cmd nproc
cmd free -h
cmd df -h /
cmd df -i /
cmd id
cmd sudo -n true
cmd cat /etc/os-release
cmd cat /proc/cmdline
cmd findmnt -no SOURCE,FSTYPE,OPTIONS /
cmd getconf PAGESIZE
note "GitHub env"
env | grep -E '^(GITHUB_|RUNNER_|ImageOS|ImageVersion)' | sort
note "cloud / DMI identity (same label can be AWS or Azure)"
cmd cat /sys/class/dmi/id/sys_vendor
cmd cat /sys/class/dmi/id/product_name
cmd systemd-detect-virt

section "1. kernel version and build config"
cmd uname -r
cmd ls -la "/lib/modules/$(uname -r)"
cmd ls /usr/src
cmd cat "/boot/config-$(uname -r)"
note "lockdown / secure boot"
cmd cat /sys/kernel/security/lockdown
cmd ls /sys/firmware/efi
cmd which mokutil
cmd mokutil --sb-state
cmd sudo dmesg | grep -i -E 'secure boot|lockdown|module verification' | tail -20

section "2. headers and toolchain"
cmd which make gcc clang ld pkg-config
cmd gcc --version
cmd apt-cache policy "linux-headers-$(uname -r)"
cmd sh -c 'apt-cache search "^linux-headers" | head -20'
cmd dpkg -l | grep -E 'linux-headers|linux-tools'

section "3. module loading (independent of building)"
cmd lsmod
cmd sudo modprobe brd
cmd lsmod
cmd sudo modprobe -r brd
cmd modinfo loop
cmd cat /proc/sys/kernel/modules_disabled

section "4. build and load a trivial module against available headers"
KSRC="/lib/modules/$(uname -r)/build"
if [ -d "$KSRC" ]; then
  note "building hello.ko against $KSRC"
  cp -r "$SCRIPT_DIR/module" "$WORK/module"
  if [ -d "$WORK/module" ]; then
    ( cd "$WORK/module" && cmd make )
    cmd modinfo "$WORK/module/hello.ko"
    cmd sudo insmod "$WORK/module/hello.ko"
    cmd lsmod
    cmd sudo rmmod hello
    cmd sudo dmesg | tail -5
  else
    note "module source not found"
  fi
else
  note "no kernel build tree at $KSRC"
  note "trying generic headers if installed"
  GENERIC="$(ls -d /usr/src/linux-headers-* 2>/dev/null | head -1)"
  note "generic headers: ${GENERIC:-none}"
  if [ -n "$GENERIC" ]; then
    cp -r "$SCRIPT_DIR/module" "$WORK/module"
    ( cd "$WORK/module" && cmd make KDIR="$GENERIC" )
    [ -f "$WORK/module/hello.ko" ] && cmd sudo insmod "$WORK/module/hello.ko"
  fi
fi

section "5. loop device, block device, O_DIRECT"
cmd losetup -f
cmd ls -l /dev/loop-control /dev/loop0
dd if=/dev/zero of="$WORK/disk.img" bs=1M count=256 status=none
LOOP="$(sudo losetup --find --show "$WORK/disk.img")"
note "loop=$LOOP"
cmd sudo mkfs.ext4 -q -F "$LOOP"
mkdir -p "$WORK/loopmnt"
cmd sudo mount "$LOOP" "$WORK/loopmnt"
cmd df -h "$WORK/loopmnt"
cmd sudo sh -c "dd if=/dev/zero of='$WORK/loopmnt/direct.bin' bs=1M count=64 oflag=direct status=none"
cmd sudo sh -c "dd if='$WORK/loopmnt/direct.bin' of=/dev/null bs=1M iflag=direct status=none"
cmd sudo touch "$WORK/loopmnt/x"
cmd sudo chown "$(id -u):$(id -g)" "$WORK/loopmnt/x"
cmd sudo umount "$WORK/loopmnt"
cmd sudo losetup -d "$LOOP"
LOOP=""

section "6. FUSE"
cmd ls -l /dev/fuse
cmd which fusermount3 fusermount mount.fuse3
cmd fusermount3 --version
cmd pkg-config --modversion fuse3
if pkg-config --exists fuse3; then
  cp "$SCRIPT_DIR/fuse_hello.c" "$WORK/"
  ( cd "$WORK" && cmd cc -O2 -o fuse_hello fuse_hello.c $(pkg-config --cflags --libs fuse3) )
  if [ -x "$WORK/fuse_hello" ]; then
    mkdir -p "$MNT"
    "$WORK/fuse_hello" "$MNT" -f &
    FUSE_PID=$!
    sleep 1
    cmd ls -la "$MNT"
    cmd cat "$MNT/hello"
    cmd stat "$MNT/hello"
    kill "$FUSE_PID" 2>/dev/null; wait "$FUSE_PID" 2>/dev/null; FUSE_PID=""
    cmd fusermount3 -u "$MNT"
  fi
else
  note "libfuse3 dev headers missing"
fi
note "FUSE passthrough support (kernel)"
cmd grep -i -E 'fuse|virtiofs' "/boot/config-$(uname -r)"
cmd cat /sys/module/fuse/parameters/* 2>/dev/null

section "7. mounts, bind mount, overlayfs, user namespaces"
mkdir -p "$WORK/a" "$WORK/b" "$WORK/lower" "$WORK/upper" "$WORK/merged"
echo hello > "$WORK/a/f"
cmd sudo mount --bind "$WORK/a" "$WORK/b"
cmd cat "$WORK/b/f"
cmd sudo umount "$WORK/b"
cmd unshare -Ur true
cmd unshare -Ur -m true
cmd sh -c "unshare -Ur -m sh -c 'mount --bind $WORK/a $WORK/b && cat $WORK/b/f'"
mkdir -p "$WORK/overlay-work"
cmd sudo mount -t overlay overlay -o lowerdir="$WORK/lower",upperdir="$WORK/upper",workdir="$WORK/overlay-work" "$WORK/merged"
cmd sudo umount "$WORK/merged" 2>/dev/null
cmd mount --version

section "8. io_uring"
cmd cat /proc/sys/kernel/io_uring_disabled
cp "$SCRIPT_DIR/uring_probe.c" "$WORK/"
( cd "$WORK" && cmd cc -O2 -o uring_probe uring_probe.c && cmd ./uring_probe )

section "9. perf / PMU"
cmd cat /proc/sys/kernel/perf_event_paranoid
cmd which perf
cmd perf --version
cmd perf stat -e cycles,instructions true
cmd sudo perf stat -e cycles,instructions,cache-references,cache-misses,L1-dcache-load-misses,LLC-load-misses,dTLB-load-misses true
cmd ls /sys/bus/event_source/devices/
cmd sh -c "grep -m1 -E 'model name|Hardware|Processor' /proc/cpuinfo"
cmd sh -c "grep -m1 '^flags' /proc/cpuinfo | wc -w"

section "10. KVM / virtualization"
cmd ls -l /dev/kvm
cmd grep -E -c '(vmx|svm)' /proc/cpuinfo
cmd systemd-detect-virt
cmd dmidecode -s system-product-name

section "11. disk characteristics"
cmd lsblk -d -o NAME,ROTA,SIZE,MODEL,TRAN
cmd cat /sys/block/*/queue/rotational
cmd cat /sys/block/*/queue/scheduler
cmd cat /sys/block/*/queue/read_ahead_kb
cmd findmnt -T "$PWD"
if command -v fio >/dev/null; then
  FIO="$WORK/fiofile"
  for spec in "randread 4k 32" "randwrite 4k 32" "read 128k 8" "write 128k 8"; do
    set -- $spec
    note "fio rw=$1 bs=$2 iodepth=$3"
    cmd fio --name="$1" --filename="$FIO" --size=256m --bs="$2" --iodepth="$3" --numjobs=2 \
        --ioengine=libaio --rw="$1" --direct=1 --runtime=5 --time_based --group_reporting --unlink=1
  done
else
  note "fio not installed"
  cmd sh -c "dd if=/dev/zero of='$WORK/dd.bin' bs=1M count=512 oflag=direct"
  cmd sh -c "dd if='$WORK/dd.bin' of=/dev/null bs=1M iflag=direct"
fi
cmd stat -f "$PWD"
cmd stat -f /tmp
cmd df -h / /tmp /dev/shm
cmd ls -la /dev/shm

section "12. limits and cgroup"
cmd ulimit -a
cmd cat /proc/sys/fs/file-max
cmd cat /proc/sys/vm/dirty_ratio
cmd cat /proc/sys/vm/dirty_background_ratio
cmd cat /proc/sys/vm/swappiness
cmd mount | grep cgroup
cmd cat /sys/fs/cgroup/cgroup.controllers

section "13. timing sanity"
cmd sh -c 'time true'
cmd sh -c 'time find /usr -xdev -type f 2>/dev/null | wc -l'

section "done"
note "probe complete: $OUT"
