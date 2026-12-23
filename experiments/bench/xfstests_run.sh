#!/usr/bin/env bash
# Run a subset of xfstests' own generic tests on a filesystem.
#
# Usage: xfstests_run.sh XFSTESTS FSTYP OUTDIR TESTS...
# Env: TEST_DEV TEST_DIR SCRATCH_DEV SCRATCH_MNT
#
# For tmpdskfs the devices are block devices (loop devices) and the module
# must already be loaded. "mkfs" is a no-op: every mount starts from an empty
# namespace, and the mount uses the explicit overwrite option.
set -uo pipefail

X=${1:?xfstests dir}
fstyp=${2:?fstyp}
out=${3:?outdir}
shift 3
tests=("$@")

export TEST_DEV=${TEST_DEV:?TEST_DEV not set}
export TEST_DIR=${TEST_DIR:?TEST_DIR not set}
export SCRATCH_DEV=${SCRATCH_DEV:?SCRATCH_DEV not set}
export SCRATCH_MNT=${SCRATCH_MNT:?SCRATCH_MNT not set}
export FSTYP=$fstyp
mkdir -p "$TEST_DIR" "$SCRATCH_MNT" "$out"

cat > "$X/common/$fstyp" <<'EOF'
# No on-disk format: the backing device is used as-is and every mount starts
# with an empty namespace.
_test_mkfs() { :; }
_scratch_mkfs() { :; }
EOF

if [ "$fstyp" = tmpdskfs ]; then
	export TEST_FS_MOUNT_OPTS="-o overwrite"
	export MOUNT_OPTIONS="-o overwrite"
	# common/rc defines _test_mkfs/_scratch_mkfs after sourcing common/$FSTYP,
	# so the no-op overrides have to come last. The ext4 control restores it.
	cat >> "$X/common/rc" <<'EOF'

# tmpdskfs has no on-disk format; every mount starts with a fresh namespace.
_test_mkfs() { :; }
_scratch_mkfs() { :; }
EOF
fi

rm -rf "$X/results"
TEST_TIMEOUT=${TEST_TIMEOUT:-900}
: > "$out/summary.csv"
echo "test,rc,result" >> "$out/summary.csv"
for t in "${tests[@]}"; do
	log="$out/${t//\//_}.log"
	(
		cd "$X" || exit 1
		timeout -k 10 "$TEST_TIMEOUT" ./check "$t"
	) > "$log" 2>&1
	trc=$?
	res=$(grep -E '^(Passed|Failed|Ran|[0-9]+ tests skipped)' "$log" | tail -1 | tr ',' ' ')
	echo "$t,$trc,$res" >> "$out/summary.csv"
	echo "$t rc=$trc $res"
	# A timed-out test can leave the filesystems mounted and processes
	# using them; detach before the next test.
	sync
	if ! umount "$TEST_DIR" "$SCRATCH_MNT" 2>/dev/null; then
		fuser -km "$TEST_DIR" "$SCRATCH_MNT" 2>/dev/null || true
		umount -l "$TEST_DIR" "$SCRATCH_MNT" 2>/dev/null || true
	fi
done
rc=0
cp -a "$X/results" "$out/results" 2>/dev/null || true
if [ "$fstyp" = tmpdskfs ]; then
	git -C "$X" checkout -- common/rc 2>/dev/null || true
fi
cat "$out/summary.csv"
exit $rc
