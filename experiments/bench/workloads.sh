#!/usr/bin/env bash
# Real CI-shaped workloads, measured with /usr/bin/time -v and optionally strace.
# Linux runner recommended (uses /usr/bin/time, strace, reflink).
#
# Usage: workloads.sh [all|git|npm|pnpm|cargo|tar|agent|clone|churn] [outdir]
# Requires: git, python3. Optional: npm, pnpm, cargo, rg, strace, zstd.
set -uo pipefail

MODE="${1:-all}"
OUT="${2:-workload-results}"
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
WORK="${CI_OS_WORK:-$PWD/.work}"
mkdir -p "$OUT" "$WORK"
OUT="$(cd "$OUT" && pwd)"

log() { printf '\n### %s\n' "$*"; }

summary() { # name exit
	local name=$1 rc=$2
	local t="$OUT/$name.time"
	local elapsed rss inb outb
	elapsed=$(grep 'Elapsed (wall clock)' "$t" 2>/dev/null | sed 's/.*): //' | head -1)
	rss=$(awk -F': ' '/Maximum resident/{print $2}' "$t" 2>/dev/null | head -1)
	inb=$(awk -F': ' '/File system inputs/{print $2}' "$t" 2>/dev/null | head -1)
	outb=$(awk -F': ' '/File system outputs/{print $2}' "$t" 2>/dev/null | head -1)
	printf '%s,%s,%s,%s,%s,%s\n' "$name" "$rc" "$elapsed" "$rss" "$inb" "$outb" >> "$OUT/summary.csv"
}

timeit() { # name cmd...
	local name=$1
	shift
	log "$name: $*"
	/usr/bin/time -v -o "$OUT/$name.time" "$@"
	local rc=$?
	echo "[exit $rc]"
	summary "$name" "$rc"
	return $rc
}

analyze() { # label dir
	local label=$1 dir=$2
	[ -d "$dir" ] || return 0
	log "analyze $label ($dir)"
	python3 "$SCRIPT_DIR/analyze.py" "$dir" > "$OUT/$label.analysis.txt" 2>&1
	printf '  files=%s logical=%s\n' \
		"$(awk '/^files:/{print $2}' "$OUT/$label.analysis.txt")" \
		"$(awk '/^logical bytes:/{print $3}' "$OUT/$label.analysis.txt")"
}

have() { command -v "$1" >/dev/null 2>&1; }

printf 'workload,exit,elapsed,max_rss_kb,fs_input_blocks,fs_output_blocks\n' > "$OUT/summary.csv"

# ---------------------------------------------------------------- git
git_workload() {
	local src="$WORK/git-src" w="$WORK/git-checkout"
	log "prepare synthetic git repo"
	rm -rf "$src" "$w"
	python3 - "$src" <<'PY'
import os, random, sys
root = sys.argv[1]
rnd = random.Random(42)
dirs = [f"src/mod{i:03d}" for i in range(120)] + [f"pkg/p{i:03d}" for i in range(80)]
for d in dirs:
    os.makedirs(os.path.join(root, d), exist_ok=True)
n = 0
for d in dirs:
    for i in range(50):
        size = rnd.choice([0, 32, 128, 512, 2048, 8192, 32768, 65536])
        p = os.path.join(root, d, f"f{i:03d}.txt")
        with open(p, "wb") as f:
            f.write((f"file {n} " * 32).encode()[:size].ljust(size, b"x"))
        n += 1
print("files", n)
PY
	( cd "$src" && git init -q && git add -A &&
	  git -c user.email=a@b -c user.name=ci commit -qm init )
	timeit git-clone git clone -q "$src" "$w"
	timeit git-status sh -c "cd '$w' && git status --porcelain >/dev/null"
	timeit git-checkout sh -c "cd '$w' && find . -mindepth 1 -maxdepth 1 ! -name .git -exec rm -rf {} + && git checkout -q -- ."
	timeit git-worktree sh -c "cd '$w' && git worktree add -q ../git-wt HEAD"
	timeit git-worktree-remove sh -c "cd '$w' && git worktree remove --force ../git-wt"
	analyze git-checkout "$w"
}

