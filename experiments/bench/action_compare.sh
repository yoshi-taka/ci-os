#!/usr/bin/env bash
# Real CI comparison of ext4 and tmpdskfs on one runner.
#
# Every measured tmpdskfs cycle mounts through the real action scripts
# (.github/tmpdskfs-action/main.js + post.js) with the automatic prebuilt-module
# path (GITHUB_ACTION_REPOSITORY=yoshi-taka/tmpdskfs, fresh RUNNER_TEMP per cycle).
# A cycle is marked failed unless module-source=prebuilt and mounted=true.
#
# Workloads (same input for both filesystems, run inside the workspace):
#   pnpm  - offline cold install from a warmed shared pnpm store
#   cache - restore a 10k-file tree (ext4 tar extract) / checkpoint mount, then
#           full read scan and a capped 100-file update
#   oss   - pinned ripgrep clone, status, checkout, clean build, incremental
#           build and cargo test --no-run with an offline shared CARGO_HOME
#
# Must run as root (memrun, insmod/mount, loop mounts).
# Usage: bash action_compare.sh [outdir]
# Env: REPS SEED WORKLOADS MEM_LIMIT N_FILES IMG_MB OSS_REPO OSS_COMMIT
#      TMPDSKFS_KO GITHUB_TOKEN CELL_TIMEOUT WORK_TIMEOUT STEP_TIMEOUT
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
SELF="$HERE/$(basename "$0")"
ACTION_MAIN="$ROOT/.github/tmpdskfs-action/main.js"
ACTION_POST="$ROOT/.github/tmpdskfs-action/post.js"
MEMRUN="$ROOT/experiments/kfs/memrun.sh"
TMPDSKFS_KO=${TMPDSKFS_KO:-$ROOT/experiments/rust-freestanding/vfs_probe/tmpdskfs.ko}

now() { date +%s%N; }
to_ms() { echo $(( ($2 - $1) / 1000000 )); }

output_get() { # <github-output> <key>
	awk -v k="$2" 'index($0, k "=") == 1 { print substr($0, length(k) + 2); exit }' "$1" 2> /dev/null
}

io_snapshot() { # <cgroup-dir>
	local cg=$1
	if [ -r "$cg/io.stat" ]; then
		awk '{
			for (i = 1; i <= NF; i++) {
				split($i, a, "=")
				if (a[1] == "rbytes") r += a[2]
				else if (a[1] == "wbytes") w += a[2]
			}
		} END { printf "%d %d\n", r + 0, w + 0 }' "$cg/io.stat"
	else
		echo "- -"
	fi
}

step_run() { # <name> <timeout_s> <cmd...>
	local name=$1 tmo=$2 t0 t1 rc
	shift 2
	t0=$(now)
	timeout -k 10 "$tmo" "$@"
	rc=$?
	t1=$(now)
	printf '%s,%s,%s\n' "$name" "$rc" "$(to_ms "$t0" "$t1")" >> "$STEPS"
	return "$rc"
}

run_pnpm() {
	cp "$PKG_JSON" "$WS/package.json" || return 1
	if [ -f "$PNPM_LOCK" ]; then
		cp "$PNPM_LOCK" "$WS/pnpm-lock.yaml" || return 1
	fi
	local args=(install --offline --ignore-scripts --store-dir "$PNPM_STORE")
	if [ -f "$WS/pnpm-lock.yaml" ]; then
		args+=(--frozen-lockfile)
	fi
	step_run pnpm-install "$STEP_TIMEOUT" pnpm "${args[@]}"
}

run_cache_work() {
	local rc
	step_run scan "$STEP_TIMEOUT" \
		bash -c 'find . -type f -print0 | xargs -0 -r cat > /dev/null'
	rc=$?
	[ "$rc" -eq 0 ] || return "$rc"
	step_run update "$STEP_TIMEOUT" \
		bash -c 'find . -type f | LC_ALL=C sort | head -n 100 | while IFS= read -r f; do printf "update\n" >> "$f" || exit 1; done'
	return $?
}

