#!/usr/bin/env bash
# FS x memory limit x repetition matrix, randomized order, one runner.
# Each cell runs mount -> ripgrep CI -> export -> destroy inside its own
# cgroup memory limit (memrun.sh), so peak memory and OOM kills are per cell.
# Must run as root.
# Usage: bash fs_matrix.sh [outdir]
# Env: FS_LIST MEM_LIST REPS IMG_MB SEED OSS_REPO OSS_COMMIT OSS_REF
#      KFS_KO TMPDSKFS_KO WORK_TIMEOUT
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
MNT=${MNT:-/tmp/fs-matrix-mnt}
IMG=${IMG:-/tmp/fs-matrix.img}
EXT4_IMG=${EXT4_IMG:-/tmp/fs-matrix-ext4.img}
OUT=${1:-$HERE/fs-matrix-results}
FS_LIST=${FS_LIST:-ext4 tmpfs tmpdskfs kfs}
MEM_LIST=${MEM_LIST:-512M 1G 2G 4G}
REPS=${REPS:-5}
IMG_MB=${IMG_MB:-4096}
SEED=${SEED:-1}
OSS_REPO=${OSS_REPO:-https://github.com/BurntSushi/ripgrep}
OSS_REF=${OSS_REF:-/tmp/oss-ref}
WORK_TIMEOUT=${WORK_TIMEOUT:-300}
CELL_TIMEOUT=${CELL_TIMEOUT:-600}

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }
mkdir -p "$OUT/runs" "$MNT"
# Absolute: oss_ci.sh runs with the mounted FS as cwd, so relative
# output paths would land inside the filesystem under test.
OUT=$(cd "$OUT" && pwd)

# One pinned commit for the whole matrix: every cell clones the same bytes.
if [ ! -d "$OSS_REF" ]; then
	git clone -q --bare "$OSS_REPO" "$OSS_REF" || exit 1
fi
git -C "$OSS_REF" fetch -q origin || true
if [ -z "${OSS_COMMIT:-}" ]; then
	OSS_COMMIT=$(git -C "$OSS_REF" rev-parse HEAD)
fi
if ! git -C "$OSS_REF" rev-parse --verify -q "$OSS_COMMIT^{commit}" > /dev/null; then
	echo "commit $OSS_COMMIT not in $OSS_REF" >&2
	exit 1
fi
git -C "$OSS_REF" update-ref refs/heads/pinned "$OSS_COMMIT"
export OSS_COMMIT OSS_REF

# Warm the cargo registry outside the matrix: the first clean build would
# otherwise pay the network download inside one random cell.
WARM=${WARM:-/tmp/oss-warm}
if [ ! -d "$WARM" ]; then
	git clone -q --depth 1 --branch pinned "file://$OSS_REF" "$WARM" &&
		( cd "$WARM" && cargo build --quiet ) || true
fi

{
	echo "date=$(date -u)"
	uname -a
	echo "nproc=$(nproc)"
	free -h
	rustc -vV
	cargo -V
	echo "fs_list=$FS_LIST"
	echo "mem_list=$MEM_LIST"
	echo "reps=$REPS"
	echo "img_mb=$IMG_MB"
	echo "seed=$SEED"
	echo "oss_repo=$OSS_REPO"
	echo "oss_commit=$OSS_COMMIT"
	echo "work_timeout=$WORK_TIMEOUT"
} > "$OUT/meta.txt" 2>&1

python3 - "$SEED" "$REPS" "$MEM_LIST" "$FS_LIST" > "$OUT/order.txt" <<'PY'
import random
import sys

seed, reps = int(sys.argv[1]), int(sys.argv[2])
mems, fss = sys.argv[3].split(), sys.argv[4].split()
runs = [(r, m, f) for r in range(1, reps + 1) for m in mems for f in fss]
random.Random(seed).shuffle(runs)
for r, m, f in runs:
    print(r, m, f)
PY

while read -r rep mem fs; do
	label="r${rep}-${mem}-${fs}"
	rd="$OUT/runs/$label"
	echo "[$(date -u +%H:%M:%S)] $label"
	timeout -k 10 "$CELL_TIMEOUT" bash "$ROOT/experiments/kfs/memrun.sh" "$mem" "$label" "$rd" -- \
		bash "$HERE/matrix_run_one.sh" "$fs" "$label" "$rd" \
		"$MNT" "$IMG" "$EXT4_IMG" "$IMG_MB" || true
done < "$OUT/order.txt"

python3 "$HERE/matrix_summary.py" "$OUT"
echo "done $(date -u)" >> "$OUT/meta.txt"