# ---------------------------------------------------------------- real OSS repo
# A real repository's CI-shaped steps: clone, status, checkout, build.
# OSS_REPO selects the repository; the default is small enough for CI.
git_oss_workload() {
	local repo="${OSS_REPO:-https://github.com/BurntSushi/ripgrep}"
	local w="$WORK/oss"

	log "real OSS repo: $repo"
	rm -rf "$w"
	timeit oss-clone git clone -q --depth 1 "$repo" "$w"
	timeit oss-status sh -c "cd '$w' && git status --porcelain >/dev/null"
	timeit oss-checkout sh -c "cd '$w' && git checkout -q -- ."
	if command -v cargo >/dev/null 2>&1; then
		timeit oss-build sh -c "cd '$w' && cargo build --quiet"
		timeit oss-test sh -c "cd '$w' && cargo test --quiet --no-run"
	else
		log "cargo missing, skip build"
	fi
	analyze oss "$w"
}

# ---------------------------------------------------------------- npm
npm_workload() {
	have npm || { log "npm missing, skip"; return; }
	local w="$WORK/npm"
	log "prepare npm project"
	rm -rf "$w"
	mkdir -p "$w"
	cat > "$w/package.json" <<'JSON'
{
  "name": "ci-os-npm-probe",
  "version": "1.0.0",
  "private": true,
  "dependencies": {
    "typescript": "^5",
    "lodash": "^4",
    "esbuild": "^0.25",
    "express": "^4",
    "react": "^18",
    "react-dom": "^18",
    "eslint": "^9",
    "prettier": "^3",
    "vite": "^6",
    "@types/node": "^22"
  }
}
JSON
	timeit npm-install sh -c "cd '$w' && npm install --no-audit --no-fund"
	timeit npm-install-warm sh -c "cd '$w' && rm -rf node_modules && npm install --no-audit --no-fund"
	analyze npm "$w"
}

# ---------------------------------------------------------------- pnpm
pnpm_workload() {
	have pnpm || { log "pnpm missing, skip"; return; }
	local w="$WORK/pnpm" store="$WORK/pnpm-store"
	log "prepare pnpm project"
	rm -rf "$w"
	mkdir -p "$w"
	cp "$WORK/npm/package.json" "$w/package.json" 2>/dev/null || cat > "$w/package.json" <<'JSON'
{"name":"ci-os-pnpm-probe","version":"1.0.0","private":true,
 "dependencies":{"typescript":"^5","lodash":"^4"}}
JSON
	timeit pnpm-install-cold sh -c "cd '$w' && pnpm install --ignore-scripts --store-dir '$store'"
	timeit pnpm-install-warm sh -c "cd '$w' && rm -rf node_modules && pnpm install --ignore-scripts --store-dir '$store'"
	analyze pnpm "$w"
}

# ---------------------------------------------------------------- cargo
cargo_workload() {
	have cargo || { log "cargo missing, skip"; return; }
	local w="$WORK/cargo"
	log "prepare cargo project"
	rm -rf "$w"
	mkdir -p "$w"
	cargo new -q --vcs none "$w/app"
	cat >> "$w/app/Cargo.toml" <<'TOML'
serde = { version = "1", features = ["derive"] }
serde_json = "1"
regex = "1"
TOML
	timeit cargo-fetch sh -c "cd '$w/app' && cargo fetch"
	timeit cargo-build sh -c "cd '$w/app' && cargo build"
	timeit cargo-build-touch sh -c "cd '$w/app' && touch src/main.rs && cargo build"
	timeit cargo-clean sh -c "cd '$w/app' && cargo clean"
	timeit cargo-build-cold sh -c "cd '$w/app' && cargo build"
	analyze cargo-target "$w/app/target"
}

# ---------------------------------------------------------------- tar
tar_workload() {
	local src="$WORK/npm" out="$WORK/tar-out"
	[ -d "$src" ] || src="$WORK/git-checkout"
	[ -d "$src" ] || { log "no source tree for tar, skip"; return; }
	rm -rf "$out"
	mkdir -p "$out"
	log "create archive"
	/usr/bin/time -v -o "$OUT/tar-create.time" tar -C "$(dirname "$src")" -cf "$WORK/tree.tar" "$(basename "$src")"
	summary tar-create $?
	have zstd && { /usr/bin/time -v -o "$OUT/zstd-compress.time" zstd -q -T0 -3 -f "$WORK/tree.tar" -o "$WORK/tree.tar.zst"; summary zstd-compress $?; }
	timeit tar-extract tar -C "$out" -xf "$WORK/tree.tar"
	analyze tar-extract "$out"
}

