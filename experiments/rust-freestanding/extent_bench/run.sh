#!/usr/bin/env bash
# Build, load and unload the C-vs-Rust extent benchmark.
# Must run as root (insmod). Usage: sudo bash run.sh [outdir]
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
OUT="${1:-$HERE/extent-bench-results}"

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }
# Ignore boot-time noise in the error checks.
dmesg -c > /dev/null 2>&1 || true
mkdir -p "$OUT"

{
	echo "date=$(date -u)"
	uname -a
	rustc --version
	gcc --version | head -1
} > "$OUT/env.txt" 2>&1

echo "== build =="
make -C "$HERE" > "$OUT/build.log" 2>&1 || {
	echo "BUILD FAILED"
	tail -40 "$OUT/build.log"
	exit 1
}

echo "== insmod =="
if ! insmod "$HERE/extent_bench.ko"; then
	echo "INSMOD FAILED"
	dmesg | tail -20 | tee "$OUT/dmesg.txt"
	exit 1
fi

echo "== dmesg =="
dmesg | grep kfs_ext_bench | tee "$OUT/bench.txt"

echo "== rmmod =="
if ! rmmod extent_bench; then
	echo "RMMOD FAILED"
	dmesg | tail -20 | tee -a "$OUT/dmesg.txt"
	exit 1
fi

dmesg | grep -E 'WARNING:|BUG:|Oops|general protection|Unable to handle' \
	> "$OUT/kernel-errors.txt" || true
if [ -s "$OUT/kernel-errors.txt" ]; then
	echo "KERNEL ERRORS:"
	cat "$OUT/kernel-errors.txt"
	exit 1
fi
grep -q "MATCH" "$OUT/bench.txt" || { echo "MISMATCH OR NO RESULT"; exit 1; }
echo "EXTENT_BENCH_OK"
