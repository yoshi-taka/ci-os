#!/usr/bin/env bash
# FS-body evaluation for ext4, tmpfs and tmpdskfs (normal writer mount, no
# checkpoint / clone). Suites: micro, read, perf, scale, memory, disk, workloads.
# Must run as root.
# Usage: bash fs_body_eval.sh <suite> [outdir]
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
SELF="$HERE/$(basename "$0")"
SUITE=${1:-}
OUT_ARG=${2:-}
KO=${TMPDSKFS_KO:-$ROOT/experiments/rust-freestanding/vfs_probe/tmpdskfs.ko}
KO_OLD=${TMPDSKFS_KO_OLD:-}
export KO_OLD
BENCH=${BENCH:-$HERE/fs_body_bench}
PAR=${PAR:-$HERE/fs_body_par}
PWRITE=${PWRITE:-$HERE/fs_body_pwrite}
MMAP=${MMAP:-$HERE/fs_body_mmap}
MEMRUN=${MEMRUN:-$ROOT/experiments/kfs/memrun.sh}
IMG_MB=${IMG_MB:-8192}
TMPFS_SIZE=${TMPFS_SIZE:-10G}
SEED=${SEED:-1}
REPS=${REPS:-3}
FS_LIST=${FS_LIST:-"ext4 ext4_nojrnl ext4_loop tmpfs tmpdskfs"}
WORK=${WORK:-/var/tmp/fs-body-work-$$}
MNT="$WORK/mnt"
CUR_IMG=""
CUR_FS=""
CUR_LOOP=""
CUR_ROOT_DIR=""
TMPDSKFS_MOUNT_OPTS=""
TMPDSKFS_MOUNT_SOURCE=""
PERF_EVENTS=""

now_ns() { date +%s%N; }
to_ms() { echo $(( ($2 - $1) / 1000000 )); }

log() { echo "[$(date -u +%H:%M:%S)] $*"; }

is_tmpdskfs_fs() {
	case "$1" in
	tmpdskfs|tmpdskfs_old|single) return 0 ;;
	*) return 1 ;;
	esac
}

run() { "$@"; }

cleanup_fs() {
	if mountpoint -q "$MNT" 2>/dev/null; then
		timeout 120 umount "$MNT" 2>/dev/null || timeout 20 umount -l "$MNT" 2>/dev/null || true
	fi
	if [ -d /sys/module/tmpdskfs ]; then
		timeout 60 rmmod tmpdskfs 2>/dev/null || true
	fi
	if [ -n "$CUR_LOOP" ]; then
		losetup -d "$CUR_LOOP" 2>/dev/null || true
		CUR_LOOP=""
	fi
	if [ -n "$CUR_IMG" ]; then
		rm -f "$CUR_IMG" "$CUR_IMG".priv.* "$CUR_IMG".b* 2>/dev/null || true
	fi
	if [ -n "$CUR_ROOT_DIR" ]; then
		rm -rf "$CUR_ROOT_DIR" 2>/dev/null || true
		CUR_ROOT_DIR=""
	fi
	CUR_IMG=""
	CUR_FS=""
}

trap 'cleanup_fs' EXIT
trap 'cleanup_fs; exit 124' TERM INT

mount_fs() { # fs label [ext4_min_inodes]
	local fs=$1 label=$2 inodes=${3:-}
	cleanup_fs
	mkdir -p "$MNT" || return 1
	case "$fs" in
	ext4)
		# Normal ext4 on the runner root filesystem (not loop).
		if [ "$(findmnt -n -o FSTYPE -T "$WORK" 2>/dev/null)" != "ext4" ]; then
			echo "WORK=$WORK is not on ext4 (normal ext4 unavailable)" >&2
			return 1
		fi
		CUR_ROOT_DIR="$MNT"
		;;
	ext4_loop|ext4_nojrnl)
		CUR_IMG="$WORK/${fs}-${label}.img"
		truncate -s "${IMG_MB}M" "$CUR_IMG" || return 1
		if [ "$fs" = ext4_nojrnl ]; then
			if [ -n "$inodes" ]; then mkfs.ext4 -q -F -O ^has_journal -N "$inodes" "$CUR_IMG" || return 1
			else mkfs.ext4 -q -F -O ^has_journal "$CUR_IMG" || return 1; fi
		else
			if [ -n "$inodes" ]; then mkfs.ext4 -q -F -N "$inodes" "$CUR_IMG" || return 1
			else mkfs.ext4 -q -F "$CUR_IMG" || return 1; fi
		fi
		timeout 120 mount -o loop "$CUR_IMG" "$MNT" || return 1
		;;
	tmpfs)
		timeout 120 mount -t tmpfs -o size="$TMPFS_SIZE" tmpfs "$MNT" || return 1
		;;
	tmpdskfs|tmpdskfs_old)
		# Normal writer mount:, no tmpdskfs_checkpoint=.
		local mod="$KO"
		[ "$fs" = tmpdskfs_old ] && mod="$KO_OLD"
		[ -n "$mod" ] || return 1
		if grep -aq 'tmpdskfs_mem_blocks' "$mod"; then
			timeout 60 insmod "$mod" tmpdskfs_mem_blocks=0 || return 1
		else
			timeout 60 insmod "$mod" || return 1
		fi
		CUR_IMG="$WORK/tmpdskfs-$label.img"
		if [ -z "${TMPDSKFS_MOUNT_SOURCE:-}" ]; then
			truncate -s "${IMG_MB}M" "$CUR_IMG" || return 1
		fi
		local src=${TMPDSKFS_MOUNT_SOURCE:-$CUR_IMG}
		if [ -n "${TMPDSKFS_MOUNT_OPTS:-}" ]; then
			timeout 120 mount -t tmpdskfs -o "$TMPDSKFS_MOUNT_OPTS" "$src" "$MNT" || return 1
		else
			timeout 120 mount -t tmpdskfs "$src" "$MNT" || return 1
		fi
		;;
	*)
		echo "unknown fs: $fs" >&2
		return 1
		;;
	esac
	CUR_FS=$fs
}

fs_used_bytes() {
	local v
	v=$(df -B1 --output=used "$MNT" 2>/dev/null | tail -1 | tr -d ' ')
	case "$v" in ''|*[!0-9]*) echo 0 ;; *) echo "$v" ;; esac
}

image_alloc_bytes() {
	local total=0 f v
	if [ -n "$CUR_IMG" ]; then
		for f in "$CUR_IMG" "$CUR_IMG".b*; do
			[ -f "$f" ] || continue
			v=$(du -s --block-size=1 "$f" 2>/dev/null | awk '{print $1}')
			total=$((total + ${v:-0}))
		done
	fi
	echo "$total"
}

diskstat_delta() { # before after -> "dev read_bytes write_bytes"
	python3 - "$1" "$2" <<'PY'
import sys
def load(p):
    d = {}
    with open(p) as f:
        for line in f:
            s = line.split()
            if len(s) < 11:
                continue
            d[s[2]] = (int(s[5]) * 512, int(s[9]) * 512)
    return d
b, a = load(sys.argv[1]), load(sys.argv[2])
best = None
for dev, (r, w) in a.items():
    if dev.startswith(("loop", "ram", "dm-")):
        continue
    br, bw = b.get(dev, (0, 0))
    dr, dw = r - br, w - bw
    if best is None or (dr + dw) > (best[1] + best[2]):
        best = (dev, dr, dw)
if best is None:
    print("- 0 0")
else:
    print(f"{best[0]} {best[1]} {best[2]}")
PY
}

drop_caches() {
	sync
	echo 3 > /proc/sys/vm/drop_caches 2>/dev/null || echo "warning: drop_caches unavailable" >&2
}

shuffle_words() { # seed words...
	local seed=$1
	shift
	printf '%s\n' "$@" | python3 -c 'import random,sys; r=random.Random(int(sys.argv[1])); x=sys.stdin.read().split(); r.shuffle(x); print(" ".join(x))' "$seed"
}

append_bench_file() { # outfile benchfile header_prefix row_prefix
	local outfile=$1 benchfile=$2 hpre=$3 rpre=$4 skip=0
	[ -s "$outfile" ] && skip=1
	[ -s "$benchfile" ] || return 1
	awk -v hpre="$hpre" -v rpre="$rpre" -v skip="$skip" '
		/^#/ { next }
		/^op,/ { if (!skip) print hpre $0; next }
		{ print rpre "," $0 }
	' "$benchfile" >> "$outfile"
}

append_bench() { # outfile series fs rep label timeout_s -- bench args...
	local outfile=$1 series=$2 fs=$3 rep=$4 label=$5 tmo=$6
	shift 6
	[ "${1:-}" = "--" ] && shift
	local tmp="$WORK/bench.$$.csv" err="$WORK/bench.$$.err" rc
	timeout -k 10 "$tmo" "$BENCH" "$@" > "$tmp" 2> "$err"
	rc=$?
	if [ $rc -ne 0 ]; then
		echo "[$series $fs $rep $label] exit=$rc" >> "$OUT/errors.log"
		[ -s "$err" ] && head -5 "$err" >> "$OUT/errors.log"
	fi
	append_bench_file "$outfile" "$tmp" "series,fs,rep,label," "$series,$fs,$rep,$label" || true
	rm -f "$tmp" "$err"
	return $rc
}

# ---------------------------------------------------------------- micro
suite_micro() {
	mkdir -p "$OUT/micro"
	local rep fs fs_order cfg s n dirs T
	for rep in $(seq 1 "$REPS"); do
		fs_order=$(shuffle_words $((SEED + rep)) $FS_LIST)
		for fs in $fs_order; do
			log "micro ops $fs r$rep"
			if mount_fs "$fs" "micro-ops-$fs-r$rep"; then
				append_bench "$OUT/micro/ops.csv" ops "$fs" "$rep" "ops-4k-10k" 900 -- \
					-d "$MNT" -n 10000 -t 1 -s 4096 --dirs 64 \
					--ops create,stat,open,read,read_path,write,readdir,rename,unlink
			else
				echo "mount failed micro ops $fs r$rep" >> "$OUT/errors.log"
			fi
			cleanup_fs
			for cfg in "64:20000:64" "4096:4000:64" "65536:256:16" "1048576:16:4" "67108864:2:1"; do
				IFS=: read -r s n dirs <<< "$cfg"
				log "micro size $fs s=$s n=$n r$rep"
				if mount_fs "$fs" "micro-size-$s-$fs-r$rep"; then
					append_bench "$OUT/micro/sizes.csv" size "$fs" "$rep" "s${s}-n${n}" 1200 -- \
						-d "$MNT" -n "$n" -t 1 -s "$s" --dirs "$dirs" \
						--ops create,stat,open,read,write,rename,unlink
				else
					echo "mount failed micro size $s $fs r$rep" >> "$OUT/errors.log"
				fi
				cleanup_fs
			done
			for T in 1 2 4 8 16; do
				n=$((16000 / T))
				[ "$n" -lt 1 ] && n=1
				log "micro conc $fs t=$T n=$n r$rep"
				if mount_fs "$fs" "micro-conc-t$T-$fs-r$rep"; then
					append_bench "$OUT/micro/conc.csv" conc "$fs" "$rep" "t${T}-n${n}" 1200 -- \
						-d "$MNT" -n "$n" -t "$T" -s 4096 --dirs 16 \
						--ops create,stat,open,read,write,rename,unlink
				else
					echo "mount failed micro conc t=$T $fs r$rep" >> "$OUT/errors.log"
				fi
				cleanup_fs
			done
		done
	done
}