oss_step() { # <name> <cmd...>
	local name=$1
	shift
	step_run "$name" "$STEP_TIMEOUT" "$@" >> "$RD/oss.log" 2>&1
}

run_oss() {
	local rc got f
	oss_step oss-clone git clone -q --depth 1 --branch pinned "file://$OSS_REF" "$WS/oss"
	rc=$?
	[ "$rc" -eq 0 ] || return "$rc"
	got=$(git -C "$WS/oss" rev-parse HEAD 2>> "$RD/oss.log") || return 3
	if [ "$got" != "$OSS_COMMIT" ]; then
		echo "commit mismatch: $got != $OSS_COMMIT" >> "$RD/oss.log"
		return 3
	fi
	oss_step oss-status bash -c 'cd oss && git status --porcelain >/dev/null'
	rc=$?
	[ "$rc" -eq 0 ] || return "$rc"
	oss_step oss-checkout bash -c 'cd oss && git checkout -q -- .'
	rc=$?
	[ "$rc" -eq 0 ] || return "$rc"
	oss_step oss-clean-build bash -c 'cd oss && cargo build --quiet'
	rc=$?
	[ "$rc" -eq 0 ] || return "$rc"
	f=$(cd "$WS/oss" && find crates -name '*.rs' | LC_ALL=C sort | head -1)
	if [ -z "$f" ]; then
		echo "no .rs file found under crates/" >> "$RD/oss.log"
		return 4
	fi
	printf '\n// ci-os incremental marker\n' >> "$WS/oss/$f" || return 4
	oss_step oss-incremental-build bash -c 'cd oss && cargo build --quiet'
	rc=$?
	[ "$rc" -eq 0 ] || return "$rc"
	oss_step oss-test bash -c 'cd oss && cargo test --quiet --no-run'
	return $?
}

