#!/usr/bin/env bash
# Scaling: create / read / remove N files on tmpfs, ext4 and kfs.
# Must run as root. Usage: sudo bash scale.sh [outdir]
# Env: N_LIST (space separated), DIRS or DENSITY (files per dir), REPS,
#      FILE_BYTES, IMG_MB.
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
KO="$HERE/kfs.ko"
OUT="${1:-$HERE/kfs-scale-results}"
MNT="${KFS_MNT:-/tmp/kfs-scale-mnt}"
IMG="${KFS_IMG:-/tmp/kfs-scale.img}"
TMPDSKFS_KO="${TMPDSKFS_KO:-}"
EXT4_IMG="${EXT4_IMG:-/tmp/ext4-scale.img}"
N_LIST="${N_LIST:-100000}"
FS_LIST="${FS_LIST:-tmpfs ext4 kfs}"
DIRS="${DIRS:-100}"
DENSITY="${DENSITY:-}"
REPS="${REPS:-1}"
FILE_BYTES="${FILE_BYTES:-64}"
IMG_MB="${IMG_MB:-4096}"

if [ -n "${MEM_LIMIT:-}" ] && [ -z "${MEM_WRAPPED:-}" ]; then
	export MEM_WRAPPED=1
	exec bash "$HERE/memrun.sh" "$MEM_LIMIT" "scale-$$" "$OUT" -- bash "$0" "$@"
fi

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }
dmesg -c > /dev/null 2>&1 || true
mkdir -p "$OUT" "$MNT"

{
	echo "date=$(date -u)"
	uname -a
	findmnt -no SOURCE,FSTYPE,OPTIONS -T "$OUT" || true
} > "$OUT/status.txt" 2>&1

now_ms() { echo $(( $(date +%s%N) / 1000000 )); }

# Allocated blocks of the filesystem's storage: backing image for disk
# filesystems, resident pages for tmpfs.
disk_kb() {
	local kb
	case $1 in
	tmpfs) kb=$(du -sk "$MNT" 2>/dev/null | awk '{print $1}') ;;
	ext4) kb=$(du -sk "$EXT4_IMG" 2>/dev/null | awk '{print $1}') ;;
	*) kb=$(du -sk "$IMG" 2>/dev/null | awk '{print $1}') ;;
	esac
	echo "${kb:-0}"
}

mem_now_kb() {
	if [ -r /sys/fs/cgroup/memory.current ]; then
		echo $(( $(cat /sys/fs/cgroup/memory.current) / 1024 ))
	else
		awk '/MemAvailable/ {print $2; exit}' /proc/meminfo
	fi
}

# Global memory counters, so filesystems are compared outside cgroup charging.
meminfo_kb() {
	awk '/^Cached:/ {c=$2} /^Slab:/ {s=$2} /^SReclaimable:/ {sr=$2} /^Shmem:/ {sh=$2}
	     END {print c+0, s+0, sr+0, sh+0}' /proc/meminfo
}

# Sample memory.current until the stop file appears; keep the maximum.
sample_peak() { # base stopfile outfile
	local stop=$2 out=$3 max cur
	max=$1
	while [ ! -e "$stop" ]; do
		cur=$(mem_now_kb)
		if [ "$cur" -gt "$max" ]; then
			max=$cur
			echo "$max" > "$out"
		fi
		sleep 0.02
	done
}

cc -O2 -o "$OUT/scale_files" "$HERE/scale_files.c" || exit 1

CSV="$OUT/scale.csv"
printf 'fs,n,dirs,rep,create_ms,read_ms,remove_ms,peak_delta_kb,cached_kb,slab_kb,sreclaim_kb,shmem_kb,disk_create_kb,disk_remove_kb\n' > "$CSV"

# Ask the mounted kfs instance for its counters, then save and clear dmesg.
# Only kfs has the stats_dump parameter; other filesystems are a no-op.
kfs_snapshot() { # fs outdir n dirs rep phase
	local fs=$1 out=$2 n=$3 dirs=$4 rep=$5 phase=$6

	[ "$fs" = kfs ] || return 0
	cat /sys/module/kfs/parameters/stats_dump > /dev/null 2>&1 || true
	dmesg -c > "$out/dmesg-$fs-n$n-dirs$dirs-rep$rep-$phase.txt" 2>/dev/null || true
}

