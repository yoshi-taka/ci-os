#!/usr/bin/env bash
# Workspace lifecycle sweep for rustfs_probe:
#   0 / 10k / 100k / 1M files x restore / scan / update, then repeated
#   clone-mount / small-write / clear / deferred-release cycles.
#
# Must run as root (insmod/mount). Usage: lifecycle_sweep.sh <files> <outdir>
# Env: CYCLES (default 20 for N<=100000, 5 for N>=1000000), WAIT_BOUND_S,
#      WORK, RUSTFS_KO
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
N=${1:-}
OUT=${2:-$HERE/lifecycle-${N:-sweep}}

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }
dmesg -c > /dev/null 2>&1 || true
case "$N" in
''|*[!0-9]*) echo "usage: $0 <files> [outdir]" >&2; exit 2 ;;
esac

KO=${RUSTFS_KO:-$ROOT/experiments/rust-freestanding/vfs_probe/rustfs_probe.ko}
[ -f "$KO" ] || { echo "missing module $KO" >&2; exit 2; }

mkdir -p "$OUT" || exit 2
OUT=$(cd "$OUT" && pwd)
WORK=${WORK:-/tmp/rustfs-lifecycle-sweep-$N}
WAIT_BOUND_S=${WAIT_BOUND_S:-120}
if [ -z "${CYCLES:-}" ]; then
	if [ "$N" -ge 1000000 ]; then
		CYCLES=5
	else
		CYCLES=20
	fi
fi
case "$CYCLES" in
''|*[!0-9]*) echo "CYCLES must be a non-negative integer" >&2; exit 2 ;;
esac
case "$WAIT_BOUND_S" in
''|*[!0-9]*) echo "WAIT_BOUND_S must be a non-negative integer" >&2; exit 2 ;;
esac

STATES_CSV=$OUT/lifecycle_states.csv
CYCLES_CSV=$OUT/lifecycle_cycles.csv
PROGRESS=$OUT/progress.txt
SUMMARY=$OUT/summary.txt
DMESG_FINAL=$OUT/dmesg-final.txt
KERNEL_ERR=$OUT/kernel-errors.txt
: > "$PROGRESS"
: > "$STATES_CSV"
: > "$CYCLES_CSV"

now() { date +%s%N; }
stamp() {
	local m="[$(date -u +%H:%M:%S)] $*"
	echo "$m"
	echo "$m" >> "$PROGRESS"
}

fail() {
	local m="FAILED: $*"
	echo "$m" | tee -a "$PROGRESS" >&2
	exit 1
}

# ---------------- work paths ----------------
rm -rf "$WORK" || exit 1
mkdir -p "$WORK/mnt/ckpt" "$WORK/mnt/state" "$WORK/mnt/next" "$WORK/mnt/cycle" || exit 1
CKPT=$WORK/checkpoint.img
BACK=$WORK/backing.img
SRC=$WORK/src
TAR=$WORK/src.tar
CK_MNT=$WORK/mnt/ckpt
STATE_MNT=$WORK/mnt/state
NEXT_MNT=$WORK/mnt/next
CYC_MNT=$WORK/mnt/cycle
LP=/sys/module/rustfs_probe/parameters