# ---------------------------------------------------------------- read
suite_read() {
	mkdir -p "$OUT/read"
	local rep fs fs_order
	for rep in $(seq 1 "$REPS"); do
		fs_order=$(shuffle_words $((SEED + 100 + rep)) $FS_LIST)
		for fs in $fs_order; do
			log "read $fs r$rep"
			if ! mount_fs "$fs" "read-$fs-r$rep"; then
				echo "mount failed read $fs r$rep" >> "$OUT/errors.log"
				continue
			fi
			timeout 600 "$BENCH" -d "$MNT/large" -n 8 -t 1 -s 8388608 --dirs 1 --ops create \
				> /dev/null 2>&1 || echo "create large failed $fs r$rep" >> "$OUT/errors.log"
			sync
			drop_caches
			append_bench "$OUT/read/results.csv" read "$fs" "$rep" "large_cold_preopen" 600 -- \
				-d "$MNT/large" -n 8 -t 1 -s 8388608 --dirs 1 --io-buf 1048576 --ops read
			drop_caches
			append_bench "$OUT/read/results.csv" read "$fs" "$rep" "large_cold_path" 600 -- \
				-d "$MNT/large" -n 8 -t 1 -s 8388608 --dirs 1 --io-buf 1048576 --ops read_path
			append_bench "$OUT/read/results.csv" read "$fs" "$rep" "large_warm_preopen" 600 -- \
				-d "$MNT/large" -n 8 -t 1 -s 8388608 --dirs 1 --io-buf 1048576 --ops read
			append_bench "$OUT/read/results.csv" read "$fs" "$rep" "large_warm_path" 600 -- \
				-d "$MNT/large" -n 8 -t 1 -s 8388608 --dirs 1 --io-buf 1048576 --ops read_path

			timeout 600 "$BENCH" -d "$MNT/small" -n 4096 -t 1 -s 4096 --dirs 64 --ops create \
				> /dev/null 2>&1 || echo "create small failed $fs r$rep" >> "$OUT/errors.log"
			sync
			drop_caches
			append_bench "$OUT/read/results.csv" read "$fs" "$rep" "small_cold_preopen" 600 -- \
				-d "$MNT/small" -n 4096 -t 1 -s 4096 --dirs 64 --ops read
			drop_caches
			append_bench "$OUT/read/results.csv" read "$fs" "$rep" "small_cold_path" 600 -- \
				-d "$MNT/small" -n 4096 -t 1 -s 4096 --dirs 64 --ops read_path
			append_bench "$OUT/read/results.csv" read "$fs" "$rep" "small_warm_preopen" 600 -- \
				-d "$MNT/small" -n 4096 -t 1 -s 4096 --dirs 64 --ops read
			append_bench "$OUT/read/results.csv" read "$fs" "$rep" "small_warm_path" 600 -- \
				-d "$MNT/small" -n 4096 -t 1 -s 4096 --dirs 64 --ops read_path
			cleanup_fs
		done
	done
}

# ---------------------------------------------------------------- perf
perf_probe() {
	local p="$OUT/perf/perf-probe.txt" ev
	mkdir -p "$OUT/perf"
	{
		echo "date=$(date -u)"
		echo "paranoid=$(cat /proc/sys/kernel/perf_event_paranoid 2>/dev/null)"
		command -v perf || echo "perf: not found"
		perf --version 2>&1 || true
		ls /sys/bus/event_source/devices/ 2>&1 || true
	} > "$p"
	PERF_EVENTS=""
	if ! command -v perf >/dev/null 2>&1; then
		return 1
	fi
	for ev in cycles instructions cache-references cache-misses \
		L1-dcache-loads L1-dcache-load-misses L1-icache-load-misses \
		LLC-loads LLC-load-misses dTLB-loads dTLB-load-misses \
		branch-instructions branch-misses \
		page-faults minor-faults major-faults context-switches cpu-clock task-clock; do
		if perf stat -x, -e "$ev" -- true > /dev/null 2>&1; then
			PERF_EVENTS="${PERF_EVENTS:+$PERF_EVENTS,}$ev"
			echo "OK $ev" >> "$p"
		else
			echo "FAIL $ev" >> "$p"
		fi
	done
	write_perf_events
	return 0
}

write_perf_events() {
	local f="$OUT/perf/perf-events.txt"
	: > "$f"
	local IFS=,
	for ev in $PERF_EVENTS; do
		case "$ev" in
		cycles|instructions|cache-references|cache-misses|L1-dcache-loads|\
		L1-dcache-load-misses|L1-icache-load-misses|LLC-loads|\
		LLC-load-misses|dTLB-loads|dTLB-load-misses|branch-instructions|\
		branch-misses) echo "HW $ev" >> "$f" ;;
		*) echo "SW $ev" >> "$f" ;;
		esac
	done
}

suite_perf() {
	mkdir -p "$OUT/perf/runs"
	perf_probe || true
	local rep fs fs_order op n=${PERF_N:-10000}
	if [ -z "$PERF_EVENTS" ]; then
		echo "perf unavailable; skipping perf suite" >> "$OUT/errors.log"
		return 0
	fi
	for rep in $(seq 1 "${PERF_REPS:-2}"); do
		fs_order=$(shuffle_words $((SEED + 200 + rep)) $FS_LIST)
		for fs in $fs_order; do
			if ! mount_fs "$fs" "perf-$fs-r$rep"; then
				echo "mount failed perf $fs r$rep" >> "$OUT/errors.log"
				continue
			fi
			for op in create stat open read write readdir rename unlink; do
				local rd="$OUT/perf/runs/${fs}-r${rep}-${op}"
				local root="$MNT/$op"
				mkdir -p "$rd"
				log "perf $fs r$rep $op"
				if [ "$op" != create ]; then
					timeout 600 "$BENCH" -d "$root" -n "$n" -t 1 -s 4096 --dirs 64 \
						--ops create > /dev/null 2>&1 || \
						echo "perf prepare failed $fs r$rep $op" >> "$OUT/errors.log"
				fi
				perf stat -x, -e "$PERF_EVENTS" -o "$rd/perf.csv" -- \
					"$BENCH" -d "$root" -n "$n" -t 1 -s 4096 --dirs 64 --ops "$op" \
					> "$rd/bench.csv" 2> "$rd/bench.err"
				echo "$?" > "$rd/rc"
				if [ -s "$rd/perf.csv" ]; then
					awk -v f="$fs" -v r="$rep" -v o="$op" -F, \
						'BEGIN{print "fs,rep,op,value,unit,event,run_time,pcnt,metric"}
						 !/^#/ && NF>=3 {print f "," r "," o "," $0}' "$rd/perf.csv" \
						> "$rd/perf-normalized.csv"
				fi
			done
			cleanup_fs
		done
	done
}

# ---------------------------------------------------------------- counters
suite_counters() {
	mkdir -p "$OUT/counters"
	printf 'op,fs,rep,locks,extents,backing_calls,copy_events,copy_bytes,bounce_bytes,temp_alloc_bytes\n' > "$OUT/counters/results.csv"
	printf 'op,fs,rep,locks,extents,backing_calls,copy_events,copy_bytes,bounce_bytes,temp_alloc_bytes,chunk_allocs,chunk_frees,elapsed_ns\n' > "$OUT/counters/path-ops.csv"
	local rep
	for rep in $(seq 1 "$REPS"); do
		log "counters tmpdskfs r$rep"
		if ! mount_fs tmpdskfs "counters-r$rep"; then
			echo "mount failed counters r$rep" >> "$OUT/errors.log"
			continue
		fi
		local LP=/sys/module/tmpdskfs/parameters
		echo 1 > "$LP/tmpdskfs_stats_enable"
		python3 "$HERE/path_probe.py" "$MNT" "$rep" >> "$OUT/counters/path-ops.csv" || \
			echo "path probe failed r$rep" >> "$OUT/errors.log"
		# Create one 1 MiB file, then reset counters and time read / write.
		timeout 120 "$BENCH" -d "$MNT/c" -n 1 -t 1 -s 1048576 --dirs 1 --ops create > /dev/null 2>&1
		echo 1 > "$LP/tmpdskfs_data_stats_reset"
		timeout 120 "$BENCH" -d "$MNT/c" -n 1 -t 1 -s 1048576 --dirs 1 --ops read \
			> "$OUT/counters/read-r$rep.csv" 2>&1
		local rs
		rs=$(cat "$LP/tmpdskfs_data_stats")
		append_stats_row "$OUT/counters/results.csv" read tmpdskfs "$rep" "$rs"
		echo 1 > "$LP/tmpdskfs_data_stats_reset"
		timeout 120 "$BENCH" -d "$MNT/c" -n 1 -t 1 -s 1048576 --dirs 1 --ops write \
			> "$OUT/counters/write-r$rep.csv" 2>&1
		rs=$(cat "$LP/tmpdskfs_data_stats")
		append_stats_row "$OUT/counters/results.csv" write tmpdskfs "$rep" "$rs"
		echo 1 > "$LP/tmpdskfs_data_stats_reset"
		timeout 120 "$BENCH" -d "$MNT/c-create" -n 1 -t 1 -s 1048576 --dirs 1 --ops create \
			> "$OUT/counters/create-r$rep.csv" 2>&1
		rs=$(cat "$LP/tmpdskfs_data_stats")
		append_stats_row "$OUT/counters/results.csv" create tmpdskfs "$rep" "$rs"
		cleanup_fs
	done
}

stats_values() { # "locks=.. extents=.." -> CSV of counter values
	printf '%s\n' "$1" | awk '{
		for (i = 1; i <= NF; i++) {
			split($i, kv, "=")
			v[kv[1]] = kv[2]
		}
		printf "%s,%s,%s,%s,%s,%s,%s", v["locks"], v["extents"], v["backing_calls"], v["copy_events"], v["copy_bytes"], v["bounce_bytes"], v["temp_alloc_bytes"]
	}'
}

append_stats_row() { # outfile op fs rep "locks=.. extents=.."
	local out=$1 op=$2 fs=$3 rep=$4 stats=$5
	local vals
	vals=$(stats_values "$stats")
	printf '%s,%s,%s,%s\n' "$op" "$fs" "$rep" "$vals" >> "$out"
}

# ---------------------------------------------------------------- scale
suite_scale() {
	mkdir -p "$OUT/scale"
	local n_list=${SCALE_N:-"1000 10000 100000 1000000"}
	local scale_size=${SCALE_SIZE:-64}
	local reps=${SCALE_REPS:-2} large_reps=${SCALE_REPS_LARGE:-1}
	local n rep fs fs_order dirs inodes r
	for n in $n_list; do
		r=$reps
		[ "$n" -ge 1000000 ] && r=$large_reps
		dirs=$((n / 100))
		[ "$dirs" -lt 1 ] && dirs=1
		[ "$dirs" -gt 256 ] && dirs=256
		inodes=$((n * 11 / 10 + 2048))
		for rep in $(seq 1 "$r"); do
			fs_order=$(shuffle_words $((SEED + 300 + n + rep)) $FS_LIST)
			for fs in $fs_order; do
				log "scale $fs n=$n r$rep dirs=$dirs"
				if mount_fs "$fs" "scale-n${n}-${fs}-r${rep}" "$inodes"; then
					append_bench "$OUT/scale/results.csv" scale "$fs" "$rep" "n${n}-s${scale_size}-d${dirs}" 1800 -- \
						-d "$MNT" -n "$n" -t 1 -s "$scale_size" --dirs "$dirs" \
						--ops create,stat,open,read,rename,unlink,readdir
				else
					echo "mount failed scale $fs n=$n r$rep" >> "$OUT/errors.log"
				fi
				cleanup_fs
			done
		done
	done
}

