#!/usr/bin/env bash
# Focused read/fsync/write-phase investigation for tmpdskfs and ext4 variants.
# Must run as root. Produces raw logs with metadata and a validation report.
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
OUT=${1:-io-eval-out}
READ_SIZE=${READ_SIZE:-536870912}
SYNC_ITERS=${SYNC_ITERS:-200}
WRITE_SIZE=${WRITE_SIZE:-134217728}
IMG_MB=${IMG_MB:-2048}
FS_LIST=${FS_LIST:-"ext4 ext4_nojrnl ext4_loop tmpfs tmpdskfs tmpdskfs_nojrnl"}
WORK=${WORK:-/var/tmp/io-eval-work-$$}
MNT="$WORK/mnt"
PROBE="$HERE/io_probe"
KO=${TMPDSKFS_KO:-$ROOT/experiments/rust-freestanding/vfs_probe/tmpdskfs.ko}
BUNDLE_DIR=${TMPDSKFS_BUNDLE_DIR:-$ROOT/.github/tmpdskfs-action/modules}
LOADED_KO=""
LOADED_ORIGIN=""
CUR_FS=""
CUR_IMG=""
CUR_LOOP=""
CUR_ROOT_DIR=""
CUR_BACKING_IMG=""
CUR_BACKING_MNT=""
CUR_BACKING_LOOP=""
CUR_BACKING_IMG_FILE=""

now_ns() { date +%s%N; }
log() { echo "[$(date -u +%H:%M:%S)] $*"; }
steal_ticks() { awk '/^cpu /{print $9+0}' /proc/stat; }
throttled_us() { awk '/^throttled_usec/{print $2+0}' /sys/fs/cgroup/cpu.stat 2>/dev/null || echo 0; }

mkdir -p "$OUT/raw" "$OUT/stats" "$OUT/diskstats" "$WORK"
: > "$OUT/errors.log"
printf 'fs,phase,rc,wrapper_ns,steal_delta_ticks,throttled_us_delta\n' > "$OUT/probes.csv"

cleanup_fs() {
	local unmount_t0 unmount_t1 rmmod_t0 rmmod_t1 rm_t0 rm_t1
	local umount_ns=0 rmmod_ns=0 rm_ns=0
	if [ -n "$CUR_ROOT_DIR" ]; then
		if mountpoint -q "$CUR_ROOT_DIR" 2>/dev/null; then
			umount "$CUR_ROOT_DIR" 2>/dev/null || umount -l "$CUR_ROOT_DIR" 2>/dev/null || true
		fi
		unmount_t0=$(now_ns); rm -rf "$CUR_ROOT_DIR" 2>/dev/null || true; unmount_t1=$(now_ns)
		rm_ns=$((unmount_t1 - unmount_t0))
		CUR_ROOT_DIR=""
	fi
	if mountpoint -q "$MNT" 2>/dev/null; then
		unmount_t0=$(now_ns)
		timeout 120 umount "$MNT" 2>/dev/null || timeout 20 umount -l "$MNT" 2>/dev/null || true
		unmount_t1=$(now_ns)
		umount_ns=$((unmount_t1 - unmount_t0))
	fi
	if [ -d /sys/module/tmpdskfs ]; then
		rmmod_t0=$(now_ns)
		timeout 60 rmmod tmpdskfs 2>/dev/null || true
		rmmod_t1=$(now_ns)
		rmmod_ns=$((rmmod_t1 - rmmod_t0))
	fi
	if [ -n "$CUR_LOOP" ]; then
		losetup -d "$CUR_LOOP" 2>/dev/null || true
		CUR_LOOP=""
	fi
	if [ -n "$CUR_IMG" ]; then
		rm_t0=$(now_ns)
		rm -f "$CUR_IMG" "$CUR_IMG".priv.* 2>/dev/null || true
		rm_t1=$(now_ns)
		rm_ns=$((rm_ns + rm_t1 - rm_t0))
		CUR_IMG=""
	fi
	if [ -n "$CUR_BACKING_IMG" ]; then
		rm_t0=$(now_ns); rm -f "$CUR_BACKING_IMG" 2>/dev/null || true; rm_t1=$(now_ns)
		rm_ns=$((rm_ns + rm_t1 - rm_t0))
		CUR_BACKING_IMG=""
	fi
	if mountpoint -q "$CUR_BACKING_MNT" 2>/dev/null; then
		umount "$CUR_BACKING_MNT" 2>/dev/null || umount -l "$CUR_BACKING_MNT" 2>/dev/null || true
	fi
	if [ -n "$CUR_BACKING_LOOP" ]; then
		losetup -d "$CUR_BACKING_LOOP" 2>/dev/null || true
		CUR_BACKING_LOOP=""
	fi
	if [ -n "$CUR_BACKING_IMG_FILE" ]; then
		rm -f "$CUR_BACKING_IMG_FILE" 2>/dev/null || true
		CUR_BACKING_IMG_FILE=""
	fi
	CUR_BACKING_MNT=""
	CUR_FS=""
	if [ -n "$CUR_FS_CLEANUP_LABEL" ]; then
		printf '%s,%s,%s,%s\n' "$CUR_FS_CLEANUP_LABEL" "$umount_ns" "$rmmod_ns" "$rm_ns" >> "$OUT/cleanup.csv"
		CUR_FS_CLEANUP_LABEL=""
	fi
}
CUR_FS_CLEANUP_LABEL=""
printf 'fs,umount_ns,rmmod_ns,rm_backing_ns\n' > "$OUT/cleanup.csv"
trap 'cleanup_fs' EXIT

