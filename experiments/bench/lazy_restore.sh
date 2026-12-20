#!/usr/bin/env bash
# Compare a full payload restore with a lazy, range-fetched backing.
#
# The RustFS checkpoint (metadata) is restored in both modes. In lazy mode the
# backing file is served by lazyfs over HTTP Range from a local range server;
# only the chunks a workload touches are transferred. The workload verifies
# every byte it reads against the original source tree, so missing data can
# never pass as zeros.
#
# Must run as root. Usage: lazy_restore.sh <full|lazy> [outdir]
# Env: N_FILES, PREFETCH, LAZYFS (binary), RUSTFS_KO, PORT
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
MODE=${1:?full or lazy}
WORK=${WORK:-/tmp/lazy-restore}
OUT=${2:-$WORK/out-$MODE}
N=${N_FILES:-10000}
PREFETCH=${PREFETCH:-0}
LAZYFS=${LAZYFS:-$ROOT/experiments/rust-fs/target/release/lazyfs}
RUSTFS_KO=${RUSTFS_KO:-$ROOT/experiments/rust-freestanding/vfs_probe/rustfs_probe.ko}
PORT=${PORT:-18080}

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }
mkdir -p "$OUT" "$WORK"
MNT=$WORK/mnt
LAZY=$WORK/lazy
SRC=$WORK/src
BACK=$WORK/backing.img
CKPT=$WORK/ckpt.img
PAY=$WORK/payload.img
SOURCE=$WORK/source.img
mkdir -p "$MNT" "$LAZY"

now() { date +%s%N; }
elapsed_ms() { echo $(( ($2 - $1) / 1000000 )); }

prepare_src() {
	[ -f "$WORK/src.done" ] && return
	rm -rf "$SRC"
	mkdir -p "$SRC"
	python3 - "$SRC" "$N" <<'PY'
import os, random, sys
root, n = sys.argv[1], int(sys.argv[2])
rnd = random.Random(7)
made = 0
for d in range(max(1, n // 100)):
    dp = os.path.join(root, f"pkg/d{d:04d}")
    os.makedirs(dp, exist_ok=True)
    for i in range(100):
        if made >= n:
            break
        size = rnd.choice([0, 64, 256, 1024, 4096, 8192, 16384])
        with open(os.path.join(dp, f"f{i:04d}.bin"), "wb") as f:
            f.write(rnd.randbytes(size))
        made += 1
PY
	touch "$WORK/src.done"
}

# One checkpoint for the base tree, built by direct directory ingest.
prepare_ckpt() {
	[ -s "$CKPT" ] && return
	truncate -s 8G "$BACK"
	insmod "$RUSTFS_KO" rustfs_mem_blocks=0 rustfs_checkpoint="$CKPT" || exit 1
	tar -cf "$WORK/src.tar" -C "$SRC" . || exit 1
	mount -t rustfs -o build="$WORK/src.tar" "$BACK" "$MNT" || exit 1
	umount "$MNT" || exit 1
	rmmod rustfs_probe || exit 1
}

prepare_payload() {
	local used

	# data_next is the second scalar at image offset 160.
	used=$(od -An -tu8 -j 160 -N 8 "$CKPT" | tr -d ' ')
	[ "${used:-0}" -gt 0 ] || used=$(stat -c %s "$BACK")
	if [ -s "$PAY" ] && [ "$(stat -c %s "$PAY")" = "$used" ]; then
		return
	fi
	rm -f "$PAY"
	dd if="$BACK" of="$PAY" bs=4096 count=$(( (used + 4095) / 4096 )) status=none || exit 1
	truncate -s "$used" "$PAY"
	echo "payload_bytes,$used" > "$OUT/meta.csv"
}

workload() {
	python3 - "$MNT" "$SRC" "$OUT" <<'PY' || return 1
import hashlib, os, sys, time
mnt, src, out = sys.argv[1:4]
files = []
for dp, dn, fn in os.walk(src):
    for f in fn:
        p = os.path.join(dp, f)
        files.append(os.path.relpath(p, src))
files.sort()
sel = files[: len(files) // 10] if os.environ.get("PATTERN") == "seq" else files[::10]
t0 = time.time_ns()
ok = 0
for rel in sel:
    with open(os.path.join(mnt, rel), "rb") as f:
        got = f.read()
    with open(os.path.join(src, rel), "rb") as f:
        want = f.read()
    if got != want:
        print("MISMATCH", rel, len(got), len(want))
        sys.exit(1)
    ok += 1
t1 = time.time_ns()
with open(os.path.join(out, "workload.csv"), "w") as f:
    f.write(f"files,{ok}\nwall_ms,{(t1 - t0) // 1000000}\n")
PY
}

read_served() {
	awk '{ s += $2 } END { print s + 0 }' "$1" 2> /dev/null
}

prepare_src
prepare_ckpt
prepare_payload
rm -f "$OUT/served.log" "$OUT/stats.txt" "$OUT/workload.csv"

case $MODE in
full)
	cp --sparse=always "$PAY" "$WORK/full.img"
	SOURCE=$WORK/full.img
	insmod "$RUSTFS_KO" rustfs_mem_blocks=0 rustfs_checkpoint="$CKPT" || exit 1
	mount -t rustfs "$SOURCE" "$MNT" || exit 1
	workload
	rc=$?
	umount "$MNT" || exit 1
	rmmod rustfs_probe || exit 1
	;;
lazy)
	command -v "$LAZYFS" > /dev/null || { echo "lazyfs binary missing" >&2; exit 2; }
	python3 - "$PAY" "$OUT/manifest.txt" <<'PY' || exit 1
import hashlib, sys
path, out = sys.argv[1:3]
size = __import__("os").path.getsize(path)
chunk = 1 << 20
with open(path, "rb") as f, open(out, "w") as o:
    o.write(f"size {size}\nchunk {chunk}\n")
    while True:
        b = f.read(chunk)
        if not b:
            break
        o.write(hashlib.sha256(b).hexdigest() + "\n")
PY
	bun "$HERE/range_server.js" "$PAY" "$PORT" "$OUT/served.log" &
	SRV=$!
	LAZY_PREFETCH="$PREFETCH" "$LAZYFS" "$LAZY" \
		"http://127.0.0.1:$PORT/backing" "$OUT/manifest.txt" \
		"$WORK/chunk-cache.img" "$OUT/stats.txt" &
	LPID=$!
	for _ in $(seq 1 50); do
		[ -e "$LAZY/backing" ] && break
		sleep 0.1
	done
	[ -e "$LAZY/backing" ] || { echo "lazyfs did not mount" >&2; exit 1; }
	insmod "$RUSTFS_KO" rustfs_mem_blocks=0 rustfs_checkpoint="$CKPT" || exit 1
	mkdir -p "$WORK/priv"
	mount -t rustfs -o priv_dir="$WORK/priv" "$LAZY/backing" "$MNT" || exit 1
	workload
	rc=$?
	umount "$MNT" || exit 1
	rmmod rustfs_probe || exit 1
	fusermount3 -u "$LAZY" 2> /dev/null || umount "$LAZY" 2> /dev/null || kill "$LPID" 2> /dev/null
	kill "$SRV" 2> /dev/null
	wait "$SRV" 2> /dev/null
	served=$(read_served "$OUT/served.log")
	echo "served_bytes,$served" >> "$OUT/meta.csv"
	echo "fetch_chunks,$(wc -l < "$OUT/stats.txt" 2> /dev/null || echo 0)" >> "$OUT/meta.csv"
	;;
*)
	echo "unknown mode $MODE" >&2
	exit 2
	;;
esac
exit $rc
