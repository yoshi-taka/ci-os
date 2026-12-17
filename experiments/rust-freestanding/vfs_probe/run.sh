#!/usr/bin/env bash
# Build, mount, exercise create/read/write/unlink, unmount and unload.
# Must run as root (insmod/mount). Usage: sudo bash run.sh [outdir]
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
OUT="${1:-$HERE/vfs-probe-results}"
MNT="${MNT:-/tmp/rustfs-mnt}"

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }
dmesg -c > /dev/null 2>&1 || true
mkdir -p "$OUT" "$MNT"

{
	echo "date=$(date -u)"
	uname -a
	rustc --version
} > "$OUT/env.txt" 2>&1

fail() {
	echo "FAILED: $*"
	dmesg > "$OUT/dmesg.txt"
	dmesg | tail -80
	exit 1
}

echo "== build =="
timeout 600 make -C "$HERE" > "$OUT/build.log" 2>&1 || {
	echo "BUILD FAILED"
	tail -40 "$OUT/build.log"
	exit 1
}

echo "== insmod/mount =="
insmod "$HERE/rustfs_probe.ko" rustfs_mem_blocks=4 &
pid=$!
for _ in $(seq 1 90); do
	kill -0 "$pid" 2>/dev/null || break
	sleep 1
done
if kill -0 "$pid" 2>/dev/null; then
	echo "INSMOD HUNG"
	cat "/proc/$pid/stack" > "$OUT/stack.txt" 2>&1 || true
	ps -o pid,stat,wchan,comm -p "$pid" >> "$OUT/stack.txt" 2>&1 || true
	echo l > /proc/sysrq-trigger 2>/dev/null || true
	sleep 2
	dmesg | tee "$OUT/dmesg.txt"
	kill -9 "$pid" 2>/dev/null || true
	exit 1
fi
wait "$pid" 2>/dev/null || fail "insmod"
RIMG=/tmp/rustfs-backing.img
rm -f "$RIMG"
truncate -s 256M "$RIMG"
timeout 60 mount -t rustfs "$RIMG" "$MNT" || {
	rmmod rustfs_probe
	fail "mount"
}

echo "== create/write/read =="
echo "hello rustfs" > "$MNT/a" || fail "write a"
cat "$MNT/a" > "$OUT/read-small.txt" || fail "read a"
grep -q "hello rustfs" "$OUT/read-small.txt" || fail "small content"

dd if=/dev/urandom of=/tmp/rustfs-src bs=4096 count=4 status=none
cp /tmp/rustfs-src "$MNT/big" || fail "write big"
cmp /tmp/rustfs-src "$MNT/big" || fail "big content"
md5sum /tmp/rustfs-src "$MNT/big" | tee "$OUT/md5.txt"

echo "== spill: 1 MiB through a 4-block budget =="
dd if=/dev/urandom of=/tmp/rustfs-big bs=4096 count=256 status=none
cp /tmp/rustfs-big "$MNT/huge" || fail "write huge"
cmp /tmp/rustfs-big "$MNT/huge" || fail "huge content"
rm /tmp/rustfs-big
rm "$MNT/huge" || fail "unlink huge"

echo "== unlink =="
rm "$MNT/a" "$MNT/big" || fail "unlink"
if [ -e "$MNT/a" ]; then
	fail "unlinked file still visible"
fi

echo "== umount/rmmod =="
umount "$MNT" || fail "umount"
rmmod rustfs_probe || fail "rmmod"
rm -f "$RIMG"

dmesg | grep -E "rustfs" | tee "$OUT/dmesg.txt"
ev=$(grep -o 'evictions=[0-9]*' "$OUT/dmesg.txt" | tail -1 | cut -d= -f2)
[ "${ev:-0}" -gt 0 ] || fail "no cache evictions (spill path not exercised)"
grep -E 'WARNING:|BUG:|Oops|general protection|Unable to handle' "$OUT/dmesg.txt" \
	> "$OUT/kernel-errors.txt" || true
if [ -s "$OUT/kernel-errors.txt" ]; then
	echo "KERNEL ERRORS:"
	cat "$OUT/kernel-errors.txt"
	exit 1
fi
echo "RUSTFS_VFS_OK"
