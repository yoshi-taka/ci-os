#!/usr/bin/env bash
# tmpdskfs io-round lifetime probe (evaluation instrument, not product code).
#
# Usage (Linux root, on an ALREADY mounted tmpdskfs):
#   bash lifetime.sh MOUNT BACKING_FILE OUTPUT_DIR
#
# The caller chooses normal vs fsync_noop (mount option or module parameter)
# and runs this script separately for each mode. This script does not mount,
# unmount, insmod or rmmod anything.
#
# Workload (default 400 MiB per phase, buffered writable file):
#   buffered_delete      create/write -> unlink (deleted while dirty)
#   read_before_delete   create/write -> read all -> unlink
#   fsync                create/write -> fsync -> unlink
#   sync_file_range      create/write -> sync_file_range(WRITE, 0..size) -> unlink
#   sync                 create/write -> sync(2) -> unlink
# Each step records:
#   - wall time, module stat deltas (after resetting stats for the step),
#   - backing st_blocks before/after, /proc/meminfo Dirty/Writeback,
#   - /proc/diskstats deltas for every device (device.csv),
# plus a settle_backing step after each phase (fsync only the host backing
# file) so delayed host ext4 allocation / physical writes are visible.
#
# Env overrides: SIZE_MB (400), CHUNK_BYTES (1048576), PHASES, SETTLE (1),
#                OP_CHUNK? no: CHUNK_BYTES.
# Outputs in OUTPUT_DIR: env.txt, params.txt, status.txt, progress.txt,
#   errors.log, steps.csv, summary.txt, device.csv, raw/, stats/, diskstats/.
set -uo pipefail

SIZE_MB=${SIZE_MB:-400}
CHUNK_BYTES=${CHUNK_BYTES:-1048576}
SETTLE=${SETTLE:-1}
PHASES=${PHASES:-"buffered_delete read_before_delete fsync sync_file_range sync"}
SIZE_BYTES=$(( SIZE_MB * 1024 * 1024 ))

usage() {
	echo "usage: sudo bash lifetime.sh MOUNT BACKING_FILE OUTPUT_DIR" >&2
	exit 2
}
[ "$#" -eq 3 ] || usage
MNT=$1
BACK=$2
OUT=$3

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }
[ -d "$MNT" ] || { echo "missing mount dir: $MNT" >&2; exit 2; }
[ -f "$BACK" ] || { echo "missing backing file: $BACK" >&2; exit 2; }
if command -v mountpoint >/dev/null 2>&1; then
	mountpoint -q "$MNT" || { echo "not a mountpoint: $MNT" >&2; exit 2; }
fi
case "$SIZE_MB" in ''|*[!0-9]*) echo "SIZE_MB must be an integer" >&2; exit 2 ;; esac
case "$CHUNK_BYTES" in ''|*[!0-9]*) echo "CHUNK_BYTES must be an integer" >&2; exit 2 ;; esac
[ "$SIZE_MB" -gt 0 ] && [ "$CHUNK_BYTES" -gt 0 ] || {
	echo "SIZE_MB and CHUNK_BYTES must be positive" >&2; exit 2
}

mkdir -p "$OUT/raw" "$OUT/stats" "$OUT/diskstats" || exit 2
OUT=$(cd "$OUT" && pwd) || exit 2
PROGRESS="$OUT/progress.txt"
ERRORS="$OUT/errors.log"
: > "$PROGRESS"
: > "$ERRORS"

now_ns() { date +%s%N; }
stamp() {
	local m="[$(date -u +%H:%M:%S)] $*"
	echo "$m"
	echo "$m" >> "$PROGRESS"
}
log_err() {
	local m="[$(date -u +%H:%M:%S)] ERROR: $*"
	echo "$m" >&2
	echo "$m" >> "$ERRORS"
}

# ---------------- module parameters ----------------
LP=""
for d in /sys/module/tmpdskfs/parameters /sys/module/rustfs_probe/parameters \
	/sys/module/rustfs/parameters; do
	if [ -d "$d" ]; then LP=$d; break; fi
done
if [ -z "$LP" ]; then
	for d in /sys/module/*/parameters; do
		[ -d "$d" ] || continue
		for f in "$d"/*_data_stats; do
			if [ -e "$f" ]; then LP=$d; break 2; fi
		done
	done
fi
PFX=""
if [ -n "$LP" ]; then
	for f in "$LP"/*_data_stats; do
		[ -e "$f" ] || continue
		b=${f##*/}
		PFX=${b%_data_stats}
		break
	done