# ---------------------------------------------------------------- memory
memory_cell_exec() { # fs rep label rd npt t sz dirs ops
	local fs=$1 rep=$2 label=$3 rd=$4 npt=$5 t=$6 sz=$7 dirs=$8 ops=$9

	cleanup_fs
	if ! mount_fs "$fs" "memory-$label"; then
		echo "mount failed memory $fs $label" >&2
		return 1
	fi
	trap 'cleanup_fs' EXIT
	timeout 600 "$BENCH" -d "$MNT" -n "$npt" -t "$t" -s "$sz" \
		--dirs "$dirs" --ops "$ops"
	local rc=$?
	cleanup_fs
	trap - EXIT
	return $rc
}

suite_memory() {
	mkdir -p "$OUT/memory/cells"
	local limits=${MEM_LIMITS:-"128M 256M 512M 1G 4G"}
	local reps=${MEM_REPS:-2}
	local t=${MEM_THREADS:-4}
	local npt=${MEM_FILES_PER_THREAD:-12500}
	local sz=${MEM_FILE_SIZE:-4096}
	local dirs=${MEM_DIRS:-16}
	local ops=${MEM_OPS:-"create,stat,open,read,rename,unlink"}
	local list="$WORK/memory-order.txt"
	: > "$list"
	local rep lim fs
	for rep in $(seq 1 "$reps"); do
		for lim in $limits; do
			for fs in $FS_LIST; do
				echo "$rep|$lim|$fs" >> "$list"
			done
		done
	done
	python3 - "$SEED" "$list" > "$list.shuf" <<'PY'
import random, sys
seed, p = int(sys.argv[1]), sys.argv[2]
lines = [l.strip() for l in open(p) if l.strip()]
random.Random(seed).shuffle(lines)
print("\n".join(lines))
PY
	printf 'fs,limit,rep,label,rc,exit,elapsed_s,user_s,sys_s,maxrss_kb,peak_kb,oom_kill\n' > "$OUT/memory/runs.csv"
	local tmpdskfs_stuck=0
	while IFS='|' read -r rep lim fs; do
		[ -n "${fs:-}" ] || continue
		label="mem-${fs}-${lim}-r${rep}"
		local rd="$OUT/memory/cells/$label"
		# Each cell gets its own mountpoint/image so a stuck mount cannot
		# contaminate another cell's path even if cleanup cannot detach it.
		local cell_mnt="$WORK/mnt-memory-$label"
		mkdir -p "$rd" "$cell_mnt"
		# A timed-out cell can leave a task stuck in the module and prevent
		# rmmod. Do not let that poison the remaining cells with insmod EEXIST:
		# skip only that filesystem's cells and keep ext4/tmpfs running.
		if [ "$fs" = tmpdskfs ] || [ "$fs" = tmpdskfs_old ]; then
			if [ "$tmpdskfs_stuck" = 1 ]; then
				echo "memory cell skipped module-stuck $fs limit=$lim r$rep" >> "$OUT/errors.log"
				echo "$fs,$lim,$rep,$label,125,125,,,,,,," >> "$OUT/memory/runs.csv"
				continue
			fi
			if [ -d /sys/module/tmpdskfs ]; then
				cleanup_fs
				if [ -d /sys/module/tmpdskfs ]; then
					tmpdskfs_stuck=1
					echo "$(date -u +%FT%TZ) module-stuck after previous timeout; skipping tmpdskfs cells" >> "$OUT/memory/timeouts.log"
					echo "memory cell skipped module-stuck $fs limit=$lim r$rep" >> "$OUT/errors.log"
					echo "$fs,$lim,$rep,$label,125,125,,,,,,," >> "$OUT/memory/runs.csv"
					continue
				fi
			fi
		fi
		log "memory $fs limit=$lim r$rep"
		export WORK MNT KO BENCH MEMRUN FS_LIST
		local cell_tmo=${MEM_CELL_TIMEOUT:-60}
		export MEM_CELL_TIMEOUT="$cell_tmo"
		MNT="$cell_mnt" timeout -k 5 $((cell_tmo + 15)) bash "$MEMRUN" "$lim" "$label" "$rd" -- \
			bash "$SELF" --memory-cell "$fs" "$rep" "$label" "$rd" \
			"$npt" "$t" "$sz" "$dirs" "$ops" \
			> "$rd/bench.csv" 2> "$rd/bench.err"
		local rc=$?
		local is_timeout=0
		if [ "$rc" = 124 ] || grep -q '^timeout_sec=' "$rd/$label.timeout" 2>/dev/null; then
			is_timeout=1
		elif [ "$rc" = 137 ] && ! grep -q 'Command terminated by signal 9' "$rd/$label.time" 2>/dev/null; then
			is_timeout=1
		fi
		if [ "$is_timeout" = 1 ]; then
			echo "$(date -u +%FT%TZ) memory timeout rc=$rc $fs limit=$lim r$rep" >> "$OUT/memory/timeouts.log"
			dmesg | tail -40 > "$rd/$label.dmesg" 2>/dev/null || true
		elif [ "$rc" != 0 ]; then
			if grep -q 'Command terminated by signal 9' "$rd/$label.time" 2>/dev/null; then
				echo "memory cell oom-killed rc=$rc $fs limit=$lim r$rep" >> "$OUT/errors.log"
			else
				echo "memory cell rc=$rc $fs limit=$lim r$rep" >> "$OUT/errors.log"
			fi
		fi
		(
			MNT="$cell_mnt"
			case "$fs" in
			tmpdskfs|tmpdskfs_old) CUR_IMG="$WORK/tmpdskfs-memory-$label.img" ;;
			ext4) CUR_ROOT_DIR="$cell_mnt" ;;
			ext4_loop|ext4_nojrnl) CUR_IMG="$WORK/${fs}-memory-$label.img" ;;
			*) CUR_IMG="" ;;
			esac
			cleanup_fs
		)
		append_bench_file "$OUT/memory/bench.csv" "$rd/bench.csv" \
			"series,fs,limit,rep,label," "memory,$fs,$lim,$rep,$label" || true
		if [ ! -s "$rd/$label.time" ]; then
			echo "$fs,$lim,$rep,$label,$rc,,,,,,,," >> "$OUT/memory/runs.csv"
		elif [ -f "$rd/$label.time" ]; then
			python3 - "$rd/$label.time" "$fs" "$lim" "$rep" "$label" "$rc" >> "$OUT/memory/runs.csv" <<'PY'
import sys
p, fs, lim, rep, label, rc = sys.argv[1:]
elapsed = user = sysx = rss = peak = oom = exitv = ""
first = True
for line in open(p, errors="replace"):
    line = line.strip()
    if not line:
        continue
    if first and "," in line:
        parts = line.split(",")
        if len(parts) >= 5:
            elapsed, user, sysx, rss = parts[1], parts[2], parts[3], parts[4]
        first = False
        continue
    if line.startswith("peak_kb="):
        peak = line.split("=", 1)[1]
    elif line.startswith("oom_kill="):
        oom = line.split("=", 1)[1]
    elif line.startswith("exit="):
        exitv = line.split("=", 1)[1]
print(f"{fs},{lim},{rep},{label},{rc},{exitv},{elapsed},{user},{sysx},{rss},{peak},{oom}")
PY
		else
			echo "$fs,$lim,$rep,$label,$rc,,,,,,,," >> "$OUT/memory/runs.csv"
		fi
		cleanup_fs
	done < "$list.shuf"
}

# ---------------------------------------------------------------- disk
suite_disk() {
	mkdir -p "$OUT/disk/raw"
	local reps=${DISK_REPS:-$REPS}
	printf 'fs,rep,pattern,n,size,logical_bytes,create_ms,unlink_ms,used_before,used_create,used_unlink,img_before,img_create,img_unlink,disk_dev_create,disk_read_create,disk_write_create,disk_dev_unlink,disk_read_unlink,disk_write_unlink\n' > "$OUT/disk/results.csv"
	local patterns=("small64:50000:64:64" "small4k:20000:4096:64" "large64m:1:67108864:1")
	local rep fs fs_order pat label n s dirs
	for rep in $(seq 1 "$reps"); do
		fs_order=$(shuffle_words $((SEED + 400 + rep)) $FS_LIST)
		for fs in $fs_order; do
			for p in "${patterns[@]}"; do
				pat=${p%%:*}
				IFS=: read -r _ n s dirs <<< "$p"
				label="disk-${fs}-${pat}-r${rep}"
				log "disk $fs $pat r$rep"
				if ! mount_fs "$fs" "disk-${pat}-${fs}-r${rep}"; then
					echo "mount failed disk $fs $pat r$rep" >> "$OUT/errors.log"
					continue
				fi
				local used0 used1 used2 img0 img1 img2 snap0 snap1 snap2
				# Flush setup (mkfs/image creation) outside the measured window.
				sync
				used0=$(fs_used_bytes)
				img0=$(image_alloc_bytes)
				snap0="$OUT/disk/raw/${label}-before.diskstats"
				snap1="$OUT/disk/raw/${label}-after-create.diskstats"
				snap2="$OUT/disk/raw/${label}-after-unlink.diskstats"
				cp /proc/diskstats "$snap0"
				local t0 t1 t2
				t0=$(now_ns)
				if ! append_bench "$OUT/disk/bench.csv" disk "$fs" "$rep" "$pat-create" 1800 -- \
					-d "$MNT" -n "$n" -t 1 -s "$s" --dirs "$dirs" --ops create; then
					echo "disk create failed $fs $pat r$rep" >> "$OUT/errors.log"
				fi
				sync
				t1=$(now_ns)
				used1=$(fs_used_bytes)
				img1=$(image_alloc_bytes)
				cp /proc/diskstats "$snap1"
				t2=$(now_ns)
				if ! append_bench "$OUT/disk/bench.csv" disk "$fs" "$rep" "$pat-unlink" 1800 -- \
					-d "$MNT" -n "$n" -t 1 -s "$s" --dirs "$dirs" --ops unlink; then
					echo "disk unlink failed $fs $pat r$rep" >> "$OUT/errors.log"
				fi
				sync
				local t3
				t3=$(now_ns)
				used2=$(fs_used_bytes)
				img2=$(image_alloc_bytes)
				cp /proc/diskstats "$snap2"
				local devc rc wc devu ru wu
				read -r devc rc wc <<< "$(diskstat_delta "$snap0" "$snap1")"
				read -r devu ru wu <<< "$(diskstat_delta "$snap1" "$snap2")"
				printf '%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s\n' \
					"$fs" "$rep" "$pat" "$n" "$s" "$((n * s))" \
					"$(to_ms "$t0" "$t1")" "$(to_ms "$t2" "$t3")" \
					"$used0" "$used1" "$used2" "$img0" "$img1" "$img2" \
					"$devc" "$rc" "$wc" "$devu" "$ru" "$wu" >> "$OUT/disk/results.csv"
				cleanup_fs
			done
		done
	done
}

