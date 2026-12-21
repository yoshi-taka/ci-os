#!/usr/bin/env bash
# Cargo clean/incremental/test breakdown on ext4/tmpfs/tmpdskfs.
# Runs normal timing+mapping cells and optional strace -c -w cells, with
# per-step cgroup memory peaks and tmpdskfs data/counter snapshots. Root only.
# Usage: sudo bash cargo_diag.sh [outdir]
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
OUT="${1:-$HERE/cargo-diag-results}"
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
WORK=${WORK:-/tmp/fs-body-cargo-diag-$$}
mkdir -p "$WORK" "$WORK/mnt"
WORK=$(cd "$WORK" && pwd)
MNT="$WORK/mnt"
KO=${TMPDSKFS_KO:-$ROOT/experiments/rust-freestanding/vfs_probe/tmpdskfs.ko}
OSS_REPO=${OSS_REPO:-https://github.com/BurntSushi/ripgrep}
TIMING_REPS=${TIMING_REPS:-2}
STRACE_REPS=${STRACE_REPS:-1}
DETAIL_REPS=${DETAIL_REPS:-1}
TIMING_FS=${TIMING_FS:-"ext4 tmpfs tmpdskfs"}
STRACE_FS=${STRACE_FS:-"ext4 tmpdskfs"}
DETAIL_FS=${DETAIL_FS:-"tmpdskfs"}
RUN_MODES=${RUN_MODES:-"timing strace"}
IMG_MB=${IMG_MB:-8192}
TMPFS_SIZE=${TMPFS_SIZE:-10G}
CUR_IMG=""
LP=/sys/module/tmpdskfs/parameters
CG=""
SAMPLER=""

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }
[ -f "$KO" ] || { echo "missing module $KO" >&2; exit 2; }

now_ns() { date +%s%N; }
to_ms() { echo $(( ($2 - $1) / 1000000 )); }
log() { echo "[$(date -u +%H:%M:%S)] $*"; }

cleanup_cg() {
	if [ -n "$SAMPLER" ]; then
		kill "$SAMPLER" 2>/dev/null || true
		wait "$SAMPLER" 2>/dev/null || true
		SAMPLER=""
	fi
	if [ -n "$CG" ] && [ -d "$CG" ]; then
		local i
		if [ -w "$CG/cgroup.kill" ]; then
			echo 1 > "$CG/cgroup.kill" 2>/dev/null || true
		fi
		for i in 1 2 3 4 5 6 7 8 9 10; do
			rmdir "$CG" 2>/dev/null && break
			sleep 0.05
		done
		rmdir "$CG" 2>/dev/null || true
	fi
	CG=""
}

