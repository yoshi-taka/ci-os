#!/usr/bin/env bash
# Random-order, repeated immich server CI matrix across filesystems, each
# cell under a cgroup memory limit. Must run as root.
#
# Usage: immich_eval.sh OUTDIR
# Env: FS_LIST REPS SEED MEM_LIMIT MEM_SWAP_MAX SWAP_SIZE IMG_MB
#      CELL_TIMEOUT IMMICH_REF IMMICH_SHA TMPDSKFS_KO
set -uo pipefail

OUT=${1:?usage: $0 OUTDIR}
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
FS_LIST=${FS_LIST:-"ext4 tmpfs tmpfs_swap xfs tmpdskfs"}
REPS=${REPS:-3}
SEED=${SEED:-1}
MEM_LIMIT=${MEM_LIMIT:-8G}
MEM_SWAP_MAX=${MEM_SWAP_MAX:-4G}
SWAP_SIZE=${SWAP_SIZE:-4G}
IMG_MB=${IMG_MB:-8192}
CELL_TIMEOUT=${CELL_TIMEOUT:-5400}
IMMICH_REF=${IMMICH_REF:?IMMICH_REF not set}
IMMICH_SHA=${IMMICH_SHA:?IMMICH_SHA not set}
IMMICH_DEV_IMAGE=${IMMICH_DEV_IMAGE:?IMMICH_DEV_IMAGE not set}
export TMPDSKFS_KO=${TMPDSKFS_KO:-$ROOT/experiments/rust-freestanding/vfs_probe/tmpdskfs.ko}
MNT=/tmp/immich-mnt
IMG=/tmp/immich-tmpdskfs.img
EXT4_IMG=/tmp/immich-ext4.img

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }
mkdir -p "$OUT/runs" "$MNT"
OUT=$(cd "$OUT" && pwd)
KO=$TMPDSKFS_KO

# Swap file for the tmpfs+swap cell. The runner disk is the backing store.
if printf '%s\n' "$FS_LIST" | grep -qw tmpfs_swap; then
	if ! swapon --show | grep -q .; then
		rm -f /swapfile
		fallocate -l "$SWAP_SIZE" /swapfile || dd if=/dev/zero of=/swapfile bs=1M count=$(( ${SWAP_SIZE%G} * 1024 )) status=none || exit 1
		chmod 600 /swapfile
		mkswap /swapfile > /dev/null || exit 1
		swapon /swapfile || exit 1
	fi
fi

{
	echo "date=$(date -u)"
	uname -a
	echo "nproc=$(nproc)"
	free -h
	node --version 2>/dev/null || true
	pnpm --version 2>/dev/null || true
	git --version
	echo "immich_ref=$IMMICH_REF"
	echo "immich_sha=$(git -C "$IMMICH_REF" rev-parse pinned 2>/dev/null || echo unknown)"
	echo "module_commit=$(git -C "$ROOT" rev-parse HEAD 2>/dev/null || echo unknown)"
	echo "module_sha256=$(sha256sum "$KO" | cut -d' ' -f1)"
	echo "module_path=$KO"
	echo "fs_list=$FS_LIST"
	echo "reps=$REPS seed=$SEED mem_limit=$MEM_LIMIT mem_swap_max=$MEM_SWAP_MAX"
	echo "swap:"
	swapon --show || true
} > "$OUT/meta.txt" 2>&1

python3 - "$SEED" "$REPS" "$FS_LIST" > "$OUT/order.txt" <<'PY'
import random
import sys

seed, reps = int(sys.argv[1]), int(sys.argv[2])
fss = sys.argv[3].split()
runs = [(r, f) for r in range(1, reps + 1) for f in fss]
random.Random(seed).shuffle(runs)
for r, f in runs:
    print(r, f)
PY

while read -r rep fs; do
	label="r${rep}-${fs}"
	rd="$OUT/runs/$label"
	echo "[$(date -u +%H:%M:%S)] $label"
	mkdir -p "$rd"
	swap=0
	[ "$fs" = tmpfs_swap ] && swap=$MEM_SWAP_MAX
	so0=$(awk '/^pswpout /{print $2}' /proc/vmstat)
	mem_bytes=$(numfmt --from=iec "$MEM_LIMIT")
	swap_bytes=0
	[ "$swap" != 0 ] && swap_bytes=$(numfmt --from=iec "$swap")
	USE_CONTAINER=1 \
	IMMICH_DEV_IMAGE="$IMMICH_DEV_IMAGE" \
	MEM_LIMIT_BYTES="$mem_bytes" \
	MEM_SWAP_EXTRA="$swap_bytes" \
	IMMICH_REF="$IMMICH_REF" \
	IMMICH_SHA="$IMMICH_SHA" \
	IMMICH_MEDIUM="${IMMICH_MEDIUM:-0}" \
	WORK_TIMEOUT=$((CELL_TIMEOUT - 120)) \
	timeout -k 10 "$CELL_TIMEOUT" \
		bash "$HERE/matrix_run_one.sh" "$fs" "$label" "$rd" \
		"$MNT" "$IMG" "$EXT4_IMG" "$IMG_MB"
	rc=$?
	so1=$(awk '/^pswpout /{print $2}' /proc/vmstat)
	echo "swapout_pages=$((so1 - so0)) rc=$rc" > "$rd/swap.txt"
	echo "[$(date -u +%H:%M:%S)] $label done rc=$rc"
done < "$OUT/order.txt"

echo "done $(date -u)" >> "$OUT/meta.txt"
