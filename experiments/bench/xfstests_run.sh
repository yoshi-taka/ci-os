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
(
	cd "$X" || exit 1
	./check "${tests[@]}"
) > "$out/check.log" 2>&1
rc=$?
cp -a "$X/results" "$out/results" 2>/dev/null || true
if [ "$fstyp" = tmpdskfs ]; then
	git -C "$X" checkout -- common/rc 2>/dev/null || true
fi
grep -E '^(Ran|Passed|Failed|Skipped)' "$out/check.log" || tail -30 "$out/check.log"
exit $rc