resolve_module() {
	local arch rel bundle tmpdoc
	arch=$(uname -m); [ "$arch" = aarch64 ] && arch=arm64; [ "$arch" = x86_64 ] || arch=arm64
	rel=$(uname -r)
	bundle="$BUNDLE_DIR/tmpdskfs-${rel}-${arch}-r1.bundle"
	if [ -f "$bundle" ]; then
		LOADED_ORIGIN="bundled:$bundle"
		LOADED_KO="$WORK/tmpdskfs.ko"
		python3 - "$bundle" "$LOADED_KO" <<'PY'
import base64,gzip,hashlib,json,os,sys
bundle,out=sys.argv[1:]
d=json.loads(gzip.open(bundle,'rb').read())
b=base64.b64decode(d['module_b64'])
assert d.get('format')=='tmpdskfs-module-bundle/1', d.get('format')
assert d['name']=='tmpdskfs-'+os.uname().release+'-'+( 'arm64' if os.uname().machine in ('aarch64','arm64') else 'x86_64')+'-r1.ko', d['name']
assert hashlib.sha256(b).hexdigest()==d['sha256'], 'bundle sha mismatch'
open(out,'wb').write(b)
print(f'bundle={bundle} name={d["name"]} sha256={d["sha256"]} bytes={len(b)}')
PY
		[ $? -eq 0 ] || { echo "bundle decode failed" >> "$OUT/errors.log"; exit 1; }
	else
		LOADED_ORIGIN="source:$KO"
		LOADED_KO="$KO"
	fi
	if [ ! -f "$LOADED_KO" ]; then
		echo "missing module $LOADED_KO" >> "$OUT/errors.log"
		exit 1
	fi
	{
		echo "commit=$(git -C "$ROOT" rev-parse HEAD 2>/dev/null || echo unknown)"
		echo "kernel=$(uname -r)"
		echo "arch=$(uname -m)"
		echo "module_origin=$LOADED_ORIGIN"
		echo "module_path=$LOADED_KO"
		echo "module_sha256=$(sha256sum "$LOADED_KO" | cut -d' ' -f1)"
		echo "module_name=$(modinfo -F name "$LOADED_KO" 2>/dev/null || true)"
		echo "module_rev=$(modinfo -F tmpdskfs_fs_rev "$LOADED_KO" 2>/dev/null || true)"
		echo "module_vermagic=$(modinfo -F vermagic "$LOADED_KO" 2>/dev/null || true)"
	} > "$OUT/loaded-module.txt"
}