fi

param_path() { echo "$LP/${PFX}_$1"; }
param_read() {
	local f
	f=$(param_path "$1")
	[ -n "$LP" ] && [ -r "$f" ] && cat "$f" 2>/dev/null || true
}
param_val() { param_read "$1" | tr -d ' \t\r\n'; }

STATS_ENABLE_ORIG=$(param_val stats_enable)
if [ -n "$LP" ] && [ -w "$(param_path stats_enable)" ]; then
	echo 1 > "$(param_path stats_enable)" 2>/dev/null || true
fi

reset_module_stats() {
	[ -n "$LP" ] || return 0
	[ -w "$(param_path data_stats_reset)" ] && \
		echo 1 > "$(param_path data_stats_reset)" 2>/dev/null || true
	[ -w "$(param_path lock_stats_reset)" ] && \
		echo 1 > "$(param_path lock_stats_reset)" 2>/dev/null || true
}

# Normalized key=value snapshot of every exposed evaluation counter.
capture_stats() { # outfile
	local out=$1 f raw a b c d
	: > "$out"
	if [ -z "$LP" ]; then
		echo "stats_unavailable=1" > "$out"
		return 0
	fi
	for f in "$(param_path data_stats)" "$(param_path lock_stats)" \
		"$(param_path alloc_stats)"; do
		[ -r "$f" ] || continue
		tr ' ' '\n' < "$f" | awk 'NF' >> "$out"
	done
	raw=$(param_val live_chunks)
	echo "live_chunks=${raw:-0}" >> "$out"
	raw=$(param_val mmap_stats)
	IFS=, read -r a b c d <<< "$raw" || true
	{
		echo "mmap_read_folios=${a:-0}"
		echo "mmap_read_bytes=${b:-0}"
		echo "mmap_wp_folios=${c:-0}"
		echo "mmap_wp_bytes=${d:-0}"
	} >> "$out"
	raw=$(param_read file_hist | tr -d '\n' | tr ',' ';')
	echo "file_hist=${raw:-0}" >> "$out"
}

# ---------------- host observations ----------------
backing_blocks() { stat -c '%b' -- "$BACK" 2>/dev/null || echo 0; }
dirty_kb() { awk '/^Dirty:/{print $2; exit}' /proc/meminfo 2>/dev/null || echo 0; }
writeback_kb() { awk '/^Writeback:/{print $2; exit}' /proc/meminfo 2>/dev/null || echo 0; }
cat_one() { [ -r "$1" ] && cat "$1" 2>/dev/null | tr -d '\n' || true; }

mount_fstype=$(findmnt -n -o FSTYPE -T "$MNT" 2>/dev/null || true)
mount_source=$(findmnt -n -o SOURCE -T "$MNT" 2>/dev/null || true)
mount_opts=$(findmnt -n -o OPTIONS -T "$MNT" 2>/dev/null || true)
backing_dev=$(df -P -- "$BACK" 2>/dev/null | awk 'NR==2{print $1}' || true)
output_dev=$(df -P -- "$OUT" 2>/dev/null | awk 'NR==2{print $1}' || true)
FSN_PARAM=$(param_val fsync_noop)
NOOP_MOUNT=0
case ",${mount_opts// /}," in
	*,fsync_noop,*|*,no_sync,*) NOOP_MOUNT=1 ;;
esac
if [ "${FSN_PARAM:-0}" != "0" ] || [ "$NOOP_MOUNT" = 1 ]; then
	EFFECTIVE_NOOP=1
	MODE_NAME=fsync_noop
else
	EFFECTIVE_NOOP=0
	MODE_NAME=normal
fi

