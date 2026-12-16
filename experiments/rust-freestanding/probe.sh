#!/usr/bin/env bash
# Build, load, execute and unload the freestanding Rust probe.
# Must run as root (insmod/misc device). Usage: sudo bash probe.sh [outdir]
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
OUT="${1:-$HERE/rust-freestanding-results}"

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }
# Ignore boot-time noise (e.g. SRSO mitigation warnings) in error checks.
dmesg -c > /dev/null 2>&1 || true
mkdir -p "$OUT"

{
	echo "date=$(date -u)"
	uname -a
	rustc --version
	clang --version | head -1
} > "$OUT/env.txt" 2>&1

make -C "$HERE" > "$OUT/build.log" 2>&1 || {
	echo "BUILD FAILED"
	tail -40 "$OUT/build.log"
	exit 1
}
modinfo "$HERE/rust_freestanding.ko" > "$OUT/modinfo.txt" 2>&1

if ! insmod "$HERE/rust_freestanding.ko"; then
	echo "INSMOD FAILED"
	dmesg | tail -20 > "$OUT/dmesg.txt"
	cat "$OUT/dmesg.txt"
	exit 1
fi

head -c 64 /dev/rust_freestanding > "$OUT/device-read.txt" 2>&1
cat "$OUT/device-read.txt"
[ "$(cat "$OUT/device-read.txt")" = "rust-freestanding" ] || {
	echo "DEVICE READ MISMATCH"
	exit 1
}

dmesg | tail -10 > "$OUT/dmesg-load.txt"
grep rust_freestanding "$OUT/dmesg-load.txt" || true

if ! rmmod rust_freestanding; then
	echo "RMMOD FAILED"
	dmesg | tail -20 > "$OUT/dmesg.txt"
	cat "$OUT/dmesg.txt"
	exit 1
fi
dmesg | tail -5 > "$OUT/dmesg-unload.txt"

dmesg | grep -E 'WARNING:|BUG:|Oops|general protection|Unable to handle' \
	> "$OUT/kernel-errors.txt" || true
if [ -s "$OUT/kernel-errors.txt" ]; then
	echo "KERNEL ERRORS:"
	cat "$OUT/kernel-errors.txt"
	exit 1
fi
echo "FREESTANDING_OK"
