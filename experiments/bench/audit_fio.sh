#!/usr/bin/env bash
# Audit-only warm 4 KiB random read A/B plus small-file create/write/close.
# Usage: audit_fio.sh DIR LABEL [TMPDSKFS_PARAMS_DIR]
# The backing directory must be on the filesystem under test.
set -uo pipefail
dir=$1
label=$2
params=${3:-}
mkdir -p "$dir"
f=$dir/fio.bin

dd if=/dev/zero of="$f" bs=1M count=512 status=none || exit 1
cat "$f" > /dev/null || exit 1
# Diagnostic: a warm sequential read must be memory speed. If it is disk
# speed, the page cache did not retain the file and random-read numbers are
# not comparable to a warm-cache filesystem.
fio --name=warm --filename="$f" --size=512m --rw=read --bs=1m --numjobs=1 \
	--ioengine=psync --output-format=json > /tmp/audit-fio.json 2>/dev/null &&
python3 - "$label" <<'PY'
import json, sys
j = json.load(open("/tmp/audit-fio.json"))
print(f"fio fs={sys.argv[1]} warm_seqread bw_mib={j['jobs'][0]['read']['bw'] / 1024:.1f}")
PY

for jobs in 1 4; do
	size=$((512 / jobs))m
	args=(--name=randr4k --filename="$f" --size="$size" --rw=randread
	      --bs=4k --numjobs="$jobs" --iodepth=1 --ioengine=psync
	      --runtime=8 --time_based --output-format=json)
	[ "$jobs" -gt 1 ] && args+=(--offset_increment="${size}")
	for rep in 1 2 3; do
		if ! fio "${args[@]}" > /tmp/audit-fio.json 2>/dev/null; then
			echo "fio fs=$label jobs=$jobs rep=$rep FAILED"
			continue
		fi
		python3 - "$label" "$jobs" "$rep" <<'PY'
import json, sys
j = json.load(open("/tmp/audit-fio.json"))
iops = sum(x["read"]["iops"] for x in j["jobs"])
bw = sum(x["read"]["bw"] for x in j["jobs"]) / 1024
print(f"fio fs={sys.argv[1]} jobs={sys.argv[2]} rep={sys.argv[3]} "
      f"iops={iops:.0f} bw_mib={bw:.1f}")
PY
	done
done

# Contention probe: same 4-job read with the module's lock counters on.
if [ -n "$params" ] && [ -d "$params" ]; then
	echo 1 > "$params/tmpdskfs_stats_enable" 2>/dev/null
	echo 0 > "$params/tmpdskfs_lock_stats_reset" 2>/dev/null
	fio --name=randr4k --filename="$f" --size=128m --rw=randread --bs=4k \
		--numjobs=4 --iodepth=1 --ioengine=psync --runtime=8 --time_based \
		--offset_increment=128m --output-format=json > /tmp/audit-fio.json 2>/dev/null
	echo "lock_stats $(cat "$params/tmpdskfs_lock_stats" 2>/dev/null)"
	echo "data_stats $(cat "$params/tmpdskfs_data_stats" 2>/dev/null)"
	echo 0 > "$params/tmpdskfs_stats_enable" 2>/dev/null
fi

python3 - "$dir" "$label" <<'PY'
import os, sys, time
d = os.path.join(sys.argv[1], "micro")
os.makedirs(d, exist_ok=True)
n = 2000
t = time.perf_counter_ns()
for i in range(n):
    fd = os.open(f"{d}/f{i}", os.O_CREAT | os.O_WRONLY | os.O_TRUNC, 0o644)
    os.write(fd, b"x" * 64)
    os.close(fd)
dt = time.perf_counter_ns() - t
print(f"micro fs={sys.argv[2]} create+write+close n={n} ns_per_op={dt / n:.0f}")
for i in range(n):
    os.unlink(f"{d}/f{i}")
os.rmdir(d)
PY
rm -f "$f"