{
	echo "date_utc=$(date -u +%FT%TZ)"
	echo "uname=$(uname -a)"
	echo "kernel=$(uname -r)"
	echo "arch=$(uname -m)"
	echo "nproc=$(nproc 2>/dev/null || echo unknown)"
	echo "cpu_model=$(awk -F: '/^model name/{sub(/^ +/,"",$2); print $2; exit}' /proc/cpuinfo 2>/dev/null || true)"
	echo "mem_total_kb=$(awk '/^MemTotal:/{print $2; exit}' /proc/meminfo 2>/dev/null || true)"
	echo "mount=$MNT"
	echo "mount_fstype=$mount_fstype"
	echo "mount_source=$mount_source"
	echo "mount_options=$mount_opts"
	echo "backing_file=$BACK"
	echo "backing_stat=$(stat -c 'size=%s blocks=%b blksize=%o' -- "$BACK" 2>/dev/null || true)"
	echo "backing_device=$backing_dev"
	echo "backing_fstype=$(findmnt -n -o FSTYPE -T "$BACK" 2>/dev/null || true)"
	echo "backing_mount_options=$(findmnt -n -o OPTIONS -T "$BACK" 2>/dev/null || true)"
	echo "output_dir=$OUT"
	echo "output_device=$output_dev"
	echo "output_fstype=$(findmnt -n -o FSTYPE -T "$OUT" 2>/dev/null || true)"
	echo "module_params_dir=${LP:-unavailable}"
	echo "module_prefix=${PFX:-unavailable}"
	echo "fsync_noop_param=${FSN_PARAM:-unavailable}"
	echo "fsync_noop_mount_opt=$NOOP_MOUNT"
	echo "effective_fsync_noop=$EFFECTIVE_NOOP"
	echo "mode=$MODE_NAME"
	echo "punch_hole_param=$(param_val punch_hole)"
	echo "defer_release_param=$(param_val defer_release)"
	echo "stats_enable_initial=${STATS_ENABLE_ORIG:-unavailable}"
	echo "size_bytes=$SIZE_BYTES"
	echo "size_mb=$SIZE_MB"
	echo "chunk_bytes=$CHUNK_BYTES"
	echo "phases=$PHASES"
	echo "settle=$SETTLE"
	echo "dirty_background_ratio=$(cat_one /proc/sys/vm/dirty_background_ratio)"
	echo "dirty_background_bytes=$(cat_one /proc/sys/vm/dirty_background_bytes)"
	echo "dirty_ratio=$(cat_one /proc/sys/vm/dirty_ratio)"
	echo "dirty_bytes=$(cat_one /proc/sys/vm/dirty_bytes)"
	echo "dirty_expire_centisecs=$(cat_one /proc/sys/vm/dirty_expire_centisecs)"
	echo "dirty_writeback_centisecs=$(cat_one /proc/sys/vm/dirty_writeback_centisecs)"
	echo "mem_dirty_before_kb=$(dirty_kb)"
	echo "mem_writeback_before_kb=$(writeback_kb)"
	echo "lsmod=$(lsmod 2>/dev/null | awk '$1 ~ /tmpdskfs|rustfs/ {printf "%s ", $0}' || true)"
	echo "lsblk=$(lsblk -P -o NAME,MAJ:MIN,TYPE,FSTYPE,SIZE,ROTA,MOUNTPOINT 2>/dev/null | tr '\n' ';' || true)"
	for b in /sys/block/*/queue; do
		[ -d "$b" ] || continue
		bn=$(basename "$(dirname "$b")")
		for q in scheduler rotational read_ahead_kb nr_requests write_cache max_sectors_kb; do
			[ -r "$b/$q" ] && echo "queue_${bn}_${q}=$(cat "$b/$q" 2>/dev/null)"
		done
	done
} > "$OUT/env.txt"

{
	if [ -n "$LP" ]; then
		echo "params_dir=$LP prefix=$PFX"
		for p in stats_enable fsync_noop punch_hole defer_release release_delay_ms live_chunks live_ctx; do
			f=$(param_path "$p")
			[ -r "$f" ] && echo "$p=$(cat "$f" 2>/dev/null)"
		done
		echo "--- parameter files ---"
		ls -1 "$LP" 2>/dev/null || true
	else
		echo "module parameters unavailable"
	fi
} > "$OUT/params.txt"

echo "start=$(date -u +%FT%TZ) mode=$MODE_NAME mount=$MNT backing=$BACK out=$OUT size_mb=$SIZE_MB" \
	> "$OUT/status.txt"
cp /proc/diskstats "$OUT/diskstats/initial.before" 2>/dev/null || : > "$OUT/diskstats/initial.before"

# ---------------- step instrumentation ----------------
STEPS="$OUT/steps.csv"
DEV="$OUT/device.csv"
printf 'phase,step,rc,wall_ns,backing_blocks_before,backing_blocks_after,backing_block_delta,backing_bytes_after,dirty_kb_before,dirty_kb_after,writeback_kb_after,locks_delta,extents_delta,backing_calls_delta,copy_events_delta,copy_bytes_delta,bounce_bytes_delta,temp_alloc_bytes_delta,lock_contended_delta,lock_wait_ns_delta,chunk_allocs_delta,chunk_frees_delta,live_chunks_before,live_chunks_after,mmap_read_folios_delta,mmap_read_bytes_delta,mmap_wp_folios_delta,mmap_wp_bytes_delta\n' > "$STEPS"
printf 'phase,step,device,reads_completed,reads_merged,sectors_read,ms_reading,writes_completed,writes_merged,sectors_written,ms_writing,ms_io,weighted_ms_io,discards_completed,sectors_discarded,flush_completed,ms_flushing\n' > "$DEV"

device_delta_append() { # phase step before after
	awk -v phase="$1" -v step="$2" '
		FNR == NR {
			key = $1 " " $2 " " $3;
			seen[key] = 1;
			nf[key] = NF;
			for (i = 4; i <= NF; i++) before[key SUBSEP i] = $i + 0;
			next
		}
		{
			key = $1 " " $2 " " $3;
			seen[key] = 1;
			if (NF > nf[key]) nf[key] = NF;
			for (i = 4; i <= NF; i++) after[key SUBSEP i] = $i + 0;
		}
		END {
			for (key in seen) {
				split(key, a, " ");
				changed = 0;
				for (i = 4; i <= nf[key]; i++) {
					av = ((key SUBSEP i) in after) ? after[key SUBSEP i] : 0;
					bv = ((key SUBSEP i) in before) ? before[key SUBSEP i] : 0;
					delta[key SUBSEP i] = av - bv;
					if (av - bv != 0) changed = 1;
				}
				if (!changed) continue;
				printf "%s,%s,%s,%d,%d,%d,%d,%d,%d,%d,%d,%d,%d,%d,%d,%d,%d\n",
					phase, step, a[3],
					delta[key SUBSEP 4] + 0,
					delta[key SUBSEP 5] + 0,
					delta[key SUBSEP 6] + 0,
					delta[key SUBSEP 7] + 0,
					delta[key SUBSEP 8] + 0,
					delta[key SUBSEP 9] + 0,
					delta[key SUBSEP 10] + 0,
					delta[key SUBSEP 11] + 0,
					delta[key SUBSEP 13] + 0,
					delta[key SUBSEP 14] + 0,
					delta[key SUBSEP 15] + 0,
					delta[key SUBSEP 17] + 0,
					delta[key SUBSEP 19] + 0,
					delta[key SUBSEP 20] + 0;
			}
		}' "$3" "$4" >> "$DEV"
}

run_step() { # phase step command [args...]
	local phase=$1 step=$2
	shift 2
	local sf="$OUT/stats/${phase}-${step}.before"
	local sa="$OUT/stats/${phase}-${step}.after"
	local db="$OUT/diskstats/${phase}-${step}.before"
	local da="$OUT/diskstats/${phase}-${step}.after"
	local rp="$OUT/raw/${phase}-${step}"
	local t0 t1 wall rc=0 b0 b1 d0 d1 wb1
	reset_module_stats
	capture_stats "$sf"
	cp /proc/diskstats "$db" 2>/dev/null || : > "$db"
	b0=$(backing_blocks)
	d0=$(dirty_kb)
	t0=$(now_ns)
	"$@" > "${rp}.out" 2>&1 || rc=$?
	t1=$(now_ns)
	b1=$(backing_blocks)
	d1=$(dirty_kb)
	wb1=$(writeback_kb)
	cp /proc/diskstats "$da" 2>/dev/null || : > "$da"
	capture_stats "$sa"
	wall=$(( t1 - t0 ))
	printf 'phase=%s step=%s rc=%d wall_ns=%d\n' "$phase" "$step" "$rc" "$wall" > "${rp}.meta"
	awk -v phase="$phase" -v step="$step" -v rc="$rc" -v wall="$wall" \
	    -v b0="$b0" -v b1="$b1" -v d0="$d0" -v d1="$d1" -v wb1="$wb1" '
		FNR == NR {
			k = $0; sub(/=.*/, "", k);
			v = $0; sub(/^[^=]*=/, "", v);
			before[k] = v + 0;
			next
		}
		{
			k = $0; sub(/=.*/, "", k);
			v = $0; sub(/^[^=]*=/, "", v);
			after[k] = v + 0;
		}
		function d(k) { return (after[k] + 0) - (before[k] + 0) }
		END {
			printf "%s,%s,%d,%d,%d,%d,%d,%d,%d,%d,%d,%d,%d,%d,%d,%d,%d,%d,%d,%d,%d,%d,%d,%d,%d,%d,%d,%d\n",
				phase, step, rc, wall,
				b0 + 0, b1 + 0, (b1 + 0) - (b0 + 0), (b1 + 0) * 512,
				d0 + 0, d1 + 0, wb1 + 0,
				d("locks"), d("extents"), d("backing_calls"),
				d("copy_events"), d("copy_bytes"), d("bounce_bytes"),
				d("temp_alloc_bytes"), d("contended"), d("wait_ns"),
				d("allocs"), d("frees"),
				before["live_chunks"] + 0, after["live_chunks"] + 0,
				d("mmap_read_folios"), d("mmap_read_bytes"),
				d("mmap_wp_folios"), d("mmap_wp_bytes")
		}' "$sf" "$sa" >> "$STEPS"
	device_delta_append "$phase" "$step" "$db" "$da"
	if [ "$rc" -ne 0 ]; then
		log_err "$phase/$step rc=$rc"
		cat "${rp}.out" >> "$ERRORS" 2>/dev/null || true
	else
		stamp "$phase/$step wall_ms=$(( wall / 1000000 )) blocks_delta=$(( b1 - b0 )) $(tr '\n' ' ' < "${rp}.out")"
	fi
	return "$rc"
}

