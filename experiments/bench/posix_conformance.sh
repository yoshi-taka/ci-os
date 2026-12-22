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
set -uo pipefail

dir=${1:?usage: $0 DIR LABEL OUTDIR}
label=${2:?usage: $0 DIR LABEL OUTDIR}
out=${3:?usage: $0 DIR LABEL OUTDIR}
here=$(cd "$(dirname "$0")" && pwd)
fsx=${FSX:-$here/fsx}
fsstress=${FSSTRESS:-$here/fsstress}
pjd=${PJDFSTEST_DIR:-}
mkdir -p "$out"

now() { date +%s%N; }
ms() { echo $(( ($2 - $1) / 1000000 )); }

run_fsx() {
	local seed f rc t0 t1
	if [ ! -x "$fsx" ]; then
		echo "fsx fs=$label skipped (missing $fsx)"
		return
	fi
	echo "== fsx fs=$label =="
	for seed in 1 2 3; do
		f="$dir/fsx-$seed"
		rm -f "$f"
		t0=$(now)
		# Disable every optional fallocate / clone / dedupe / copy /
		# exchange operation: this exercises the supported
		# read/write/truncate/mmap path, not the documented rejects.
		timeout 900 "$fsx" -a -N 20000 -S "$seed" -l 1048576 -o 65536 \
			-r 4096 -w 4096 -t 4096 -K -F -H -z -Y -C -I -J -B -E -0 \
			"$f" > "$out/fsx-$seed.log" 2>&1
		rc=$?
		t1=$(now)
		echo "fsx fs=$label seed=$seed rc=$rc ms=$(ms "$t0" "$t1")"
		rm -f "$f" "$f".fsx*
	done
}

run_fsstress() {
	local d args op rc t0 t1
	if [ ! -x "$fsstress" ]; then
		echo "fsstress fs=$label skipped (missing $fsstress)"
		return
	fi
	echo "== fsstress fs=$label =="

	d="$dir/fsstress-default"
	mkdir -p "$d"
	t0=$(now)
	timeout 900 "$fsstress" -d "$d" -n 1000 -p 4 -s 1 -c \
		> "$out/fsstress-default.log" 2>&1
	rc=$?
	t1=$(now)
	echo "fsstress fs=$label mode=default rc=$rc ms=$(ms "$t0" "$t1")"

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
	t0=$(now)
	timeout 900 "$fsstress" -d "$d" -n 2000 -p 4 -s 2 -c "${args[@]}" \
		> "$out/fsstress-supported.log" 2>&1
	rc=$?
	t1=$(now)
	echo "fsstress fs=$label mode=supported rc=$rc ms=$(ms "$t0" "$t1")"
}

run_pjdfstest() {
	local test rel tdir rc t0 t1 ok notok tap
	if [ -z "$pjd" ] || [ ! -x "$pjd/pjdfstest" ]; then
		echo "pjdfstest fs=$label skipped (PJDFSTEST_DIR not built)"
		return
	fi
	echo "== pjdfstest fs=$label =="
	rm -rf "$dir/pjdfstest"
	mkdir -p "$dir/pjdfstest"
	while IFS= read -r test; do
		rel=${test#"$pjd"/tests/}
		tdir="$dir/pjdfstest/${rel//\//_}"
		tap="$out/pjdfstest-${rel//\//_}.tap"
		mkdir -p "$tdir"
		t0=$(now)
		( cd "$tdir" && timeout 600 sh "$test" ) > "$tap" 2>&1
		rc=$?
		t1=$(now)
		ok=$(grep -c '^ok ' "$tap" || true)
		notok=$(grep -c '^not ok ' "$tap" || true)
		echo "pjdfstest fs=$label case=$rel rc=$rc ok=$ok not_ok=$notok ms=$(ms "$t0" "$t1")"
	done < <(find "$pjd/tests" -name '*.t' | sort)
	rm -rf "$dir/pjdfstest"
}

run_fsx
run_fsstress
run_pjdfstest
