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

run_task() { # fs limit case n size rep
	local fs=$1 lim=$2 case=$3 n=$4 sz=$5 rep=$6
	local label="$fs-$case-${lim}-r$rep"
	local dir

	if [ "$fs" = kfs ]; then
		dir="$MNT/m-$case-$lim-r$rep"
		if ! findmnt -q -T "$MNT"; then
			echo "$label: mount missing, remounting" >> "$OUT/mount-events.txt"
			mount -t kfs "$IMG" "$MNT" || echo "$label: remount failed" >> "$OUT/mount-events.txt"
		fi
	else
		dir="/tmp/m-ext4-$case-$lim-r$rep"
	fi
	bash "$HERE/memrun.sh" "$lim" "$label" "$OUT" -- \
		"$BENCH" -n "$n" -t 4 -s "$sz" -d "$dir" --layout tree \
		> "$OUT/$label.csv" 2>&1
	rm -rf "$dir"
}

TASKS=$(mktemp)
for rep in 1 2 3; do
	for lim in 128M 256M 512M; do
		for fs in kfs ext4; do
			echo "$fs $lim 100k 25000 4096 $rep" >> "$TASKS"
		done
	done
done
for rep in 1 2; do
	for lim in 1G; do
		for fs in kfs ext4; do
			echo "$fs $lim 100k 25000 4096 $rep" >> "$TASKS"
		done
	done
	for fs in kfs ext4; do
		echo "$fs 1G 1m 250000 64 $rep" >> "$TASKS"
	done
done
# randomize order within this runner, fixed seed for reproducibility
shuf --random-source=<(yes 20261215) "$TASKS" > "$OUT/order.txt"
while read -r fs lim case n sz rep; do
	run_task "$fs" "$lim" "$case" "$n" "$sz" "$rep"
done < "$OUT/order.txt"
rm -f "$TASKS"

umount "$MNT"
rmmod kfs
echo "== memory matrix =="
cat "$OUT"/*.time