# ---------------------------------------------------------------- workloads
prepare_workloads() {
	local workloads=${WORKLOADS:-"npm pnpm cargo"}
	NPM_CACHE="$WORK/npm-cache"
	PNPM_STORE="$WORK/pnpm-store"
	CARGO_HOME_WARM="$WORK/cargo-home"
	OSS_REF="$WORK/oss-ref.git"
	TMPL="$WORK/template"
	OSS_COMMIT=""
	GIT_SRC="$WORK/git-src"
	AGENT_SRC="$WORK/agent-src"
	mkdir -p "$TMPL" "$NPM_CACHE" "$PNPM_STORE" "$CARGO_HOME_WARM"
	if [[ " $workloads " == *" npm "* || " $workloads " == *" pnpm "* ]]; then
		cat > "$TMPL/package.json" <<'JSON'
{
  "name": "ci-os-fs-body-probe",
  "version": "1.0.0",
  "private": true,
  "dependencies": {
    "typescript": "^5.4.0",
    "lodash": "^4.17.21",
    "esbuild": "^0.25.0",
    "express": "^4.19.2",
    "react": "^18.3.1",
    "react-dom": "^18.3.1",
    "eslint": "^9.0.0",
    "prettier": "^3.2.5",
    "vite": "^6.0.0",
    "@types/node": "^22.0.0"
  }
}
JSON
	fi
	if [[ " $workloads " == *" npm "* ]]; then
		log "prepare npm cache and lockfile"
		local warm="$WORK/npm-warm"
		rm -rf "$warm"
		mkdir -p "$warm"
		cp "$TMPL/package.json" "$warm/package.json"
		( cd "$warm" && CI=false npm install --ignore-scripts --no-audit --no-fund --cache "$NPM_CACHE" >/dev/null )
		cp "$warm/package-lock.json" "$TMPL/package-lock.json"
		( cd "$warm" && rm -rf node_modules && CI=false npm ci --offline --ignore-scripts --no-audit --no-fund --cache "$NPM_CACHE" >/dev/null )
		rm -rf "$warm"
	fi
	if [[ " $workloads " == *" pnpm "* ]]; then
		log "prepare pnpm store and lockfile"
		local warm="$WORK/pnpm-warm"
		rm -rf "$warm"
		mkdir -p "$warm"
		cp "$TMPL/package.json" "$warm/package.json"
		( cd "$warm" && CI=false timeout 300 pnpm install --ignore-scripts --store-dir "$PNPM_STORE" --reporter=append-only >/dev/null )
		cp "$warm/pnpm-lock.yaml" "$TMPL/pnpm-lock.yaml"
		( cd "$warm" && rm -rf node_modules && CI=false timeout 300 pnpm install --offline --ignore-scripts --store-dir "$PNPM_STORE" --frozen-lockfile --reporter=append-only >/dev/null )
		rm -rf "$warm"
	fi
	if [[ " $workloads " == *" cargo "* ]]; then
		log "prepare cargo registry and pinned repo"
		if [ ! -d "$OSS_REF" ]; then
			git clone -q --bare "${OSS_REPO:-https://github.com/BurntSushi/ripgrep}" "$OSS_REF" || return 1
		fi
		OSS_COMMIT=$(git -C "$OSS_REF" rev-parse --verify -q 'HEAD^{commit}') || return 1
		git -C "$OSS_REF" update-ref refs/heads/pinned "$OSS_COMMIT" || return 1
		local warm="$WORK/cargo-warm"
		rm -rf "$warm"
		git clone -q --depth 1 --branch pinned "file://$OSS_REF" "$warm" || return 1
		( cd "$warm" && CARGO_HOME="$CARGO_HOME_WARM" cargo fetch >/dev/null &&
			CARGO_HOME="$CARGO_HOME_WARM" CARGO_NET_OFFLINE=true cargo build --quiet >/dev/null &&
			CARGO_HOME="$CARGO_HOME_WARM" CARGO_NET_OFFLINE=true cargo test --quiet --no-run >/dev/null ) || return 1
		rm -rf "$warm"
	fi
	if [[ " $workloads " == *" git "* ]]; then
		log "prepare git source"
		rm -rf "$GIT_SRC"
		mkdir -p "$GIT_SRC"
		python3 - "$GIT_SRC" <<'PY' || return 1
import os, random, sys
root = sys.argv[1]
rnd = random.Random(42)
dirs = [f"src/mod{i:03d}" for i in range(80)] + [f"pkg/p{i:03d}" for i in range(40)]
for d in dirs:
    os.makedirs(os.path.join(root, d), exist_ok=True)
n = 0
for d in dirs:
    for i in range(50):
        size = rnd.choice([0, 32, 128, 512, 2048, 8192, 32768, 65536])
        with open(os.path.join(root, d, f"f{i:03d}.txt"), "wb") as f:
            f.write((f"file {n} " * 32).encode()[:size].ljust(size, b"x"))
        n += 1
print("git source files", n)
PY
		( cd "$GIT_SRC" && git init -q && git add -A &&
		  git -c user.email=ci@example.invalid -c user.name=ci commit -qm init ) || return 1
	fi
	if [[ " $workloads " == *" agent "* ]]; then
		log "prepare agent source"
		rm -rf "$AGENT_SRC"
		mkdir -p "$AGENT_SRC"
		python3 - "$AGENT_SRC" <<'PY' || return 1
import os, random, sys
root = sys.argv[1]
rnd = random.Random(7)
for d in range(120):
    dp = os.path.join(root, f"pkg/mod{d:03d}")
    os.makedirs(dp, exist_ok=True)
    for i in range(24):
        size = rnd.choice([0, 64, 512, 2048, 8192, 32768])
        with open(os.path.join(dp, f"f{i:03d}.txt"), "wb") as f:
            f.write((f"agent {d} {i} " * 16).encode()[:size].ljust(size, b"x"))
PY
	fi
	export NPM_CACHE PNPM_STORE CARGO_HOME_WARM OSS_REF OSS_COMMIT TMPL GIT_SRC AGENT_SRC
	echo "$OSS_COMMIT" > "$OUT/workloads/oss-commit.txt" 2>/dev/null || true
}

workload_cell_exec() { # fs workload rep rd
	local fs=$1 wk=$2 rep=$3 rd=$4
	mkdir -p "$rd"
	local steps="$rd/steps.csv"
	printf 'fs,workload,rep,step,rc,elapsed_ms,elapsed_s,user_s,sys_s,maxrss_kb,fs_in_blocks,fs_out_blocks\n' > "$steps"
	local timefile="$rd/step.time"
	time_step() { # name cmd...
		local name=$1 rc t0 t1
		shift
		t0=$(now_ns)
		/usr/bin/time -f '%e,%U,%S,%M,%I,%O' -o "$timefile" "$@"
		rc=$?
		t1=$(now_ns)
		local e u s rss ib ob
		IFS=, read -r e u s rss ib ob <<< "$(tail -1 "$timefile")"
		printf '%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s\n' \
			"$fs" "$wk" "$rep" "$name" "$rc" "$(to_ms "$t0" "$t1")" \
			"${e:-0}" "${u:-0}" "${s:-0}" "${rss:-0}" "${ib:-0}" "${ob:-0}" >> "$steps"
		return $rc
	}
	local ws="$MNT/ws"
	mkdir -p "$ws"
	local trc=0
	case "$wk" in
	npm)
		cd "$ws" || return 1
		time_step npm-ci env CI=false npm ci --offline --ignore-scripts --no-audit --no-fund --cache "$NPM_CACHE" > "$rd/npm.log" 2>&1
		trc=$?
		[ "$trc" -eq 0 ] || return "$trc"
		;;
	pnpm)
		cd "$ws" || return 1
		time_step pnpm-install env CI=false pnpm install --offline --ignore-scripts --store-dir "$PNPM_STORE" --frozen-lockfile --reporter=append-only > "$rd/pnpm.log" 2>&1
		trc=$?
		[ "$trc" -eq 0 ] || return "$trc"
		;;
	cargo)
		local repo="$ws/oss"
		export CARGO_HOME="$CARGO_HOME_WARM" CARGO_NET_OFFLINE=true CARGO_TERM_COLOR=never
		time_step oss-clone git clone -q --depth 1 --branch pinned "file://$OSS_REF" "$repo" > "$rd/cargo.log" 2>&1 || return 1
		time_step oss-status bash -c "cd '$repo' && git status --porcelain >/dev/null" >> "$rd/cargo.log" 2>&1 || return 1
		time_step oss-checkout bash -c "cd '$repo' && git checkout -q -- ." >> "$rd/cargo.log" 2>&1 || return 1
		time_step oss-clean-build bash -c "cd '$repo' && cargo build --quiet" >> "$rd/cargo.log" 2>&1 || return 1
		local f
		f=$(cd "$repo" && find crates -name '*.rs' | LC_ALL=C sort | head -1)
		[ -n "$f" ] || return 4
		printf '\n// fs-body incremental marker\n' >> "$repo/$f" || return 4
		time_step oss-incremental-build bash -c "cd '$repo' && cargo build --quiet" >> "$rd/cargo.log" 2>&1 || return 1
		time_step oss-test bash -c "cd '$repo' && cargo test --quiet --no-run" >> "$rd/cargo.log" 2>&1 || return 1
		;;
	git)
		local repo="$ws/repo"
		time_step git-clone git clone -q "$GIT_SRC" "$repo" > "$rd/git.log" 2>&1 || return 1
		time_step git-status bash -c "cd '$repo' && git status --porcelain >/dev/null" >> "$rd/git.log" 2>&1 || return 1
		time_step git-checkout bash -c "cd '$repo' && git checkout -q -- ." >> "$rd/git.log" 2>&1 || return 1
		time_step git-worktree bash -c "cd '$repo' && git worktree add -q ../git-wt HEAD" >> "$rd/git.log" 2>&1 || return 1
		time_step git-worktree-remove bash -c "cd '$repo' && git worktree remove --force ../git-wt" >> "$rd/git.log" 2>&1 || return 1
		;;
	agent)
		local repo="$ws/agent"
		time_step agent-copy cp -a "$AGENT_SRC" "$repo" > "$rd/agent.log" 2>&1 || return 1
		time_step agent-list bash -c "cd '$repo' && rg --files . >/dev/null" >> "$rd/agent.log" 2>&1 || return 1
		time_step agent-grep bash -c "cd '$repo' && rg -l 'agent' . >/dev/null" >> "$rd/agent.log" 2>&1 || return 1
		time_step agent-read bash -c "cd '$repo' && find . -type f | LC_ALL=C sort | head -n 2000 | xargs -r cat >/dev/null" >> "$rd/agent.log" 2>&1 || return 1
		time_step agent-edit python3 - "$repo" <<'PY' >> "$rd/agent.log" 2>&1 || return 1
import os, sys, tempfile
root = sys.argv[1]
n = 0
for dp, _, fns in os.walk(root):
    for fn in sorted(fns):
        p = os.path.join(dp, fn)
        if n >= 500:
            break
        with open(p, "rb") as f:
            data = f.read()
        fd, tmp = tempfile.mkstemp(dir=dp)
        with os.fdopen(fd, "wb") as f:
            f.write(data + b"\n# agent edit\n")
        os.replace(tmp, p)
        n += 1
    if n >= 500:
        break
PY
		;;
	*)
		return 2
		;;
	esac
	if is_tmpdskfs_fs "$fs"; then
		python3 - "$ws" "$fs" "$wk" "$rep" "$rd/names.csv" <<'PY' || true