cleanup_fs() {
	if mountpoint -q "$MNT" 2>/dev/null; then
		timeout 120 umount "$MNT" 2>/dev/null || timeout 20 umount -l "$MNT" 2>/dev/null || true
	fi
	if [ -d /sys/module/tmpdskfs ]; then
		timeout 60 rmmod tmpdskfs 2>/dev/null || true
	fi
	if [ -n "$CUR_IMG" ]; then
		rm -f "$CUR_IMG" "$CUR_IMG".priv.* 2>/dev/null || true
		CUR_IMG=""
	fi
	rm -f "$WORK"/*.img "$WORK"/*.priv.* 2>/dev/null || true
}

trap 'cleanup_cg; cleanup_fs' EXIT
trap 'cleanup_cg; cleanup_fs; exit 124' TERM INT

mount_fs() {
	local fs=$1
	cleanup_fs
	case "$fs" in
	ext4)
		CUR_IMG="$WORK/fs.img"
		truncate -s "${IMG_MB}M" "$CUR_IMG" || return 1
		mkfs.ext4 -q -F "$CUR_IMG" || return 1
		timeout 120 mount -o loop "$CUR_IMG" "$MNT" || return 1
		;;
	tmpfs)
		timeout 120 mount -t tmpfs -o size="$TMPFS_SIZE" tmpfs "$MNT" || return 1
		;;
	tmpdskfs)
		local src_dir="${TMPDSKFS_SRC_DIR:-$WORK}"
		if [ "$src_dir" != "$WORK" ] && ! mountpoint -q "$src_dir" 2>/dev/null; then
			mkdir -p "$src_dir" || return 1
			mount -t tmpfs -o size=2G tmpfs "$src_dir" || return 1
		fi
		CUR_IMG="$src_dir/fs.img"
		timeout 60 insmod "$KO" || return 1
		truncate -s "${IMG_MB}M" "$CUR_IMG" || return 1
		timeout 120 mount -t tmpdskfs "$CUR_IMG" "$MNT" || return 1
		;;
	*)
		return 1
		;;
	esac
	mkdir -p "$MNT/ws"
}

new_cgroup() {
	local name=$1
	cleanup_cg
	CG="/sys/fs/cgroup/ci-os-cargo-${name}-$$"
	mkdir -p "$CG" || return 1
	echo "${MEM_LIMIT:-8G}" > "$CG/memory.max" || return 1
	echo 0 > "$CG/memory.swap.max" 2>/dev/null || true
	echo 0 > "$CG/memory.peak" 2>/dev/null || true
}

start_sampler() {
	local series=$1
	: > "$series"
	(
		while :; do
			local n cur st
			n=$(date +%s%N)
			cur=$(cat "$CG/memory.current" 2>/dev/null || echo 0)
			st=$(awk '/^(anon|file|kernel|slab|shmem|kernel_stack|pagetables|percpu|sock|vmalloc|file_dirty|file_writeback|pgscan_direct|pgsteal_direct|workingset_refault_file) /{printf "%s=%s ",$1,$2}' "$CG/memory.stat" 2>/dev/null)
			echo "$n $cur $st" >> "$series"
			sleep 0.02
		done
	) &
	SAMPLER=$!
}

stop_sampler() {
	if [ -n "$SAMPLER" ]; then
		kill "$SAMPLER" 2>/dev/null || true
		wait "$SAMPLER" 2>/dev/null || true
		SAMPLER=""
	fi
}

memstat_kb() {
	local v
	v=$(awk -v k="$1" '$1==k{print $2}' "$CG/memory.stat" 2>/dev/null)
	echo $(( ${v:-0} / 1024 ))
}
memstat_val() {
	awk -v k="$1" '$1==k{print $2}' "$CG/memory.stat" 2>/dev/null
}
kv_val() {
	printf '%s\n' "$1" | tr ' ' '\n' | awk -F= -v k="$2" '$1==k{print $2}' | head -1
}

# run_step <fs> <rep> <rd> <step> <stats 0|1> <strace 0|1> -- <cmd...>
run_step() {
	local fs=$1 rep=$2 rd=$3 step=$4 stats=$5 strace=$6
	shift 7
	local timefile="$rd/step.time"
	local tracefile="$rd/trace-$step.txt"
	local start_ns end_ns start_kb peak_bytes after_kb rc line
	local e u s rss ib ob minfl majfl
	start_ns=$(now_ns)
	start_kb=$(( $(cat "$CG/memory.current" 2>/dev/null || echo 0) / 1024 ))
	if [ "$stats" = 1 ] && [ "$fs" = tmpdskfs ]; then
		echo 1 > "$LP/tmpdskfs_data_stats_reset" 2>/dev/null || true
		echo 1 > "$LP/tmpdskfs_lock_stats_reset" 2>/dev/null || true
	fi
	echo 0 > "$CG/memory.peak" 2>/dev/null || true
	local cmd=(/usr/bin/time -f '%e,%U,%S,%M,%I,%O,%R,%F' -o "$timefile")
	if [ "$strace" = 1 ]; then
		cmd+=(strace -f -c -w -o "$tracefile")
	elif [ "$strace" = 2 ]; then
		cmd+=(strace -f -T -s 0 -yy -e trace=write,lseek -o "$tracefile")
	fi
	cmd+=("$@")
	(
		echo "$BASHPID" > "$CG/cgroup.procs" || exit 2
		exec "${cmd[@]}"
	) &
	local pid=$!
	wait "$pid"
	rc=$?
	end_ns=$(now_ns)
	peak_bytes=$(cat "$CG/memory.peak" 2>/dev/null || echo 0)
	after_kb=$(( $(cat "$CG/memory.current" 2>/dev/null || echo 0) / 1024 ))
	line=$(tail -1 "$timefile" 2>/dev/null || true)
	IFS=, read -r e u s rss ib ob minfl majfl <<< "$line"
	printf '%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s\n' \
		"$fs" "$rep" "$step" "$rc" "$start_ns" "$end_ns" \
		"$(to_ms "$start_ns" "$end_ns")" "${e:-}" "${u:-}" "${s:-}" \
		"${rss:-}" "${ib:-}" "${ob:-}" "${minfl:-}" "${majfl:-}" \
		"$(( peak_bytes / 1024 ))" "$start_kb" "$after_kb" \
		"$(memstat_kb anon)" "$(memstat_kb file)" "$(memstat_kb kernel)" \
		"$(memstat_kb slab)" "$(memstat_kb shmem)" "$(memstat_kb kernel_stack)" \
		"$(memstat_kb pagetables)" "$(memstat_kb percpu)" "$(memstat_kb sock)" \
		"$(memstat_kb vmalloc)" "$(memstat_kb file_dirty)" \
		"$(memstat_kb file_writeback)" "$(memstat_val pgscan_direct)" \
		"$(memstat_val pgsteal_direct)" \
		"$(memstat_val workingset_refault_file)" \
		>> "$rd/steps.csv"
	if [ "$stats" = 1 ] && [ "$fs" = tmpdskfs ]; then
		local ds ls mm
		ds=$(cat "$LP/tmpdskfs_data_stats" 2>/dev/null || true)
		ls=$(cat "$LP/tmpdskfs_lock_stats" 2>/dev/null || true)
		mm=$(cat "$LP/tmpdskfs_mmap_stats" 2>/dev/null || true)
		printf '%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s\n' \
			"$fs" "$rep" "$step" \
			"$(kv_val "$ds" locks)" "$(kv_val "$ds" extents)" \
			"$(kv_val "$ds" backing_calls)" "$(kv_val "$ds" copy_events)" \
			"$(kv_val "$ds" copy_bytes)" "$(kv_val "$ds" bounce_bytes)" \
			"$(kv_val "$ds" temp_alloc_bytes)" \
			"$(kv_val "$ds" chunk_allocs)" "$(kv_val "$ds" chunk_frees)" \
			"$(printf '%s' "$mm" | cut -d, -f1)" \
			"$(printf '%s' "$mm" | cut -d, -f2)" \
			"$(printf '%s' "$mm" | cut -d, -f3)" \
			"$(printf '%s' "$mm" | cut -d, -f4)" \
			"$(kv_val "$ls" contended)" "$(kv_val "$ls" wait_ns)" \
			>> "$rd/counters.csv"
	fi
	[ "$rc" = 0 ] || echo "step_rc=$rc fs=$fs rep=$rep step=$step" >> "$rd/errors.log"
	return "$rc"
}

STEPS_HEADER='fs,rep,step,rc,start_ns,end_ns,elapsed_ms,elapsed_s,user_s,sys_s,maxrss_kb,fs_in_blocks,fs_out_blocks,minor_faults,major_faults,peak_kb,start_kb,after_kb,anon_kb,file_kb,kernel_kb,slab_kb,shmem_kb,kernel_stack_kb,pagetables_kb,percpu_kb,sock_kb,vmalloc_kb,file_dirty_kb,file_writeback_kb,pgscan_direct,pgsteal_direct,workingset_refault_file'
COUNTERS_HEADER='fs,rep,step,locks,extents,backing_calls,copy_events,copy_bytes,bounce_bytes,temp_alloc_bytes,chunk_allocs,chunk_frees,mmap_read_folios,mmap_read_bytes,mmap_wp_folios,mmap_wp_bytes,lock_contended,lock_wait_ns'

run_cell() { # fs rep mode(strace 0/1)
	local fs=$1 rep=$2 strace=$3 mode=$4
	local rd="$OUT/$mode/$fs-r$rep"
	mkdir -p "$rd"
	printf '%s\n' "$STEPS_HEADER" > "$rd/steps.csv"
	if [ "$mode" = strace ] && [ "$fs" = tmpdskfs ]; then
		printf '%s\n' "$COUNTERS_HEADER" > "$rd/counters.csv"
	fi
	: > "$rd/errors.log"
	log "cell $mode $fs r$rep"
	if ! mount_fs "$fs"; then
		echo "mount failed $fs $mode r$rep" >> "$rd/errors.log"
		cleanup_fs
		return 1
	fi
	if ! new_cgroup "${mode}-${fs}-${rep}"; then
		echo "cgroup unavailable" >> "$rd/errors.log"
		cleanup_fs
		return 1
	fi
	local stats=0
	if [ "$fs" = tmpdskfs ]; then
		if [ "$mode" = strace ]; then
			stats=1
			echo 1 > "$LP/tmpdskfs_stats_enable" 2>/dev/null || stats=0
		fi
	fi
	start_sampler "$rd/memory.series"
	local ws="$MNT/ws"
	export CARGO_HOME="$WORK/cargo-home"
	export CARGO_NET_OFFLINE=true
	export CARGO_TERM_COLOR=never
	run_step "$fs" "$rep" "$rd" oss-clone "$stats" "$strace" -- \
		git clone -q --depth 1 --branch pinned "file://$WORK/oss-ref.git" "$ws/oss"
	run_step "$fs" "$rep" "$rd" oss-status "$stats" "$strace" -- \
		bash -c "cd '$ws/oss' && git status --porcelain >/dev/null"
	run_step "$fs" "$rep" "$rd" oss-checkout "$stats" "$strace" -- \
		bash -c "cd '$ws/oss' && git checkout -q -- ."
	run_step "$fs" "$rep" "$rd" oss-clean-build "$stats" "$strace" -- \
		bash -c "cd '$ws/oss' && cargo build --quiet"
	local f
	f=$(cd "$ws/oss" && find crates -name '*.rs' | LC_ALL=C sort | head -1)
	if [ -n "$f" ]; then
		printf '\n// cargo-diag incremental marker\n' >> "$ws/oss/$f"
	else
		echo "no source file found" >> "$rd/errors.log"
	fi
	run_step "$fs" "$rep" "$rd" oss-incremental-build "$stats" "$strace" -- \
		bash -c "cd '$ws/oss' && cargo build --quiet"
	run_step "$fs" "$rep" "$rd" oss-test "$stats" "$strace" -- \
		bash -c "cd '$ws/oss' && cargo test --quiet --no-run"
	stop_sampler
	if [ "$stats" = 1 ]; then
		echo 0 > "$LP/tmpdskfs_stats_enable" 2>/dev/null || true
	fi
	cleanup_cg
	cleanup_fs
}

# Prepare a pinned local repo and one offline cargo home outside the tested FS.
log "prepare cargo source and offline registry"
mkdir -p "$WORK/cargo-home"
if [ ! -d "$WORK/oss-ref.git" ]; then
	git clone -q --bare "$OSS_REPO" "$WORK/oss-ref.git" || exit 1
fi
OSS_COMMIT=$(git -C "$WORK/oss-ref.git" rev-parse --verify -q 'HEAD^{commit}') || exit 1
git -C "$WORK/oss-ref.git" update-ref refs/heads/pinned "$OSS_COMMIT" || exit 1
echo "$OSS_COMMIT" > "$OUT/oss-commit.txt"
rm -rf "$WORK/cargo-warm"
git clone -q --depth 1 --branch pinned "file://$WORK/oss-ref.git" "$WORK/cargo-warm" || exit 1
( cd "$WORK/cargo-warm" && CARGO_HOME="$WORK/cargo-home" cargo fetch >/dev/null ) || exit 1
rm -rf "$WORK/cargo-warm"

if [[ " $RUN_MODES " == *" timing "* ]]; then
	for rep in $(seq 1 "$TIMING_REPS"); do
		for fs in $TIMING_FS; do
			run_cell "$fs" "$rep" 0 timing
		done
	done
fi
if [[ " $RUN_MODES " == *" strace "* ]]; then
	for rep in $(seq 1 "$STRACE_REPS"); do
		for fs in $STRACE_FS; do
			run_cell "$fs" "$rep" 1 strace
		done
	done
fi
if [[ " $RUN_MODES " == *" detail "* ]]; then
	for rep in $(seq 1 "$DETAIL_REPS"); do
		for fs in $DETAIL_FS; do
			run_cell "$fs" "$rep" 2 detail
		done
	done
fi
log "done"
