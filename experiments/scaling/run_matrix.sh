#!/usr/bin/env bash
# Create-scaling decomposition on a GitHub-hosted runner.
#
# Compares the same metadata workload on:
#   ext4 (data=ordered), ext4 without journal, ext4 data=journal, ext4 data=writeback,
#   tmpfs, ramfs
# and varies:
#   threads 1 vs 4, shared directory vs private directories,
#   one mount (4 threads) vs two processes on the same mount vs two mounts.
#
# Requires sudo for mounts. Linux only.
# Usage: run_matrix.sh [outdir]
set -uo pipefail

OUT="${1:-scaling-results}"
N="${N:-10000}"
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
BENCH="$ROOT/experiments/bench/meta_bench"
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"

if [ ! -x "$BENCH" ]; then
	cc -O2 -pthread -o "$BENCH" "$ROOT/experiments/bench/meta_bench.c" || exit 1
fi

WORK="$(mktemp -d)"
MNT="$WORK/mnt"
mkdir -p "$MNT"
: > "$OUT/mounts.txt"
: > "$OUT/errors.txt"
: > "$OUT/cross.csv"

cleanup() {
	for m in $(mount | awk -v p="$MNT" '$3 ~ p {print $3}' | sort -r); do
		sudo umount -l "$m" 2>/dev/null || true
	done
	rm -rf "$WORK"
}
trap cleanup EXIT

run_bench() { # label dir
	local label=$1 dir=$2 t mode arg d
	for t in 1 4; do
		for mode in private shared; do
			arg=""
			[ "$mode" = shared ] && arg="--shared"
			d="$dir/run-$t-$mode"
			rm -rf "$d"
			"$BENCH" -n "$N" -t "$t" -d "$d" --layout tree $arg \
				> "$OUT/$label-t$t-$mode.csv" 2>&1
			rm -rf "$d"
		done
	done
}

with_ext4() { # label mkfs_opts mount_opts
	local label=$1 mk=$2 mo=$3 img="$WORK/$1.img" dir="$MNT/$1"
	truncate -s 4G "$img"
	# shellcheck disable=SC2086
	mkfs.ext4 -q -F $mk "$img" || { echo "$label: mkfs failed" >> "$OUT/errors.txt"; return; }
	mkdir -p "$dir"
	if sudo mount -o loop,"$mo" "$img" "$dir"; then
		sudo chown "$(id -u):$(id -g)" "$dir"
		findmnt -no SOURCE,FSTYPE,OPTIONS -T "$dir" >> "$OUT/mounts.txt"
		run_bench "$label" "$dir"
		sudo umount "$dir"
	else
		echo "$label: mount failed" >> "$OUT/errors.txt"
	fi
	rm -f "$img"
}

with_tmpfs() { # label
	local label=$1 dir="$MNT/$1"
	mkdir -p "$dir"
	if sudo mount -t tmpfs -o size=4G tmpfs "$dir"; then
		sudo chown "$(id -u):$(id -g)" "$dir"
		findmnt -no SOURCE,FSTYPE,OPTIONS -T "$dir" >> "$OUT/mounts.txt"
		run_bench "$label" "$dir"
		sudo umount "$dir"
	else
		echo "$label: mount failed" >> "$OUT/errors.txt"
	fi
}

with_ramfs() {
	local dir="$MNT/ramfs"
	mkdir -p "$dir"
	if sudo mount -t ramfs ramfs "$dir"; then
		sudo chown "$(id -u):$(id -g)" "$dir"
		findmnt -no SOURCE,FSTYPE,OPTIONS -T "$dir" >> "$OUT/mounts.txt"
		run_bench "ramfs" "$dir"
		sudo umount "$dir"
	else
		echo "ramfs: mount failed" >> "$OUT/errors.txt"
	fi
}

cross() { # label dirA dirB
	local label=$1 a=$2 b=$3 t0 t1
	t0=$(date +%s%N)
	"$BENCH" -n "$N" -t 4 -d "$a/x-single" --layout tree > "$OUT/$label-single.csv" 2>&1
	t1=$(date +%s%N)
	echo "$label,one-mount-4t,$(( (t1 - t0) / 1000000 ))" >> "$OUT/cross.csv"
	rm -rf "$a/x-single"

	t0=$(date +%s%N)
	"$BENCH" -n "$N" -t 2 -d "$a/x-a" --layout tree > "$OUT/$label-same-a.csv" 2>&1 &
	"$BENCH" -n "$N" -t 2 -d "$a/x-b" --layout tree > "$OUT/$label-same-b.csv" 2>&1 &
	wait
	t1=$(date +%s%N)
	echo "$label,same-mount-2x2t,$(( (t1 - t0) / 1000000 ))" >> "$OUT/cross.csv"
	rm -rf "$a/x-a" "$a/x-b"

	t0=$(date +%s%N)
	"$BENCH" -n "$N" -t 2 -d "$a/x-a" --layout tree > "$OUT/$label-cross-a.csv" 2>&1 &
	"$BENCH" -n "$N" -t 2 -d "$b/x-b" --layout tree > "$OUT/$label-cross-b.csv" 2>&1 &
	wait
	t1=$(date +%s%N)
	echo "$label,two-mounts-2x2t,$(( (t1 - t0) / 1000000 ))" >> "$OUT/cross.csv"
	rm -rf "$a/x-a" "$b/x-b"
}

cross_ext4() {
	local d1="$MNT/cross1" d2="$MNT/cross2"
	truncate -s 2G "$WORK/c1.img"; truncate -s 2G "$WORK/c2.img"
	mkfs.ext4 -q -F "$WORK/c1.img"; mkfs.ext4 -q -F "$WORK/c2.img"
	mkdir -p "$d1" "$d2"
	sudo mount -o loop "$WORK/c1.img" "$d1"
	sudo mount -o loop "$WORK/c2.img" "$d2"
	sudo chown "$(id -u):$(id -g)" "$d1" "$d2"
	cross "ext4" "$d1" "$d2"
	sudo umount "$d1"; sudo umount "$d2"
	rm -f "$WORK/c1.img" "$WORK/c2.img"
}

cross_tmpfs() {
	local d1="$MNT/t1" d2="$MNT/t2"
	mkdir -p "$d1" "$d2"
	sudo mount -t tmpfs -o size=2G tmpfs "$d1"
	sudo mount -t tmpfs -o size=2G tmpfs "$d2"
	sudo chown "$(id -u):$(id -g)" "$d1" "$d2"
	cross "tmpfs" "$d1" "$d2"
	sudo umount "$d1"; sudo umount "$d2"
}

echo "N=$N files/thread, bench=$BENCH" > "$OUT/context.txt"
uname -a >> "$OUT/context.txt"
nproc >> "$OUT/context.txt"

with_ext4 ext4-ordered "" "defaults"
with_ext4 ext4-nojournal "-O ^has_journal" "defaults"
with_ext4 ext4-data-journal "" "data=journal"
with_ext4 ext4-writeback "" "data=writeback"
with_tmpfs tmpfs
with_ramfs
cross_ext4
cross_tmpfs

echo "DONE"
cat "$OUT/cross.csv"
cat "$OUT/mounts.txt"
cat "$OUT/errors.txt"
