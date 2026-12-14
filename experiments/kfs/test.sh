#!/usr/bin/env bash
# kfs smoke test + metadata benchmark. Must run as root (insmod/mount).
# Usage: sudo bash test.sh [outdir]
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
KO="$HERE/kfs.ko"
BENCH="${BENCH:-$HERE/meta_bench}"
IMG="${KFS_IMG:-/tmp/kfs-store.img}"
MNT="${KFS_MNT:-/tmp/kfs-mnt}"
OUT="${1:-$HERE/kfs-results}"
N="${N:-5000}"

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }
mkdir -p "$OUT" "$MNT"
rm -f "$IMG"
truncate -s 2G "$IMG"

insmod "$KO" || { dmesg | tail -20; exit 1; }
mount -t kfs "$IMG" "$MNT" || { dmesg | tail -20; rmmod kfs; exit 1; }

echo "== basic namespace =="
mkdir -p "$MNT/a/b"
for i in $(seq 1 1000); do echo "hello $i" > "$MNT/a/b/f$i"; done
cat "$MNT/a/b/f500"
ls "$MNT/a/b" | wc -l
mv "$MNT/a/b/f1" "$MNT/a/b/g1"
rm "$MNT/a/b/g1"

sync
umount "$MNT"
echo "== remount and verify persistence =="
mount -t kfs "$IMG" "$MNT" || { dmesg | tail; rmmod kfs; exit 1; }
echo "count after remount: $(ls "$MNT/a/b" | wc -l)"
echo "f500 after remount: $(cat "$MNT/a/b/f500")"
[ "$(ls "$MNT/a/b" | wc -l)" = 999 ] || echo "MISMATCH: expected 999"
[ "$(cat "$MNT/a/b/f500")" = "hello 500" ] || echo "MISMATCH: f500"

if [ -x "$BENCH" ]; then
	echo "== metadata benchmark on kfs =="
	"$BENCH" -n "$N" -t 1 -d "$MNT/bench" --layout tree > "$OUT/kfs-meta-t1.csv"
	"$BENCH" -n "$N" -t 4 -d "$MNT/bench4" --layout tree > "$OUT/kfs-meta-t4.csv"
	echo "== metadata benchmark on runner root ext4 =="
	mkdir -p /tmp/kfs-ext4-bench
	"$BENCH" -n "$N" -t 1 -d /tmp/kfs-ext4-bench --layout tree > "$OUT/ext4-meta-t1.csv"
	"$BENCH" -n "$N" -t 4 -d /tmp/kfs-ext4-bench --layout tree > "$OUT/ext4-meta-t4.csv"
	rm -rf /tmp/kfs-ext4-bench
else
	echo "bench binary not found: $BENCH"
fi

umount "$MNT"
rmmod kfs
dmesg | tail -40 > "$OUT/dmesg.txt"
dmesg | grep -E 'WARNING:|BUG:|Oops|general protection|Unable to handle' > "$OUT/kernel-errors.txt" || true
du -h "$IMG" > "$OUT/store-size.txt"
cat "$OUT/store-size.txt"
echo "== index memory / store =="
grep 'kfs: index' "$OUT/dmesg.txt" || true
[ -s "$OUT/kernel-errors.txt" ] && { echo "KERNEL ERRORS:"; cat "$OUT/kernel-errors.txt"; exit 1; }
exit 0