collect_env() {
	{
		echo "date_utc=$(date -u +%FT%TZ)"
		echo "uname=$(uname -a)"
		echo "cpu_model=$(awk -F: '/^model name/{gsub(/^ +/,"",$2); print $2; exit}' /proc/cpuinfo)"
		echo "nproc=$(nproc)"
		echo "mem_total_kb=$(awk '/^MemTotal:/{print $2}' /proc/meminfo)"
		echo "root_mount=$(findmnt -n -o SOURCE,FSTYPE,OPTIONS / | tr '\n' ' ')"
		echo "work_mount=$(findmnt -n -o SOURCE,FSTYPE,OPTIONS -T "$WORK" 2>/dev/null | tr '\n' ' ')"
		echo "cpu_max=$(cat /sys/fs/cgroup/cpu.max 2>/dev/null || true)"
		echo "cpu_stat_before=$(tr '\n' ';' < /sys/fs/cgroup/cpu.stat 2>/dev/null || true)"
		echo "steal_ticks_before=$(steal_ticks)"
		echo "steal_line=$(grep '^cpu ' /proc/stat)"
		echo "loadavg_before=$(cat /proc/loadavg)"
		echo "lsblk=$(lsblk -P -o NAME,MAJ:MIN,TYPE,FSTYPE,SIZE,ROTA,DISC-GRAN,DISC-MAX,LOG-SEC,PHY-SEC,MOUNTPOINT 2>/dev/null | tr '\n' ';')"
		for b in /sys/block/*; do
			[ -d "$b/queue" ] || continue
			bn=${b##*/}
			for q in scheduler rotational read_ahead_kb nr_requests write_cache max_sectors_kb nomerges; do
				[ -r "$b/queue/$q" ] && echo "queue_${bn}_${q}=$(cat "$b/queue/$q" 2>/dev/null)"
			done
		done
		for f in /sys/block/nvme*/device/model /sys/block/nvme*/device/serial /sys/block/xvd*/device/model; do [ -r "$f" ] && echo "dev_$(echo "$f" | cut -d/ -f4)_$(basename "$f")=$(cat "$f")"; done
		if command -v nvme >/dev/null 2>&1; then echo "nvme_list=$(nvme list 2>&1 | tr '\n' ';')"; fi
		if command -v curl >/dev/null 2>&1; then
			tok=$(curl -sS --max-time 1 -X PUT "http://169.254.169.254/latest/api/token" -H 'X-aws-ec2-metadata-token-ttl-seconds: 60' 2>/dev/null || true)
			if [ -n "$tok" ]; then
				for k in instance-type instance-id placement/availability-zone; do
					echo "imds_$(echo "$k" | tr '/' '_')=$(curl -sS --max-time 1 -H "X-aws-ec2-metadata-token: $tok" "http://169.254.169.254/latest/meta-data/$k" 2>/dev/null || true)"
				done
			else
				echo "imds=unavailable"
			fi
		fi
		echo "cpu_credit=${BENCH_CPU_CREDIT:-unavailable}"
		echo "ebs_config=${BENCH_EBS_CONFIG:-unavailable}"
	} > "$OUT/env.txt"
	for f in /proc/self/cgroup; do [ -r "$f" ] && echo "self_cgroup=$(cat $f)" >> "$OUT/env.txt"; done
}

