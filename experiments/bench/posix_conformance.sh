#!/usr/bin/env bash
# Independent POSIX conformance audit for a mounted filesystem.
#
# Runs the upstream xfstests fsx / fsstress binaries and pjdfstest against a
# directory. The caller runs the same script on an ext4 control so that a
# failure can be attributed to the filesystem under test rather than to the
# runner environment.
#
# Usage: posix_conformance.sh DIR LABEL OUTDIR
# Env:
#   FSX            path to xfstests ltp/fsx
#   FSSTRESS       path to xfstests ltp/fsstress
#   PJDFSTEST_DIR  pjdfstest source tree with a built ./pjdfstest
#   PJD_SKIP       pjdfstest top-level dirs to skip (default: special files and
#                  features this filesystem documents as unsupported)
set -uo pipefail

dir=${1:?usage: $0 DIR LABEL OUTDIR}
label=${2:?usage: $0 DIR LABEL OUTDIR}
out=${3:?usage: $0 DIR LABEL OUTDIR}
here=$(cd "$(dirname "$0")" && pwd)
fsx=${FSX:-$here/fsx}
fsstress=${FSSTRESS:-$here/fsstress}
pjd=${PJDFSTEST_DIR:-}
pjd_skip=${PJD_SKIP:-"mkfifo mknod posix_fallocate chflags"}
mkdir -p "$out"

now() { date +%s%N; }
ms() { echo $(( ($2 - $1) / 1000000 )); }

# Associate kernel messages with the suite/case that produced them. Only the
# root-run audit can read and clear the ring; without that, the logs still
# carry fsx/fsstress output and the workflow's final dmesg check applies.
kmsg_mark() {
	[ "$(id -u)" = 0 ] || return 0
	dmesg -c > /dev/null 2>&1 || true
}
kmsg_collect() { # TAG
	local tag=$1 tmp="$out/.kmsg.tmp"
	[ "$(id -u)" = 0 ] || return 0
	dmesg -c > "$tmp" 2>/dev/null || return 0
	[ -s "$tmp" ] || { rm -f "$tmp"; return 0; }
	{ echo "### $tag"; cat "$tmp"; } >> "$out/kernel-log.txt"
	if grep -qE 'WARNING:|BUG:|Oops|general protection|Unable to handle' "$tmp"; then
		echo "kernel_warning fs=$label tag=$tag"
	fi
	rm -f "$tmp"
}

tap_counts() { # TAP FILE -> "ok todo bad"
	awk '
		/^ok /     { ok++ }
		/^not ok / { if ($0 ~ /# TODO/) todo++; else bad++ }
		END        { printf "%d %d %d\n", ok, todo, bad }
	' "$1"
}

summary="$out/summary.txt"
: > "$summary"

run_fsx() {
	local seed f rc t0 t1
	if [ ! -x "$fsx" ]; then
		echo "fsx fs=$label skipped (missing $fsx)" | tee -a "$summary"
		return
	fi
	echo "== fsx fs=$label =="
	kmsg_mark
	for seed in 1 2 3; do
		f="$dir/fsx-$seed"
		rm -f "$f"
		t0=$(now)
		# Disable every optional fallocate / clone / dedupe / copy /
		# exchange operation: this exercises the supported
		# read/write/truncate/mmap path, not the documented rejects.
		timeout 600 "$fsx" -a -N 20000 -S "$seed" -l 1048576 -o 65536 \
			-r 4096 -w 4096 -t 4096 -K -F -H -z -Y -C -I -J -B -E -0 \
			"$f" > "$out/fsx-$seed.log" 2>&1
		rc=$?
		t1=$(now)
		echo "fsx fs=$label seed=$seed rc=$rc ms=$(ms "$t0" "$t1")" | tee -a "$summary"
		rm -f "$f" "$f".fsx*
	done
	kmsg_collect fsx
}

run_fsstress() {
	local d args op rc t0 t1
	if [ ! -x "$fsstress" ]; then
		echo "fsstress fs=$label skipped (missing $fsstress)" | tee -a "$summary"
		return
	fi
	echo "== fsstress fs=$label =="

	d="$dir/fsstress-default"
	mkdir -p "$d"
	kmsg_mark
	t0=$(now)
	timeout 600 "$fsstress" -d "$d" -n 1000 -p 4 -s 1 -c \
		> "$out/fsstress-default.log" 2>&1
	rc=$?
	t1=$(now)
	echo "fsstress fs=$label mode=default rc=$rc ms=$(ms "$t0" "$t1")" | tee -a "$summary"
	kmsg_collect fsstress-default

	# Supported operation set: no fallocate/punch, no O_DIRECT, no xattr,
	# no device nodes. The default pass above exercises the rest and its
	# errors are recorded, not hidden.
	args=(-z)
	for op in creat mkdir link symlink rename unlink read write writev \
		truncate stat getdents fsync fdatasync sync chown readlink \
		rmdir mread mwrite; do
		args+=(-f "$op=1")
	done
	d="$dir/fsstress-supported"
	mkdir -p "$d"
	kmsg_mark
	t0=$(now)
	timeout 600 "$fsstress" -d "$d" -n 2000 -p 4 -s 2 -c "${args[@]}" \
		> "$out/fsstress-supported.log" 2>&1
	rc=$?
	t1=$(now)
	echo "fsstress fs=$label mode=supported rc=$rc ms=$(ms "$t0" "$t1")" | tee -a "$summary"
	kmsg_collect fsstress-supported
}

run_pjdfstest() {
	local test rel top tdir rc t0 t1 tap ok todo bad
	local tok=0 ttodo=0 tbad=0
	if [ -z "$pjd" ] || [ ! -x "$pjd/pjdfstest" ]; then
		echo "pjdfstest fs=$label skipped (PJDFSTEST_DIR not built)" | tee -a "$summary"
		return
	fi
	echo "== pjdfstest fs=$label =="
	rm -rf "$dir/pjdfstest"
	mkdir -p "$dir/pjdfstest"
	kmsg_mark
	while IFS= read -r test; do
		rel=${test#"$pjd"/tests/}
		top=${rel%%/*}
		case " $pjd_skip " in
		*" $top "*)
			echo "pjdfstest fs=$label case=$rel skipped=unsupported" | tee -a "$summary"
			continue
			;;
		esac
		tdir="$dir/pjdfstest/${rel//\//_}"
		tap="$out/pjdfstest-${rel//\//_}.tap"
		mkdir -p "$tdir"
		echo "$rel" > "$out/progress.txt"
		t0=$(now)
		( cd "$tdir" && timeout 300 sh "$test" ) > "$tap" 2>&1
		rc=$?
		t1=$(now)
		read -r ok todo bad < <(tap_counts "$tap")
		tok=$((tok + ok)); ttodo=$((ttodo + todo)); tbad=$((tbad + bad))
		echo "pjdfstest fs=$label case=$rel rc=$rc ok=$ok todo=$todo not_ok=$bad ms=$(ms "$t0" "$t1")" | tee -a "$summary"
		kmsg_collect "pjdfstest-$rel"
	done < <(find "$pjd/tests" -name '*.t' | sort)
	echo "pjdfstest_total fs=$label ok=$tok todo=$ttodo not_ok=$tbad" | tee -a "$summary"
	rm -f "$out/progress.txt"
	rm -rf "$dir/pjdfstest"
}

run_fsx
run_fsstress
run_pjdfstest
