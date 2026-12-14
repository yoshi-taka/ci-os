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

/usr/bin/time -f "$LABEL,%e,%U,%S,%M" -o "$OUT/$LABEL.time" "$@"
rc=$?
{
	echo "peak_kb=$(( $(cat "$CG/memory.peak" 2>/dev/null || echo 0) / 1024 ))"
	echo "oom_kill=$(awk '/^oom_kill /{print $2}' "$CG/memory.events" 2>/dev/null || echo 0)"
	echo "exit=$rc"
} >> "$OUT/$LABEL.time"

echo $$ > /sys/fs/cgroup/cgroup.procs 2>/dev/null || true
rmdir "$CG" 2>/dev/null || true
exit $rc
