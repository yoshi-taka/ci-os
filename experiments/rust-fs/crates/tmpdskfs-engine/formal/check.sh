#!/usr/bin/env bash
# Formal checks for the extent/size arithmetic and the backing mapping
# contract. Every proof query must be unsat; expected counterexamples must be
# sat so the models are not vacuous. Also guards the C adapter's actual
# backing page-cache accesses.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../../../../.." && pwd)"
Z3="${Z3:-z3}"

command -v "$Z3" >/dev/null || { echo "z3 not found" >&2; exit 2; }

proved=0
run_proof() {
	local smt=$1 out
	out=$("$Z3" "$HERE/$smt")
	echo "== $smt"
	echo "$out"
	if grep -qE '^(sat|unknown)$' <<< "$out"; then
		echo "FORMAL CHECK FAILED: $smt is not a proof" >&2
		exit 1
	fi
	proved=$((proved + $(grep -c '^unsat$' <<< "$out")))
}

run_proof extent_lemmas.smt2
run_proof backing_contract.smt2

out=$("$Z3" "$HERE/backing_old_counterexample.smt2")
echo "== backing_old_counterexample.smt2"
echo "$out"
grep -qx 'sat' <<< "$out" || {
	echo "FORMAL CHECK FAILED: expected counterexample was not found" >&2
	exit 1
}

# Connect the mapping contract to the C adapter: no backing page-cache
# access may go through the inode's mapping instead of f->f_mapping.
C="$REPO/experiments/rust-freestanding/vfs_probe/vfs_probe_main.c"
if grep -nE 'file_inode\((f|bf|be->(base|priv))\)->i_mapping' "$C" |
   grep -vE '^[0-9]+:[[:space:]]*(\*|//|/\*)'; then
	echo "ADAPTER GUARD FAILED: backing uses file_inode()->i_mapping" >&2
	exit 1
fi
grep -q 'return f->f_mapping;' "$C" || {
	echo "ADAPTER GUARD FAILED: tmpdskfs_backing_mapping is missing" >&2
	exit 1
}

echo "FORMAL_OK ($proved lemmas proved, 1 counterexample found)"
