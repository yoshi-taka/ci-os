#!/usr/bin/env bash
# Write-path ablation for kfs. Must run as root (insmod/mount).
#
# Configurations:
#   direct     log_mode=0 (one kernel_write per unit, current baseline)
#   buf-64K    log_mode=1 buf_kb=64
#   buf-256K   log_mode=1 buf_kb=256
#   buf-1M     log_mode=1 buf_kb=1024
#   buf-4M     log_mode=1 buf_kb=4096
#
# Every configuration gets a fresh 2 GB sparse image. Application time and
# unmount (flush) time are recorded separately.
# Usage: ablate.sh [outdir]
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
KO="$HERE/kfs.ko"
BENCH="${BENCH:-$HERE/meta_bench}"
OUT="${1:-$HERE/ablation-results}"
MNT=/tmp/kfs-ablate-mnt
IMG=/tmp/kfs-ablate.img
N="${N:-5000}"

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }
mkdir -p "$OUT" "$MNT"
printf 'config,suite,elapsed_s,user_s,sys_s,maxrss_kb\n' > "$OUT/ablation.csv"
: > "$OUT/stats.txt"
: > "$OUT/unmount.csv"

run_cfg() { # label mode kb [extra module params]
	local label=$1 mode=$2 kb=$3 extra=${4:-}
	local t0 t1

	echo "### $label (log_mode=$mode buf_kb=$kb $extra)"
	rm -f "$IMG"
	truncate -s 2G "$IMG"
	dmesg -C 2>/dev/null || true
	# shellcheck disable=SC2086
	if ! insmod "$KO" log_mode="$mode" buf_kb="$kb" $extra; then
		echo "$label,insmod,FAIL" >> "$OUT/ablation.csv"
		return
	fi
	if ! mount -t kfs "$IMG" "$MNT"; then
		echo "$label,mount,FAIL" >> "$OUT/ablation.csv"
		rmmod kfs
		return
	fi

	/usr/bin/time -f "$label,meta-t4,%e,%U,%S,%M" -a -o "$OUT/ablation.csv" \
		"$BENCH" -n "$N" -t 4 -d "$MNT/bench" --layout tree \
		> "$OUT/$label-meta.csv" 2>&1
	rm -rf "$MNT/bench"

	mkdir -p "$MNT/e2e/npm"
	printf '{"name":"x","version":"1.0.0","dependencies":{"typescript":"^5","lodash":"^4"}}' \
		> "$MNT/e2e/npm/package.json"
	/usr/bin/time -f "$label,npm,%e,%U,%S,%M" -a -o "$OUT/ablation.csv" \
		sh -c "cd '$MNT/e2e/npm' && npm install --no-audit --no-fund" \
		> "$OUT/$label-npm.log" 2>&1

	mkdir -p "$MNT/e2e/cargo"
	( cd "$MNT/e2e/cargo" && cargo new -q app --vcs none )
	/usr/bin/time -f "$label,cargo-new,%e,%U,%S,%M" -a -o "$OUT/ablation.csv" \
		sh -c "cd '$MNT/e2e/cargo' && cargo new -q app2 --vcs none" \
		> "$OUT/$label-cargonew.log" 2>&1
	/usr/bin/time -f "$label,cargo-build,%e,%U,%S,%M" -a -o "$OUT/ablation.csv" \
		sh -c "cd '$MNT/e2e/cargo/app' && cargo build" \
		> "$OUT/$label-cargo.log" 2>&1

	mkdir -p "$MNT/trunc"
	for i in $(seq 1 1000); do
		dd if=/dev/zero of="$MNT/trunc/f$i" bs=64k count=1 status=none
	done
	t0=$(date +%s%N)
	find "$MNT/trunc" -type f -exec truncate -s 0 {} +
	t1=$(date +%s%N)
	echo "$label,truncate-ms,$(( (t1 - t0) / 1000000 ))" >> "$OUT/truncate.csv"
	rm -rf "$MNT/trunc"

	t0=$(date +%s%N)
	umount "$MNT" || umount -l "$MNT"
	t1=$(date +%s%N)
	echo "$label,umount-ms,$(( (t1 - t0) / 1000000 ))" >> "$OUT/unmount.csv"
	rmmod kfs
	dmesg | grep -E 'kfs: (stats|index)' >> "$OUT/stats.txt" || true
}

# Warm the package/tool caches once so all configurations see the same
# external cache state; otherwise the first config pays for cold npm/cargo.
mkdir -p /tmp/kfs-warm/npm
printf '{"name":"warm","version":"1.0.0","dependencies":{"typescript":"^5","lodash":"^4"}}' \
	> /tmp/kfs-warm/npm/package.json
( cd /tmp/kfs-warm/npm && npm install --no-audit --no-fund >/dev/null 2>&1 )
( cd /tmp/kfs-warm && cargo new -q warmapp --vcs none && cd warmapp && cargo build >/dev/null 2>&1 )
rm -rf /tmp/kfs-warm

CONFIGS=(
	"direct 0 256"
	"atomic-direct 4 64"
	"buf-64K 1 64"
	"buf-256K 1 256"
	"buf-1M 1 1024"
	"buf-4M 1 4096"
	"no-meta-log 1 64 no_meta_log=1"
	"pcache-64K 1 64 use_pagecache=1"
	"rcache-64K 1 64 read_pagecache=1"
	"trunc-on 1 64"
	"trunc-off 1 64 invalidate_truncate=0"
)
for rep in 1 2; do
	for c in "${CONFIGS[@]}"; do
		echo "rep$rep $c"
	done
done | shuf --random-source=<(yes 20261215) > /tmp/kfs-ablate-order.txt

while read -r rep label mode kb extra; do
	# shellcheck disable=SC2086
	run_cfg "$label-r$rep" "$mode" "$kb" "$extra"
done < /tmp/kfs-ablate-order.txt

echo "== ablation =="
cat "$OUT/ablation.csv"
echo "== unmount =="
cat "$OUT/unmount.csv"
echo "== stats =="
cat "$OUT/stats.txt"
