#!/usr/bin/env bash
set -euo pipefail

usage() {
    echo "usage: bash experiments/io-round/single/run.sh EMPTY_SCRATCH_DIR" >&2
    echo "  Linux ext4 scratch directory; only disposable regular files are used." >&2
}

if [[ $# -ne 1 ]]; then
    usage
    exit 2
fi

DIR=$1
if [[ "$(uname -s)" != Linux ]]; then
    echo "error: this experiment requires Linux (O_DIRECT, pwritev, mincore)" >&2
    exit 2
fi
if [[ ! -d "$DIR" ]]; then
    echo "error: scratch path is not a directory: $DIR" >&2
    exit 2
fi
if [[ ! -w "$DIR" || ! -x "$DIR" ]]; then
    echo "error: scratch directory is not writable: $DIR" >&2
    exit 2
fi

# Refuse a non-empty directory rather than sharing it with other data.
shopt -s nullglob dotglob
entries=("$DIR"/*)
shopt -u nullglob dotglob
if (( ${#entries[@]} != 0 )); then
    echo "error: scratch directory must be empty: $DIR" >&2
    exit 2
fi

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
BUILD_DIR=$(mktemp -d "${TMPDIR:-/tmp}/io-round-single.XXXXXX")
cleanup() {
    # DIR was verified empty, so only files carrying our prefix can be ours.
    find "$DIR" -maxdepth 1 -type f -name 'cache-bypass-*.bin' -delete 2>/dev/null || true
    rm -rf -- "$BUILD_DIR"
}
trap cleanup EXIT HUP INT TERM

CC=${CC:-cc}
"$CC" -O2 -Wall -Wextra -Werror -std=c11 \
    -o "$BUILD_DIR/cache_bypass" "$SCRIPT_DIR/cache_bypass.c"

# If detected, report the filesystem but do not reject overlays/containers:
# the kernel checks (O_DIRECT, regular file, alignment) still enforce safety.
if command -v findmnt >/dev/null 2>&1; then
    fstype=$(findmnt -no FSTYPE -T "$DIR" 2>/dev/null || true)
    if [[ -n "$fstype" ]]; then
        echo "note: scratch filesystem: $fstype (intended: ext4)" >&2
    fi
fi

echo "note: buffered vs O_DIRECT aligned pwritev on fresh 64 MiB regular files" >&2
"$BUILD_DIR/cache_bypass" "$DIR"
