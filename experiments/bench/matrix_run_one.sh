#!/usr/bin/env bash
# One matrix cell, run inside memrun: mount -> ripgrep CI -> export -> destroy.
# Usage: matrix_run_one.sh <fs> <label> <rundir> <mnt> <img> <ext4_img> <img_mb>
# Env: OSS_REF, OSS_COMMIT, KFS_KO, TMPDSKFS_KO, TMPDSKFS_PARAMS, WORK_TIMEOUT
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
TMPDSKFS_KO=${TMPDSKFS_KO:-$ROOT/experiments/rust-freestanding/vfs_probe/tmpdskfs.ko}
TMPDSKFS_PARAMS=${TMPDSKFS_PARAMS:-tmpdskfs_mem_blocks=0}
WORK_TIMEOUT=${WORK_TIMEOUT:-300}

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
	timeout 120 mkfs.ext4 -q -F "$EXT4_IMG" || exit 1
	timeout 120 mount -o loop "$EXT4_IMG" "$MNT" || exit 1
	;;
xfs)
	XFS_IMG=${XFS_IMG:-${EXT4_IMG%.img}-xfs.img}
	rm -f "$XFS_IMG"
	truncate -s "${IMG_MB}M" "$XFS_IMG"
	timeout 120 mkfs.xfs -q -f "$XFS_IMG" || exit 1
	timeout 120 mount -o loop "$XFS_IMG" "$MNT" || exit 1
	;;
tmpfs)
	timeout 120 mount -t tmpfs -o size=8G tmpfs "$MNT" || exit 1
	;;
tmpfs_swap)
	# Same mount as tmpfs; the caller allows swap in the memory cgroup and
	# the job has a swap file enabled.
	timeout 120 mount -t tmpfs -o size=8G tmpfs "$MNT" || exit 1
	;;
kfs)
	timeout 120 insmod "$KFS_KO" || exit 1
	rm -f "$IMG"
	truncate -s "${IMG_MB}M" "$IMG"
	timeout 120 mount -t kfs "$IMG" "$MNT" || { timeout 60 rmmod kfs; exit 1; }
	;;
tmpdskfs)
	timeout 120 insmod "$TMPDSKFS_KO" $TMPDSKFS_PARAMS || exit 1
	rm -f "$IMG"
	truncate -s "${IMG_MB}M" "$IMG"
	timeout 120 mount -t tmpdskfs "$IMG" "$MNT" || { timeout 60 rmmod tmpdskfs; exit 1; }
	;;
*)
	echo "unknown fs: $fs" >&2
	exit 1
	;;
esac
mount_ms=$(ms "$start" "$(now)")

mkdir -p "$MNT/work"
start=$(now)
WORKLOAD=${WORKLOAD:-$HERE/oss_ci.sh}
if [ "${USE_CONTAINER:-0}" = 1 ]; then
	IMAGE=${IMMICH_DEV_IMAGE:?IMMICH_DEV_IMAGE not set}
	MEM_LIMIT_BYTES=${MEM_LIMIT_BYTES:-8589934592}
	MEM_SWAP_EXTRA=${MEM_SWAP_EXTRA:-0}
	mkdir -p "$MNT/work" "$rd"
	chmod 777 "$MNT/work"
	timeout -k 10 "$WORK_TIMEOUT" docker run --rm \
		--add-host host.docker.internal:host-gateway \
		-v /var/run/docker.sock:/var/run/docker.sock \
		--memory="$MEM_LIMIT_BYTES" \
		--memory-swap="$((MEM_LIMIT_BYTES + MEM_SWAP_EXTRA))" \
		-v "$MNT/work:/work" \
		-v "$ROOT:/repo:ro" \
		-v "$IMMICH_REF:/immich-src:ro" \
		-v "$rd:/out" \
		-v "$HOME/.rustup:/root/.rustup" \
		-v "$HOME/.cargo:/root/.cargo" \
		-v "${PNPM_STORE:-/tmp/pnpm-store}:/root/.local/share/pnpm/store" \
		-v "${PNPM_CACHE:-/tmp/pnpm-cache}:/root/.cache/pnpm" \
		-w /work \
		-e CI_OS_WORK=/work \
		-e IMMICH_REF=/immich-src \
		-e IMMICH_SHA="$IMMICH_SHA" \
		-e TESTCONTAINERS_HOST_OVERRIDE=host.docker.internal \
		-e IMMICH_MEDIUM="${IMMICH_MEDIUM:-0}" \
		--entrypoint bash \
		"$IMAGE" -uc '
			export PATH=/root/.cargo/bin:$PATH
			bash /repo/experiments/bench/immich_container_setup.sh
			bash /repo/experiments/bench/immich_ci.sh /out
		'
	work_rc=$?
else
	CI_OS_WORK="$MNT/work" OSS_REF="${OSS_REF:-}" OSS_COMMIT="${OSS_COMMIT:-}" \
		IMMICH_REF="${IMMICH_REF:-}" IMMICH_SHA="${IMMICH_SHA:-}" \
		timeout -k 10 "$WORK_TIMEOUT" bash "$WORKLOAD" "$rd/work"
	work_rc=$?
fi
work_ms=$(ms "$start" "$(now)")

# Export: push everything out of the FS and detach it.
start=$(now)
timeout 120 sync
timeout 180 umount "$MNT"
export_rc=$?
export_ms=$(ms "$start" "$(now)")

# Destroy: module teardown and backing-image removal.
start=$(now)
case $fs in
kfs) timeout 120 rmmod kfs ;;
tmpdskfs) timeout 120 rmmod tmpdskfs ;;
ext4) rm -f "$EXT4_IMG" ;;
xfs) rm -f "${XFS_IMG:-${EXT4_IMG%.img}-xfs.img}" ;;
tmpfs) : ;;
tmpfs_swap) : ;;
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
