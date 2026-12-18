#!/usr/bin/env bash
# One matrix cell, run inside memrun: mount -> ripgrep CI -> export -> destroy.
# Usage: matrix_run_one.sh <fs> <label> <rundir> <mnt> <img> <ext4_img> <img_mb>
# Env: OSS_REF, OSS_COMMIT, KFS_KO, RUSTFS_KO, RUSTFS_PARAMS, WORK_TIMEOUT
set -uo pipefail

fs=$1
label=$2
rd=$3
MNT=$4
IMG=$5
EXT4_IMG=$6
IMG_MB=$7
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
KFS_KO=${KFS_KO:-$ROOT/experiments/kfs/kfs.ko}
RUSTFS_KO=${RUSTFS_KO:-$ROOT/experiments/rust-freestanding/vfs_probe/rustfs_probe.ko}
RUSTFS_PARAMS=${RUSTFS_PARAMS:-rustfs_mem_blocks=0}
WORK_TIMEOUT=${WORK_TIMEOUT:-900}

now() { date +%s%N; }
ms() { echo $(( ($2 - $1) / 1000000 )); }

mkdir -p "$rd" "$MNT"
cat /proc/diskstats > "$rd/diskstats.before" 2>/dev/null || true
dmesg -c > /dev/null 2>&1 || true

start=$(now)
case $fs in
ext4)
	rm -f "$EXT4_IMG"
	truncate -s "${IMG_MB}M" "$EXT4_IMG"
	mkfs.ext4 -q -F "$EXT4_IMG" || exit 1
	mount -o loop "$EXT4_IMG" "$MNT" || exit 1
	;;
tmpfs)
	mount -t tmpfs -o size=8G tmpfs "$MNT" || exit 1
	;;
kfs)
	insmod "$KFS_KO" || exit 1
	rm -f "$IMG"
	truncate -s "${IMG_MB}M" "$IMG"
	mount -t kfs "$IMG" "$MNT" || { rmmod kfs; exit 1; }
	;;
rustfs)
	insmod "$RUSTFS_KO" $RUSTFS_PARAMS || exit 1
	rm -f "$IMG"
	truncate -s "${IMG_MB}M" "$IMG"
	mount -t rustfs "$IMG" "$MNT" || { rmmod rustfs_probe; exit 1; }
	;;
*)
	echo "unknown fs: $fs" >&2
	exit 1
	;;
esac
mount_ms=$(ms "$start" "$(now)")

mkdir -p "$MNT/work"
start=$(now)
CI_OS_WORK="$MNT/work" OSS_REF="$OSS_REF" OSS_COMMIT="$OSS_COMMIT" \
	timeout -k 10 "$WORK_TIMEOUT" bash "$HERE/oss_ci.sh" "$rd/work"
work_rc=$?
work_ms=$(ms "$start" "$(now)")

# Export: push everything out of the FS and detach it.
start=$(now)
sync
umount "$MNT"
export_rc=$?
export_ms=$(ms "$start" "$(now)")

# Destroy: module teardown and backing-image removal.
start=$(now)
case $fs in
kfs) rmmod kfs ;;
rustfs) rmmod rustfs_probe ;;
ext4) rm -f "$EXT4_IMG" ;;
tmpfs) : ;;
esac
rm -f "$IMG"
destroy_ms=$(ms "$start" "$(now)")

cat /proc/diskstats > "$rd/diskstats.after" 2>/dev/null || true
dmesg > "$rd/dmesg.txt" 2>/dev/null || true

total_ms=$(( mount_ms + work_ms + export_ms + destroy_ms ))
{
	echo "fs,label,mount_ms,work_rc,work_ms,export_rc,export_ms,destroy_ms,total_ms"
	echo "$fs,$label,$mount_ms,$work_rc,$work_ms,$export_rc,$export_ms,$destroy_ms,$total_ms"
} > "$rd/phases.csv"
cat "$rd/phases.csv"
