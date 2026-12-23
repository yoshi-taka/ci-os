#!/usr/bin/env bash
# One immich server CI pass inside $CI_OS_WORK (a directory on the
# filesystem under test). The checkout is from a local pinned reference, so
# the measured work is the filesystem's, not the network's.
#
# Usage: immich_ci.sh OUTDIR
# Env: CI_OS_WORK, IMMICH_REF (repo with a "pinned" ref), IMMICH_SHA
#      INSTALL_TIMEOUT / BUILD_TIMEOUT / TEST_TIMEOUT (seconds)
set -uo pipefail

OUT=${1:?outdir}
WORK=${CI_OS_WORK:?CI_OS_WORK not set}
REF=${IMMICH_REF:?IMMICH_REF not set}
SHA=${IMMICH_SHA:?IMMICH_SHA not set}
INSTALL_TIMEOUT=${INSTALL_TIMEOUT:-1800}
BUILD_TIMEOUT=${BUILD_TIMEOUT:-1800}
TEST_TIMEOUT=${TEST_TIMEOUT:-1800}
W="$WORK/immich"
mkdir -p "$OUT"
echo "stage,rc,elapsed_s,user_s,sys_s,maxrss_kb" > "$OUT/stages.csv"

timeit() { # name cmd...
	local name=$1 rc
	shift
	/usr/bin/time -f "$name,%x,%e,%U,%S,%M" -o "$OUT/$name.time" "$@"
	rc=$?
	cat "$OUT/$name.time" >> "$OUT/stages.csv"
	echo "[$name rc=$rc]"
	return $rc
}

rm -rf "$W"
timeit checkout git clone -q --branch pinned "file://$REF" "$W" || exit 1
got=$(git -C "$W" rev-parse HEAD)
if [ "$got" != "$SHA" ]; then
	echo "commit mismatch: $got != $SHA"
	exit 3
fi
cd "$W" || exit 1

timeit install timeout -k 10 "$INSTALL_TIMEOUT" \
	pnpm install --filter immich --frozen-lockfile || true
# The server build resolves the workspace plugin packages and the native
# addon; immich's own CI builds them before the server.
timeit plugins timeout -k 10 "$INSTALL_TIMEOUT" sh -c '
	pnpm --filter @immich/sdk --filter @immich/plugin-sdk \
		--filter @immich/plugin-core install --frozen-lockfile &&
	pnpm --filter @immich/sdk --filter @immich/plugin-sdk build &&
	( pnpm --filter @immich/plugin-core build ||
	  pnpm --filter @immich/plugin-core build:tsc )' || true
timeit native timeout -k 10 "$BUILD_TIMEOUT" sh -c '
	pnpm --filter @immich/native-core install --frozen-lockfile &&
	pnpm --filter @immich/native-core build' || true
timeit build timeout -k 10 "$BUILD_TIMEOUT" \
	pnpm --filter immich build || true
timeit test timeout -k 10 "$TEST_TIMEOUT" \
	pnpm --filter immich test --run || true
# Medium tests start their Postgres through testcontainers (host Docker
# socket); only run them when the cell asks for it.
if [ "${IMMICH_MEDIUM:-0}" = 1 ]; then
	timeit test_medium timeout -k 10 "$TEST_TIMEOUT" \
		pnpm --filter immich test:medium --run || true
fi
