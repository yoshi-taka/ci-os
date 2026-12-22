#!/usr/bin/env bash
# Regression: fsync(A) must not flush a dirty file B whose backing data lies
# between two extents of A. Requires root and a built tmpdskfs.ko/io_probe.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
KO=${TMPDSKFS_KO:-$ROOT/experiments/rust-freestanding/vfs_probe/tmpdskfs.ko}
PROBE=${IO_PROBE:-$HERE/io_probe}
WORK=${WORK:-/var/tmp/fsync-scope-check-$$}
MNT="$WORK/mnt"
mkdir -p "$MNT"
cleanup() {
	umount "$MNT" 2>/dev/null || true
	rmmod tmpdskfs 2>/dev/null || true
	rm -rf "$WORK" 2>/dev/null || true
}
trap cleanup EXIT
test -f "$KO"
test -x "$PROBE"
timeout 60 insmod "$KO"
truncate -s 128M "$WORK/backing.img"
timeout 60 mount -t tmpdskfs "$WORK/backing.img" "$MNT"
test "$(findmnt -n -o FSTYPE -M "$MNT")" = tmpdskfs
mkdir -p "$MNT/d"
out=$("$PROBE" dirty_split --dir "$MNT/d" --size 1048576 --sync fsync)
echo "$out"
dirty_after=$(sed -n 's/.*dirty_after_kb=\([0-9-]*\).*/\1/p' <<<"$out")
write_delta=$(sed -n 's/.*disk_write_delta=\([0-9-]*\).*/\1/p' <<<"$out")
test -n "$dirty_after"
test -n "$write_delta"
# B (1 MiB) must remain dirty after fsync(A); the buggy min..max flush left 0.
test "$dirty_after" -ge 512
test "$write_delta" -lt 3500000
umount "$MNT"
rmmod tmpdskfs
rm -rf "$WORK"
trap - EXIT
echo "fsync scope regression OK dirty_after_kb=$dirty_after write_delta=$write_delta"
