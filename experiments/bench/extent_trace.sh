#!/usr/bin/env bash
# Real linker workload trace for extent generation. Runs a clean Cargo build
# and test-harness link inside tmpdskfs with an evaluation-only trace module.
# Must run as root. Usage: bash extent_trace.sh <outdir>
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
KO=${TMPDSKFS_KO:-$ROOT/experiments/rust-freestanding/vfs_probe/tmpdskfs.ko}
OUT=${1:-extent-trace-results}
WORK=${WORK:-/tmp/extent-trace-work-$$}
MNT="$WORK/mnt"
IMG="$WORK/tmpdskfs.img"
REPO=${TRACE_REPO:-https://github.com/BurntSushi/ripgrep}
TRACE_COMMIT=${TRACE_COMMIT:-3e85c6c148fdce38a99ceeb9d2780dc7b03b4a4f}
CARGO_HOME_TRACE="$WORK/cargo-home"
PARAM=/sys/module/tmpdskfs/parameters

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }
mkdir -p "$OUT" "$WORK"
OUT=$(cd "$OUT" && pwd)

cleanup() {
	if mountpoint -q "$MNT" 2>/dev/null; then
		timeout 120 umount "$MNT" || timeout 20 umount -l "$MNT" || true
	fi
	if [ -d /sys/module/tmpdskfs ]; then
		timeout 60 rmmod tmpdskfs 2>/dev/null || true
	fi
}
trap cleanup EXIT

disk_snapshot() { # path
	cp /proc/diskstats "$1" 2>/dev/null || : > "$1"
}

disk_written_bytes() { # before after
	python3 - "$1" "$2" <<'PY'
import sys
def load(p):
    d = {}
    with open(p) as f:
        for line in f:
            s = line.split()
            if len(s) < 11:
                continue
            d[s[2]] = (int(s[5]) * 512, int(s[9]) * 512)
    return d
b, a = load(sys.argv[1]), load(sys.argv[2])
best = None
for dev, (r, w) in a.items():
    if dev.startswith(("loop", "ram", "dm-")):
        continue
    br, bw = b.get(dev, (0, 0))
    dr, dw = r - br, w - bw
    if best is None or (dr + dw) > (best[1] + best[2]):
        best = (dev, dr, dw)
print(best[2] if best else 0)
PY
}

