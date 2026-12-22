#!/usr/bin/env bash
# Prove the extent arithmetic lemmas with Z3. Every (check-sat) must be unsat.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
Z3="${Z3:-z3}"

command -v "$Z3" >/dev/null || { echo "z3 not found" >&2; exit 2; }
out=$("$Z3" "$HERE/extent_lemmas.smt2")
echo "$out"
if grep -qE '^(sat|unknown)$' <<< "$out"; then
	echo "FORMAL CHECK FAILED" >&2
	exit 1
fi
echo "FORMAL_OK ($(grep -c '^unsat$' <<< "$out") lemmas proved)"
