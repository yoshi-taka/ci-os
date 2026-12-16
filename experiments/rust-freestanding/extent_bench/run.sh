#!/usr/bin/env bash
# Build, load and unload the C-vs-Rust extent benchmark.
# Must run as root (insmod). Usage: sudo bash run.sh [outdir]
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
OUT="${1:-$HERE/extent-bench-results}"

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }
# Ignore boot-time noise in the error checks.
dmesg -c > /dev/null 2>&1 || true
# Keep messages in the ring buffer but off the console: fbcon on the arm64
# Azure VM can block in vblank waits inside printk.
echo 0 > /proc/sys/kernel/printk 2>/dev/null || true
trap 'echo 7 > /proc/sys/kernel/printk 2>/dev/null || true' EXIT
mkdir -p "$OUT"

{
	echo "date=$(date -u)"
	uname -a
	rustc --version
	gcc --version | head -1
} > "$OUT/env.txt" 2>&1

echo "== build =="
if ! timeout 600 make -C "$HERE" > "$OUT/build.log" 2>&1; then
	echo "BUILD FAILED"
	tail -40 "$OUT/build.log"
	exit 1
fi

run_mode() {
	local mask=$1 pid rc

	echo "== mask $mask =="
	insmod "$HERE/extent_bench.ko" bench_mask="$mask" &
	pid=$!
	for _ in $(seq 1 45); do
		kill -0 "$pid" 2>/dev/null || break
		sleep 1
	done
	if kill -0 "$pid" 2>/dev/null; then
		echo "INSMOD HUNG (mask $mask)"
		# Another route to the stuck task's kernel stack besides NMI.
		cat "/proc/$pid/stack" > "$OUT/stack.txt" 2>&1 || true
		ps -o pid,stat,wchan,comm -p "$pid" >> "$OUT/stack.txt" 2>&1 || true
		# Force a backtrace of every CPU/task while the stuck task is alive.
		echo l > /proc/sysrq-trigger 2>/dev/null || true
		echo w > /proc/sysrq-trigger 2>/dev/null || true
		sleep 2
		dmesg | grep -E "kfs_ext_bench" | tee "$OUT/stages.txt"
		dmesg | tee "$OUT/dmesg.txt"
		kill -9 "$pid" 2>/dev/null || true
		# Do not wait: a task stuck in the kernel cannot be reaped here, and
		# waiting would keep the step alive past its timeout and lose the log.
		exit 1
	fi
	wait "$pid" 2>/dev/null
	rc=$?
	if [ "$rc" != 0 ]; then
		echo "INSMOD FAILED (mask $mask, rc=$rc)"
		dmesg | tail -20 | tee -a "$OUT/dmesg.txt"
		exit 1
	fi
	if ! timeout 60 rmmod extent_bench; then
		echo "RMMOD FAILED (mask $mask)"
		dmesg | tail -20 | tee -a "$OUT/dmesg.txt"
		exit 1
	fi
}

for mask in 1 3 5 15; do
	run_mode "$mask"
done

echo "== dmesg =="
dmesg | grep kfs_ext_bench | tee "$OUT/bench.txt"

dmesg | grep -E 'WARNING:|BUG:|Oops|general protection|Unable to handle' \
	> "$OUT/kernel-errors.txt" || true
if [ -s "$OUT/kernel-errors.txt" ]; then
	echo "KERNEL ERRORS:"
	cat "$OUT/kernel-errors.txt"
	exit 1
fi
grep -q "MATCH" "$OUT/bench.txt" || { echo "MISMATCH OR NO RESULT"; exit 1; }
echo "EXTENT_BENCH_OK"
