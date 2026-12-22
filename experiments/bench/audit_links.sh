#!/usr/bin/env bash
# Audit-only hardlink + npm/pnpm attribution.
# Usage: audit_links.sh DIR LABEL [TMPDSKFS_PARAMS] [BACKING_IMG]
set -uo pipefail
dir=$1
label=$2
params=${3:-}
backing=${4:-}
here=$(cd "$(dirname "$0")" && pwd)
lbin=${LINK_BENCH:-$here/link_bench}
mkdir -p "$dir"
NS=${NS:-"1000 10000 100000 1000000"}

stat_backing() {
	[ -n "$backing" ] && [ -e "$backing" ] || return 0
	printf 'backing_bytes=%s backing_blocks512=%s live_chunks=%s\n' \
		"$(stat -c %s "$backing")" "$(stat -c %b "$backing")" \
		"$(cat "${params}/tmpdskfs_live_chunks" 2>/dev/null || echo -)"
}
stats_line() {
	[ -n "$params" ] || return 0
	echo "data_stats $(cat "$params/tmpdskfs_data_stats" 2>/dev/null)"
	echo "lock_stats $(cat "$params/tmpdskfs_lock_stats" 2>/dev/null)"
}
[ -n "$params" ] && echo 0 > "$params/tmpdskfs_data_stats_reset" 2>/dev/null
[ -n "$params" ] && echo 0 > "$params/tmpdskfs_lock_stats_reset" 2>/dev/null

t() { date +%s%N; }
ms() { echo $(( ($2 - $1) / 1000000 )); }
count_tree() { # dir
	find "$1" -type f 2>/dev/null | wc -l
}
count_hl() {
	find "$1" -type f -links +1 2>/dev/null | wc -l
}

# ---------------------------------------------------------------- hardlinks
for n in $NS; do
	d=$dir/lb-$n
	rm -rf "$d"
	mkdir -p "$d"
	t0=$(t)
	"$lbin" --dir "$d" --n "$n" --label "$label"
	rc=$?
	t1=$(t)
	echo "linkbench fs=$label n=$n total_ms=$(ms "$t0" "$t1") rc=$rc"
	t0=$(t)
	timeout 300 rm -rf "$d"
	rc=$?
	t1=$(t)
	echo "linkbench fs=$label n=$n rm_rf_ms=$(ms "$t0" "$t1") rc=$rc"
done

# ---------------------------------------------------------------- punch A/B
# 2 MiB files are page aligned, so a last unlink can release their blocks.
# `sync` is inside the timed region: the point is writeback that never has to
# happen, not just the unlink syscall.
if [ -n "$params" ] && [ -e "$params/tmpdskfs_punch_hole" ]; then
	for mode in 0 1; do
		echo "$mode" > "$params/tmpdskfs_punch_hole"
		rm -rf "$dir/pa"
		mkdir -p "$dir/pa"
		python3 - "$dir/pa" <<'PY'
import os, sys
d = sys.argv[1]
for i in range(50):
    with open(f"{d}/f{i}", "wb") as f:
        f.write(bytes([i]) * (2 << 20))
        f.flush()
        os.fsync(f.fileno())
PY
		b0=$(stat -c %b "$backing" 2>/dev/null || echo 0)
		t0=$(t)
		rm -rf "$dir/pa"
		sync
		t1=$(t)
		b1=$(stat -c %b "$backing" 2>/dev/null || echo 0)
		echo "punch fs=$label mode=$mode delete_sync_ms=$(ms "$t0" "$t1") backing_blocks_before=$b0 after=$b1"
	done
	echo 0 > "$params/tmpdskfs_punch_hole"
fi

# ---------------------------------------------------------------- pnpm/npm
command -v pnpm > /dev/null || { echo "pnpm missing, skip"; exit 0; }
ws=$dir/ws
store=$dir/store
host=${HOST_DIR:-/tmp/audit-host-$label}
rm -rf "$ws" "$store" "$host"
mkdir -p "$ws" "$host/ws" "$host/store"
cat > "$ws/package.json" <<'JSON'
{
  "name": "tmpdskfs-link-audit",
  "version": "1.0.0",
  "private": true,
  "dependencies": {
    "typescript": "^5.4.0",
    "lodash": "^4.17.21",
    "esbuild": "^0.25.0",
    "express": "^4.19.2",
    "react": "^18.3.1",
    "react-dom": "^18.3.1",
    "prettier": "^3.2.5"
  }
}
JSON
export CI=false
echo "pnpm_version=$(pnpm --version)"
stat_backing
t0=$(t)
( cd "$ws" && pnpm install --ignore-scripts --store-dir "$store" --reporter=silent ) \
	> "$dir/pnpm-warm.log" 2>&1 || { echo "pnpm warm failed"; tail -5 "$dir/pnpm-warm.log"; exit 1; }