# ---------------- cleanup ----------------
cleanup() {
	local rc=$?
	local d
	trap - EXIT INT TERM
	set +e
	dmesg > "$OUT/dmesg-at-exit.txt" 2>/dev/null || true
	for d in "$WORK"/mnt/*; do
		[ -d "$d" ] || continue
		timeout 10 umount "$d" > /dev/null 2>&1 || true
	done
	if [ -d /sys/module/rustfs_probe ]; then
		timeout 180 rmmod rustfs_probe > /dev/null 2>&1 || true
	fi
	dmesg > "$DMESG_FINAL" 2>/dev/null || true
	if [ "$rc" -eq 0 ]; then
		rm -rf "$WORK" 2>/dev/null || true
	fi
	exit "$rc"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

check_dmesg() {
	if dmesg 2>/dev/null | grep -E 'WARNING:|BUG:|Oops|general protection|Unable to handle' > "$KERNEL_ERR"; then
		cat "$KERNEL_ERR" >&2
		fail "kernel error detected in dmesg"
	fi
	: > "$KERNEL_ERR"
}

csv_add() {
	local out=$1
	shift
	local IFS=,
	printf '%s\n' "$*" >> "$out"
}

priv_files() {
	local c=0 f
	for f in "$BACK".priv.*; do
		[ -f "$f" ] || continue
		c=$((c + 1))
	done
	echo "$c"
}

priv_bytes() {
	local s=0 f sz
	for f in "$BACK".priv.*; do
		[ -f "$f" ] || continue
		sz=$(stat -c %s "$f" 2>/dev/null || echo 0)
		s=$((s + sz))
	done
	echo "$s"
}

# cgroup v2 memory snapshots of this job's cgroup; fallback 0 if unavailable.
CG_PATH=$(awk -F: '$1 == "0" { print $3; exit }' /proc/self/cgroup 2>/dev/null || true)
CG_DIR="/sys/fs/cgroup${CG_PATH:-/}"
[ -d "$CG_DIR" ] || CG_DIR=/sys/fs/cgroup
cg_read() {
	local v=0
	if [ -r "$CG_DIR/$1" ]; then
		read -r v < "$CG_DIR/$1" 2>/dev/null || v=0
	fi
	echo "${v:-0}"
}

wait_release() {
	local deadline_ns i p t
	deadline_ns=$(( $(now) + WAIT_BOUND_S * 1000000000 ))
	i=0
	while :; do
		read -r p < "$LP/rustfs_release_pending" 2>/dev/null || p=0
		p=${p:-0}
		if [ "$p" = 0 ]; then
			return 0
		fi
		i=$((i + 1))
		if [ $((i % 100)) -eq 0 ]; then
			t=$(now)
			if [ "$t" -ge "$deadline_ns" ]; then
				fail "deferred release stuck: pending=$p after ${WAIT_BOUND_S}s"
			fi
		fi
		sleep 0.01
	done
}

CKPT_SHA=
CKPT_BYTES=0
LIVE_CTX_BASE=0
LIVE_CHUNKS_BASE=0

assert_clean() {
	local where=$1 p lc lk pf sha
	read -r p < "$LP/rustfs_release_pending" 2>/dev/null || p=0
	[ "${p:-0}" = 0 ] || fail "$where: release_pending=$p"
	read -r lc < "$LP/rustfs_live_ctx" 2>/dev/null || lc=0
	read -r lk < "$LP/rustfs_live_chunks" 2>/dev/null || lk=0
	[ "${lc:-0}" = "$LIVE_CTX_BASE" ] || fail "$where: live_ctx=$lc baseline=$LIVE_CTX_BASE"
	[ "${lk:-0}" = "$LIVE_CHUNKS_BASE" ] || fail "$where: live_chunks=$lk baseline=$LIVE_CHUNKS_BASE"
	pf=$(priv_files)
	[ "$pf" = 0 ] || fail "$where: $pf private backing file(s) left"
	sha=$(sha256sum "$CKPT" | cut -d' ' -f1)
	[ "$sha" = "$CKPT_SHA" ] || fail "$where: checkpoint sha changed ($sha != $CKPT_SHA)"
}

# ---------------- checkpoint creation (tar ingest only) ----------------
create_checkpoint() {
	rm -f "$CKPT" "$BACK"
	truncate -s 8G "$BACK" || fail "truncate backing"
	if [ "$N" -gt 0 ]; then
		stamp "generating metadata-heavy source tree for N=$N files"
		timeout 1800 python3 - "$SRC" "$N" <<'PY' || fail "generate source tree"
import os, random, sys
root, n = sys.argv[1], int(sys.argv[2])
rnd = random.Random(7)
os.makedirs(root, exist_ok=True)
dirs = max(1, min(10000, (n + 99) // 100))
sizes = [0, 64, 256, 1024]
made = 0
for d in range(dirs):
    if made >= n:
        break
    dp = os.path.join(root, "pkg", f"d{d:04d}")
    os.makedirs(dp, exist_ok=True)
    for i in range(100):
        if made >= n:
            break
        size = rnd.choice(sizes)
        with open(os.path.join(dp, f"f{i:04d}.bin"), "wb") as f:
            payload = (f"{d}-{i}-".encode() * 1024)[:size]
            f.write(payload.ljust(size, b"x"))
        made += 1
assert made == n, (made, n)
PY
		stamp "tarring source tree"
		timeout 1800 tar -cf "$TAR" -C "$SRC" . || fail "tar source tree"
	fi

	insmod "$KO" rustfs_mem_blocks=0 rustfs_checkpoint="$CKPT" || fail "insmod checkpoint creator"
	if [ "$N" -gt 0 ]; then
		stamp "creating checkpoint via tar ingest (build=)"
		timeout 1200 mount -t rustfs -o build="$TAR" "$BACK" "$CK_MNT" || fail "checkpoint build mount"
	else
		stamp "creating empty checkpoint (no build)"
		timeout 300 mount -t rustfs "$BACK" "$CK_MNT" || fail "checkpoint empty mount"
	fi
	timeout 600 umount "$CK_MNT" || fail "checkpoint umount/save"
	timeout 60 rmmod rustfs_probe || fail "rmmod checkpoint creator"
	[ -s "$CKPT" ] || fail "checkpoint file missing or empty"
	CKPT_BYTES=$(stat -c %s "$CKPT" 2>/dev/null || echo 0)
	[ "$CKPT_BYTES" -ge 32 ] || fail "checkpoint too small ($CKPT_BYTES bytes)"
	CKPT_SHA=$(sha256sum "$CKPT" | cut -d' ' -f1)
	if [ "$N" -gt 0 ]; then
		rm -rf "$SRC" "$TAR" || fail "remove source tree/tar"
	fi
	check_dmesg
	stamp "checkpoint ready bytes=$CKPT_BYTES sha=$CKPT_SHA"
}

create_checkpoint

# ---------------- load module for measurements ----------------
stamp "loading module with rustfs_checkpoint=$CKPT"
insmod "$KO" rustfs_mem_blocks=0 rustfs_checkpoint="$CKPT" || fail "insmod payload module"
echo 1 > "$LP/rustfs_defer_release" || fail "set rustfs_defer_release=1"
echo 0 > "$LP/rustfs_release_delay_ms" || fail "set rustfs_release_delay_ms=0"
read -r LIVE_CTX_BASE < "$LP/rustfs_live_ctx" 2>/dev/null || LIVE_CTX_BASE=0
read -r LIVE_CHUNKS_BASE < "$LP/rustfs_live_chunks" 2>/dev/null || LIVE_CHUNKS_BASE=0
[ "$LIVE_CTX_BASE" = 0 ] || fail "live_ctx baseline is $LIVE_CTX_BASE, expected 0"
[ "$LIVE_CHUNKS_BASE" = 0 ] || fail "live_chunks baseline is $LIVE_CHUNKS_BASE, expected 0"
assert_clean "after module load"
stamp "module loaded: live_ctx=$LIVE_CTX_BASE live_chunks=$LIVE_CHUNKS_BASE cgroup=$CG_DIR"

# ---------------- workloads ----------------
run_state_workload() {
	local state=$1
	case "$state" in
	restore)
		OP_FILES=0
		return 0
		;;
	scan)
		timeout 1200 python3 - "$STATE_MNT" "$N" <<'PY' || fail "scan workload failed"
import os, sys
root, expected = sys.argv[1], int(sys.argv[2])
stack = [root]
count = 0
total = 0
while stack:
    d = stack.pop()
    with os.scandir(d) as it:
        for e in it:
            if e.is_dir(follow_symlinks=False):
                stack.append(e.path)
            elif e.is_file(follow_symlinks=False):
                with open(e.path, "rb", buffering=0) as f:
                    while True:
                        b = f.read(65536)
                        if not b:
                            break
                        total += len(b)
                count += 1
assert count == expected, (count, expected)
print(f"scan files={count} bytes={total}")
PY
		OP_FILES=$N
		;;
	update)
		local touched
		if [ "$N" -le 10000 ]; then
			touched=100
		elif [ "$N" -le 100000 ]; then
			touched=500
		else
			touched=1000
		fi
		timeout 600 python3 - "$STATE_MNT" "$N" "$touched" <<'PY' || fail "update workload failed"
import os, sys
root, n, touched = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
modify = touched // 2 if n > 0 else 0
create = touched - modify
for j in range(modify):
    pos = (j * n) // modify
    d, f = divmod(pos, 100)
    p = os.path.join(root, "pkg", f"d{d:04d}", f"f{f:04d}.bin")
    payload = b"UPDATED-%04d" % j
    with open(p, "r+b") as fh:
        fh.seek(0)
        fh.write(payload)
    with open(p, "rb") as fh:
        got = fh.read(len(payload))
    assert got == payload, (p, got)
upd_dir = os.path.join(root, "_upd")
os.makedirs(upd_dir, exist_ok=True)
for j in range(create):
    p = os.path.join(upd_dir, f"u{j:04d}.bin")
    payload = b"CREATED-%04d" % j
    with open(p, "wb") as fh:
        fh.write(payload)
    with open(p, "rb") as fh:
        assert fh.read() == payload, p
print(f"update modified={modify} created={create}")
PY
		OP_FILES=$touched
		;;
	*)
		fail "unknown state $state"
		;;
	esac
}

STATE_HEADER=(size state checkpoint_bytes checkpoint_sha mount_ms op_ms op_files
	umount_ms clear_ns pending_after_umount wait_release_ms release_ns
	next_usable_ms priv_bytes_before_clear priv_files_before_clear
	priv_bytes_after_clear priv_files_after_clear priv_bytes_after_release
	priv_files_after_release mem_current_before_mount mem_peak_before_mount
	mem_current_after_mount mem_peak_after_mount mem_current_after_workload
	mem_peak_after_workload mem_current_after_clear mem_peak_after_clear
	mem_current_after_release mem_peak_after_release live_ctx_baseline
	live_chunks_baseline live_ctx_after_release live_chunks_after_release
	checkpoint_sha_unchanged)
csv_add "$STATES_CSV" "${STATE_HEADER[@]}"

for state in restore scan update; do
	stamp "state $state: start"
	assert_clean "before state $state"

	mem_cur_before=$(cg_read memory.current)
	mem_peak_before=$(cg_read memory.peak)
	t_mount0=$(now)
	timeout 300 mount -t rustfs "$BACK" "$STATE_MNT" || fail "state $state: mount failed"
	t_mount1=$(now)
	mount_ms=$(( (t_mount1 - t_mount0) / 1000000 ))
	mem_cur_after_mount=$(cg_read memory.current)
	mem_peak_after_mount=$(cg_read memory.peak)

	OP_FILES=0
	t_op0=$(now)
	run_state_workload "$state"
	t_op1=$(now)
	op_ms=$(( (t_op1 - t_op0) / 1000000 ))
	mem_cur_after_workload=$(cg_read memory.current)
	mem_peak_after_workload=$(cg_read memory.peak)

	priv_before_bytes=$(priv_bytes)
	priv_before_files=$(priv_files)
	if [ "$state" = update ] && [ "$priv_before_bytes" -le 0 ]; then
		fail "state update: no private backing bytes written"
	fi

	read -r rel_total_before < "$LP/rustfs_release_total_ns" 2>/dev/null || rel_total_before=0
	t_umount0=$(now)
	timeout 120 umount "$STATE_MNT" || fail "state $state: umount failed"
	# Read the deferred queue state immediately; with delay=0 the kthread may
	# already have finished by the time userspace runs, so 0 is possible.
	read -r pending_after < "$LP/rustfs_release_pending" 2>/dev/null || pending_after=0
	pending_after=${pending_after:-0}
	read -r clear_ns < "$LP/rustfs_clear_last_ns" 2>/dev/null || clear_ns=0
	clear_ns=${clear_ns:-0}
	t_umount1=$(now)
	umount_ms=$(( (t_umount1 - t_umount0) / 1000000 ))
	[ "$pending_after" -le 1 ] || fail "state $state: pending jumped to $pending_after"

	mem_cur_after_clear=$(cg_read memory.current)
	mem_peak_after_clear=$(cg_read memory.peak)
	priv_after_clear_bytes=$(priv_bytes)
	priv_after_clear_files=$(priv_files)
	read -r pending_after_clear < "$LP/rustfs_release_pending" 2>/dev/null || pending_after_clear=0
	pending_after_clear=${pending_after_clear:-0}
	if [ "$pending_after" = 0 ]; then
		# Release had already completed before this snapshot.
		[ "$priv_after_clear_files" = 0 ] || \
			fail "state $state: pending=0 but $priv_after_clear_files private file(s) remain"
	elif [ "$pending_after_clear" = 1 ]; then
		# Deferred Release has not run yet: Clear must leave private data alone.
		[ "$priv_after_clear_files" = "$priv_before_files" ] || \
			fail "state $state: private files changed while pending ($priv_before_files -> $priv_after_clear_files)"
		[ "$priv_after_clear_bytes" = "$priv_before_bytes" ] || \
			fail "state $state: private bytes changed while pending ($priv_before_bytes -> $priv_after_clear_bytes)"
	fi

	wait_release
	rel_total=0
	for _ in $(seq 1 200); do
		read -r rel_total < "$LP/rustfs_release_total_ns" 2>/dev/null || rel_total=0
		[ "${rel_total:-0}" != "${rel_total_before:-0}" ] && break
		sleep 0.005
	done
	[ "${rel_total:-0}" != "${rel_total_before:-0}" ] || \
		fail "state $state: release_total_ns did not advance (Release did not run)"
	t_release=$(now)
	wait_release_ms=$(( (t_release - t_umount1) / 1000000 ))
	read -r release_ns < "$LP/rustfs_release_last_ns" 2>/dev/null || release_ns=0
	release_ns=${release_ns:-0}

	mem_cur_after_release=$(cg_read memory.current)
	mem_peak_after_release=$(cg_read memory.peak)
	priv_after_release_bytes=$(priv_bytes)
	priv_after_release_files=$(priv_files)
	read -r live_ctx_after < "$LP/rustfs_live_ctx" 2>/dev/null || live_ctx_after=0
	read -r live_chunks_after < "$LP/rustfs_live_chunks" 2>/dev/null || live_chunks_after=0
	live_ctx_after=${live_ctx_after:-0}
	live_chunks_after=${live_chunks_after:-0}
	[ "$priv_after_release_files" = 0 ] || \
		fail "state $state: $priv_after_release_files private file(s) left after Release"
	[ "$live_ctx_after" = "$LIVE_CTX_BASE" ] || \
		fail "state $state: live_ctx=$live_ctx_after after Release (baseline $LIVE_CTX_BASE)"
	[ "$live_chunks_after" = "$LIVE_CHUNKS_BASE" ] || \
		fail "state $state: live_chunks=$live_chunks_after after Release (baseline $LIVE_CHUNKS_BASE)"
	assert_clean "state $state after Release"

	# Next workspace: fresh clone must be usable to first ls/read.
	t_next0=$(now)
	timeout 300 mount -t rustfs "$BACK" "$NEXT_MNT" || fail "state $state: next-workspace mount failed"
	ls "$NEXT_MNT" > /dev/null || fail "state $state: next-workspace ls failed"
	if [ "$N" -gt 0 ]; then
		cat "$NEXT_MNT/pkg/d0000/f0000.bin" > /dev/null || \
			fail "state $state: next-workspace read failed"
	fi
	t_next1=$(now)
	next_usable_ms=$(( (t_next1 - t_next0) / 1000000 ))
	timeout 120 umount "$NEXT_MNT" || fail "state $state: next-workspace umount failed"
	wait_release
	assert_clean "state $state next-workspace"

	csv_add "$STATES_CSV" "$N" "$state" "$CKPT_BYTES" "$CKPT_SHA" \
		"$mount_ms" "$op_ms" "$OP_FILES" "$umount_ms" "$clear_ns" \
		"$pending_after" "$wait_release_ms" "$release_ns" "$next_usable_ms" \
		"$priv_before_bytes" "$priv_before_files" \
		"$priv_after_clear_bytes" "$priv_after_clear_files" \
		"$priv_after_release_bytes" "$priv_after_release_files" \
		"${mem_cur_before:-0}" "${mem_peak_before:-0}" \
		"${mem_cur_after_mount:-0}" "${mem_peak_after_mount:-0}" \
		"${mem_cur_after_workload:-0}" "${mem_peak_after_workload:-0}" \
		"${mem_cur_after_clear:-0}" "${mem_peak_after_clear:-0}" \
		"${mem_cur_after_release:-0}" "${mem_peak_after_release:-0}" \
		"$LIVE_CTX_BASE" "$LIVE_CHUNKS_BASE" \
		"$live_ctx_after" "$live_chunks_after" 1
	stamp "state $state: mount=${mount_ms}ms op=${op_ms}ms umount=${umount_ms}ms pending=$pending_after clear_ns=$clear_ns wait=${wait_release_ms}ms release_ns=$release_ns next=${next_usable_ms}ms priv=${priv_before_bytes}->${priv_after_clear_bytes}->${priv_after_release_bytes}"
	check_dmesg
done

# ---------------- repeated clone/clear/release cycles ----------------
stamp "cycles: start ($CYCLES cycles)"
CYCLE_HEADER=(size cycle mount_ms create_ms umount_ms clear_ns
	pending_after_umount wait_release_ms release_ns priv_bytes_after_release
	priv_files_after_release live_ctx live_chunks mem_current_after_release
	mem_peak_after_release checkpoint_sha_unchanged)
csv_add "$CYCLES_CSV" "${CYCLE_HEADER[@]}"

MAX_PENDING=0
CYC_PRIV_FILES_FINAL=0
CYC_MEM_FIRST=""
CYC_MEM_LAST=""
CYC_MEM_MIN=""
CYC_MEM_MAX=""
for i in $(seq 1 "$CYCLES"); do
	wait_release
	assert_clean "cycle $i before mount"

	t_m0=$(now)
	timeout 300 mount -t rustfs "$BACK" "$CYC_MNT" || fail "cycle $i: mount failed"
	t_m1=$(now)
	mount_ms=$(( (t_m1 - t_m0) / 1000000 ))

	t_c0=$(now)
	printf 'cycle-%d\n' "$i" > "$CYC_MNT/cycle-$i.txt" || fail "cycle $i: create failed"
	[ "$(cat "$CYC_MNT/cycle-$i.txt")" = "cycle-$i" ] || fail "cycle $i: readback failed"
	t_c1=$(now)
	create_ms=$(( (t_c1 - t_c0) / 1000000 ))

	read -r rel_total_before < "$LP/rustfs_release_total_ns" 2>/dev/null || rel_total_before=0
	t_u0=$(now)
	timeout 120 umount "$CYC_MNT" || fail "cycle $i: umount failed"
	read -r pending_after < "$LP/rustfs_release_pending" 2>/dev/null || pending_after=0
	pending_after=${pending_after:-0}
	read -r clear_ns < "$LP/rustfs_clear_last_ns" 2>/dev/null || clear_ns=0
	clear_ns=${clear_ns:-0}
	t_u1=$(now)
	umount_ms=$(( (t_u1 - t_u0) / 1000000 ))
	[ "$pending_after" -le 1 ] || fail "cycle $i: pending jumped to $pending_after"
	if [ "$pending_after" -gt "$MAX_PENDING" ]; then
		MAX_PENDING=$pending_after
	fi

	wait_release
	rel_total=0
	for _ in $(seq 1 200); do
		read -r rel_total < "$LP/rustfs_release_total_ns" 2>/dev/null || rel_total=0
		[ "${rel_total:-0}" != "${rel_total_before:-0}" ] && break
		sleep 0.005
	done
	[ "${rel_total:-0}" != "${rel_total_before:-0}" ] || \
		fail "cycle $i: release_total_ns did not advance"
	t_rel=$(now)
	wait_release_ms=$(( (t_rel - t_u1) / 1000000 ))
	read -r release_ns < "$LP/rustfs_release_last_ns" 2>/dev/null || release_ns=0
	release_ns=${release_ns:-0}

	priv_rel_bytes=$(priv_bytes)
	priv_rel_files=$(priv_files)
	read -r live_ctx < "$LP/rustfs_live_ctx" 2>/dev/null || live_ctx=0
	read -r live_chunks < "$LP/rustfs_live_chunks" 2>/dev/null || live_chunks=0
	live_ctx=${live_ctx:-0}
	live_chunks=${live_chunks:-0}
	mem_cur=$(cg_read memory.current)
	mem_peak=$(cg_read memory.peak)
	[ "$priv_rel_files" = 0 ] || fail "cycle $i: $priv_rel_files private file(s) left after Release"
	[ "$live_ctx" = "$LIVE_CTX_BASE" ] || fail "cycle $i: live_ctx=$live_ctx"
	[ "$live_chunks" = "$LIVE_CHUNKS_BASE" ] || fail "cycle $i: live_chunks=$live_chunks"
	assert_clean "cycle $i after Release"

	if [ -z "$CYC_MEM_FIRST" ]; then
		CYC_MEM_FIRST=$mem_cur
		CYC_MEM_MIN=$mem_cur
		CYC_MEM_MAX=$mem_cur
	fi
	CYC_MEM_LAST=$mem_cur
	if [ "$mem_cur" -lt "$CYC_MEM_MIN" ]; then CYC_MEM_MIN=$mem_cur; fi
	if [ "$mem_cur" -gt "$CYC_MEM_MAX" ]; then CYC_MEM_MAX=$mem_cur; fi
	CYC_PRIV_FILES_FINAL=$priv_rel_files

	csv_add "$CYCLES_CSV" "$N" "$i" "$mount_ms" "$create_ms" "$umount_ms" \
		"$clear_ns" "$pending_after" "$wait_release_ms" "$release_ns" \
		"$priv_rel_bytes" "$priv_rel_files" "$live_ctx" "$live_chunks" \
		"$mem_cur" "$mem_peak" 1
	if [ $((i % 5)) -eq 0 ] || [ "$i" = "$CYCLES" ]; then
		stamp "cycle $i/$CYCLES: mount=${mount_ms}ms create=${create_ms}ms umount=${umount_ms}ms pending=$pending_after wait=${wait_release_ms}ms priv=${priv_rel_bytes}/${priv_rel_files} live_ctx=$live_ctx live_chunks=$live_chunks mem_current=$mem_cur"
	fi
	check_dmesg
done

wait_release
assert_clean "after cycles"
read -r PENDING_FINAL < "$LP/rustfs_release_pending" 2>/dev/null || PENDING_FINAL=0
PENDING_FINAL=${PENDING_FINAL:-0}
[ "$PENDING_FINAL" = 0 ] || fail "final release_pending=$PENDING_FINAL"
[ "$MAX_PENDING" -le 1 ] || fail "max pending=$MAX_PENDING exceeded 1"
CYC_PRIV_FILES_FINAL=$(priv_files)
[ "$CYC_PRIV_FILES_FINAL" = 0 ] || fail "final private files=$CYC_PRIV_FILES_FINAL"
[ -n "$CYC_MEM_FIRST" ] || { CYC_MEM_FIRST=0; CYC_MEM_LAST=0; CYC_MEM_MIN=0; CYC_MEM_MAX=0; }

check_dmesg
{
	echo "size=$N"
	echo "cycles=$CYCLES"
	echo "checkpoint_bytes=$CKPT_BYTES"
	echo "checkpoint_sha=$CKPT_SHA"
	echo "max_pending=$MAX_PENDING"
	echo "pending_final=$PENDING_FINAL"
	echo "private_files_final=$CYC_PRIV_FILES_FINAL"
	echo "live_ctx_baseline=$LIVE_CTX_BASE"
	echo "live_chunks_baseline=$LIVE_CHUNKS_BASE"
	echo "cgroup_current_first=$CYC_MEM_FIRST"
	echo "cgroup_current_last=$CYC_MEM_LAST"
	echo "cgroup_current_min=$CYC_MEM_MIN"
	echo "cgroup_current_max=$CYC_MEM_MAX"
	echo "status=OK"
} > "$SUMMARY"
stamp "summary: size=$N cycles=$CYCLES max_pending=$MAX_PENDING pending_final=$PENDING_FINAL priv_files=$CYC_PRIV_FILES_FINAL cgroup_current first=$CYC_MEM_FIRST last=$CYC_MEM_LAST min=$CYC_MEM_MIN max=$CYC_MEM_MAX"
echo "LIFECYCLE_SWEEP_OK size=$N"
exit 0