import collections, os, sys
root, fs, wk, rep, out = sys.argv[1:]
hist = collections.Counter()
for dp, dn, fn in os.walk(root):
    for name in dn + fn:
        hist[len(name.encode("utf-8", "surrogateescape"))] += 1
with open(out, "w") as f:
    for n in sorted(hist):
        f.write(f"{fs},{wk},{rep},{n},{hist[n]}\n")
PY
	fi
	return 0
}

mount_named_fs() { # cfg label
	local cfg=$1 label=$2
	TMPDSKFS_MOUNT_OPTS=""
	case "$cfg" in
	single|tmpdskfs|tmpdskfs_old) mount_fs "$cfg" "$label" ;;
	ext4|ext4_loop|ext4_nojrnl|tmpfs) mount_fs "$cfg" "$label" ;;
	*) return 1 ;;
	esac
}

suite_workloads() {
	mkdir -p "$OUT/workloads/cells"
	local workloads=${WORKLOADS:-"npm pnpm cargo"}
	local reps=${WORKLOAD_REPS:-3}
	prepare_workloads || { echo "workload prep failed" >> "$OUT/errors.log"; return 1; }
	export NPM_CACHE PNPM_STORE CARGO_HOME_WARM OSS_REF OSS_COMMIT TMPL WORKLOADS
	local list="$WORK/workload-order.txt"
	: > "$list"
	local rep wk fs
	for rep in $(seq 1 "$reps"); do
		for wk in $workloads; do
			for fs in $FS_LIST; do echo "$rep|$wk|$fs" >> "$list"; done
		done
	done
	python3 - "$SEED" "$list" > "$list.shuf" <<'PY'
import random, sys
seed, p = int(sys.argv[1]), sys.argv[2]
lines = [l.strip() for l in open(p) if l.strip()]
random.Random(seed).shuffle(lines)
print("\n".join(lines))
PY
	printf 'fs,workload,rep,label,rc,exit,elapsed_s,user_s,sys_s,maxrss_kb,peak_kb,oom_kill\n' > "$OUT/workloads/cells.csv"
	printf 'fs,workload,rep,locks,extents,backing_calls,copy_events,copy_bytes,bounce_bytes,temp_alloc_bytes\n' > "$OUT/workloads/data-counters.csv"
	printf 'fs,workload,rep,len,count\n' > "$OUT/workloads/names.csv"
	printf 'workload,rep,files,e0,e1,e2,e3,e4,e5,e6,e7,e8,e9,e10,e11,e12,e13,e14,e15\n' > "$OUT/workloads/file-hist.csv"
	printf 'workload,rep,read_folios,read_bytes,wp_folios,wp_bytes\n' > "$OUT/workloads/mmap-stats.csv"
	local LP=/sys/module/tmpdskfs/parameters
	while IFS='|' read -r rep wk fs; do
		[ -n "${fs:-}" ] || continue
		local label="wl-${wk}-${fs}-r${rep}"
		local rd="$OUT/workloads/cells/$label"
		mkdir -p "$rd"
		log "workload $wk $fs r$rep"
		if ! mount_named_fs "$fs" "workload-${wk}-${fs}-r${rep}"; then
			echo "$fs,$wk,$rep,$label,mount_failed,,,,,,,," >> "$OUT/workloads/cells.csv"
			continue
		fi
		mkdir -p "$MNT/ws"
		export WORK MNT KO BENCH MEMRUN FS_LIST
		case "$wk" in
		npm)
			cp "$TMPL/package.json" "$TMPL/package-lock.json" "$MNT/ws/" || true ;;
		pnpm)
			cp "$TMPL/package.json" "$TMPL/pnpm-lock.yaml" "$MNT/ws/" || true ;;
		esac
		local want_stats=${WORKLOAD_DATA_COUNTERS:-0}
		if is_tmpdskfs_fs "$fs" && { [ "$want_stats" = 1 ] || [ "${WORKLOAD_MMAP_STATS:-0}" = 1 ]; } && [ -w "$LP/tmpdskfs_stats_enable" ]; then
			echo 1 > "$LP/tmpdskfs_stats_enable"
			echo 1 > "$LP/tmpdskfs_data_stats_reset"
		fi
		MEM_CELL_TIMEOUT="${WORKLOAD_CELL_TIMEOUT:-600}" \
			bash "$MEMRUN" "${WORKLOAD_MEM_LIMIT:-8G}" "$label" "$rd" -- \
			bash "$SELF" --workload-cell "$fs" "$wk" "$rep" "$rd" \
			> "$rd/stdout.log" 2> "$rd/stderr.log"
		local rc=$?
		if is_tmpdskfs_fs "$fs"; then
			[ -f "$rd/names.csv" ] && cat "$rd/names.csv" >> "$OUT/workloads/names.csv"
			if [ -r "$LP/tmpdskfs_file_hist" ]; then
				printf '%s,%s,%s\n' "$wk" "$rep" "$(cat "$LP/tmpdskfs_file_hist")" >> "$OUT/workloads/file-hist.csv"
			fi
			if [ "${WORKLOAD_MMAP_STATS:-0}" = 1 ] && [ -r "$LP/tmpdskfs_mmap_stats" ]; then
				printf '%s,%s,%s\n' "$wk" "$rep" "$(cat "$LP/tmpdskfs_mmap_stats")" >> "$OUT/workloads/mmap-stats.csv"
			fi
		fi
		if [ "$want_stats" = 1 ] && is_tmpdskfs_fs "$fs"; then
			local rs
			rs=$(cat "$LP/tmpdskfs_data_stats" 2>/dev/null || true)
			if [ -n "$rs" ]; then
				printf '%s,%s,%s,%s\n' "$fs" "$wk" "$rep" "$(stats_values "$rs")" >> "$OUT/workloads/data-counters.csv"
			fi
		fi
		if [ -f "$rd/$label.time" ]; then
			python3 - "$rd/$label.time" "$fs" "$wk" "$rep" "$label" "$rc" >> "$OUT/workloads/cells.csv" <<'PY'
import sys
p, fs, wk, rep, label, rc = sys.argv[1:]
elapsed = user = sysx = rss = peak = oom = exitv = ""
first = True
for line in open(p, errors="replace"):
    line = line.strip()
    if not line:
        continue
    if first and "," in line:
        parts = line.split(",")
        if len(parts) >= 5:
            elapsed, user, sysx, rss = parts[1], parts[2], parts[3], parts[4]
        first = False
        continue
    if line.startswith("peak_kb="):
        peak = line.split("=", 1)[1]
    elif line.startswith("oom_kill="):
        oom = line.split("=", 1)[1]
    elif line.startswith("exit="):
        exitv = line.split("=", 1)[1]
print(f"{fs},{wk},{rep},{label},{rc},{exitv},{elapsed},{user},{sysx},{rss},{peak},{oom}")
PY
		else
			echo "$fs,$wk,$rep,$label,$rc,,,,,,,," >> "$OUT/workloads/cells.csv"
		fi
		cleanup_fs
	done < "$list.shuf"
}

# ---------------------------------------------------------------- isolation
suite_par() {
	mkdir -p "$OUT/par"
	[ -x "$PAR" ] || { echo "missing $PAR" >> "$OUT/errors.log"; return 1; }
	local reps=${PAR_REPS:-2}
	local iters=${PAR_ITERS:-100}
	local size=${PAR_SIZE:-65536}
	local threads_list=${PAR_THREADS:-"1 2 4 8 16 32"}
	printf 'fs,rep,mode,threads,ops,bytes,mean_ns,mb_per_s,errors,locks,extents,backing_calls,copy_events,copy_bytes,bounce_bytes,temp_alloc_bytes,lock_contended,lock_wait_ns,p50_ns,p95_ns,p99_ns\n' > "$OUT/par/results.csv"
	local rep fs T fs_order mode tmp extra
	for rep in $(seq 1 "$reps"); do
		fs_order=$(shuffle_words $((SEED + 400 + rep)) $FS_LIST)
		for fs in $fs_order; do
			if ! mount_fs "$fs" "par-$fs-r$rep"; then
				echo "mount failed par $fs r$rep" >> "$OUT/errors.log"
				continue
			fi
			if [ "$fs" = tmpdskfs ] && [ -w /sys/module/tmpdskfs/parameters/tmpdskfs_stats_enable ]; then
				echo 1 > /sys/module/tmpdskfs/parameters/tmpdskfs_stats_enable
			fi
			for T in $threads_list; do
				for mode in same_file_read same_file_write same_file_write_off \
					same_dir_inode_read same_dir_inode_write \
					diff_inode_read diff_inode_write diff_inode_append \
					diff_inode_write_rand \
					same_dir_create diff_dir_create diff_dir_mixed \
					same_dir_rename diff_dir_rename \
					same_dir_unlink diff_dir_unlink; do
					log "par $fs r$rep t$T $mode"
					tmp="$OUT/par/.run.csv"
					extra=""
					[ "$fs" = tmpdskfs ] && extra="--stats"
					if ! timeout 120 "$PAR" -d "$MNT/par" --mode "$mode" \
						-t "$T" -n "$iters" -s "$size" $extra > "$tmp" 2>> "$OUT/errors.log"; then
						echo "par failed $fs r$rep t$T $mode" >> "$OUT/errors.log"
					fi
					local row
					row=$(tail -1 "$tmp" 2>/dev/null)
					if [ -n "$row" ]; then
						printf '%s,%s,%s\n' "$fs" "$rep" "$row" >> "$OUT/par/results.csv"
					fi
				done
			done
			rm -f "$OUT/par/.run.csv"
			cleanup_fs
		done
	done

	# Host backing-inode serialization probe (ext4 on the runner workspace):
	# same_inode is the single backing-file model; diff_inode is independent
	# backing inodes. This isolates the host inode lock from the Core lock.
	if [ -x "$PWRITE" ]; then
		printf 'rep,mode,threads,ops,size,mean_ns,mb_per_s,errors,p50_ns,p95_ns,p99_ns\n' > "$OUT/par/host-inode.csv"
		local htmp="$WORK/host-par.$$.csv" hrow
		for rep in $(seq 1 "$reps"); do
			rm -rf "$WORK/host-par"
			for mode in same_inode diff_inode; do
				for T in $threads_list; do
					log "host par r$rep t$T $mode"
					if timeout 120 "$PWRITE" -d "$WORK/host-par" --mode "$mode" \
						-t "$T" -n "$iters" -s "$size" > "$htmp" 2>> "$OUT/errors.log"; then
						hrow=$(tail -1 "$htmp" 2>/dev/null)
						[ -n "$hrow" ] && printf '%s,%s\n' "$rep" "$hrow" >> "$OUT/par/host-inode.csv"
					else
						echo "host par failed $mode t$T r$rep" >> "$OUT/errors.log"
					fi
				done
			done
			rm -rf "$WORK/host-par"
		done
		rm -f "$htmp"
	fi
}

