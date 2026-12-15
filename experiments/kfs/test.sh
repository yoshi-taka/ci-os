#!/usr/bin/env bash
# kfs smoke test + metadata benchmark. Must run as root (insmod/mount).
# Usage: sudo bash test.sh [outdir]
set -uo pipefail

FAIL=0
mismatch() { echo "MISMATCH: $*" >&2; FAIL=1; }

HERE="$(cd "$(dirname "$0")" && pwd)"
KO="$HERE/kfs.ko"
BENCH="${BENCH:-$HERE/meta_bench}"
IMG="${KFS_IMG:-/tmp/kfs-store.img}"
MNT="${KFS_MNT:-/tmp/kfs-mnt}"
OUT="${1:-$HERE/kfs-results}"
N="${N:-5000}"

# Optional: run the whole suite under a cgroup memory budget (same-budget CI).
if [ -n "${MEM_LIMIT:-}" ] && [ -z "${MEM_WRAPPED:-}" ]; then
	export MEM_WRAPPED=1
	exec bash "$HERE/memrun.sh" "$MEM_LIMIT" "test-$$" "$OUT" -- bash "$0" "$@"
fi

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }
# Ignore boot-time noise (e.g. SRSO mitigation warnings) in error checks.
dmesg -c > /dev/null 2>&1 || true
mkdir -p "$OUT" "$MNT"
echo "start $(date -u) mem_limit=${MEM_LIMIT:-none}" > "$OUT/status.txt"
findmnt -no SOURCE,FSTYPE,OPTIONS -T "$OUT" >> "$OUT/status.txt" 2>&1 || true
rm -f "$IMG"
truncate -s 2G "$IMG"

insmod "$KO" ${KFS_PARAMS:-} || { dmesg | tail -20; exit 1; }
mount -t kfs "$IMG" "$MNT" || { dmesg | tail -20; rmmod kfs; exit 1; }

echo "== basic namespace =="
mkdir -p "$MNT/a/b"
for i in $(seq 1 1000); do echo "hello $i" > "$MNT/a/b/f$i"; done
cat "$MNT/a/b/f500"
ls "$MNT/a/b" | wc -l
mv "$MNT/a/b/f1" "$MNT/a/b/g1"
rm "$MNT/a/b/g1"

echo "== semantics: open-unlink, truncate, rename-over =="
echo open-data > "$MNT/a/b/openfile"
exec 3< "$MNT/a/b/openfile"
rm "$MNT/a/b/openfile"
[ "$(cat <&3)" = "open-data" ] || mismatch "open-unlink"
exec 3<&-
echo 123456789 > "$MNT/a/b/trunc"
truncate -s 4 "$MNT/a/b/trunc"
[ "$(cat "$MNT/a/b/trunc")" = "1234" ] || mismatch "truncate"
echo aaa > "$MNT/a/b/rx"
echo bbb > "$MNT/a/b/ry"
mv "$MNT/a/b/rx" "$MNT/a/b/ry"
[ "$(cat "$MNT/a/b/ry")" = "aaa" ] || mismatch "rename-over"
rm -f "$MNT/a/b/trunc" "$MNT/a/b/ry"

echo "== semantics: hardlink and symlink =="
ln "$MNT/a/b/f2" "$MNT/a/b/hard2"
[ "$(cat "$MNT/a/b/hard2")" = "hello 2" ] || mismatch "hardlink"
ln -s f3 "$MNT/a/b/sym3"
[ "$(readlink "$MNT/a/b/sym3")" = "f3" ] || mismatch "readlink"
[ "$(cat "$MNT/a/b/sym3")" = "hello 3" ] || mismatch "symlink read"
rm -f "$MNT/a/b/hard2" "$MNT/a/b/sym3"

