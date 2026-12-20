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
SRC_DIR=${SRC_DIR:-}
WORKLOAD=${WORKLOAD:-read}
CARGO_PROJECT=${CARGO_PROJECT:-}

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
	if [ -n "$SRC_DIR" ]; then
		SRC=$SRC_DIR
		return 0
	fi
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
	if [ "$WORKLOAD" = cargo ]; then
		local t0 t1

		[ -n "$CARGO_PROJECT" ] || return 1
		rm -rf "$CARGO_PROJECT/target"
		t0=$(now)
		( cd "$CARGO_PROJECT" && CARGO_HOME="$MNT" CARGO_NET_OFFLINE=true \
			cargo build --quiet ) || return 1
		t1=$(now)
		printf 'files,1\nwall_ms,%s\n' "$(( (t1 - t0) / 1000000 ))" > "$OUT/workload.csv"
		( cd "$CARGO_PROJECT/target/debug" &&
		  find . -maxdepth 1 -type f -executable -print0 | sort -z |
		  xargs -0 -r sha256sum ) > "$OUT/bin.sha" 2> /dev/null
		return 0
	fi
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
	CHUNK=${CHUNK_BYTES:-1048576}
	if [ -n "${LAZY_URL_FILE:-}" ]; then
		URL=$(cat "$LAZY_URL_FILE")
		INDEX=${INDEX_FILE:?INDEX_FILE required with LAZY_URL_FILE}
		SRV=
	else
		python3 "$HERE/make_framed_payload.py" "$PAY" "$WORK/blob.zst" \
			"$WORK/index.txt" "$CHUNK" || exit 1
		bun "$HERE/range_server.js" "$WORK/blob.zst" "$PORT" "$OUT/served.log" &
		SRV=$!
		URL="http://127.0.0.1:$PORT/backing"
		INDEX=$WORK/index.txt
	fi
	LAZY_PREFETCH="$PREFETCH" "$LAZYFS" "$LAZY" \
		"$URL" "$INDEX" \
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
	if [ -n "$SRV" ]; then
		kill "$SRV" 2> /dev/null
		wait "$SRV" 2> /dev/null
	fi
	served=$(awk '{ s += $3 } END { print s + 0 }' "$OUT/stats.txt" 2> /dev/null)
	echo "served_bytes,$served" >> "$OUT/meta.csv"
	echo "fetch_chunks,$(wc -l < "$OUT/stats.txt" 2> /dev/null || echo 0)" >> "$OUT/meta.csv"
	;;
*)
	echo "unknown mode $MODE" >&2
	exit 2
	;;
esac
exit $rc