# ---------------------------------------------------------------- lifecycle
suite_lifecycle() {
	mkdir -p "$OUT/lifecycle"
	local reps=${LIFE_REPS:-3}
	local n=${LIFE_FILES:-2000}
	local dirs=${LIFE_DIRS:-32}
	local src="$WORK/life-src"
	local mnt="$MNT"
	rm -rf "$src" "$mnt"
	mkdir -p "$src" "$mnt"
	local per=$(( (n + dirs - 1) / dirs )) d f
	for d in $(seq 1 "$dirs"); do
		mkdir -p "$src/d$d"
		for f in $(seq 1 "$per"); do
			[ $(( (d - 1) * per + f )) -gt "$n" ] && break
			printf 'life %d/%d\n' "$d" "$f" > "$src/d$d/f$f"
		done
	done
	dd if=/dev/urandom of="$src/blob.bin" bs=1K count=1024 status=none
	printf 'fs,rep,image_ms,mount_ms,populate_ms,export_ms,destroy_ms,total_ms\n' > "$OUT/lifecycle/results.csv"
	local img="$WORK/life-$$.img"
	# One module load is per-job setup, like the real CI runner; unload at end.
	if [[ " $FS_LIST " == *" tmpdskfs "* ]]; then
		cleanup_fs
		mkdir -p "$MNT"
		local mt0 mt1
		mt0=$(now_ns)
		insmod "$KO" tmpdskfs_mem_blocks=0 2>/dev/null || insmod "$KO" || true
		mt1=$(now_ns)
		printf 'module_load_ms=%d\n' "$(to_ms "$mt0" "$mt1")" > "$OUT/lifecycle/module.txt"
	fi
	local rep fs fs_order t0 t1 t2 t3 t4 t5
	for rep in $(seq 1 "$reps"); do
		fs_order=$(shuffle_words $((SEED + 600 + rep)) $FS_LIST)
		for fs in $fs_order; do
			[ "$fs" = tmpdskfs_old ] && continue
			log "lifecycle $fs r$rep"
			if mountpoint -q "$mnt" 2>/dev/null; then umount "$mnt" 2>/dev/null || true; fi
			rm -rf "$mnt"/* "$mnt"/.[!.]* 2>/dev/null || true
			rm -f "$img" "$img".priv.*
			t0=$(now_ns)
			case "$fs" in
			ext4)
				truncate -s "${IMG_MB}M" "$img" || { echo "lifecycle image failed ext4" >> "$OUT/errors.log"; continue; }
				mkfs.ext4 -q -F "$img" || { echo "lifecycle mkfs failed" >> "$OUT/errors.log"; continue; }
				;;
			tmpdskfs)
				truncate -s "${IMG_MB}M" "$img" || { echo "lifecycle image failed tmpdskfs" >> "$OUT/errors.log"; continue; }
				;;
			tmpfs) : ;;
			esac
			t1=$(now_ns)
			case "$fs" in
			ext4) mount -o loop "$img" "$mnt" || { echo "lifecycle mount failed ext4" >> "$OUT/errors.log"; continue; } ;;
			tmpfs) mount -t tmpfs -o size="$TMPFS_SIZE" tmpfs "$mnt" || { echo "lifecycle mount failed tmpfs" >> "$OUT/errors.log"; continue; } ;;
			tmpdskfs) mount -t tmpdskfs "$img" "$mnt" || { echo "lifecycle mount failed tmpdskfs" >> "$OUT/errors.log"; continue; } ;;
			esac
			t2=$(now_ns)
			cp -a "$src/." "$mnt/" || { echo "lifecycle populate failed $fs" >> "$OUT/errors.log"; }
			t3=$(now_ns)
			tar -C "$mnt" -cf /dev/null . || { echo "lifecycle export failed $fs" >> "$OUT/errors.log"; }
			t4=$(now_ns)
			sync
			umount "$mnt" 2>/dev/null || true
			rm -f "$img" "$img".priv.*
			t5=$(now_ns)
			printf '%s,%s,%s,%s,%s,%s,%s,%s\n' 				"$fs" "$rep" "$(to_ms "$t0" "$t1")" "$(to_ms "$t1" "$t2")" 				"$(to_ms "$t2" "$t3")" "$(to_ms "$t3" "$t4")" 				"$(to_ms "$t4" "$t5")" "$(to_ms "$t0" "$t5")" >> "$OUT/lifecycle/results.csv"
		done
	done
	rm -rf "$src" "$mnt" "$img" "$img".priv.*
}

# ---------------------------------------------------------------- longrun
suite_longrun() {
	mkdir -p "$OUT/longrun"
	local reps=${LONGRUN_REPS:-1}
	local cycles=${LONGRUN_CYCLES:-5}
	local files=${LONGRUN_FILES:-5000}
	local size=${LONGRUN_SIZE:-4096}
	local dirs=${LONGRUN_DIRS:-32}
	local npm_cycles=${LONGRUN_NPM_CYCLES:-3}
	printf 'fs,rep,cycle,files,size,create_ms,unlink_ms,img_after_create,img_after_unlink,used_after_create,used_after_unlink\n' > "$OUT/longrun/churn.csv"
	printf 'fs,rep,cycle,img_after_cycle,img_delta,used_after_cycle,ws_bytes,npm_ms,rc\n' > "$OUT/longrun/npm-cycles.csv"
	local rep fs fs_order cy t0 t1 t2 img1 img2 u1 u2
	for rep in $(seq 1 "$reps"); do
		fs_order=$(shuffle_words $((SEED + 700 + rep)) $FS_LIST)
		for fs in $fs_order; do
			[ "$fs" = tmpdskfs_old ] && continue
			log "longrun churn $fs r$rep"
			if ! mount_fs "$fs" "longrun-churn-$fs-r$rep"; then
				echo "mount failed longrun $fs r$rep" >> "$OUT/errors.log"
				continue
			fi
			for cy in $(seq 1 "$cycles"); do
				t0=$(now_ns)
				timeout 600 "$BENCH" -d "$MNT/churn" -n "$files" -t 1 -s "$size" --dirs "$dirs" --ops create >/dev/null 2>&1 || echo "longrun create failed $fs c$cy" >> "$OUT/errors.log"
				t1=$(now_ns)
				img1=$(image_alloc_bytes); u1=$(fs_used_bytes)
				timeout 600 "$BENCH" -d "$MNT/churn" -n "$files" -t 1 -s "$size" --dirs "$dirs" --ops unlink >/dev/null 2>&1 || echo "longrun unlink failed $fs c$cy" >> "$OUT/errors.log"
				sync
				t2=$(now_ns)
				img2=$(image_alloc_bytes); u2=$(fs_used_bytes)
				printf '%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s\n' "$fs" "$rep" "$cy" "$files" "$size" 					"$(to_ms "$t0" "$t1")" "$(to_ms "$t1" "$t2")" "$img1" "$img2" "$u1" "$u2" >> "$OUT/longrun/churn.csv"
			done
			cleanup_fs
		done
	done

	# Repeated npm ci in one persistent workspace: a real long-lived agent
	# workspace pattern (dependency tree removed and recreated every cycle).
	if [ "${LONGRUN_NPM:-0}" = 1 ]; then
		mkdir -p "$OUT/workloads"
		WORKLOADS=npm prepare_workloads || { echo "longrun npm prep failed" >> "$OUT/errors.log"; }
		export NPM_CACHE TMPL
		local nfs_order nfs="$FS_LIST"
		for rep in $(seq 1 "$reps"); do
			nfs_order=$(shuffle_words $((SEED + 710 + rep)) $nfs)
			for fs in $nfs_order; do
				[ "$fs" = tmpdskfs_old ] && continue
				log "longrun npm $fs r$rep"
				if ! mount_fs "$fs" "longrun-npm-$fs-r$rep"; then
					echo "mount failed longrun npm $fs r$rep" >> "$OUT/errors.log"
					continue
				fi
				mkdir -p "$MNT/ws"
				cp "$TMPL/package.json" "$TMPL/package-lock.json" "$MNT/ws/" || true
				local prev=0 img ws used rc npm_ms
				for cy in $(seq 1 "$npm_cycles"); do
					t0=$(now_ns)
					( cd "$MNT/ws" && CI=false timeout 300 npm ci --offline --ignore-scripts --no-audit --no-fund --cache "$NPM_CACHE" >/dev/null 2>&1 )
					rc=$?
					t1=$(now_ns)
					npm_ms=$(to_ms "$t0" "$t1")
					sync
					img=$(image_alloc_bytes); used=$(fs_used_bytes)
					ws=$(du -sb "$MNT/ws" 2>/dev/null | awk '{print $1}')
					printf '%s,%s,%s,%s,%s,%s,%s,%s,%s\n' "$fs" "$rep" "$cy" "$img" "$((img - prev))" "$used" "${ws:-0}" "$npm_ms" "$rc" >> "$OUT/longrun/npm-cycles.csv"
					prev=$img
					rm -rf "$MNT/ws/node_modules"
				done
				cleanup_fs
			done
		done
	fi
}

# ---------------------------------------------------------------- mmap
suite_mmap() {
	mkdir -p "$OUT/mmap/raw"
	[ -x "$MMAP" ] || { echo "missing $MMAP" >> "$OUT/errors.log"; return 1; }
	local reps=${MMAP_REPS:-3}
	local files=${MMAP_FILES:-128}
	local size=${MMAP_SIZE:-65536}
	local label_cfg="files${files}-size${size}"
	printf 'fs,rep,label,op,files,size,pages,bytes,ns,ns_per_page,errors\n' > "$OUT/mmap/results.csv"
	local rep fs fs_order
	for rep in $(seq 1 "$reps"); do
		fs_order=$(shuffle_words $((SEED + 500 + rep)) $FS_LIST)
		for fs in $fs_order; do
			log "mmap $fs r$rep"
			if ! mount_fs "$fs" "mmap-$fs-r$rep"; then
				echo "mount failed mmap $fs r$rep" >> "$OUT/errors.log"
				continue
			fi
			timeout 120 "$MMAP" -d "$MNT/mm" --op prepare -n "$files" -s "$size" \
				> "$OUT/mmap/raw/${fs}-r${rep}-prepare.csv" 2>> "$OUT/errors.log" || \
				echo "mmap prepare failed $fs r$rep" >> "$OUT/errors.log"
			for step in cold warm; do
				timeout 120 "$MMAP" -d "$MNT/mm" --op read -n "$files" -s "$size" \
					> "$OUT/mmap/raw/${fs}-r${rep}-read-${step}.csv" 2>> "$OUT/errors.log" || \
					echo "mmap read $step failed $fs r$rep" >> "$OUT/errors.log"
				tail -n +2 "$OUT/mmap/raw/${fs}-r${rep}-read-${step}.csv" 2>/dev/null | \
					sed "s/^/$fs,$rep,$step,/" >> "$OUT/mmap/results.csv"
			done
			timeout 120 "$MMAP" -d "$MNT/mm" --op write -n "$files" -s "$size" \
				> "$OUT/mmap/raw/${fs}-r${rep}-write.csv" 2>> "$OUT/errors.log" || \
				echo "mmap write failed $fs r$rep" >> "$OUT/errors.log"
			tail -n +2 "$OUT/mmap/raw/${fs}-r${rep}-write.csv" 2>/dev/null | \
				sed "s/^/$fs,$rep,write,/" >> "$OUT/mmap/results.csv"
			cleanup_fs
		done
	done
}

# ---------------------------------------------------------------- pnpm probe
suite_pnpmprobe() {
	mkdir -p "$OUT/pnpmprobe"
	local reps=${PNPMPROBE_REPS:-3}
	if [ ! -f "$WORK/template/package.json" ] || [ ! -f "$WORK/template/pnpm-lock.yaml" ] || [ ! -d "$WORK/pnpm-store" ]; then
		log "pnpmprobe prepare store/template"
		WORKLOADS=pnpm prepare_workloads || {
			echo "pnpmprobe prep failed" >> "$OUT/errors.log"
			return 1
		}
	else
		TMPL="$WORK/template"
		PNPM_STORE="$WORK/pnpm-store"
	fi
	export PNPM_STORE TMPL
	local LP=/sys/module/tmpdskfs/parameters
	printf 'fs,rep,run,rc,elapsed_s,user_s,sys_s,maxrss_kb\n' > "$OUT/pnpmprobe/runs.csv"
	printf 'fs,rep,run,locks,extents,backing_calls,copy_events,copy_bytes,bounce_bytes,temp_alloc_bytes\n' > "$OUT/pnpmprobe/data-counters.csv"
	local rep fs run rc
	for rep in $(seq 1 "$reps"); do
		for fs in $FS_LIST; do
			if ! mount_fs "$fs" "pnpmprobe-${fs}-r${rep}"; then
				echo "mount failed pnpmprobe $fs r$rep" >> "$OUT/errors.log"
				continue
			fi
			if [ "$fs" = tmpdskfs ] && [ -w /sys/module/tmpdskfs/parameters/tmpdskfs_stats_enable ]; then
				echo 1 > /sys/module/tmpdskfs/parameters/tmpdskfs_stats_enable
			fi
			for run in clean strace; do
				rm -rf "$MNT/ws"
				mkdir -p "$MNT/ws"
				cp "$TMPL/package.json" "$TMPL/pnpm-lock.yaml" "$MNT/ws/" || continue
				local log="$OUT/pnpmprobe/${fs}-r${rep}-${run}.log"
				local tf="$OUT/pnpmprobe/${fs}-r${rep}-${run}.time"
				local sf="$OUT/pnpmprobe/strace-${fs}-r${rep}.txt"
				if [ "$fs" = tmpdskfs ] && [ -w "$LP/tmpdskfs_data_stats_reset" ]; then
					echo 1 > "$LP/tmpdskfs_data_stats_reset"
				fi
				log "pnpmprobe $fs r$rep $run"
				if [ "$run" = clean ]; then
					( cd "$MNT/ws" && /usr/bin/time -f '%e,%U,%S,%M' -o "$tf" \
						timeout 120 env CI=false pnpm install --offline --ignore-scripts \
						--store-dir "$PNPM_STORE" --frozen-lockfile \
						--reporter=append-only ) > "$log" 2>&1
					rc=$?
				else
					( cd "$MNT/ws" && /usr/bin/time -f '%e,%U,%S,%M' -o "$tf" \
						timeout 180 strace -f -c -o "$sf" \
						env CI=false pnpm install --offline --ignore-scripts \
						--store-dir "$PNPM_STORE" --frozen-lockfile \
						--reporter=append-only ) > "$log" 2>&1
					rc=$?
				fi
				if [ "$fs" = tmpdskfs ]; then
					local rs vals
					rs=$(cat "$LP/tmpdskfs_data_stats" 2>/dev/null || true)
					if [ -n "$rs" ]; then
						vals=$(stats_values "$rs")
						printf '%s,%s,%s,%s\n' "$fs" "$rep" "$run" "$vals" >> \
							"$OUT/pnpmprobe/data-counters.csv"
					fi
				fi
				local e u s rss
				IFS=, read -r e u s rss <<< "$(tail -1 "$tf" 2>/dev/null)"
				printf '%s,%s,%s,%s,%s,%s,%s,%s\n' "$fs" "$rep" "$run" "$rc" \
					"${e:-}" "${u:-}" "${s:-}" "${rss:-}" >> "$OUT/pnpmprobe/runs.csv"
			done
			cleanup_fs
		done
	done
}


# ---------------------------------------------------------------- pnpm same-runner A/B
suite_pnpm_ab() {
	mkdir -p "$OUT/pnpm-ab"
	local oldko=${TMPDSKFS_KO_OLD:-}
	if [ ! -f "$oldko" ]; then
		echo "missing TMPDSKFS_KO_OLD" >> "$OUT/errors.log"
		return 1
	fi
	if [ ! -f "$WORK/template/package.json" ] || [ ! -f "$WORK/template/pnpm-lock.yaml" ] || [ ! -d "$WORK/pnpm-store" ]; then
		WORKLOADS=pnpm prepare_workloads || {
			echo "pnpm-ab prep failed" >> "$OUT/errors.log"
			return 1
		}
	else
		TMPL="$WORK/template"
		PNPM_STORE="$WORK/pnpm-store"
	fi
	export PNPM_STORE TMPL
	local reps=${PNPM_AB_REPS:-10}
	local cfgs=${PNPM_AB_CFGS:-"old new ext4 tmpfs"}
	local list="$WORK/pnpm-ab-order.txt"
	: > "$list"
	local rep cfg
	for rep in $(seq 1 "$reps"); do
		for cfg in $cfgs; do echo "$rep|$cfg" >> "$list"; done
	done
	python3 - "$SEED" "$list" > "$list.shuf" <<'PYW'
import random, sys
seed, p = int(sys.argv[1]), sys.argv[2]
lines = [l.strip() for l in open(p) if l.strip()]
random.Random(seed).shuffle(lines)
print("\n".join(lines))
PYW
	local LP=/sys/module/tmpdskfs/parameters
	printf 'cfg,rep,rc,elapsed_s,user_s,sys_s,maxrss_kb\n' > "$OUT/pnpm-ab/runs.csv"
	printf 'cfg,rep,locks,extents,backing_calls,copy_events,copy_bytes,bounce_bytes,temp_alloc_bytes,lock_contended,lock_wait_ns\n' > "$OUT/pnpm-ab/counters.csv"
	local saved_ko tf e u sy rss rc is_tmpdskfs stats=""
	saved_ko=$KO
	while IFS='|' read -r rep cfg; do
		[ -n "${cfg:-}" ] || continue
		log "pnpm-ab $cfg r$rep"
		is_tmpdskfs=1
		TMPDSKFS_MOUNT_OPTS=""
		case "$cfg" in
		old)
			KO="$oldko" ;;
		new|single)
			;;
		ext4|tmpfs)
			is_tmpdskfs=0 ;;
		*) ;;
		esac
		if [ "$is_tmpdskfs" = 1 ]; then
			if ! mount_fs tmpdskfs "pnpmab-$cfg-r$rep"; then
				KO=$saved_ko; echo "$cfg,$rep,mount_failed,,,,," >> "$OUT/pnpm-ab/runs.csv"; continue
			fi
			if [ -w "$LP/tmpdskfs_stats_enable" ]; then
				echo 1 > "$LP/tmpdskfs_stats_enable"
				echo 1 > "$LP/tmpdskfs_data_stats_reset"
				echo 1 > "$LP/tmpdskfs_lock_stats_reset"
			fi
		else
			if ! mount_fs "$cfg" "pnpmab-$cfg-r$rep"; then
				KO=$saved_ko; echo "$cfg,$rep,mount_failed,,,,," >> "$OUT/pnpm-ab/runs.csv"; continue
			fi
		fi
		KO=$saved_ko
		rm -rf "$MNT/ws"
		mkdir -p "$MNT/ws"
		cp "$TMPL/package.json" "$TMPL/pnpm-lock.yaml" "$MNT/ws/" || true
		tf="$WORK/pnpmab.$$.time"
		( cd "$MNT/ws" && /usr/bin/time -f '%e,%U,%S,%M' -o "$tf" \
			timeout 120 env CI=false pnpm install --offline --ignore-scripts \
			--store-dir "$PNPM_STORE" --frozen-lockfile \
			--reporter=append-only ) > "$OUT/pnpm-ab/${cfg}-r${rep}.log" 2>&1
		rc=$?
		IFS=, read -r e u sy rss <<< "$(tail -1 "$tf" 2>/dev/null)"
		printf '%s,%s,%s,%s,%s,%s,%s\n' "$cfg" "$rep" "$rc" "${e:-}" "${u:-}" "${sy:-}" "${rss:-}" >> "$OUT/pnpm-ab/runs.csv"
		if [ "$is_tmpdskfs" = 1 ] && [ -r "$LP/tmpdskfs_data_stats" ]; then
			local ds ls dv lw toks
			ds=$(cat "$LP/tmpdskfs_data_stats" 2>/dev/null || true)
			ls=$(cat "$LP/tmpdskfs_lock_stats" 2>/dev/null || true)
			dv=$(printf '%s' "$ds" | sed -n 's/.*locks=\([0-9]*\).*/\1/p')
			toks=$(printf '%s' "$ds" | sed -n 's/.*extents=\([0-9]*\) backing_calls=\([0-9]*\) copy_events=\([0-9]*\) copy_bytes=\([0-9]*\) bounce_bytes=\([0-9]*\) temp_alloc_bytes=\([0-9]*\).*/\1,\2,\3,\4,\5,\6/p')
			lw=$(printf '%s' "$ls" | sed -n 's/.*contended=\([0-9]*\) wait_ns=\([0-9]*\).*/\1,\2/p')
			printf '%s,%s,%s,%s,%s\n' "$cfg" "$rep" "${dv:-}" "${toks:-}" "${lw:-}" >> "$OUT/pnpm-ab/counters.csv"
		fi
		cleanup_fs
	done < "$list.shuf"
}