perf_probe() {
	{
		echo "paranoid=$(cat /proc/sys/kernel/perf_event_paranoid 2>/dev/null || echo missing)"
		command -v perf || echo "perf: not found"
		for ev in cycles instructions branch-instructions branch-misses cache-references cache-misses task-clock page-faults minor-faults major-faults context-switches; do
			if command -v perf >/dev/null 2>&1 && perf stat -x, -e "$ev" -- true >/dev/null 2>&1; then echo "OK $ev"; else echo "FAIL $ev"; fi
		done
	} > "$OUT/perf-probe.txt"
}

mount_fs() { # fs label
	local fs=$1 label=$2
	CUR_FS_CLEANUP_LABEL="$fs"
	cleanup_fs
	CUR_FS_CLEANUP_LABEL="$fs"
	mkdir -p "$MNT" || return 1
	case "$fs" in
	ext4)
		if [ "$(findmnt -n -o FSTYPE -T "$WORK")" != "ext4" ]; then
			echo "WORK=$WORK is not on ext4" >> "$OUT/errors.log"; return 1
		fi
		CUR_ROOT_DIR="$MNT"
		;;
	ext4_loop|ext4_nojrnl)
		CUR_IMG="$WORK/${fs}-${label}.img"
		truncate -s "${IMG_MB}M" "$CUR_IMG" || return 1
		if [ "$fs" = ext4_nojrnl ]; then
			mkfs.ext4 -q -F -O ^has_journal "$CUR_IMG" || return 1
		else
			mkfs.ext4 -q -F "$CUR_IMG" || return 1
		fi
		mount -o loop "$CUR_IMG" "$MNT" || return 1
		;;
	tmpfs)
		mount -t tmpfs -o size=2G tmpfs "$MNT" || return 1
		;;
	tmpdskfs|tmpdskfs_nojrnl)
		local backing_root="$WORK"
		if [ "$fs" = tmpdskfs_nojrnl ]; then
			CUR_BACKING_IMG_FILE="$WORK/backing-nojrnl-${label}.img"
			truncate -s "${IMG_MB}M" "$CUR_BACKING_IMG_FILE" || return 1
			mkfs.ext4 -q -F -O ^has_journal "$CUR_BACKING_IMG_FILE" || return 1
			CUR_BACKING_MNT="$WORK/backing-nojrnl-mnt"
			mkdir -p "$CUR_BACKING_MNT"
			CUR_BACKING_LOOP=$(losetup --find --show "$CUR_BACKING_IMG_FILE") || return 1
			mount "$CUR_BACKING_LOOP" "$CUR_BACKING_MNT" || return 1
			backing_root="$CUR_BACKING_MNT"
		fi
		CUR_BACKING_IMG="$backing_root/tmpdskfs-backing-${label}.img"
		truncate -s 1536M "$CUR_BACKING_IMG" || return 1
		timeout 60 insmod "$LOADED_KO" || return 1
		timeout 120 mount -t tmpdskfs "$CUR_BACKING_IMG" "$MNT" || return 1
		if [ -d /sys/module/tmpdskfs/parameters ]; then
			echo 1 > /sys/module/tmpdskfs/parameters/tmpdskfs_stats_enable 2>/dev/null || true
			lsmod | awk '$1=="tmpdskfs"{print "loaded_module=" $0}' >> "$OUT/loaded-module.txt"
		fi
		;;
	*) echo "unknown fs $fs" >> "$OUT/errors.log"; return 1 ;;
	esac
	CUR_FS=$fs
	CUR_FS_CLEANUP_LABEL="$fs"
}

reset_module_stats() {
	[ -d /sys/module/tmpdskfs/parameters ] || return 0
	echo 1 > /sys/module/tmpdskfs/parameters/tmpdskfs_data_stats_reset 2>/dev/null || true
}

save_module_stats() { # fs phase
	local f="$OUT/stats/$1-$2.stats"
	if [ -r /sys/module/tmpdskfs/parameters/tmpdskfs_data_stats ]; then
		cat /sys/module/tmpdskfs/parameters/tmpdskfs_data_stats > "$f"
		cat /sys/module/tmpdskfs/parameters/tmpdskfs_lock_stats >> "$f"
	else
		echo "n/a" > "$f"
	fi
}