# ---------------- operations ----------------
op_write() {
	python3 - "$1" "$SIZE_BYTES" "$CHUNK_BYTES" <<'PY'
import os, sys
path, size, chunk = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
if chunk > size:
    chunk = size
buf = bytes([0x5a]) * chunk
view = memoryview(buf)
fd = os.open(path, os.O_CREAT | os.O_WRONLY | os.O_TRUNC, 0o644)
try:
    left = size
    while left:
        n = chunk if left >= chunk else left
        off = 0
        while off < n:
            w = os.write(fd, view[off:n])
            if w <= 0:
                raise OSError("short write")
            off += w
        left -= n
finally:
    os.close(fd)
print(f"op=write bytes={size} chunk={chunk}")
PY
}

op_read() {
	python3 - "$1" "$SIZE_BYTES" "$CHUNK_BYTES" <<'PY'
import os, sys
path, size, chunk = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
if chunk > size:
    chunk = size
fd = os.open(path, os.O_RDONLY)
total = 0
try:
    while True:
        b = os.read(fd, chunk)
        if not b:
            break
        if b.count(0x5a) != len(b):
            raise SystemExit("read data mismatch")
        total += len(b)
finally:
    os.close(fd)
if total != size:
    raise SystemExit(f"short read {total} != {size}")
print(f"op=read bytes={total} chunk={chunk}")
PY
}

