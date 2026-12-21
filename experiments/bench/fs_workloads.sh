#!/usr/bin/env bash
# Run the real CI-shaped workloads (experiments/bench/workloads.sh) on each
# candidate filesystem under one memory budget, so results are comparable.
# Must run as root. Usage: sudo bash fs_workloads.sh [outdir]
# Env: FS_LIST, MODE, MEM_LIMIT, IMG_MB, KFS_KO, TMPDSKFS_KO
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
MNT="${MNT:-/tmp/fs-work-mnt}"
IMG="${IMG:-/tmp/fs-work.img}"
EXT4_IMG="${EXT4_IMG:-/tmp/ext4-work.img}"
OUT="${1:-$HERE/fs-workload-results}"
FS_LIST="${FS_LIST:-ext4 tmpfs tmpdskfs kfs}"
MODE="${MODE:-git}"
IMG_MB="${IMG_MB:-4096}"
KFS_KO="${KFS_KO:-$ROOT/experiments/kfs/kfs.ko}"
TMPDSKFS_KO="${TMPDSKFS_KO:-}"

if [ -n "${MEM_LIMIT:-}" ] && [ -z "${MEM_WRAPPED:-}" ]; then
	export MEM_WRAPPED=1
	exec bash "$ROOT/experiments/kfs/memrun.sh" "$MEM_LIMIT" "fs-work-$$" "$OUT" -- \
		bash "$0" "$@"
fi

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }
dmesg -c > /dev/null 2>&1 || true
mkdir -p "$OUT" "$MNT"

{
	echo "date=$(date -u)"
	uname -a
} > "$OUT/status.txt" 2>&1

run_one() {
	local fs=$1 rc

	case $fs in
	ext4)
		rm -f "$EXT4_IMG"
		truncate -s "${IMG_MB}M" "$EXT4_IMG"
		mkfs.ext4 -q -F "$EXT4_IMG" || return 1
		mount -o loop "$EXT4_IMG" "$MNT" || return 1
		;;
	tmpfs)
		mount -t tmpfs -o size=8G tmpfs "$MNT" || return 1
		;;
	kfs)
		insmod "$KFS_KO" || return 1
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

	echo "[$(date +%H:%M:%S)] $fs: workload $MODE"
	rm -rf "$MNT/work"
	mkdir -p "$MNT/work"
	CI_OS_WORK="$MNT/work" timeout -k 10 "${WORK_TIMEOUT:-1800}" \
		bash "$HERE/workloads.sh" "$MODE" "$OUT/$fs"
	rc=$?
	echo "[$(date +%H:%M:%S)] $fs: done rc=$rc"

	umount "$MNT"
	case $fs in
	kfs) rmmod kfs ;;
	tmpdskfs) rmmod tmpdskfs ;;
	ext4) rm -f "$EXT4_IMG" ;;
	esac
	return $rc
}

for fs in $FS_LIST; do
	run_one "$fs" || echo "$fs: workload failed" >&2
done

echo "== summary =="
for f in "$OUT"/*/summary.csv; do
	[ -f "$f" ] || continue
	fs=$(basename "$(dirname "$f")")
	awk -F, -v fs="$fs" 'NR > 1 { printf "%s,%s\\n", fs, $0 }' "$f"
done | tee "$OUT/all-summary.csv"
echo "done $(date -u)" >> "$OUT/status.txt"
