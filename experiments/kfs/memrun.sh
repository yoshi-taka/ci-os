#!/usr/bin/env bash
# Run one command under a cgroup v2 memory limit and record peak usage + OOM.
# Must run as root.
# Usage: memrun.sh <LIMIT> <LABEL> <OUTDIR> -- <cmd...>
# LIMIT examples: 128M 256M 512M 1G
set -uo pipefail

LIMIT=$1
LABEL=$2
OUT=$3
shift 3
[ "${1:-}" = "--" ] && shift
mkdir -p "$OUT"

CG="/sys/fs/cgroup/ci-os-$LABEL-$$"
if ! mkdir -p "$CG" 2>/dev/null || ! echo "$LIMIT" > "$CG/memory.max" 2>/dev/null; then
	echo "$LABEL,cgroup-unavailable" > "$OUT/$LABEL.time"
	exit 2
fi
echo 0 > "$CG/memory.peak" 2>/dev/null || true
echo 0 > "$CG/memory.swap.max" 2>/dev/null || true
if ! echo $$ > "$CG/cgroup.procs" 2>/dev/null; then
	echo "$LABEL,cgroup-move-failed" > "$OUT/$LABEL.time"
	exit 2
fi

snapshot() {
	for r in memory io cpu; do
		echo "# $1 pressure $r"
		cat /proc/pressure/$r 2>/dev/null
	done
	echo "# $1 vmstat"
	cat /proc/vmstat 2>/dev/null
	echo "# $1 diskstats"
	cat /proc/diskstats 2>/dev/null
}
snapshot before > "$OUT/$LABEL.snap" 2>&1
ROOT_BEFORE=$(cat /sys/fs/cgroup/memory.current 2>/dev/null || echo 0)
CG_BEFORE=$(cat "$CG/memory.current" 2>/dev/null || echo 0)

# Time series for OOM analysis: sampled every 100 ms while the workload runs.
: > "$OUT/$LABEL.series"
(
	while :; do
		now=$(date +%s%N)
		cur=$(cat "$CG/memory.current" 2>/dev/null || echo 0)
		st=$(awk '/^(anon|file|kernel|slab|shmem|kernel_stack|pagetables|percpu|sock|vmalloc|file_dirty|file_writeback|pgscan_direct|pgsteal_direct|workingset_refault_file) /{printf "%s=%s ",$1,$2}' "$CG/memory.stat" 2>/dev/null)
		echo "$now $cur $st" >> "$OUT/$LABEL.series"
		sleep 0.1
	done
) &
SAMPLER=$!

/usr/bin/time -f "$LABEL,%e,%U,%S,%M" -o "$OUT/$LABEL.time" "$@"
rc=$?
{
	echo "peak_kb=$(( $(cat "$CG/memory.peak" 2>/dev/null || echo 0) / 1024 ))"
	echo "oom_kill=$(awk '/^oom_kill /{print $2}' "$CG/memory.events" 2>/dev/null || echo 0)"
	echo "exit=$rc"
} >> "$OUT/$LABEL.time"

snapshot after >> "$OUT/$LABEL.snap" 2>&1
kill "$SAMPLER" 2>/dev/null || true
wait "$SAMPLER" 2>/dev/null || true

{
	echo "# memory.max"
	cat "$CG/memory.max" 2>/dev/null
	echo "# cgroup memory.current before"
	echo "$CG_BEFORE"
	echo "# cgroup memory.current after"
	cat "$CG/memory.current" 2>/dev/null
	echo "# root memory.current before"
	echo "$ROOT_BEFORE"
	echo "# root memory.current after"
	cat /sys/fs/cgroup/memory.current 2>/dev/null
	echo "# memory.stat after"
	cat "$CG/memory.stat" 2>/dev/null
	echo "# memory.events"
	cat "$CG/memory.events" 2>/dev/null
	echo "# meminfo"
	grep -E 'MemTotal|MemFree|MemAvailable|Cached|Dirty|Writeback|Slab|SReclaimable|SUnreclaim' /proc/meminfo
} > "$OUT/$LABEL.mem" 2>&1
dmesg | tail -30 > "$OUT/$LABEL.dmesg" 2>/dev/null || true

echo $$ > /sys/fs/cgroup/cgroup.procs 2>/dev/null || true
rmdir "$CG" 2>/dev/null || true
exit $rc