metrics_phase() { # name
	local name=$1
	sync
	local snap_before="$WORK/disk-$name-before" snap_after="$WORK/disk-$name-after"
	local wall
	wall=$(sed -n 's/.*wall_ns=\([0-9]*\).*/\1/p' "$OUT/status-$name.txt")
	local file_stats
	file_stats=$(python3 - "$MNT/oss" <<'PY'
import os, sys
files = total = 0
for dp, _, fns in os.walk(sys.argv[1]):
    for fn in fns:
        p = os.path.join(dp, fn)
        try:
            st = os.lstat(p)
        except OSError:
            continue
        if os.path.isfile(p) and not os.path.islink(p):
            files += 1
            total += st.st_size
print(f"{files},{total}")
PY
)
	local nfiles=${file_stats%,*} lbytes=${file_stats#*,}
	local bsize bblocks
	read -r bsize bblocks < <(stat -c '%s %b' "$IMG" 2>/dev/null || echo '0 0')
	local phy_write
	phy_write=$(disk_written_bytes "$snap_before" "$snap_after")
	{
		echo "phase=$name"
		echo "wall_ns=$wall"
		echo "logical_files=$nfiles"
		echo "logical_bytes=$lbytes"
		echo "backing_apparent_bytes=$bsize"
		echo "backing_alloc_bytes=$((bblocks * 512))"
		echo "physical_write_bytes=$phy_write"
		echo "extent_hist=$(cat "$PARAM/tmpdskfs_file_hist" 2>/dev/null || true)"
		echo "alloc_stats=$(cat "$PARAM/tmpdskfs_alloc_stats" 2>/dev/null || true)"
	} > "$OUT/metrics-$name.txt"
}

dump_phase() { # name
	local name=$1
	cat "$PARAM/tmpdskfs_extent_trace" > "$OUT/summary-$name.txt"
	cat "$PARAM/tmpdskfs_trace_top" > "$OUT/top-$name.txt"
	# Map the traced inode numbers back to paths for the report.
	python3 - "$PARAM/tmpdskfs_trace_top" "$PARAM/tmpdskfs_trace_ino" "$MNT" \
		"$OUT/top-$name.csv" "$OUT/files-$name.txt" <<'PY'
import os, subprocess, sys
top_path, ino_param, mnt, csv_out, detail_out = sys.argv[1:]
raw = open(top_path).read().strip()
parts = raw.split("|")
rows = []
for p in parts[1:]:
    if not p:
        continue
    ino, ext, size, mapped = (int(x) for x in p.split(","))
    if ino:
        rows.append((ino, ext, size, mapped))
inodes = {r[0] for r in rows}
paths = {}
for dp, dn, fn in os.walk(mnt):
    for fnm in fn:
        p = os.path.join(dp, fnm)
        try:
            st = os.lstat(p)
        except OSError:
            continue
        if st.st_ino in inodes:
            paths[st.st_ino] = (os.path.relpath(p, mnt), st.st_size)
with open(csv_out, "w") as f:
    f.write("ino,extents,trace_size,trace_mapped,stat_size,path\n")
    for ino, ext, size, mapped in rows:
        path, st_size = paths.get(ino, ("?", 0))
        f.write(f"{ino},{ext},{size},{mapped},{st_size},{path}\n")
with open(detail_out, "w") as f:
    for ino, ext, size, mapped in rows[:4]:
        try:
            open(ino_param, "w").write(str(ino))
            detail = open(ino_param).read().strip()
        except OSError as e:
            detail = f"error={e}"
        path = paths.get(ino, ("?", 0))[0]
        f.write(f"ino={ino} path={path} top_extents={ext} top_size={size} top_mapped={mapped}\n")
        f.write(detail + "\n")
PY
}

echo "== prepare warm Cargo tree on host =="
if [ -n "$TRACE_COMMIT" ]; then
	git clone -q "$REPO" "$WORK/src" || exit 1
	git -C "$WORK/src" checkout -q "$TRACE_COMMIT" || exit 1
else
	git clone -q --depth 1 "$REPO" "$WORK/src" || exit 1
fi
git -C "$WORK/src" rev-parse HEAD > "$OUT/source-commit.txt" || true
( cd "$WORK/src" && CARGO_HOME="$CARGO_HOME_TRACE" cargo fetch --locked --quiet ) || exit 1
rm -rf "$WORK/src/.git"

echo "== mount trace module =="
mkdir -p "$MNT"
truncate -s 4G "$IMG" || exit 1
insmod "$KO" || exit 1
mount -t tmpdskfs "$IMG" "$MNT" || exit 1
mkdir -p "$MNT/oss"
cp -a "$WORK/src/." "$MNT/oss/" || exit 1
sync

export CARGO_HOME="$CARGO_HOME_TRACE" CARGO_NET_OFFLINE=true CARGO_TERM_COLOR=never
for phase in build test; do
	echo "== trace phase: $phase =="
	echo 1 > "$PARAM/tmpdskfs_extent_trace_reset" || exit 1
	sync
	disk_snapshot "$WORK/disk-$phase-before"
	start=$(date +%s%N)
	if [ "$phase" = build ]; then
		( cd "$MNT/oss" && /usr/bin/time -f '%e,%U,%S,%M' -o "$OUT/time-$phase.txt" \
			cargo build --locked --quiet ) > "$OUT/log-$phase.txt" 2>&1
		rc=$?
	else
		( cd "$MNT/oss" && /usr/bin/time -f '%e,%U,%S,%M' -o "$OUT/time-$phase.txt" \
			cargo test --locked --quiet --no-run ) >> "$OUT/log-$phase.txt" 2>&1
		rc=$?
	fi
	end=$(date +%s%N)
	echo "rc=$rc wall_ns=$((end - start))" > "$OUT/status-$phase.txt"
	[ "$rc" -eq 0 ] || { echo "phase $phase failed (rc=$rc)"; tail -40 "$OUT/log-$phase.txt"; exit 1; }
	sync
	disk_snapshot "$WORK/disk-$phase-after"
	dump_phase "$phase"
	metrics_phase "$phase"
	cat "$OUT/summary-$phase.txt"
	cat "$OUT/metrics-$phase.txt"
	cat "$OUT/top-$phase.txt"
done

echo "== done =="
