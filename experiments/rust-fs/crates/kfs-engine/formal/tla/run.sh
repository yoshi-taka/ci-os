#!/usr/bin/env bash
# Run TLC on the extent state-machine model.
#
# FailMode="new" must pass exhaustive exploration; FailMode="old" must be
# caught by the ModelOK invariant, otherwise the model is vacuous.
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
JAVA="${JAVA:-java}"
TLA2TOOLS="${TLA2TOOLS:-$HERE/tla2tools.jar}"

command -v "$JAVA" >/dev/null || { echo "java not found (set JAVA)" >&2; exit 2; }
[ -f "$TLA2TOOLS" ] || { echo "set TLA2TOOLS to tla2tools.jar" >&2; exit 2; }

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

run_cfg() {
	(cd "$WORK" && "$JAVA" -cp "$TLA2TOOLS" tlc2.TLC -workers 1 \
		-config "$HERE/$1" "$HERE/Extent.tla")
}

echo "== FailMode=new (must pass) =="
if ! run_cfg Extent_new.cfg > "$WORK/new.log" 2>&1; then
	echo "NEW MODEL FAILED"
	tail -20 "$WORK/new.log"
	exit 1
fi
grep -E "No error has been found|states generated" "$WORK/new.log" | tail -2

echo "== FailMode=old (must find the split-loss violation) =="
run_cfg Extent_old.cfg > "$WORK/old.log" 2>&1
if ! grep -q "Invariant Inv is violated" "$WORK/old.log"; then
	echo "OLD MODEL DID NOT FAIL AS EXPECTED"
	tail -20 "$WORK/old.log"
	exit 1
fi
grep -E "Invariant Inv is violated" "$WORK/old.log" | head -1
echo "TLA_OK"
