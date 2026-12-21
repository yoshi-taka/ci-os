#!/usr/bin/env bash
# Capture workspace/backing/cgroup/disk snapshot for one action-eval job.
# Usage: action_eval_snapshot.sh <phase> <outdir> <condition>
set -uo pipefail
phase=$1
outdir=$2
cond=$3
mkdir -p "$outdir"
ws=${GITHUB_WORKSPACE:-$PWD}
cg=""
if [ -r /proc/self/cgroup ]; then
  rel=$(awk -F: '$1 == "0" {print $3; exit}' /proc/self/cgroup)
  cg="/sys/fs/cgroup${rel}"
fi
{
  echo "phase=$phase"
  echo "condition=$cond"
  echo "timestamp_ns=$(date +%s%N)"
  echo "workspace=$ws"
  echo "cgroup=$cg"
  echo "workspace_files=$(find "$ws" -type f 2>/dev/null | wc -l)"
  echo "workspace_du_apparent=$(du -sb "$ws" 2>/dev/null | awk '{print $1}')"
  echo "workspace_du_allocated=$(du -s --block-size=1 "$ws" 2>/dev/null | awk '{print $1}')"
  backing="${RUNNER_TEMP:-/tmp}/tmpdskfs/backing.img"
  if [ -f "$backing" ]; then
    echo "backing_apparent=$(stat -c %s "$backing" 2>/dev/null)"
    echo "backing_allocated=$(( $(stat -c %b "$backing" 2>/dev/null || echo 0) * 512 ))"
  fi
  echo "root_df_used=$(df -B1 --output=used "$ws" 2>/dev/null | tail -1 | tr -d ' ')"
  echo "root_df_avail=$(df -B1 --output=avail "$ws" 2>/dev/null | tail -1 | tr -d ' ')"
  if [ -n "$cg" ] && [ -r "$cg/memory.current" ]; then
    echo "cg_memory_current=$(cat "$cg/memory.current" 2>/dev/null)"
    echo "cg_memory_peak=$(cat "$cg/memory.peak" 2>/dev/null || true)"
    echo "cg_memory_max=$(cat "$cg/memory.max" 2>/dev/null || true)"
    echo "cg_memory_events=$(tr '\n' ';' < "$cg/memory.events" 2>/dev/null || true)"
  fi
  grep -E 'MemTotal|MemAvailable|Cached|Dirty|Writeback' /proc/meminfo 2>/dev/null || true
} > "$outdir/snapshot-$phase.txt"
