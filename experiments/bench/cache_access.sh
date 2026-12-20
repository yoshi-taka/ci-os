#!/usr/bin/env bash
# Measure real cache access: which files of a package-manager cache a build
# actually reads, how many bytes, in what order, and how much two jobs share.
#
# Usage: cache_access.sh <cargo|pnpm|go> <outdir>
# Needs: strace, python3, git; cargo/pnpm/go for the matching mode.
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
ECO=${1:?ecosystem}
OUT=${2:?outdir}
WORK=${WORK:-/tmp/cache-access-$ECO}
mkdir -p "$OUT" "$WORK"
OUT=$(cd "$OUT" && pwd)
WORK=$(cd "$WORK" && pwd)

now() { date +%s%N; }

trace() { # log cmd...
	local log=$1
	shift
	strace -f -tt -y -s 512 -o "$log" \
		-e trace=openat,open,read,pread64,readv,preadv,lseek,close,dup2,dup3,clone,clone3,fork,vfork,execve \
		"$@"
}

report() { # name log cache-root
	python3 "$HERE/cache_access.py" "$2" "$3" "$OUT/$1.json" "$OUT/$1.txt" \
		> "$OUT/$1.summary" || return 1
}

cargo_work() {
	local rg=$WORK/rg
	export CARGO_HOME=$WORK/cargo-home
	if [ ! -d "$rg/.git" ]; then
		git clone -q --depth 1 https://github.com/BurntSushi/ripgrep "$rg" || return 1
	fi
	( cd "$rg" && cargo fetch -q ) || return 1
	du -sb "$CARGO_HOME" > "$OUT/cache_bytes"

	rm -rf "$rg/target"
	t0=$(now)
	( cd "$rg" && trace "$OUT/build.log" cargo build --quiet ) || return 1
	echo "build_wall_ms,$(( ($(now) - t0) / 1000000 ))" > "$OUT/wall.csv"
	report build "$OUT/build.log" "$CARGO_HOME" || return 1

	rm -rf "$rg/target"
	t0=$(now)
	( cd "$rg" && trace "$OUT/test.log" cargo test --quiet --no-run ) || return 1
	echo "test_wall_ms,$(( ($(now) - t0) / 1000000 ))" >> "$OUT/wall.csv"
	report test "$OUT/test.log" "$CARGO_HOME" || return 1
	python3 "$HERE/cache_overlap.py" "$OUT/build.txt" "$OUT/test.txt" \
		"$OUT/overlap.json" > /dev/null
}

pnpm_work() {
	command -v pnpm > /dev/null || { echo "pnpm missing" >&2; return 2; }
	local store=$WORK/pnpm-store
	local a=$WORK/proj-a b=$WORK/proj-b
	rm -rf "$a" "$b"
	mkdir -p "$a" "$b"
	cat > "$a/package.json" <<'EOF'
{ "name": "a", "version": "1.0.0",
  "dependencies": { "lodash": "4.17.21", "express": "4.19.2", "typescript": "5.5.4" } }
EOF
	cat > "$b/package.json" <<'EOF'
{ "name": "b", "version": "1.0.0",
  "dependencies": { "lodash": "4.17.21", "chalk": "4.1.2", "typescript": "5.5.4" } }
EOF
	( cd "$a" && pnpm install --store-dir "$store" --ignore-scripts > /dev/null 2>&1 ) || return 1
	( cd "$b" && pnpm install --store-dir "$store" --ignore-scripts > /dev/null 2>&1 ) || return 1
	du -sb "$store" > "$OUT/cache_bytes"

	rm -rf "$a/node_modules"
	t0=$(now)
	( cd "$a" && trace "$OUT/a.log" pnpm install --offline --store-dir "$store" --ignore-scripts ) || return 1
	echo "a_wall_ms,$(( ($(now) - t0) / 1000000 ))" > "$OUT/wall.csv"
	report a "$OUT/a.log" "$store" || return 1

	rm -rf "$b/node_modules"
	t0=$(now)
	( cd "$b" && trace "$OUT/b.log" pnpm install --offline --store-dir "$store" --ignore-scripts ) || return 1
	echo "b_wall_ms,$(( ($(now) - t0) / 1000000 ))" >> "$OUT/wall.csv"
	report b "$OUT/b.log" "$store" || return 1
	python3 "$HERE/cache_overlap.py" "$OUT/a.txt" "$OUT/b.txt" \
		"$OUT/overlap.json" > /dev/null
}

go_work() {
	command -v go > /dev/null || { echo "go missing" >&2; return 2; }
	export GOMODCACHE=$WORK/go-mod
	export GOFLAGS=-mod=mod
	local a=$WORK/go-a b=$WORK/go-b
	rm -rf "$a" "$b"
	mkdir -p "$a" "$b"
	( cd "$a" && go mod init example.com/a > /dev/null &&
	  go get github.com/spf13/cobra@v1.8.1 github.com/google/uuid@v1.6.0 > /dev/null 2>&1 &&
	  go mod tidy > /dev/null 2>&1 &&
	  printf 'package main\nimport ("fmt";"github.com/spf13/cobra";"github.com/google/uuid")\nfunc main(){_ = cobra.Command{};fmt.Println(uuid.New())}\n' > main.go ) || return 1
	( cd "$b" && go mod init example.com/b > /dev/null &&
	  go get github.com/spf13/cobra@v1.8.1 github.com/stretchr/testify@v1.9.0 > /dev/null 2>&1 &&
	  go mod tidy > /dev/null 2>&1 &&
	  printf 'package main\nimport ("github.com/spf13/cobra";"github.com/stretchr/testify/assert")\nfunc main(){_ = cobra.Command{};_ = assert.New(nil)}\n' > main.go ) || return 1
	du -sb "$GOMODCACHE" > "$OUT/cache_bytes"

	t0=$(now)
	( cd "$a" && trace "$OUT/a.log" go build -o /dev/null . ) || return 1
	echo "a_wall_ms,$(( ($(now) - t0) / 1000000 ))" > "$OUT/wall.csv"
	report a "$OUT/a.log" "$GOMODCACHE" || return 1

	t0=$(now)
	( cd "$b" && trace "$OUT/b.log" go build -o /dev/null . ) || return 1
	echo "b_wall_ms,$(( ($(now) - t0) / 1000000 ))" >> "$OUT/wall.csv"
	report b "$OUT/b.log" "$GOMODCACHE" || return 1
	python3 "$HERE/cache_overlap.py" "$OUT/a.txt" "$OUT/b.txt" \
		"$OUT/overlap.json" > /dev/null
}

case $ECO in
cargo) cargo_work ;;
pnpm) pnpm_work ;;
go) go_work ;;
*) echo "unknown ecosystem $ECO" >&2; exit 2 ;;
esac
rc=$?
echo "ecosystem=$ECO exit=$rc"
cat "$OUT"/*.summary 2> /dev/null
cat "$OUT/overlap.json" 2> /dev/null
exit $rc
