#!/usr/bin/env bash
# Run TLC on the extent and allocator state-machine models.
#
# Each "old"/"dup" configuration injects a known bug and must be caught by the
# stated invariant, otherwise the model is vacuous; the "new" configurations
# must pass exhaustive exploration.
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
JAVA="${JAVA:-java}"
TLA2TOOLS="${TLA2TOOLS:-$HERE/tla2tools.jar}"

command -v "$JAVA" >/dev/null || { echo "java not found (set JAVA)" >&2; exit 2; }
[ -f "$TLA2TOOLS" ] || { echo "set TLA2TOOLS to tla2tools.jar" >&2; exit 2; }

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
cp "$HERE/Extent.tla" "$HERE/Alloc.tla" "$WORK/"

run_case() {
	local label=$1 module=$2 cfg=$3 inv=$4 expect=$5
	local log="$WORK/$label.log"

	(cd "$WORK" && "$JAVA" -cp "$TLA2TOOLS" tlc2.TLC -workers 1 \
		-config "$HERE/$cfg" "$module") > "$log" 2>&1
	if [ "$expect" = pass ]; then
		if ! grep -q "No error has been found" "$log"; then
			echo "$label FAILED"
			tail -20 "$log"
			exit 1
		fi
		grep -E "No error has been found|states generated" "$log" | tail -2
	else
		if ! grep -q "Invariant $inv is violated" "$log"; then
			echo "$label DID NOT FIND THE EXPECTED VIOLATION"
			tail -20 "$log"
			exit 1
		fi
		grep -E "Invariant $inv is violated" "$log" | head -1
	fi
}

echo "== Extent FailMode=new (must pass) =="
run_case extent-new Extent.tla Extent_new.cfg Inv pass

echo "== Extent FailMode=old (must find the split-loss violation) =="
run_case extent-old Extent.tla Extent_old.cfg Inv fail

echo "== Alloc Mode=new (must pass) =="
run_case alloc-new Alloc.tla Alloc_new.cfg Inv pass

echo "== Alloc Mode=dup (must find the double-allocation violation) =="
run_case alloc-dup Alloc.tla Alloc_dup.cfg NoDouble fail

echo "TLA_OK"