t1=$(t)
echo "pnpm fs=$label step=warm ms=$(ms "$t0" "$t1")"
cp "$ws/package.json" "$ws/pnpm-lock.yaml" "$host/ws/" || exit 1
cp -a "$store/." "$host/store/" || exit 1

run_pnpm() { # tag WS STORE [extra pnpm args]
	local tag=$1 pws=$2 pstore=$3 rc
	local extra=${4:-}
	rm -rf "$pws/node_modules"
	/usr/bin/time -f "pnpm fs=$label cfg=$tag real=%e user=%U sys=%S rss_kb=%M" \
		-o "$dir/time-$tag.txt" \
		sh -c "cd '$pws' && pnpm install --offline --frozen-lockfile --ignore-scripts --store-dir '$pstore' $extra --reporter=silent" \
		> "$dir/pnpm-$tag.log" 2>&1
	rc=$?
	cat "$dir/time-$tag.txt" 2>/dev/null
	echo "pnpm fs=$label cfg=$tag rc=$rc files=$(count_tree "$pws/node_modules") hardlinks=$(count_hl "$pws/node_modules")"
	stat_backing
}

for rep in 1 2; do
	run_pnpm "fsstore-fsws-r$rep" "$ws" "$store"
	run_pnpm "hoststore-fsws-r$rep" "$ws" "$host/store"
	run_pnpm "fsstore-hostws-r$rep" "$host/ws" "$store"
	run_pnpm "hoststore-hostws-r$rep" "$host/ws" "$host/store"
done

for method in auto hardlink copy; do
	for rep in 1 2; do
		run_pnpm "method-$method-r$rep" "$ws" "$store" \
			--package-import-method="$method"
	done
done

# Post-eviction install: drop every inode, then let pnpm reload the store.
# Without preserved owner/timestamps pnpm re-verifies every package file.
echo 3 > /proc/sys/vm/drop_caches 2>/dev/null || true
run_pnpm "post-evict-r1" "$ws" "$store"
run_pnpm "post-evict-r2" "$ws" "$store"

# syscall attribution of the default import method
rm -rf "$ws/node_modules"
( cd "$ws" && strace -f -c -o "$dir/strace-pnpm.txt" pnpm install --offline \
	--frozen-lockfile --ignore-scripts --store-dir "$store" --reporter=silent ) \
	> /dev/null 2>&1 || true
head -30 "$dir/strace-pnpm.txt"
stat_backing
rm -rf "$ws/node_modules"
stat_backing

if command -v npm > /dev/null; then
	t0=$(t)
	( cd "$ws" && npm install --ignore-scripts --no-audit --no-fund \
		--cache "$dir/npm-cache" ) > "$dir/npm-warm.log" 2>&1 || {
		echo "npm warm failed"; tail -5 "$dir/npm-warm.log"; exit 1; }
	t1=$(t)
	echo "npm fs=$label step=warm ms=$(ms "$t0" "$t1")"
	rm -rf "$ws/node_modules"
	/usr/bin/time -f "npm fs=$label step=ci real=%e user=%U sys=%S rss_kb=%M in_blocks=%I out_blocks=%O" \
		-o "$dir/npm-time.txt" \
		sh -c "cd '$ws' && npm ci --offline --ignore-scripts --no-audit --no-fund --cache '$dir/npm-cache'" \
		> "$dir/npm-ci.log" 2>&1
	cat "$dir/npm-time.txt"
	stat_backing
	stats_line
	rm -rf "$ws/node_modules"
	stat_backing
	( cd "$ws" && strace -f -c -o "$dir/strace-npm.txt" npm ci --offline \
		--ignore-scripts --no-audit --no-fund --cache "$dir/npm-cache" ) \
		> /dev/null 2>&1 || true
	head -20 "$dir/strace-npm.txt"
	rm -rf "$ws/node_modules"
fi
