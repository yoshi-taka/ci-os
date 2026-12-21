#!/usr/bin/env bash
# Real parallel build and parallel Agent-edit workloads across one runner's
# filesystems. Mounts each filesystem, runs a clean Cargo build at 1 and 4
# jobs and a multi-process source edit at 1 and 8 processes, and reports
# elapsed wall time in randomized order. Must run as root.
# Usage: PAR_SRC=<warm cargo source> bash parallel_workloads.sh <outdir>
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
OUT=${1:-parallel-workloads}
WORK=${PAR_WORK:-/tmp/parallel-work-$$}
MNT="$WORK/mnt"
IMG="$WORK/rustfs.img"
KO=${RUSTFS_KO:-$ROOT/experiments/rust-freestanding/vfs_probe/rustfs_probe.ko}
KO_OLD=${RUSTFS_KO_OLD:-}
SRC=${PAR_SRC:-$WORK/src}
AGENT_SRC="$WORK/agent-src"
CARGO_HOME_P=${CARGO_HOME:-$WORK/cargo-home}
REPS=${PAR_REAL_REPS:-2}
FS_LIST=${PAR_FS_LIST:-"rustfs_old rustfs ext4 tmpfs"}
REAL_WORKLOADS=${PAR_WORKLOADS:-"cargo_j1 cargo_j4 agent_p1 agent_p8"}
IMG_MB=${PAR_IMG_MB:-4096}

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }
mkdir -p "$OUT" "$WORK" "$MNT" "$AGENT_SRC"
OUT=$(cd "$OUT" && pwd)

cleanup_mount() {
	if mountpoint -q "$MNT" 2>/dev/null; then
		timeout 120 umount "$MNT" || timeout 20 umount -l "$MNT" || true
	fi
	if [ -d /sys/module/rustfs_probe ]; then
		timeout 60 rmmod rustfs_probe 2>/dev/null || true
	fi
}
trap 'cleanup_mount; rm -f "$IMG"' EXIT

mount_fs() { # fs
	cleanup_mount
	rm -rf "$MNT"; mkdir -p "$MNT"
	local fs=$1
	case "$fs" in
	rustfs|rustfs_old)
		local mod="$KO"
		[ "$fs" = rustfs_old ] && mod="$KO_OLD"
		insmod "$mod" || return 1
		rm -f "$IMG"; truncate -s "${IMG_MB}M" "$IMG" || return 1
		mount -t rustfs "$IMG" "$MNT" || return 1
		;;
	ext4)
		rm -f "$IMG"; truncate -s "${IMG_MB}M" "$IMG" || return 1
		mkfs.ext4 -q -F "$IMG" || return 1
		mount -o loop "$IMG" "$MNT" || return 1
		;;
	tmpfs)
		mount -t tmpfs -o size=6G tmpfs "$MNT" || return 1
		;;
	*) return 1 ;;
	esac
}

prepare_agent_src() {
	[ -f "$AGENT_SRC/.ready" ] && return
	rm -rf "$AGENT_SRC"; mkdir -p "$AGENT_SRC"
	python3 - "$AGENT_SRC" <<'PY'
import os, sys
root = sys.argv[1]
for d in range(120):
    dp = os.path.join(root, f"pkg/mod{d:03d}")
    os.makedirs(dp, exist_ok=True)
    for i in range(24):
        p = os.path.join(dp, f"f{i:03d}.txt")
        with open(p, "wb") as f:
            f.write((f"agent {d} {i}\n" * 200).encode())
with open(os.path.join(root, ".ready"), "w") as f:
    f.write("1\n")
PY
}

run_agent_edits() { # root workers
	python3 - "$1" "$2" <<'PY'
import os, sys, tempfile, time
from concurrent.futures import ProcessPoolExecutor
root = sys.argv[1]
workers = int(sys.argv[2])
files = []
for dp, _, fns in os.walk(root):
    for fn in sorted(fns):
        if fn != ".ready":
            files.append(os.path.join(dp, fn))
def work(paths):
    for p in paths:
        with open(p, "rb") as f:
            data = f.read()
        fd, tmp = tempfile.mkstemp(dir=os.path.dirname(p))
        try:
            with os.fdopen(fd, "wb") as f:
                f.write(data + b"# agent edit\n")
            os.replace(tmp, p)
        except BaseException:
            try: os.unlink(tmp)
            except OSError: pass
            raise
chunks = [files[i::workers] for i in range(workers)]
t0 = time.monotonic_ns()
if workers == 1:
    work(chunks[0])
else:
    with ProcessPoolExecutor(max_workers=workers) as ex:
        list(ex.map(work, chunks))
dt = (time.monotonic_ns() - t0) / 1e9
print(f"{dt:.6f}")
PY
}