run_probe() { # fs phase cmd...
	local fs=$1 phase=$2; shift 2
	local tmp="$OUT/raw/.tmp.$$" raw="$OUT/raw/${fs}-${phase}.txt"
	local sb sa thb tha rc t0 t1
	rm -f "$tmp"
	cp /proc/diskstats "$OUT/diskstats/${fs}-${phase}.before" 2>/dev/null || true
	sb=$(steal_ticks); thb=$(throttled_us)
	t0=$(now_ns)
	"$@" > "$tmp" 2>&1
	rc=$?
	t1=$(now_ns)
	sa=$(steal_ticks); tha=$(throttled_us)
	cp /proc/diskstats "$OUT/diskstats/${fs}-${phase}.after" 2>/dev/null || true
	{
		echo "fs=$fs"
		echo "phase=$phase"
		echo "rc=$rc"
		echo "wrapper_ns=$((t1 - t0))"
		echo "steal_before=$sb"
		echo "steal_after=$sa"
		echo "throttled_before=$thb"
		echo "throttled_after=$tha"
		cat "$tmp"
	} > "$raw"
	rm -f "$tmp"
	printf '%s,%s,%s,%s,%s,%s\n' "$fs" "$phase" "$rc" "$((t1 - t0))" "$((sa - sb))" "$((tha - thb))" >> "$OUT/probes.csv"
	if [ "$rc" -ne 0 ]; then
		echo "$fs $phase exit=$rc" >> "$OUT/errors.log"
		cat "$raw" >> "$OUT/errors.log"
	fi
	save_module_stats "$fs" "$phase"
}