op_unlink() {
	python3 - "$1" <<'PY'
import os, sys
os.unlink(sys.argv[1])
print("op=unlink rc=0")
PY
}

op_fsync() {
	python3 - "$1" <<'PY'
import os, sys
fd = os.open(sys.argv[1], os.O_RDWR)
try:
    os.fsync(fd)
finally:
    os.close(fd)
print("op=fsync rc=0")
PY
}

op_sync_file_range() {
	python3 - "$1" "$SIZE_BYTES" <<'PY'
import ctypes, os, sys
path, size = sys.argv[1], int(sys.argv[2])
libc = ctypes.CDLL(None, use_errno=True)
sfr = getattr(libc, "sync_file_range", None)
if sfr is None:
    raise SystemExit("sync_file_range symbol unavailable")
sfr.argtypes = [ctypes.c_int, ctypes.c_longlong, ctypes.c_longlong, ctypes.c_uint]
sfr.restype = ctypes.c_int
fd = os.open(path, os.O_RDWR)
try:
    # SYNC_FILE_RANGE_WRITE = 2; explicit full length (not nbytes=0).
    rc = sfr(fd, 0, size, 2)
    if rc != 0:
        e = ctypes.get_errno()
        raise OSError(e, os.strerror(e))
finally:
    os.close(fd)
print(f"op=sync_file_range offset=0 nbytes={size} flags=WRITE rc=0")
PY
}

op_sync() {
	python3 - <<'PY'
import os
os.sync()
print("op=sync rc=0")
PY
}

op_settle_backing() {
	python3 - "$BACK" <<'PY'
import os, sys
fd = os.open(sys.argv[1], os.O_RDWR)
try:
    os.fsync(fd)
finally:
    os.close(fd)
print("op=settle_backing fsync(host backing) rc=0")
PY
}

