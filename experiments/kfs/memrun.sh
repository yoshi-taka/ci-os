#!/usr/bin/env bash
# Run one command under a cgroup v2 memory limit and record peak usage + OOM.
# Must run as root.
# Usage: memrun.sh <LIMIT> <LABEL> <OUTDIR> -- <cmd...>
# LIMIT examples: 128M 256M 512M 1G
# Each invocation has an independent timeout (MEM_CELL_TIMEOUT, default 60 s)
# and cleans its cgroup/processes even when the workload stalls.
set -uo pipefail

LIMIT=$1
LABEL=$2
OUT=$3
shift 3
[ "${1:-}" = "--" ] && shift
mkdir -p "$OUT"

TMO=${MEM_CELL_TIMEOUT:-60}
CG="/sys/fs/cgroup/ci-os-$LABEL-$$"
SAMPLER=""
CLEANED=0

move_self_out() {
	echo $$ > /sys/fs/cgroup/cgroup.procs 2>/dev/null || true
}

cleanup_cg() {
	[ "$CLEANED" = 1 ] && return 0
	CLEANED=1
	if [ -n "$SAMPLER" ]; then
		kill "$SAMPLER" 2>/dev/null || true
		wait "$SAMPLER" 2>/dev/null || true
		SAMPLER=""
	fi
	move_self_out
	if [ -d "$CG" ]; then
		if [ -w "$CG/cgroup.kill" ]; then
			echo 1 > "$CG/cgroup.kill" 2>/dev/null || true
		fi
		local i
		for i in 1 2 3 4 5 6 7 8 9 10; do
			rmdir "$CG" 2>/dev/null && break
			sleep 0.05
		done
		rmdir "$CG" 2>/dev/null || true
	fi
}

dump_stuck() {
	local pid
	{
		echo "# timeout $(date -u +%FT%TZ) label=$LABEL limit=$LIMIT"
		if [ -d "$CG" ]; then
			for pid in $(cat "$CG/cgroup.procs" 2>/dev/null); do
				echo "pid=$pid comm=$(cat "/proc/$pid/comm" 2>/dev/null) wchan=$(cat "/proc/$pid/wchan" 2>/dev/null) state=$(awk '/^State:/{print $2,$3}' "/proc/$pid/status" 2>/dev/null)"
				for task in /proc/$pid/task/*; do
					tid=${task##*/}
					echo "  tid=$tid comm=$(cat "$task/comm" 2>/dev/null) wchan=$(cat "$task/wchan" 2>/dev/null)"
					# Reading /proc/pid/task/tid/stack can block on a stuck task;
					# bound the read and never let dump_stuck hold cleanup.
					( timeout -k 0.2 0.5 cat "$task/stack" 2>/dev/null ) &
					local rp=$! i
					for i in 1 2 3 4 5; do
						kill -0 "$rp" 2>/dev/null || break
						sleep 0.1
					done
					kill -9 "$rp" 2>/dev/null || true
				done
			done
		fi
	} >> "$OUT/$LABEL.timeout" 2>&1
}

trap 'dump_stuck; cleanup_cg' TERM INT
trap 'cleanup_cg' EXIT

if ! mkdir -p "$CG" 2>/dev/null || ! echo "$LIMIT" > "$CG/memory.max" 2>/dev/null; then
	echo "$LABEL,cgroup-unavailable" > "$OUT/$LABEL.time"
	exit 2
fi
echo 0 > "$CG/memory.peak" 2>/dev/null || true
echo "${MEM_SWAP_MAX:-0}" > "$CG/memory.swap.max" 2>/dev/null || true
# Keep this harness shell and the sampler outside the target cgroup so an
# OOM kill only terminates the workload and the harness still records it.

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

(
	# The child writes its own pid before exec so the workload and all its
	# children are inside the cgroup from the start; the harness stays out.
	echo "$BASHPID" > "$CG/cgroup.procs" || exit 2
	exec /usr/bin/time -f "$LABEL,%e,%U,%S,%M" -o "$OUT/$LABEL.time" "$@"
) &
CHILD=$!
START=$(date +%s)
RC=0
while kill -0 "$CHILD" 2>/dev/null; do
	NOW=$(date +%s)
	if [ $((NOW - START)) -ge "$TMO" ]; then
		dump_stuck
		move_self_out
		if [ -w "$CG/cgroup.kill" ]; then
			echo 1 > "$CG/cgroup.kill" 2>/dev/null || true
		else
			for pid in $(cat "$CG/cgroup.procs" 2>/dev/null); do
				[ "$pid" = "$$" ] || kill -9 "$pid" 2>/dev/null || true
			done
		fi
		# Never wait unboundedly for a task stuck in D state: record the
		# timeout, release the cgroup, and let the cell's caller isolate it.
		kill -9 "$CHILD" 2>/dev/null || true
		cleanup_cg
		echo "timeout_sec=$TMO" >> "$OUT/$LABEL.timeout"
		exit 124
	fi
	sleep 0.2
done
wait "$CHILD"
RC=$?
{
	echo "peak_kb=$(( $(cat "$CG/memory.peak" 2>/dev/null || echo 0) / 1024 ))"
	echo "oom_kill=$(awk '/^oom_kill /{print $2}' "$CG/memory.events" 2>/dev/null || echo 0)"
	echo "exit=$RC"
} >> "$OUT/$LABEL.time"

snapshot after >> "$OUT/$LABEL.snap" 2>&1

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

cleanup_cg
exit $RC