probe_fs() {
	local fs=$1 label=$2
	log "mount $fs"
	if ! mount_fs "$fs" "$label"; then
		echo "mount failed $fs" >> "$OUT/errors.log"
		cleanup_fs
		return 1
	fi
	cp /proc/diskstats "$OUT/diskstats/${fs}-start.before" 2>/dev/null || true
	local mnt_type
	mnt_type=$(findmnt -n -o FSTYPE -M "$MNT" 2>/dev/null || true)
	[ -n "$mnt_type" ] || mnt_type=$fs
	{
		echo "fs=$fs"
		echo "mount_type=$mnt_type"
		echo "mount_source=$(findmnt -n -o SOURCE -M "$MNT" 2>/dev/null || true)"
		echo "mount_opts=$(findmnt -n -o OPTIONS -M "$MNT" 2>/dev/null || true)"
		if [ "$fs" = ext4_loop ] || [ "$fs" = ext4_nojrnl ]; then
			echo "image_journal=$(tune2fs -l "$CUR_IMG" 2>/dev/null | awk -F: '/has_journal/{gsub(/^ +/,"",$2); print $2}')"
		fi
	} > "$OUT/raw/${fs}-mount.txt"

	# Sequential read: cold then warm page cache.
	log "$fs: prepare read file"
	reset_module_stats
	run_probe "$fs" "read_prepare" "$PROBE" prepare --path "$MNT/read.bin" --size "$READ_SIZE" --fsync
	sync; drop_caches 2>/dev/null || true
	reset_module_stats
	run_probe "$fs" "seqread_cold_1m" "$PROBE" seqread --path "$MNT/read.bin" --buf 1048576 --reps 1 --warm 0
	reset_module_stats
	run_probe "$fs" "seqread_warm_1m" "$PROBE" seqread --path "$MNT/read.bin" --buf 1048576 --reps 3 --warm 1
	reset_module_stats
	run_probe "$fs" "seqread_warm_64k" "$PROBE" seqread --path "$MNT/read.bin" --buf 65536 --reps 2 --warm 1
	if grep -q '^OK instructions' "$OUT/perf-probe.txt" 2>/dev/null; then
		reset_module_stats
		run_probe "$fs" "seqread_warm_perf" perf stat -x, -e instructions,cycles,branch-instructions,branch-misses,cache-references,cache-misses,task-clock,page-faults,context-switches -- "$PROBE" seqread --path "$MNT/read.bin" --buf 1048576 --reps 1 --warm 1
	fi

	# statfs observation after a real file exists.
	{
		echo "df:"
		df -B1 --output=source,fstype,size,used,avail,pcent,target "$MNT" 2>&1 || true
		echo "statfs:"
		stat -f -c 'type=%T bsize=%S blocks=%b bfree=%f bavail=%a files=%c ffree=%d' "$MNT" 2>&1 || true
		echo "file:"
		stat -c 'size=%s blocks=%b blksize=%o' "$MNT/read.bin" 2>&1 || true
	} > "$OUT/raw/${fs}-statfs.txt"

	# Fsync paths.
	log "$fs: sync probes"
	run_probe "$fs" "sync_prepare" "$PROBE" prepare --path "$MNT/sync.bin" --size 16777216 --fsync
	sync
	reset_module_stats
	run_probe "$fs" "fsync_only" "$PROBE" sync_loop --path "$MNT/sync.bin" --iters "$SYNC_ITERS" --op fsync
	reset_module_stats
	: > "$MNT/append.bin"
	run_probe "$fs" "pwrite_same_fsync" "$PROBE" sync_loop --path "$MNT/sync.bin" --iters "$SYNC_ITERS" --op pwrite_fsync --pattern same --chunk 4096
	reset_module_stats
	run_probe "$fs" "pwrite_same_fdatasync" "$PROBE" sync_loop --path "$MNT/sync.bin" --iters "$SYNC_ITERS" --op pwrite_fdatasync --pattern same --chunk 4096
	reset_module_stats
	run_probe "$fs" "pwrite_cyclic_fsync" "$PROBE" sync_loop --path "$MNT/sync.bin" --iters "$SYNC_ITERS" --op pwrite_fsync --pattern cyclic --chunk 4096 --size 16777216
	reset_module_stats
	run_probe "$fs" "pwrite_only" "$PROBE" sync_loop --path "$MNT/sync.bin" --iters "$SYNC_ITERS" --op pwrite_only --pattern same --chunk 4096
	run_probe "$fs" "pwrite_append_fsync" "$PROBE" sync_loop --path "$MNT/append.bin" --iters "$SYNC_ITERS" --op pwrite_fsync --pattern append --chunk 4096

	# Dirty flush scope: write 32 files, then fsync only file 0.
	mkdir -p "$MNT/dirty"
	run_probe "$fs" "dirty_scope" "$PROBE" dirty_scope --dir "$MNT/dirty" --nfiles 16 --size 1048576 --sync fsync
	run_probe "$fs" "dirty_scope_fdatasync" "$PROBE" dirty_scope --dir "$MNT/dirty" --nfiles 16 --size 1048576 --sync fdatasync
	run_probe "$fs" "dirty_split" "$PROBE" dirty_split --dir "$MNT/dirty" --size 1048576 --sync fsync
	mkdir -p "$MNT/dirfsync"
	run_probe "$fs" "dir_fsync" "$PROBE" dir_fsync --dir "$MNT/dirfsync" --nfiles 16 --size 1048576 --sync fsync

	# Write completion phases: write syscall, fsync, system sync. Each on fresh files.
	log "$fs: write phases"
	reset_module_stats
	run_probe "$fs" "write_phase_none" "$PROBE" write_phase --path "$MNT/write-none.bin" --size "$WRITE_SIZE" --sync none
	sync
	reset_module_stats
	run_probe "$fs" "write_phase_fsync" "$PROBE" write_phase --path "$MNT/write-fsync.bin" --size "$WRITE_SIZE" --sync fsync
	sync
	reset_module_stats
	run_probe "$fs" "write_phase_sync" "$PROBE" write_phase --path "$MNT/write-sync.bin" --size "$WRITE_SIZE" --sync sync

	# Cleanup / reclaim timing.
	log "$fs: cleanup"
	CUR_FS_CLEANUP_LABEL="$fs"
	cleanup_fs
}

