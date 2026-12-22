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
	rm -rf "$d"
	t1=$(t)
	echo "linkbench fs=$label n=$n rm_rf_ms=$(ms "$t0" "$t1")"
done

# ---------------------------------------------------------------- pnpm/npm
command -v pnpm > /dev/null || { echo "pnpm missing, skip"; exit 0; }
ws=$dir/ws
store=$dir/store
rm -rf "$ws" "$store"
mkdir -p "$ws"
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

for method in auto hardlink copy; do
	rm -rf "$ws/node_modules"
	t0=$(t)
	( cd "$ws" && pnpm install --offline --frozen-lockfile --ignore-scripts \
		--store-dir "$store" --package-import-method="$method" --reporter=silent ) \
		> "$dir/pnpm-$method.log" 2>&1
	rc=$?
	t1=$(t)
	files=$(find "$ws/node_modules" -type f 2>/dev/null | wc -l)
	hl=$(find "$ws/node_modules" -type f -links +1 2>/dev/null | wc -l)
	echo "pnpm fs=$label method=$method rc=$rc ms=$(ms "$t0" "$t1") files=$files hardlinks=$hl"
	stat_backing
	stats_line
done

# syscall attribution of the default import method
rm -rf "$ws/node_modules"
( cd "$ws" && strace -f -c -o "$dir/strace-pnpm.txt" pnpm install --offline \
	--frozen-lockfile --ignore-scripts --store-dir "$store" --reporter=silent ) \
	> /dev/null 2>&1 || true
grep -E "link|rename|unlink|openat|newfstatat|getdents|write" "$dir/strace-pnpm.txt" | head -15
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
fi