prepare_agent_src
printf 'fs,rep,workload,rc,elapsed_s,user_s,sys_s,maxrss_kb\n' > "$OUT/results.csv"
pairs=()
for fs in $FS_LIST; do
	for wk in $REAL_WORKLOADS; do
		pairs+=("$fs:$wk")
	done
done

for rep in $(seq 1 "$REPS"); do
	mapfile -t order < <(python3 - "$rep" "${pairs[@]}" <<'PY'
import random, sys
seed = int(sys.argv[1]); xs = sys.argv[2:]
random.Random(1000 + seed).shuffle(xs)
print("\n".join(xs))
PY
)
	for pair in "${order[@]}"; do
		fs=${pair%%:*}; wk=${pair#*:}
		echo "[$(date -u +%H:%M:%S)] rep=$rep $fs $wk"
		if ! mount_fs "$fs"; then
			printf '%s,%s,%s,%s,,,,\n' "$fs" "$rep" "$wk" mount_failed >> "$OUT/results.csv"
			continue
		fi
		tf="$WORK/time.txt"
		rc=0
		if [[ "$wk" == cargo_* ]]; then
			mkdir -p "$MNT/oss"
			cp -a "$SRC/." "$MNT/oss/" || rc=$?
			rm -rf "$MNT/oss/target"
			jobs=${wk#cargo_j}
			if [ "$rc" = 0 ]; then
				( cd "$MNT/oss" && CARGO_HOME="$CARGO_HOME_P" \
					CARGO_NET_OFFLINE=true CARGO_TERM_COLOR=never \
					CARGO_BUILD_JOBS="$jobs" \
					/usr/bin/time -f '%e,%U,%S,%M' -o "$tf" \
					cargo build --locked --quiet ) >/dev/null 2>&1 || rc=$?
			fi
		elif [ "$wk" = agent_p1 ] || [ "$wk" = agent_p8 ]; then
			mkdir -p "$MNT/agent"
			cp -a "$AGENT_SRC/." "$MNT/agent/" || rc=$?
			workers=${wk#agent_p}
			if [ "$rc" = 0 ]; then
				el=$(run_agent_edits "$MNT/agent" "$workers" 2>/dev/null) || rc=$?
			fi
		elif [ "$wk" = agent_read ]; then
			mkdir -p "$MNT/agent"
			cp -a "$AGENT_SRC/." "$MNT/agent/" || rc=$?
			if [ "$rc" = 0 ]; then
				el=$(python3 - "$MNT/agent" <<'PY'
import os, sys, time
root = sys.argv[1]
files = []
for dp, _, fns in os.walk(root):
    for fn in fns:
        if fn != ".ready":
            files.append(os.path.join(dp, fn))
t0 = time.monotonic_ns()
total = 0
for p in files:
    with open(p, "rb") as f:
        total += len(f.read())
dt = (time.monotonic_ns() - t0) / 1e9
if not total:
    raise SystemExit(1)
print(f"{dt:.6f}")
PY
) || rc=$?
			fi
		fi
		if [[ "$wk" == agent_* && "$rc" = 0 ]]; then
			printf '%s,%s,%s,%s,%s,,,\n' "$fs" "$rep" "$wk" "$rc" "${el:-0}" >> "$OUT/results.csv"
		elif [ -f "$tf" ]; then
			IFS=, read -r el us sy rss < "$tf" || true
			printf '%s,%s,%s,%s,%s,%s,%s,%s\n' "$fs" "$rep" "$wk" "$rc" "${el:-0}" "${us:-0}" "${sy:-0}" "${rss:-0}" >> "$OUT/results.csv"
		else
			printf '%s,%s,%s,%s,,,,\n' "$fs" "$rep" "$wk" "$rc" >> "$OUT/results.csv"
		fi
		cleanup_mount
	done
done
cleanup_mount
echo "done"
