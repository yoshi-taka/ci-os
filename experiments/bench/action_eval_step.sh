#!/usr/bin/env bash
# Run one measured CI step and append timing/resource row.
# Usage: action_eval_step.sh <label> <csv> -- <command...>
set -uo pipefail
label=$1
csv=$2
shift 2
[ "${1:-}" = "--" ] && shift
if [ ! -s "$csv" ]; then
  printf 'step,rc,elapsed_ms,user_s,sys_s,maxrss_kb,fs_in_blocks,fs_out_blocks\n' > "$csv"
fi
tf="${RUNNER_TEMP:-/tmp}/action-eval-step.$$.time"
t0=$(date +%s%N)
/usr/bin/time -f '%e,%U,%S,%M,%I,%O' -o "$tf" "$@"
rc=$?
t1=$(date +%s%N)
e=0; u=0; s=0; rss=0; ib=0; ob=0
IFS=, read -r e u s rss ib ob <<< "$(tail -1 "$tf" 2>/dev/null)"
rm -f "$tf"
printf '%s,%s,%s,%s,%s,%s,%s,%s\n' \
  "$label" "$rc" "$(( (t1 - t0) / 1000000 ))" \
  "${u:-0}" "${s:-0}" "${rss:-0}" "${ib:-0}" "${ob:-0}" >> "$csv"
exit "$rc"
