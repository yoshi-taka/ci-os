#!/usr/bin/env bash
# Same-memory-budget comparison: ext4 vs kfs under cgroup v2 limits.
# Must run as root. Usage: mem_matrix.sh [outdir]
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
KO="$HERE/kfs.ko"
BENCH="${BENCH:-$HERE/meta_bench}"
OUT="${1:-$HERE/memory-results}"
MNT=/tmp/kfs-mem-mnt
IMG=/tmp/kfs-mem.img

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }
mkdir -p "$OUT" "$MNT"
rm -f "$IMG"
truncate -s 4G "$IMG"
insmod "$KO" log_mode=1 buf_kb=64 || exit 1
mount -t kfs "$IMG" "$MNT" || { rmmod kfs; exit 1; }

run_one() { # fs limit label n size dir
	bash "$HERE/memrun.sh" "$2" "$1-$3-$2" "$OUT" -- \
		"$BENCH" -n "$4" -t 4 -s "$5" -d "$6" --layout tree \
		> "$OUT/$1-$3-$2.csv" 2>&1
	rm -rf "$6"
}

for lim in 128M 256M 512M 1G; do
	run_one kfs "$lim" 100k 25000 4096 "$MNT/m-100k-$lim"
	run_one ext4 "$lim" 100k 25000 4096 "/tmp/m-ext4-100k-$lim"
done
for lim in 512M 1G; do
	run_one kfs "$lim" 1m 250000 64 "$MNT/m-1m-$lim"
	run_one ext4 "$lim" 1m 250000 64 "/tmp/m-ext4-1m-$lim"
done

umount "$MNT"
rmmod kfs
echo "== memory matrix =="
cat "$OUT"/*.time