settle_phase() {
	[ "$SETTLE" = 1 ] || return 0
	run_step "$1" settle_backing op_settle_backing || true
}

# ---------------- phases ----------------
WORK_FILE="$MNT/.io-round-lifetime-$$.bin"

cleanup() {
	local rc=$?
	trap - EXIT
	rm -f -- "$WORK_FILE" 2>/dev/null || true
	if [ -n "$LP" ] && [ -n "${STATS_ENABLE_ORIG:-}" ] && \
		[ -w "$(param_path stats_enable)" ]; then
		printf '%s\n' "$STATS_ENABLE_ORIG" > "$(param_path stats_enable)" 2>/dev/null || true
	fi
	if [ -f "$STEPS" ]; then
		awk -F, 'BEGIN {
				OFS = ",";
				print "phase,step,rc,wall_ms,blocks_before,blocks_after,blocks_delta,copy_bytes,extents,backing_calls,chunk_allocs,chunk_frees,live_chunks_after,dirty_before_kb,dirty_after_kb"
			}
			NR > 1 {
				printf "%s,%s,%s,%.1f,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s\n",
					$1, $2, $3, $4 / 1000000, $5, $6, $7,
					$16, $13, $14, $21, $22, $24, $9, $10
			}' "$STEPS" > "$OUT/summary.txt" 2>/dev/null || true
	fi
	{
		echo "end=$(date -u +%FT%TZ) rc=$rc"
		echo "mem_dirty_after_kb=$(dirty_kb)"
		echo "mem_writeback_after_kb=$(writeback_kb)"
		echo "backing_stat_after=$(stat -c 'size=%s blocks=%b blksize=%o' -- "$BACK" 2>/dev/null || true)"
	} >> "$OUT/status.txt"
	cp /proc/diskstats "$OUT/diskstats/final.after" 2>/dev/null || : > "$OUT/diskstats/final.after"
	dmesg | awk '/WARNING:|BUG:|Oops|general protection|Unable to handle/ {print}' \
		> "$OUT/kernel-errors.txt" 2>/dev/null || true
	exit "$rc"
}
trap cleanup EXIT

phase_buffered_delete() {
	rm -f -- "$WORK_FILE"
	run_step "$1" write op_write "$WORK_FILE" || true
	run_step "$1" unlink op_unlink "$WORK_FILE" || true
	settle_phase "$1"
}

phase_read_before_delete() {
	rm -f -- "$WORK_FILE"
	run_step "$1" write op_write "$WORK_FILE" || true
	run_step "$1" read op_read "$WORK_FILE" || true
	run_step "$1" unlink op_unlink "$WORK_FILE" || true
	settle_phase "$1"
}

phase_fsync() {
	rm -f -- "$WORK_FILE"
	run_step "$1" write op_write "$WORK_FILE" || true
	run_step "$1" fsync op_fsync "$WORK_FILE" || true
	run_step "$1" unlink op_unlink "$WORK_FILE" || true
	settle_phase "$1"
}

phase_sync_file_range() {
	rm -f -- "$WORK_FILE"
	run_step "$1" write op_write "$WORK_FILE" || true
	run_step "$1" sync_file_range op_sync_file_range "$WORK_FILE" || true
	run_step "$1" unlink op_unlink "$WORK_FILE" || true
	settle_phase "$1"
}

phase_sync() {
	rm -f -- "$WORK_FILE"
	run_step "$1" write op_write "$WORK_FILE" || true
	run_step "$1" sync op_sync || true
	run_step "$1" unlink op_unlink "$WORK_FILE" || true
	settle_phase "$1"
}

stamp "== lifetime probe mode=$MODE_NAME size=${SIZE_MB}MiB phases=$PHASES =="
for phase in $PHASES; do
	case "$phase" in
		buffered_delete) phase_buffered_delete "$phase" ;;
		read_before_delete) phase_read_before_delete "$phase" ;;
		fsync) phase_fsync "$phase" ;;
		sync_file_range) phase_sync_file_range "$phase" ;;
		sync) phase_sync "$phase" ;;
		*) log_err "unknown phase: $phase" ;;
	esac
done
stamp "== lifetime probe done =="

if [ -s "$ERRORS" ]; then
	echo "errors:"
	cat "$ERRORS" >&2
	echo "done=0" >> "$OUT/status.txt"
	exit 1
fi
echo "done=1" >> "$OUT/status.txt"
echo "== summary =="
cat "$OUT/summary.txt"
exit 0