# ---------------------------------------------------------------- backend
backend_mount() { # cfg label
	local cfg=$1 label=$2

	TMPDSKFS_MOUNT_OPTS=""
	TMPDSKFS_MOUNT_SOURCE=""
	case "$cfg" in
	ext4|tmpfs)
		mount_fs "$cfg" "$label"
		;;
	single)
		TMPDSKFS_MOUNT_OPTS=""
		mount_fs tmpdskfs "$label"
		;;
	*)
		return 2
		;;
	esac
}

backend_mem_cell_exec() { # cfg label rd
	local cfg=$1 label=$2 rd=$3

	cleanup_fs
	if ! backend_mount "$cfg" "mem-$label"; then
		echo "backend cell mount failed $cfg $label" >&2
		return 1
	fi
	trap 'cleanup_fs' EXIT
	timeout 120 "$MMAP" -d "$MNT/mm" --op prepare -n 16 -s 4194304 >/dev/null 2>&1
	timeout 120 "$MMAP" -d "$MNT/mm" --op write -n 16 -s 4194304 >/dev/null 2>&1
	local rc=$?
	sleep 0.35
	cleanup_fs
	trap - EXIT
	return $rc
}

backend_mmap_read_cell_exec() { # cfg label rd
	local cfg=$1 label=$2 rd=$3

	cleanup_fs
	if ! backend_mount "$cfg" "mmapread-$label"; then
		echo "mmap-read cell mount failed $cfg $label" >&2
		return 1
	fi
	trap 'cleanup_fs' EXIT
	timeout 120 "$MMAP" -d "$MNT/mm" --op prepare -n 16 -s 4194304 >/dev/null 2>&1
	sync
	echo 3 > /proc/sys/vm/drop_caches 2>/dev/null || true
	timeout 120 "$MMAP" -d "$MNT/mm" --op read -n 16 -s 4194304 >/dev/null 2>&1
	local rc=$?
	sleep 0.35
	cleanup_fs
	trap - EXIT
	return $rc
}