echo "== semantics: sparse reads across holes =="
SP="$MNT/a/b/sparse"
truncate -s 1M "$SP"
dd if=/dev/zero of="$SP" bs=4096 count=1 conv=notrunc 2>/dev/null
printf 'DATA' | dd of="$SP" bs=1 seek=$((512 * 1024)) conv=notrunc 2>/dev/null
[ "$(stat -c %s "$SP")" = 1048576 ] || mismatch "sparse size"
# hole-only read larger than KFS_CHUNK (256 KiB)
hole=$(dd if="$SP" bs=4096 skip=1 count=100 2>/dev/null | od -An -v -tx1 | tr -d ' \n0')
[ -z "$hole" ] || mismatch "sparse hole not zero"
# full read crosses multiple extents and holes
cat "$SP" > /dev/null || mismatch "sparse full read"
[ "$(dd if="$SP" bs=1 skip=$((512 * 1024)) count=4 2>/dev/null)" = DATA ] || mismatch "sparse extent read"
# partial read with unaligned offset and size
dd if="$SP" bs=1000 skip=520 count=500 of=/tmp/kfs-part 2>/dev/null
[ "$(stat -c %s /tmp/kfs-part)" = 500000 ] || mismatch "partial read size"
[ "$(dd if=/tmp/kfs-part bs=1 skip=4288 count=4 2>/dev/null)" = DATA ] || mismatch "partial read extent"
rm -f /tmp/kfs-part "$SP"

sync
umount "$MNT"
magic=$(od -An -tx4 -N4 "$IMG" | tr -d ' \n')
echo "superblock magic after unmount: $magic (expect 53464b43)"
[ "$magic" = "53464b43" ] || mismatch "superblock magic clobbered"
echo "== remount and verify persistence =="
mount -t kfs "$IMG" "$MNT" || { dmesg | tail; rmmod kfs; exit 1; }
echo "count after remount: $(ls "$MNT/a/b" | wc -l)"
echo "f500 after remount: $(cat "$MNT/a/b/f500")"
[ "$(ls "$MNT/a/b" | wc -l)" = 999 ] || mismatch "expected 999"
[ "$(cat "$MNT/a/b/f500")" = "hello 500" ] || mismatch "f500"

echo "== fault injection: failed extent allocation must keep old data =="
FI=/sys/kernel/debug/failslab
if [ -d "$FI" ] && [ -e /proc/self/make-it-fail ] && [ -w "$FI/probability" ]; then
	mkdir -p "$MNT/fi"
	F="$MNT/fi/f"
	# one 8 KiB extent, then overwrite its middle so replace must split it
	dd if=/dev/urandom of="$F" bs=8192 count=1 2>/dev/null
	dd if=/dev/urandom of=/tmp/fi-new bs=2048 count=1 2>/dev/null
	cp "$F" /tmp/fi-expected
	dd if=/tmp/fi-new of=/tmp/fi-expected bs=2048 seek=1 count=1 conv=notrunc 2>/dev/null
	old=$(md5sum < "$F")
	want=$(md5sum < /tmp/fi-expected)
	[ -w "$FI/ignore-gfp-wait" ] && echo N > "$FI/ignore-gfp-wait"
	[ -w "$FI/cache-filter" ] && echo kmalloc-64 > "$FI/cache-filter"
	echo 1 > "$FI/task-filter"
	echo 100 > "$FI/probability"
	for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16; do
		echo 1 > "$FI/times"
		# mark only the dd child, never the test shell itself
		sh -c 'echo 1 > /proc/self/make-it-fail
		       exec dd if="$1" of="$2" bs=2048 seek=1 count=1 conv=notrunc 2>/dev/null' \
			_ /tmp/fi-new "$F"
	done
	echo 0 > "$FI/probability"
	echo 0 > "$FI/times"
	[ -w "$FI/cache-filter" ] && echo > "$FI/cache-filter"
	now=$(md5sum < "$F")
	[ "$now" = "$old" ] || [ "$now" = "$want" ] ||
		mismatch "fault-injected write corrupted existing data"
	[ "$(stat -c %s "$F")" = 8192 ] || mismatch "fault-injected write changed size"
	rm -f /tmp/fi-new /tmp/fi-expected
	rm -rf "$MNT/fi"
else
	echo "failslab unavailable, skipping fault injection"
fi

if [ -x "$BENCH" ]; then
	echo "== metadata benchmark on kfs =="
	"$BENCH" -n "$N" -t 1 -d "$MNT/bench" --layout tree > "$OUT/kfs-meta-t1.csv"
	"$BENCH" -n "$N" -t 4 -d "$MNT/bench4" --layout tree > "$OUT/kfs-meta-t4.csv"
	echo "== metadata benchmark on runner root ext4 =="
	mkdir -p /tmp/kfs-ext4-bench
	"$BENCH" -n "$N" -t 1 -d /tmp/kfs-ext4-bench --layout tree > "$OUT/ext4-meta-t1.csv"
	"$BENCH" -n "$N" -t 4 -d /tmp/kfs-ext4-bench --layout tree > "$OUT/ext4-meta-t4.csv"
	rm -rf /tmp/kfs-ext4-bench