# ---------------------------------------------------------------- one cycle
if [ "${1:-}" = "--one" ]; then
	fs=${2:?}
	workload=${3:?}
	rep=${4:?}
	order_index=${5:?}
	RD=${6:?}
	CDIR=${7:?}
	LABEL=${8:?}

	[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }
	mkdir -p "$RD" "$CDIR/ws" "$CDIR/runner-temp"
	WS="$CDIR/ws"
	RTEMP="$CDIR/runner-temp"
	IMG="$CDIR/ext4.img"
	STEPS="$RD/steps.csv"
	printf 'step,rc,ms\n' > "$STEPS"

	setup_ms=""
	restore_ms=""
	work_ms=""
	cleanup_ms=""
	total_ms=""
	setup_rc=1
	work_rc=1
	cleanup_rc=1
	success=0
	module_source=""
	action_timings=""
	mounted_out=""
	fallback_out=""
	image_bytes=""
	workspace_disk_bytes=""
	io_read_bytes=""
	io_write_bytes=""

	cg_rel=$(awk -F: '$1 == "0" { print $3; exit }' /proc/self/cgroup 2> /dev/null)
	CG="/sys/fs/cgroup${cg_rel}"
	io_before=$(io_snapshot "$CG")
	TOTAL0=$(now)

	# ---- setup (fresh empty workspace) ----
	if [ "$fs" = ext4 ]; then
		rm -f "$IMG"
		T0=$(now)
		truncate -s "${IMG_MB}M" "$IMG" &&
			mkfs.ext4 -q -F "$IMG" &&
			mount -o loop "$IMG" "$WS"
		setup_rc=$?
		T1=$(now)
		setup_ms=$(to_ms "$T0" "$T1")
		printf 'setup,%s,%s\n' "$setup_rc" "$setup_ms" >> "$STEPS"
	elif [ "$fs" = tmpdskfs ]; then
		setup_rc=0
		CKPT=""
		if [ "$workload" = cache ]; then
			# Prepared once outside the measured cycles; clone mounts read the
			# checkpoint image only and never write it back.
			CKPT="$CACHE_CKPT"
		fi
		GOUT="$CDIR/github_output"
		: > "$GOUT"
		E=(
			"GITHUB_ACTION_PATH=$ROOT"
			"GITHUB_ACTION_REPOSITORY=yoshi-taka/tmpdskfs"
			"RUNNER_TEMP=$RTEMP"
			"GITHUB_OUTPUT=$GOUT"
			"INPUT_MOUNT-POINT=$WS"
			"INPUT_SOURCE=$CDIR/backing.img"
			"INPUT_MEM-BLOCKS=0"
			"INPUT_FALLBACK=false"
			"INPUT_REUSE-BACKING=false"
			"INPUT_GITHUB-TOKEN=${GITHUB_TOKEN:-}"
		)
		if [ -n "$CKPT" ]; then
			E+=("INPUT_CHECKPOINT=$CKPT")
		fi
		T0=$(now)
		timeout 300 env -u INPUT_CHECKPOINT -u INPUT_PREBUILT-MODULE \
			-u INPUT_PREBUILT-SHA256 "${E[@]}" \
			node "$ACTION_MAIN" > "$RD/action-main.log" 2>&1
		setup_rc=$?
		T1=$(now)
		setup_ms=$(to_ms "$T0" "$T1")
		if [ -f "$GOUT" ]; then
			mounted_out=$(output_get "$GOUT" mounted)
			fallback_out=$(output_get "$GOUT" fallback)
			module_source=$(output_get "$GOUT" module-source)
			action_timings=$(output_get "$GOUT" timings)
			if [ "$workload" = cache ]; then
				# tmpdskfs restores the tree during mount; report that component
				# alongside ext4's tar extract.
				restore_ms=$(printf '%s' "$action_timings" | tr ';' '\n' |
					awk -F= '$1 == "mount_ms" { printf "%.0f\n", $2; exit }')
				[ -n "$restore_ms" ] || restore_ms=""
			fi
		fi
		if [ "$setup_rc" -eq 0 ]; then
			if [ "$mounted_out" != "true" ] || [ "$fallback_out" = "true" ] ||
				[ "$module_source" != "prebuilt" ]; then
				echo "tmpdskfs action did not mount via prebuilt: rc=$setup_rc mounted=$mounted_out fallback=$fallback_out module-source=$module_source" >&2
				setup_rc=1
			fi
		fi
		printf 'action-main,%s,%s\n' "$setup_rc" "$setup_ms" >> "$STEPS"
	else
		echo "unknown fs: $fs" >&2
		T0=$(now)
		setup_rc=2
		T1=$(now)
		setup_ms=$(to_ms "$T0" "$T1")
	fi

	# ---- workload (cwd is the mounted workspace) ----
	if [ "$setup_rc" -eq 0 ]; then
		W0=$(now)
		skip_work=0
		if [ "$workload" = cache ] && [ "$fs" = ext4 ]; then
			TR0=$(now)
			timeout -k 10 "$STEP_TIMEOUT" tar -xf "$CACHE_TAR" -C "$WS" \
				> "$RD/tar-restore.log" 2>&1
			restore_rc=$?
			TR1=$(now)
			restore_ms=$(to_ms "$TR0" "$TR1")
			printf 'tar-restore,%s,%s\n' "$restore_rc" "$restore_ms" >> "$STEPS"
			if [ "$restore_rc" -ne 0 ]; then
				work_rc=$restore_rc
				skip_work=1
			fi
			W0=$(now)
		fi
		if [ "$skip_work" -eq 0 ]; then
			(
				cd "$WS" || exit 1
				case "$workload" in
				pnpm)
					run_pnpm > "$RD/pnpm.log" 2>&1
					;;
				cache)
					run_cache_work > "$RD/cache-work.log" 2>&1
					;;
				oss)
					export CARGO_HOME="$CARGO_HOME_WARM"
					export CARGO_NET_OFFLINE=true
					export CARGO_TERM_COLOR=never
					run_oss
					;;
				*)
					echo "unknown workload: $workload" >&2
					exit 2
					;;
				esac
			)
			work_rc=$?
		fi
		W1=$(now)
		work_ms=$(to_ms "$W0" "$W1")
	else
		work_rc=125
		work_ms=""
	fi

	# ---- disk footprint while the workspace is still mounted ----
	if [ "$fs" = ext4 ]; then
		if [ -f "$IMG" ]; then
			image_bytes=$(du -s --block-size=1 "$IMG" 2> /dev/null | cut -f1)
		fi
	else
		files=()
		[ -e "$CDIR/backing.img" ] && files+=("$CDIR/backing.img")
		for f in "$CDIR"/backing.img.priv.*; do
			[ -e "$f" ] && files+=("$f")
		done
		if [ "$workload" = cache ] && [ -e "$CACHE_CKPT" ]; then
			files+=("$CACHE_CKPT")
		fi
		if [ "${#files[@]}" -gt 0 ]; then
			image_bytes=$(du -s --block-size=1 "${files[@]}" 2> /dev/null |
				awk '{ s += $1 } END { print s + 0 }')
		fi
	fi
	if [ -d "$WS" ]; then
		workspace_disk_bytes=$(du -s --block-size=1 "$WS" 2> /dev/null | cut -f1)
	fi

	# ---- cleanup (umount/post, remove image artifacts, verify unloaded) ----
	C0=$(now)
	cleanup_rc=0
	if [ "$fs" = ext4 ]; then
		if mountpoint -q "$WS" > /dev/null 2>&1; then
			timeout 120 umount "$WS" || {
				cleanup_rc=1
				timeout 30 umount -l "$WS" > /dev/null 2>&1 || true
			}
		fi
		rm -f "$IMG" || cleanup_rc=1
		printf 'cleanup,%s,%s\n' "$cleanup_rc" "$(to_ms "$C0" "$(now)")" >> "$STEPS"
	elif [ "$fs" = tmpdskfs ]; then
		CENV=(
			"GITHUB_ACTION_PATH=$ROOT"
			"GITHUB_ACTION_REPOSITORY=yoshi-taka/tmpdskfs"
			"RUNNER_TEMP=$RTEMP"
		)
		timeout 180 env "${CENV[@]}" node "$ACTION_POST" > "$RD/action-post.log" 2>&1
		cleanup_rc=$?
		if mountpoint -q "$WS" > /dev/null 2>&1; then
			cleanup_rc=1
			timeout 30 umount "$WS" > /dev/null 2>&1 ||
				timeout 30 umount -l "$WS" > /dev/null 2>&1 || true
		fi
		if grep -q '^tmpdskfs ' /proc/modules 2> /dev/null; then
			cleanup_rc=1
			timeout 30 rmmod tmpdskfs > /dev/null 2>&1 || true
		fi
		rm -f "$CDIR/backing.img" "$CDIR"/backing.img.priv.* > /dev/null 2>&1 ||
			cleanup_rc=1
		printf 'action-post,%s,%s\n' "$cleanup_rc" "$(to_ms "$C0" "$(now)")" >> "$STEPS"
	fi
	C1=$(now)
	cleanup_ms=$(to_ms "$C0" "$C1")
	total_ms=$(to_ms "$TOTAL0" "$C1")

	# ---- cgroup I/O delta for the whole cycle ----
	if [ "$io_before" != "- -" ]; then
		io_after=$(io_snapshot "$CG")
		if [ "$io_after" != "- -" ]; then
			br=${io_before% *}
			bw=${io_before#* }
			ar=${io_after% *}
			aw=${io_after#* }
			io_read_bytes=$((ar - br))
			io_write_bytes=$((aw - bw))
		fi
	fi

	if [ "$setup_rc" -eq 0 ] && [ "$work_rc" -eq 0 ] && [ "$cleanup_rc" -eq 0 ]; then
		success=1
	fi

	{
		echo "fs,workload,rep,order_index,success,setup_ms,restore_ms,work_ms,cleanup_ms,total_ms,module_source,action_timings,image_bytes,workspace_disk_bytes,cgroup_out,io_read_bytes,io_write_bytes,work_rc,setup_rc,cleanup_rc"
		printf '%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s\n' \
			"$fs" "$workload" "$rep" "$order_index" "$success" \
			"$setup_ms" "$restore_ms" "$work_ms" "$cleanup_ms" "$total_ms" \
			"$module_source" "$action_timings" "$image_bytes" "$workspace_disk_bytes" \
			"$CG" "$io_read_bytes" "$io_write_bytes" \
			"$work_rc" "$setup_rc" "$cleanup_rc"
	} > "$RD/result.csv"
	exit 0
fi

# ---------------------------------------------------------------- outer run
[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }

OUT=${1:-$HERE/action-compare-results}
REPS=${REPS:-5}
SEED=${SEED:-1}
WORKLOADS=${WORKLOADS:-"pnpm cache oss"}
MEM_LIMIT=${MEM_LIMIT:-8G}
N_FILES=${N_FILES:-10000}
IMG_MB=${IMG_MB:-4096}
CELL_TIMEOUT=${CELL_TIMEOUT:-1800}
WORK_TIMEOUT=${WORK_TIMEOUT:-900}
STEP_TIMEOUT=${STEP_TIMEOUT:-$WORK_TIMEOUT}
WORK_ROOT=${WORK_ROOT:-/tmp/action-compare-work-$$}
GITHUB_TOKEN=${GITHUB_TOKEN:-${GH_TOKEN:-}}
OSS_REPO=${OSS_REPO:-https://github.com/BurntSushi/ripgrep}
OSS_COMMIT=${OSS_COMMIT:-}

[ -n "$WORKLOADS" ] || { echo "WORKLOADS is empty" >&2; exit 2; }
for w in $WORKLOADS; do
	case "$w" in
	pnpm | cache | oss) ;;
	*)
		echo "unknown workload: $w" >&2
		exit 2
		;;
	esac
done

OUT=$(mkdir -p "$OUT" && cd "$OUT" && pwd) || exit 1
mkdir -p "$WORK_ROOT" || exit 1
WORK_ROOT=$(cd "$WORK_ROOT" && pwd)
PREP="$WORK_ROOT/prep"
CYCLES="$WORK_ROOT/cycles"
mkdir -p "$OUT/runs" "$PREP" "$CYCLES"

CACHE_SRC="$PREP/cache-src"
CACHE_TAR="$PREP/cache.tar"
CACHE_CKPT="$PREP/cache.ckpt"
PKG_JSON="$PREP/package.json"
PNPM_LOCK="$PREP/pnpm-lock.yaml"
PNPM_STORE="$PREP/pnpm-store"
OSS_REF=${OSS_REF:-$PREP/oss-ref.git}
case "$OSS_REF" in
/*) ;;
*) OSS_REF="$WORK_ROOT/$OSS_REF" ;;
esac
case "$TMPDSKFS_KO" in
/*) ;;
*) TMPDSKFS_KO="$ROOT/$TMPDSKFS_KO" ;;
esac
CARGO_HOME_WARM="$PREP/cargo-home"
PREP_LOG="$OUT/prep.log"

export OUT WORK_ROOT PREP CACHE_TAR CACHE_CKPT PKG_JSON PNPM_LOCK PNPM_STORE \
	OSS_REF OSS_COMMIT CARGO_HOME_WARM GITHUB_TOKEN IMG_MB WORK_TIMEOUT \
	STEP_TIMEOUT

has_workload() {
	case " $WORKLOADS " in
	*" $1 "*) return 0 ;;
	*) return 1 ;;
	esac
}

prepare_pnpm() {
	has_workload pnpm || return 0
	command -v pnpm > /dev/null 2>&1 || { echo "pnpm not found" >&2; return 1; }
	cat > "$PKG_JSON" <<'JSON'
{
  "name": "ci-os-pnpm-probe",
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
	local warm="$PREP/pnpm-warm"
	rm -rf "$warm" "$PNPM_STORE"
	mkdir -p "$warm"
	cp "$PKG_JSON" "$warm/package.json"
	(
		cd "$warm" &&
			CI=false pnpm install --ignore-scripts --store-dir "$PNPM_STORE" \
				--reporter=append-only
	) || return 1
	[ -s "$warm/pnpm-lock.yaml" ] || { echo "pnpm-lock.yaml was not generated" >&2; return 1; }
	cp "$warm/pnpm-lock.yaml" "$PNPM_LOCK" || return 1
	# Verify that the exact offline install used in measured cycles works.
	(
		cd "$warm" &&
			rm -rf node_modules &&
			CI=false pnpm install --offline --ignore-scripts \
				--store-dir "$PNPM_STORE" --frozen-lockfile --reporter=append-only
	) || return 1
	rm -rf "$warm"
	echo "pnpm store warmed at $PNPM_STORE"
}

prepare_cache() {
	has_workload cache || return 0
	[ -f "$TMPDSKFS_KO" ] || { echo "missing local module $TMPDSKFS_KO (build it first)" >&2; return 1; }
	local prep_mnt="$PREP/cache-mnt"
	local back="$PREP/cache-build.backing"

	rm -rf "$CACHE_SRC"
	mkdir -p "$CACHE_SRC"
	python3 - "$CACHE_SRC" "$N_FILES" <<'PY' || return 1
import os, random, sys
root, n = sys.argv[1], int(sys.argv[2])
rnd = random.Random(11)
made = 0
dirs = max(1, (n + 99) // 100)
for d in range(dirs):
    dp = os.path.join(root, f"pkg/d{d:04d}")
    os.makedirs(dp, exist_ok=True)
    for i in range(100):
        if made >= n:
            break
        size = rnd.choice([0, 64, 256, 1024, 4096, 16384, 65536])
        with open(os.path.join(dp, f"f{i:04d}.bin"), "wb") as f:
            f.write((f"{d}-{i}-".encode() * 1024)[:size].ljust(size, b"x"))
        made += 1
print(f"prepared {made} files")
PY
	tar --mtime='@0' --owner=0 --group=0 --numeric-owner \
		-cf "$CACHE_TAR" -C "$CACHE_SRC" . || return 1

	rm -f "$CACHE_CKPT" "$back"
	mkdir -p "$prep_mnt"
	if mountpoint -q "$prep_mnt" 2> /dev/null; then
		umount "$prep_mnt" || return 1
	fi
	truncate -s "${IMG_MB}M" "$back" || return 1
	rmmod tmpdskfs 2> /dev/null || true
	insmod "$TMPDSKFS_KO" tmpdskfs_checkpoint="$CACHE_CKPT" || return 1
	if ! mount -t tmpdskfs -o build="$CACHE_TAR" "$back" "$prep_mnt"; then
		rmmod tmpdskfs 2> /dev/null || true
		return 1
	fi
	sync
	if ! umount "$prep_mnt"; then
		umount -l "$prep_mnt" 2> /dev/null || true
		rmmod tmpdskfs 2> /dev/null || true
		return 1
	fi
	rmmod tmpdskfs || return 1
	[ -s "$CACHE_CKPT" ] || { echo "checkpoint was not written" >&2; return 1; }
	rm -f "$back"
	echo "cache tar=$(stat -c %s "$CACHE_TAR") bytes checkpoint=$(stat -c %s "$CACHE_CKPT") bytes files=$N_FILES"
}

prepare_oss() {
	has_workload oss || return 0
	if [ ! -d "$OSS_REF" ]; then
		git clone -q --bare "$OSS_REPO" "$OSS_REF" || return 1
	fi
	if [ -n "$OSS_COMMIT" ]; then
		if ! git -C "$OSS_REF" cat-file -e "${OSS_COMMIT}^{commit}" 2> /dev/null; then
			git -C "$OSS_REF" fetch -q origin \
				'+refs/heads/*:refs/remotes/origin/*' \
				'+refs/tags/*:refs/tags/*' || return 1
		fi
	else
		OSS_COMMIT=$(git -C "$OSS_REF" rev-parse --verify -q 'HEAD^{commit}') || return 1
	fi
	[ -n "$OSS_COMMIT" ] || { echo "cannot determine OSS commit" >&2; return 1; }
	git -C "$OSS_REF" cat-file -e "${OSS_COMMIT}^{commit}" 2> /dev/null ||
		{ echo "commit $OSS_COMMIT not in $OSS_REF" >&2; return 1; }
	git -C "$OSS_REF" update-ref refs/heads/pinned "$OSS_COMMIT" || return 1
	export OSS_COMMIT

	mkdir -p "$CARGO_HOME_WARM"
	local warm="$PREP/oss-warm"
	rm -rf "$warm"
	git clone -q --depth 1 --branch pinned "file://$OSS_REF" "$warm" || return 1
	local got
	got=$(git -C "$warm" rev-parse HEAD) || return 1
	[ "$got" = "$OSS_COMMIT" ] || { echo "warm clone commit mismatch: $got" >&2; return 1; }
	(
		cd "$warm" &&
			CARGO_HOME="$CARGO_HOME_WARM" CARGO_TERM_COLOR=never cargo fetch &&
			CARGO_HOME="$CARGO_HOME_WARM" CARGO_NET_OFFLINE=true cargo build --quiet &&
			CARGO_HOME="$CARGO_HOME_WARM" CARGO_NET_OFFLINE=true cargo test --quiet --no-run
	) || return 1
	rm -rf "$warm"
	echo "oss pinned commit=$OSS_COMMIT cargo_home=$CARGO_HOME_WARM"
}

run_prep() {
	local name=$1
	shift
	echo "== prep $name $(date -u) ==" >> "$PREP_LOG"
	if ! "$@" >> "$PREP_LOG" 2>&1; then
		echo "prep $name failed; tail of $PREP_LOG:" >&2
		tail -n 40 "$PREP_LOG" >&2
		exit 1
	fi
}

cleanup_stray() { # <cycle-dir>
	local cdir=$1 f mp
	if [ -f "$cdir/runner-temp/tmpdskfs-action-state.json" ] && [ -f "$ACTION_POST" ]; then
		timeout 180 env \
			"GITHUB_ACTION_PATH=$ROOT" \
			"GITHUB_ACTION_REPOSITORY=yoshi-taka/tmpdskfs" \
			"RUNNER_TEMP=$cdir/runner-temp" \
			node "$ACTION_POST" > /dev/null 2>&1 || true
	fi
	if command -v pkill > /dev/null 2>&1; then
		pkill -TERM -f "$cdir" 2> /dev/null || true
		sleep 0.2 2> /dev/null || true
		pkill -KILL -f "$cdir" 2> /dev/null || true
	fi
	if [ -r /proc/mounts ]; then
		awk -v p="$cdir" 'index($2, p) == 1 { print $2 }' /proc/mounts 2> /dev/null |
			while IFS= read -r mp; do
				[ -n "$mp" ] || continue
				umount "$mp" 2> /dev/null || umount -l "$mp" 2> /dev/null || true
			done
	fi
	if grep -q '^tmpdskfs ' /proc/modules 2> /dev/null; then
		if ! grep -q ' tmpdskfs ' /proc/mounts 2> /dev/null; then
			rmmod tmpdskfs 2> /dev/null || true
		fi
	fi
	rm -rf "$cdir"
}

: > "$PREP_LOG"
if has_workload pnpm; then run_prep pnpm prepare_pnpm; fi
if has_workload cache; then run_prep cache prepare_cache; fi
if has_workload oss; then run_prep oss prepare_oss; fi

export OSS_COMMIT OSS_REF CARGO_HOME_WARM CACHE_TAR CACHE_CKPT PKG_JSON PNPM_LOCK PNPM_STORE

{
	echo "date=$(date -u)"
	uname -a
	echo "nproc=$(nproc 2> /dev/null || echo '?')"
	free -h 2> /dev/null || true
	rustc -vV 2> /dev/null || true
	cargo -V 2> /dev/null || true
	node --version 2> /dev/null || true
	pnpm --version 2> /dev/null || true
	git --version 2> /dev/null || true
	python3 --version 2> /dev/null || true
	echo "reps=$REPS seed=$SEED workloads=$WORKLOADS mem_limit=$MEM_LIMIT n_files=$N_FILES img_mb=$IMG_MB"
	echo "oss_repo=$OSS_REPO oss_commit=$OSS_COMMIT"
	echo "cache_tar=$CACHE_TAR bytes=$(stat -c %s "$CACHE_TAR" 2> /dev/null || echo '')"
	echo "cache_ckpt=$CACHE_CKPT bytes=$(stat -c %s "$CACHE_CKPT" 2> /dev/null || echo '')"
	echo "tmpdskfs_ko=$TMPDSKFS_KO sha256=$(sha256sum "$TMPDSKFS_KO" 2> /dev/null | cut -d' ' -f1)"
} > "$OUT/meta.txt" 2>&1

# One randomized order across every (rep, workload, filesystem) cell.
python3 - "$SEED" "$REPS" "$WORKLOADS" > "$OUT/order.txt" <<'PY'
import random, sys
seed, reps = int(sys.argv[1]), int(sys.argv[2])
workloads = sys.argv[3].split()
runs = [(rep, w, fs) for rep in range(1, reps + 1)
        for w in workloads for fs in ("ext4", "tmpdskfs")]
random.Random(seed).shuffle(runs)
for i, (rep, w, fs) in enumerate(runs, 1):
    print(i, rep, w, fs)
PY

while read -r idx rep workload fs; do
	[ -n "${idx:-}" ] || continue
	label="o${idx}-r${rep}-${workload}-${fs}"
	rd="$OUT/runs/$label"
	cdir="$CYCLES/$label"
	rm -rf "$cdir" "$rd"
	mkdir -p "$cdir" "$rd"
	echo "[$(date -u +%H:%M:%S)] order=$idx rep=$rep workload=$workload fs=$fs label=$label"
	timeout -k 10 "$CELL_TIMEOUT" bash "$MEMRUN" "$MEM_LIMIT" "$label" "$rd" -- \
		bash "$SELF" --one "$fs" "$workload" "$rep" "$idx" "$rd" "$cdir" "$label" || true
	if [ ! -s "$rd/result.csv" ]; then
		echo "no result for $label; recording failed cycle" >&2
		{
			echo "fs,workload,rep,order_index,success,setup_ms,restore_ms,work_ms,cleanup_ms,total_ms,module_source,action_timings,image_bytes,workspace_disk_bytes,cgroup_out,io_read_bytes,io_write_bytes,work_rc,setup_rc,cleanup_rc"
			printf '%s,%s,%s,%s,0,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,1,1,1\n' \
				"$fs" "$workload" "$rep" "$idx" "" "" "" "" "" "" "" "" "" "" "" ""
		} > "$rd/result.csv"
	fi
	cleanup_stray "$cdir"
done < "$OUT/order.txt"

python3 "$HERE/action_compare_summary.py" "$OUT"
echo "done $(date -u)" >> "$OUT/meta.txt"