suite_backend() {
	mkdir -p "$OUT/backend"
	[ -x "$PAR" ] || { echo "missing $PAR" >> "$OUT/errors.log"; return 1; }
	[ -x "$MMAP" ] || { echo "missing $MMAP" >> "$OUT/errors.log"; return 1; }
	local reps=${BACKEND_REPS:-2}
	local cfgs=${BACKEND_CFGS:-"single ext4 tmpfs"}
	local scale_ns=${BACKEND_SCALE_NS:-"10000 100000"}
	local modes="same_file_read same_file_write diff_inode_read diff_inode_write same_dir_create diff_dir_create"
	local LP=/sys/module/tmpdskfs/parameters
	local rep cfg fs_order mode T tmp row cfg_list n
	cfg_list="$cfgs"
	printf 'cfg,rep,mode,threads,ops,bytes,mean_ns,mb_per_s,errors,locks,extents,backing_calls,copy_events,copy_bytes,bounce_bytes,temp_alloc_bytes,lock_contended,lock_wait_ns\n' > "$OUT/backend/par.csv"
	printf 'cfg,rep,label,op,files,size,pages,bytes,ns,ns_per_page,errors\n' > "$OUT/backend/mmap.csv"
	printf 'cfg,rep,workload,logical_bytes,fs_alloc_bytes,disk_write_bytes,dev\n' > "$OUT/backend/io.csv"
	for rep in $(seq 1 "$reps"); do
		fs_order=$(shuffle_words $((SEED + 700 + rep)) $cfg_list)
		for cfg in $fs_order; do
			log "backend $cfg r$rep"
			if ! backend_mount "$cfg" "be-$cfg-r$rep"; then
				echo "backend mount failed $cfg r$rep" >> "$OUT/errors.log"
				continue
			fi
			local extra=""
			case "$cfg" in
			ext4|ext4_loop|ext4_nojrnl|tmpfs)
				extra="" ;;
			*)
				if [ -w "$LP/tmpdskfs_stats_enable" ]; then
					echo 1 > "$LP/tmpdskfs_stats_enable"
				fi
				extra="--stats" ;;
			esac
			# 1) mmap cold/warm/write with diskstat and allocation capture.
			# Run before other suites so no earlier dirty pages pollute the
			# backing writeback/fsync delta.
			if timeout 120 "$MMAP" -d "$MNT/mm" --op prepare -n 128 -s 65536 >/dev/null 2>> "$OUT/errors.log"; then
				for step in cold warm; do
					timeout 120 "$MMAP" -d "$MNT/mm" --op read -n 128 -s 65536 > "$WORK/be-mmap.$$.csv" 2>> "$OUT/errors.log" || true
					tail -n +2 "$WORK/be-mmap.$$.csv" 2>/dev/null | sed "s/^/$cfg,$rep,$step,/" >> "$OUT/backend/mmap.csv"
				done
				cp /proc/diskstats "$WORK/be-disk0.$$" 2>/dev/null || true
				timeout 120 "$MMAP" -d "$MNT/mm" --op write -n 128 -s 65536 > "$WORK/be-mmap.$$.csv" 2>> "$OUT/errors.log" || true
				cp /proc/diskstats "$WORK/be-disk1.$$" 2>/dev/null || true
				tail -n +2 "$WORK/be-mmap.$$.csv" 2>/dev/null | sed "s/^/$cfg,$rep,write,/" >> "$OUT/backend/mmap.csv"
				local dev rb wb alloc used
				read -r dev rb wb <<< "$(diskstat_delta "$WORK/be-disk0.$$" "$WORK/be-disk1.$$")"
				used=$(fs_used_bytes)
				alloc=$(image_alloc_bytes)
				if [ "$cfg" = ext4 ] || [ "$cfg" = ext4_loop ] || [ "$cfg" = ext4_nojrnl ] || [ "$cfg" = tmpfs ]; then alloc=$used; fi
				printf '%s,%s,mmap_write,%d,%d,%d,%s\n' "$cfg" "$rep" $((128 * 65536)) "$alloc" "$wb" "$dev" >> "$OUT/backend/io.csv"
				rm -f "$WORK/be-mmap.$$.csv" "$WORK/be-disk0.$$" "$WORK/be-disk1.$$"
			else
				echo "backend mmap prepare failed $cfg r$rep" >> "$OUT/errors.log"
			fi
			# 2) parallel isolation (pinned for CPU-owned shard semantics)
			for T in 1 4 16; do
				for mode in $modes; do
					tmp="$WORK/be-par.$$.csv"
					if timeout 120 "$PAR" -d "$MNT/par" --mode "$mode" -t "$T" -n 80 -s 65536 --pin $extra > "$tmp" 2>> "$OUT/errors.log"; then
						row=$(tail -1 "$tmp")
						[ -n "$row" ] && printf '%s,%s,%s\n' "$cfg" "$rep" "$row" >> "$OUT/backend/par.csv"
					else
						echo "backend par failed $cfg $mode T$T r$rep" >> "$OUT/errors.log"
					fi
				done
			done
			# 3) small operation mix, then 4) file-count degradation
			append_bench "$OUT/backend/ops.csv" backend "$cfg" "$rep" "ops-4k-1k" 300 -- \
				-d "$MNT/ops" -n 1000 -t 1 -s 4096 --dirs 16 \
				--ops create,stat,open,read,write,readdir,rename,unlink
			for n in $scale_ns; do
				append_bench "$OUT/backend/scale.csv" backend_scale "$cfg" "$rep" "n$n" 900 -- \
					-d "$MNT/scale" -n "$n" -t 1 -s 4096 --dirs 16 \
					--ops create,stat,read,write,unlink,readdir
			done
			cleanup_fs
			# 5) cgroup peak/breakdown for a 64 MiB mmap write.
			local rd="$OUT/backend/memory/be-$cfg-r$rep"
			mkdir -p "$rd"
			export WORK MNT KO BENCH PAR MMAP
			bash "$MEMRUN" 1G "be-$cfg-r$rep" "$rd" -- \
				bash "$SELF" --backend-cell "$cfg" "$cfg-r$rep" "$rd" \
				> "$rd/bench.csv" 2> "$rd/bench.err" || true
			if [ "${BACKEND_MMAP_READ_MEM:-0}" = 1 ]; then
				local rdr="$OUT/backend/memory/be-$cfg-mmapread-r$rep"
				mkdir -p "$rdr"
				bash "$MEMRUN" 1G "be-$cfg-mmapread-r$rep" "$rdr" -- \
					bash "$SELF" --backend-mmap-read-cell "$cfg" "$cfg-mmapread-r$rep" "$rdr" \
					> "$rdr/bench.csv" 2> "$rdr/bench.err" || true
			fi
		done
		"$MMAP" -d "$WORK" --op anon -n 128 -s 65536 > "$WORK/be-anon.$$.csv" 2>> "$OUT/errors.log" || true
		tail -n +2 "$WORK/be-anon.$$.csv" 2>/dev/null | sed "s/^/anon,$rep,anon,/" >> "$OUT/backend/mmap.csv"
		rm -f "$WORK/be-anon.$$.csv"
	done
	cleanup_fs
}

# ---------------------------------------------------------------- main
if [ "${1:-}" = "--workload-cell" ]; then
	shift
	workload_cell_exec "$@"
	exit $?
fi
if [ "${1:-}" = "--memory-cell" ]; then
	shift
	memory_cell_exec "$@"
	exit $?
fi
if [ "${1:-}" = "--backend-cell" ]; then
	shift
	backend_mem_cell_exec "$@"
	exit $?
fi
if [ "${1:-}" = "--backend-mmap-read-cell" ]; then
	shift
	backend_mmap_read_cell_exec "$@"
	exit $?
fi
ulimit -n 65536 2>/dev/null || true

if [ -z "$SUITE" ]; then
	echo "usage: $0 <micro|read|perf|counters|scale|memory|disk|workloads|pnpmprobe|par|mmap|backend|pnpm-ab> [outdir]" >&2
	exit 2
fi
[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }
ulimit -n 65536 2>/dev/null || true
[ -x "$BENCH" ] || { echo "missing benchmark: $BENCH" >&2; exit 2; }
OUT="${OUT_ARG:-$HERE/fs-body-${SUITE}-results}"
mkdir -p "$OUT" || exit 2
OUT=$(cd "$OUT" && pwd)
mkdir -p "$WORK" "$MNT" || exit 2
WORK=$(cd "$WORK" && pwd)
MNT="$WORK/mnt"
: > "$OUT/errors.log"
dmesg -c > /dev/null 2>&1 || true

{
	echo "date=$(date -u)"
	echo "suite=$SUITE"
	echo "fs_list=$FS_LIST"
	echo "seed=$SEED reps=$REPS"
	uname -a
	nproc
	lscpu | sed -n '1,30p'
	free -h 2>/dev/null || true
	df -h /tmp / 2>/dev/null || true
	findmnt -no SOURCE,FSTYPE,OPTIONS -T / 2>&1 || true
	findmnt -no SOURCE,FSTYPE,OPTIONS -T /tmp 2>&1 || true
	cat /proc/sys/kernel/perf_event_paranoid 2>/dev/null || true
	echo "cpu_model=$(awk -F: '/^model name/{gsub(/^ +/, "", $2); print $2; exit}' /proc/cpuinfo)"
	echo "steal_line=$(grep '^cpu ' /proc/stat)"
	echo "cpu_max=$(cat /sys/fs/cgroup/cpu.max 2>/dev/null || true)"
	echo "cpu_stat=$(tr '\n' ';' < /sys/fs/cgroup/cpu.stat 2>/dev/null || true)"
	echo "lsblk=$(lsblk -P -o NAME,TYPE,FSTYPE,SIZE,ROTA,DISC-GRAN,DISC-MAX,MOUNTPOINT 2>/dev/null | tr '\n' ';')"
	for b in /sys/block/*/queue; do [ -d "$b" ] || continue; bn=$(basename "$(dirname "$b")"); for q in scheduler rotational read_ahead_kb nr_requests write_cache max_sectors_kb; do [ -r "$b/$q" ] && echo "queue_${bn}_${q}=$(cat "$b/$q")"; done; done
	echo "cpu_credit=${BENCH_CPU_CREDIT:-unavailable}"
	echo "ebs_config=${BENCH_EBS_CONFIG:-unavailable}"
} > "$OUT/meta.txt"

trap 'cleanup_fs; dmesg > "$OUT/dmesg.txt" 2>/dev/null || true' EXIT

case "$SUITE" in
micro) suite_micro ;;
read) suite_read ;;
perf) suite_perf ;;
counters) suite_counters ;;
scale) suite_scale ;;
memory) suite_memory ;;
disk) suite_disk ;;
workloads) suite_workloads ;;
pnpmprobe) suite_pnpmprobe ;;
par) suite_par ;;
mmap) suite_mmap ;;
backend) suite_backend ;;
lifecycle) suite_lifecycle ;;
longrun) suite_longrun ;;
pnpm-ab) suite_pnpm_ab ;;
*) echo "unknown suite: $SUITE" >&2; exit 2 ;;
esac

cleanup_fs
dmesg > "$OUT/dmesg.txt" 2>/dev/null || true
{
	echo "steal_line_after=$(grep '^cpu ' /proc/stat)"
	echo "cpu_stat_after=$(tr '\n' ';' < /sys/fs/cgroup/cpu.stat 2>/dev/null || true)"
	echo "loadavg_after=$(cat /proc/loadavg)"
} > "$OUT/meta-after.txt"
echo "done $(date -u)" > "$OUT/done.txt"
echo "suite $SUITE complete: $OUT"
