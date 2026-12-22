#!/usr/bin/env bash
# Same-runner comparison of current tmpdskfs vs old 4cb28eb (rustfs_probe) and ext4.
set -uo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
OUT=${1:-legacy-compare-out}
OLD_KO=${OLD_KO:?OLD_KO required}
CUR_KO=${CUR_KO:?CUR_KO required}
READ_SIZE=${READ_SIZE:-268435456}
SYNC_ITERS=${SYNC_ITERS:-200}
PROBE="$HERE/io_probe"
WORK=${WORK:-/var/tmp/legacy-compare-$$}
MNT="$WORK/mnt"
VARIANTS=${VARIANTS:-"ext4 old_direct old_lru current"}
mkdir -p "$OUT/raw" "$WORK" "$OUT/diskstats"
: > "$OUT/errors.log"
printf 'variant,phase,rc,wrapper_ns\n' > "$OUT/probes.csv"
now_ns(){ date +%s%N; }
steal_ticks(){ awk '/^cpu /{print $9+0}' /proc/stat; }

cleanup_fs(){
	if mountpoint -q "$MNT" 2>/dev/null; then timeout 60 umount "$MNT" 2>/dev/null || umount -l "$MNT" 2>/dev/null || true; fi
	rmmod rustfs_probe 2>/dev/null || true
	rmmod tmpdskfs 2>/dev/null || true
	rm -rf "$MNT" 2>/dev/null || true
	rm -f "$WORK"/*.img 2>/dev/null || true
}
trap cleanup_fs EXIT

run_probe(){
	local v=$1 phase=$2; shift 2
	local tmp="$OUT/raw/.tmp.$$" raw="$OUT/raw/${v}-${phase}.txt" rc t0 t1 sb sa
	rm -f "$tmp"
	sb=$(steal_ticks); t0=$(now_ns)
	"$@" > "$tmp" 2>&1; rc=$?
	t1=$(now_ns); sa=$(steal_ticks)
	{
		echo "variant=$v"; echo "phase=$phase"; echo "rc=$rc"; echo "wrapper_ns=$((t1-t0))"; echo "steal_before=$sb"; echo "steal_after=$sa"; cat "$tmp"
	} > "$raw"
	rm -f "$tmp"
	printf '%s,%s,%s,%s\n' "$v" "$phase" "$rc" "$((t1-t0))" >> "$OUT/probes.csv"
	[ "$rc" = 0 ] || { echo "$v $phase rc=$rc" >> "$OUT/errors.log"; cat "$raw" >> "$OUT/errors.log"; }
}

setup_variant(){
	local v=$1
	cleanup_fs
	mkdir -p "$MNT"
	case "$v" in
	ext4) [ "$(findmnt -n -o FSTYPE -T "$WORK")" = ext4 ] || { echo "WORK not ext4" >> "$OUT/errors.log"; return 1; } ;;
	old_direct) insmod "$OLD_KO" rustfs_mem_blocks=0 || return 1; truncate -s 1536M "$WORK/old.img"; mount -t rustfs "$WORK/old.img" "$MNT" || return 1 ;;
	old_lru) insmod "$OLD_KO" rustfs_mem_blocks=64 || return 1; truncate -s 1536M "$WORK/old.img"; mount -t rustfs "$WORK/old.img" "$MNT" || return 1 ;;
	current) insmod "$CUR_KO" || return 1; truncate -s 1536M "$WORK/cur.img"; mount -t tmpdskfs "$WORK/cur.img" "$MNT" || return 1 ;;
	esac
}

probe_variant(){
	local v=$1
	if ! setup_variant "$v"; then echo "setup failed $v" >> "$OUT/errors.log"; cleanup_fs; return 1; fi
	{
		echo "variant=$v"
		echo "mount_type=$(findmnt -n -o FSTYPE -M "$MNT" 2>/dev/null || true)"
		echo "steal_line=$(grep '^cpu ' /proc/stat)"
		echo "work_mount=$(findmnt -n -o SOURCE,FSTYPE,OPTIONS -T "$WORK" 2>/dev/null | tr '\n' ' ')"
	} > "$OUT/raw/${v}-env.txt"
	run_probe "$v" read_prepare "$PROBE" prepare --path "$MNT/read.bin" --size "$READ_SIZE" --fsync
	sync; echo 3 > /proc/sys/vm/drop_caches 2>/dev/null || true
	run_probe "$v" seqread_cold_1m "$PROBE" seqread --path "$MNT/read.bin" --buf 1048576 --reps 1 --warm 0
	run_probe "$v" seqread_warm_1m "$PROBE" seqread --path "$MNT/read.bin" --buf 1048576 --reps 3 --warm 1
	run_probe "$v" seqread_warm_64k "$PROBE" seqread --path "$MNT/read.bin" --buf 65536 --reps 2 --warm 1
	run_probe "$v" sync_prepare "$PROBE" prepare --path "$MNT/sync.bin" --size 16777216 --fsync
	sync
	run_probe "$v" fsync_only "$PROBE" sync_loop --path "$MNT/sync.bin" --iters "$SYNC_ITERS" --op fsync
	run_probe "$v" pwrite_same_fsync "$PROBE" sync_loop --path "$MNT/sync.bin" --iters "$SYNC_ITERS" --op pwrite_fsync --pattern same --chunk 4096
	run_probe "$v" pwrite_same_fdatasync "$PROBE" sync_loop --path "$MNT/sync.bin" --iters "$SYNC_ITERS" --op pwrite_fdatasync --pattern same --chunk 4096
	run_probe "$v" pwrite_cyclic_fsync "$PROBE" sync_loop --path "$MNT/sync.bin" --iters "$SYNC_ITERS" --op pwrite_fsync --pattern cyclic --chunk 4096 --size 16777216
	run_probe "$v" pwrite_only "$PROBE" sync_loop --path "$MNT/sync.bin" --iters "$SYNC_ITERS" --op pwrite_only --pattern same --chunk 4096
	run_probe "$v" write_phase_none "$PROBE" write_phase --path "$MNT/write.bin" --size 67108864 --sync none
	sync
	cleanup_fs
}

{
	echo "date_utc=$(date -u +%FT%TZ)"
	echo "uname=$(uname -a)"
	echo "cpu_model=$(awk -F: '/^model name/{gsub(/^ +/,"",$2);print $2;exit}' /proc/cpuinfo)"
	echo "root=$(findmnt -n -o SOURCE,FSTYPE,OPTIONS / | tr '\n' ' ')"
	echo "work=$(findmnt -n -o SOURCE,FSTYPE,OPTIONS -T "$WORK" | tr '\n' ' ')"
	for k in old current; do
		if [ "$k" = old ]; then ko="$OLD_KO"; else ko="$CUR_KO"; fi
		echo "${k}_sha256=$(sha256sum "$ko" | cut -d' ' -f1)"
		echo "${k}_name=$(modinfo -F name "$ko")"
		echo "${k}_rev=$(modinfo "$ko" | grep -E 'fs_rev|vermagic' | tr '\n' ';')"
	done
	echo "git_head=$(git -C "$ROOT" rev-parse HEAD 2>/dev/null || echo unknown)"
} > "$OUT/env.txt"

for v in $VARIANTS; do probe_variant "$v"; done
cleanup_fs
(
	cd "$OUT" && find raw -type f -print0 | sort -z | xargs -0 sha256sum > manifest.sha256
) || true
if [ -s "$OUT/errors.log" ]; then
	printf 'complete=false\n' > "$OUT/validation.txt"
	echo "VALIDATION FAILED" >&2; cat "$OUT/errors.log" >&2; exit 1
fi
printf 'complete=true\n' > "$OUT/validation.txt"
echo "VALIDATION OK"