# ---------------------------------------------------------------- agent
agent_workload() {
	local w="$WORK/git-checkout"
	if [ ! -d "$w" ]; then
		log "prepare synthetic agent workspace"
		mkdir -p "$w"
		python3 - "$w" <<'PY'
import os, random, sys
root = sys.argv[1]
rnd = random.Random(7)
for d in range(120):
    dp = os.path.join(root, f"pkg/mod{d:03d}")
    os.makedirs(dp, exist_ok=True)
    for i in range(60):
        size = rnd.choice([0, 64, 512, 2048, 8192, 32768])
        with open(os.path.join(dp, f"f{i:03d}.txt"), "wb") as f:
            f.write((f"agent {d} {i} " * 16).encode()[:size].ljust(size, b"x"))
PY
	fi
	have rg || { log "rg missing, skip agent"; return; }
	timeit agent-list sh -c "rg --files '$w' | wc -l"
	timeit agent-grep sh -c "rg -l 'file' '$w' >/dev/null"
	timeit agent-read sh -c "rg --files '$w' | head -5000 | xargs -r cat >/dev/null"
	timeit agent-edit python3 - "$w" <<'PY'
import os, sys
root = sys.argv[1]
n = 0
for dp, _, fns in os.walk(root):
    for fn in fns:
        p = os.path.join(dp, fn)
        if n >= 200:
            sys.exit(0)
        try:
            with open(p, "rb") as f:
                data = f.read()
        except OSError:
            continue
        tmp = p + ".tmp"
        with open(tmp, "wb") as f:
            f.write(data + b"\n# agent edit\n")
        os.replace(tmp, p)
        n += 1
PY
}

# ---------------------------------------------------------------- clone strategies
clone_workload() {
	local src="$WORK/npm"
	[ -d "$src/node_modules" ] || src="$WORK/git-checkout"
	[ -d "$src" ] || { log "no source tree for clone, skip"; return; }
	log "clone strategies on $src"
	rm -rf "$WORK/clone-full" "$WORK/clone-hard" "$WORK/clone-reflink"
	timeit clone-full cp -a "$src" "$WORK/clone-full"
	timeit clone-hardlinks cp -al "$src" "$WORK/clone-hard"
	timeit clone-reflink sh -c "cp -a --reflink=always '$src' '$WORK/clone-reflink'"
	du -sh "$WORK/clone-full" "$WORK/clone-hard" 2>/dev/null
	timeit remove-full rm -rf "$WORK/clone-full"
	timeit remove-hardlinks rm -rf "$WORK/clone-hard"
	rm -rf "$WORK/clone-reflink"
}

# ---------------------------------------------------------------- churn
churn_workload() {
	local base="$WORK/git-checkout"
	[ -d "$base" ] || { log "no base for churn, skip"; return; }
	log "10x workspace create/destroy"
	export CI_OS_CHURN_BASE="$base"
	/usr/bin/time -v -o "$OUT/churn.time" bash -c '
		for i in $(seq 1 10); do
			rm -rf "$CI_OS_CHURN_BASE.churn-$i"
			cp -a "$CI_OS_CHURN_BASE" "$CI_OS_CHURN_BASE.churn-$i"
			rm -rf "$CI_OS_CHURN_BASE.churn-$i"
		done'
	summary churn $?
}

case "$MODE" in
	all)
		git_workload
		npm_workload
		pnpm_workload
		cargo_workload
		tar_workload
		agent_workload
		clone_workload
		churn_workload
		;;
	git) git_workload ;;
	git-oss) git_oss_workload ;;
	npm) npm_workload ;;
	pnpm) pnpm_workload ;;
	cargo) cargo_workload ;;
	tar) tar_workload ;;
	agent) agent_workload ;;
	clone) clone_workload ;;
	churn) churn_workload ;;
	*) echo "unknown mode: $MODE" >&2; exit 2 ;;
esac

log "summary ($OUT/summary.csv)"
cat "$OUT/summary.csv"
