#!/usr/bin/env bash
# One ripgrep CI run on the filesystem mounted at $CI_OS_WORK.
# Clones the pinned commit from a local reference repo (same bytes every run),
# then does a clean build, a one-file incremental build, and a test build.
# Usage: oss_ci.sh <outdir>
# Env: CI_OS_WORK, OSS_REF (repo with a "pinned" ref), OSS_COMMIT
set -uo pipefail

OUT=${1:?outdir}
WORK=${CI_OS_WORK:?CI_OS_WORK not set}
OSS_REF=${OSS_REF:?OSS_REF not set}
OSS_COMMIT=${OSS_COMMIT:?OSS_COMMIT not set}
W="$WORK/oss"
mkdir -p "$OUT"
echo "name,rc" > "$OUT/steps.csv"

log() { printf '\n### %s\n' "$*"; }

timeit() { # name cmd...
	local name=$1 rc
	shift
	log "$name: $*"
	/usr/bin/time -v -o "$OUT/$name.time" "$@"
	rc=$?
	echo "[exit $rc]"
	printf '%s,%s\n' "$name" "$rc" >> "$OUT/steps.csv"
	return $rc
}

rm -rf "$W"
timeit oss-clone git clone -q --depth 1 --branch pinned "file://$OSS_REF" "$W" || exit 1
got=$(git -C "$W" rev-parse HEAD)
if [ "$got" != "$OSS_COMMIT" ]; then
	log "commit mismatch: $got != $OSS_COMMIT"
	exit 3
fi

timeit oss-status sh -c "cd '$W' && git status --porcelain >/dev/null"
timeit oss-checkout sh -c "cd '$W' && git checkout -q -- ."
timeit oss-clean-build sh -c "cd '$W' && cargo build --quiet"

# Deterministic single-file change: rebuild one crate and its dependents.
f=$(cd "$W" && find crates -name '*.rs' | LC_ALL=C sort | head -1)
printf '\n// ci-os incremental marker\n' >> "$W/$f"
if [ "${PROFILE_STRACE:-0}" = 1 ]; then
	timeit oss-incremental-build sh -c "cd '$W' && strace -c -f -o '$OUT/strace-incremental.txt' cargo build --quiet"
else
	timeit oss-incremental-build sh -c "cd '$W' && cargo build --quiet"
fi
timeit oss-test sh -c "cd '$W' && cargo test --quiet --no-run"