run_one() {
	local fs=$1 n=$2 dirs=$3 rep=$4
	local t0 t1 t2 t3 base stop peakfile sampler peak
	local c0 s0 sr0 sh0 c1 s1 sr1 sh1

	case $fs in
	tmpfs)
		mount -t tmpfs -o size=8G tmpfs "$MNT" || return 1
		;;
	ext4)
		rm -f "$EXT4_IMG"
		truncate -s "${IMG_MB}M" "$EXT4_IMG"
		mkfs.ext4 -q -F -N "$((n + 1024))" "$EXT4_IMG" || return 1
		mount -o loop "$EXT4_IMG" "$MNT" || return 1
		;;
	kfs)
		insmod "$KO" || return 1
		rm -f "$IMG"
		truncate -s "${IMG_MB}M" "$IMG"
		mount -t kfs "$IMG" "$MNT" || { rmmod kfs; return 1; }
		;;
	tmpdskfs)
		[ -n "$TMPDSKFS_KO" ] || return 1
		insmod "$TMPDSKFS_KO" ${TMPDSKFS_PARAMS:-tmpdskfs_mem_blocks=0} || return 1
		rm -f "$IMG"
		truncate -s "${IMG_MB}M" "$IMG"
		mount -t tmpdskfs "$IMG" "$MNT" || { rmmod tmpdskfs; return 1; }
		;;
	*)
		return 1
		;;
	esac

	base=$(mem_now_kb)
	read -r c0 s0 sr0 sh0 <<< "$(meminfo_kb)"
	stop="$OUT/.stop"
	peakfile="$OUT/.peak"
	rm -f "$stop" "$peakfile"
	echo "$base" > "$peakfile"
	sample_peak "$base" "$stop" "$peakfile" &
	sampler=$!

	t0=$(now_ms)
	"$OUT/scale_files" create "$MNT" "$n" "$FILE_BYTES" "$dirs" ||
		echo "$fs: create failed" >&2
	t1=$(now_ms)
	disk_create=$(disk_kb "$fs")
	kfs_snapshot "$fs" "$OUT" "$n" "$dirs" "$rep" create
	"$OUT/scale_files" read "$MNT" "$n" 0 "$dirs" ||
		echo "$fs: read failed" >&2
	t2=$(now_ms)
	kfs_snapshot "$fs" "$OUT" "$n" "$dirs" "$rep" read
	"$OUT/scale_files" remove "$MNT" "$n" 0 "$dirs" ||
		echo "$fs: remove failed" >&2
	t3=$(now_ms)
	disk_remove=$(disk_kb "$fs")
	kfs_snapshot "$fs" "$OUT" "$n" "$dirs" "$rep" remove
	touch "$stop"
	wait "$sampler"
	peak=$(cat "$peakfile" 2>/dev/null || echo "$base")
	read -r c1 s1 sr1 sh1 <<< "$(meminfo_kb)"

	printf '%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s\n' "$fs" "$n" "$dirs" "$rep" \
		$((t1 - t0)) $((t2 - t1)) $((t3 - t2)) $((peak - base)) \
		$((c1 - c0)) $((s1 - s0)) $((sr1 - sr0)) $((sh1 - sh0)) \
		"$disk_create" "$disk_remove" >> "$CSV"
	echo "$fs n=$n dirs=$dirs rep=$rep create=$((t1 - t0))ms read=$((t2 - t1))ms remove=$((t3 - t2))ms peak+$((peak - base))KiB"

	umount "$MNT"
	kfs_snapshot "$fs" "$OUT" "$n" "$dirs" "$rep" umount
	case $fs in
	kfs) rmmod kfs ;;
	tmpdskfs) rmmod tmpdskfs ;;
	ext4) rm -f "$EXT4_IMG" ;;
	esac
}

for n in $N_LIST; do
	if [ -n "$DENSITY" ] && [ "$DENSITY" -gt 0 ] 2>/dev/null; then
		dirs=$(( n / DENSITY ))
		[ "$dirs" -lt 1 ] && dirs=1
	else
		dirs=$DIRS
	fi
	for rep in $(seq 1 "$REPS"); do
		for fs in $FS_LIST; do
			run_one "$fs" "$n" "$dirs" "$rep"
		done
	done
done

cat "$CSV"
echo "done $(date -u)" >> "$OUT/status.txt"