else
	echo "bench binary not found: $BENCH"
fi

if [ "${E2E:-0}" = 1 ]; then
	echo "== end-to-end suites =="
	E2E_OUT="$OUT/e2e.csv"
	printf 'label,elapsed,user,sys,maxrss_kb\n' > "$E2E_OUT"
	e2e() {
		local label=$1
		shift
		/usr/bin/time -f "$label,%e,%U,%S,%M" -a -o "$E2E_OUT" "$@" ||
			echo "$label,FAIL" >> "$E2E_OUT"
	}
	SRC=/home/runner/work/ci-os/ci-os
	tar -C "$SRC" -cf /tmp/e2e-src.tar experiments/bench
	run_suite() { # base label
		local base=$1 label=$2
		rm -rf "$base"
		mkdir -p "$base"
		e2e "$label-git-clone" git clone -q "file://$SRC" "$base/repo"
		e2e "$label-git-status" sh -c "cd '$base/repo' && git status --porcelain >/dev/null"
		mkdir -p "$base/tar"
		e2e "$label-tar-extract" tar -xf /tmp/e2e-src.tar -C "$base/tar"
		mkdir -p "$base/npm"
		printf '{"name":"x","version":"1.0.0","dependencies":{"typescript":"^5","lodash":"^4"}}' > "$base/npm/package.json"
		e2e "$label-npm-install" sh -c "cd '$base/npm' && npm install --no-audit --no-fund"
		if command -v pnpm >/dev/null; then
			e2e "$label-pnpm-install" sh -c "cd '$base/npm' && rm -rf node_modules && pnpm install --ignore-scripts"
		fi
		e2e "$label-cache-extract" sh -c "tar -C '$base/npm' -cf /tmp/e2e-nm.tar node_modules && mkdir -p '$base/cache' && tar -xf /tmp/e2e-nm.tar -C '$base/cache'"
		e2e "$label-agent-parallel" sh -c "for i in 1 2 3 4; do rg -l 'fn ' '$base/repo' >/dev/null & done; wait"
		e2e "$label-churn" sh -c "mkdir -p '$base/churn' && for i in \$(seq 1 5000); do echo x > \"$base/churn/f\$i\"; done && n=\$(ls '$base/churn' | wc -l) && [ \"\$n\" = 5000 ] && rm -rf '$base/churn'"
		e2e "$label-cargo-new" sh -c "cd '$base' && cargo new -q app --vcs none"
		e2e "$label-cargo-build" sh -c "cd '$base/app' && cargo build"
		e2e "$label-agent-grep" sh -c "rg -l 'fn ' '$base/repo' >/dev/null"
		e2e "$label-agent-read" sh -c "rg --files '$base/repo' | head -2000 | xargs -r cat >/dev/null"
		e2e "$label-agent-edit" sh -c "for f in \$(rg --files '$base/repo/experiments/bench' | head -10); do echo '# e2e' >> \"\$f\"; done"
	}
	run_suite "$MNT/e2e" kfs
	run_suite /tmp/e2e-ext4 ext4
	cat "$E2E_OUT"
	if grep -q ',FAIL' "$E2E_OUT"; then
		echo "E2E FAILURES:" >&2
		grep ',FAIL' "$E2E_OUT" >&2
		FAIL=1
	fi
fi

umount "$MNT"
rmmod kfs
dmesg | tail -40 > "$OUT/dmesg.txt"
dmesg | grep -E 'WARNING:|BUG:|Oops|general protection|Unable to handle' > "$OUT/kernel-errors.txt" || true
du -h "$IMG" > "$OUT/store-size.txt"
cat "$OUT/store-size.txt"
echo "== index memory / store =="
grep 'kfs: index' "$OUT/dmesg.txt" || true
echo "done $(date -u)" >> "$OUT/status.txt"
[ -s "$OUT/kernel-errors.txt" ] && { echo "KERNEL ERRORS:"; cat "$OUT/kernel-errors.txt"; exit 1; }
[ "$FAIL" = 0 ] || { echo "FAILURES detected" >&2; exit 1; }
exit 0