drop_caches() {
	if [ -w /proc/sys/vm/drop_caches ]; then
		echo 3 > /proc/sys/vm/drop_caches 2>/dev/null || true
	fi
}

main() {
	collect_env
	perf_probe
	resolve_module
	log "module: $(head -4 "$OUT/loaded-module.txt" | tr '\n' ' ')"
	for fs in $FS_LIST; do
		probe_fs "$fs" "run"
	done
	cleanup_fs
	{
		echo "steal_ticks_after=$(steal_ticks)"
		echo "steal_line_after=$(grep '^cpu ' /proc/stat)"
		echo "cpu_stat_after=$(tr '\n' ';' < /sys/fs/cgroup/cpu.stat 2>/dev/null || true)"
		echo "loadavg_after=$(cat /proc/loadavg)"
	} >> "$OUT/env.txt"
	# Validation: every probe must be rc=0 and raw/stats must exist and be non-empty.
	local fails=0 rows=0
	while IFS=, read -r fs phase rc rest; do
		[ "$fs" = "fs" ] && continue
		rows=$((rows + 1))
		if [ "$rc" != 0 ]; then echo "probe $fs/$phase rc=$rc" >> "$OUT/errors.log"; fails=$((fails + 1)); fi
		if [ ! -s "$OUT/raw/${fs}-${phase}.txt" ]; then echo "missing raw ${fs}/${phase}" >> "$OUT/errors.log"; fails=$((fails + 1)); fi
		if [ ! -s "$OUT/stats/${fs}-${phase}.stats" ]; then echo "missing stats ${fs}/${phase}" >> "$OUT/errors.log"; fails=$((fails + 1)); fi
	done < "$OUT/probes.csv"
	# Fsync scope regression: A has two extents with dirty B packed between
	# them; fsyncing A must leave B's dirty page in cache rather than flushing
	# the whole min..max backing span.
	local ds_after=""
	if [ -f "$OUT/raw/tmpdskfs-dirty_split.txt" ]; then
		ds_after=$(sed -n 's/.*dirty_after_kb=\([0-9][0-9_-]*\).*//p' "$OUT/raw/tmpdskfs-dirty_split.txt" | head -1)
		if [ -z "$ds_after" ] || [ "$ds_after" -lt 128 ]; then
			echo "fsync scope regression: tmpdskfs dirty_after_kb=$ds_after" >> "$OUT/errors.log"
			fails=$((fails + 1))
		fi
	fi
	if [ -s "$OUT/errors.log" ]; then fails=$((fails + 1)); fi
	(
		cd "$OUT" && find raw stats diskstats -type f -print0 | sort -z | xargs -0 sha256sum > manifest.sha256
	) || fails=$((fails + 1))
	(
		cd "$OUT" && sha256sum -c manifest.sha256 > /dev/null
	) || { echo "manifest verification failed" >> "$OUT/errors.log"; fails=$((fails + 1)); }
	printf 'probes=%d failures=%d complete=%s\n' "$rows" "$fails" "$([ "$fails" -eq 0 ] && echo true || echo false)" > "$OUT/validation.txt"
	tar -czf "$OUT/io-eval-raw.tar.gz" -C "$OUT" env.txt loaded-module.txt probes.csv cleanup.csv raw stats diskstats errors.log validation.txt 2>/dev/null || true
	if [ "$fails" -ne 0 ]; then
		echo "VALIDATION FAILED ($fails)" >&2
		cat "$OUT/errors.log" >&2
		return 1
	fi
	log "VALIDATION OK probes=$rows"
	return 0
}

main
