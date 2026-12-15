#!/usr/bin/env bash
# Probe whether a Rust-for-Linux module can be built, loaded and unloaded on
# this runner. Infeasibility is a valid outcome (exit 0); the details stay in
# the artifact so the constraints can be reported honestly.
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
OUT="${1:-$HERE/rust-kmod-results}"
KREL=$(uname -r)
KDIR="/lib/modules/$KREL/build"
CFG="/boot/config-$KREL"
[ -r "$CFG" ] || CFG="$KDIR/.config"
mkdir -p "$OUT"

{
	echo "host=$(uname -m) kernel=$KREL date=$(date -u)"
	echo "--- kernel config ---"
	if [ -r "$CFG" ]; then
		grep -E '^CONFIG_(RUST|MODULES|MODVERSIONS|MODULE_SIG|MODULE_SIG_FORCE|LOCK_DOWN|SECURITY_LOCKDOWN|LTO)' "$CFG" || true
	else
		echo "kernel config unreadable ($CFG)"
	fi
	echo "--- tools ---"
	for t in rustc cargo bindgen clang ld.lld llvm-nm llvm-objcopy; do
		printf '%-14s %s\n' "$t" "$(command -v "$t" || echo missing)"
	done
	rustc --version 2>/dev/null || true
	clang --version 2>/dev/null | head -1 || true
	bindgen --version 2>/dev/null || true
	echo "--- headers ---"
	if [ -d "$KDIR" ]; then
		echo "kdir=$KDIR"
		head -3 "$KDIR/Makefile" 2>/dev/null || true
		if [ -d "$KDIR/rust" ]; then
			ls "$KDIR/rust" | head
		else
			echo "rust/ absent from headers"
		fi
	else
		echo "headers missing: $KDIR"
	fi
} 2>&1 | tee "$OUT/probe.txt"

verdict="INFEASIBLE"
has_rust=0
if [ -r "$CFG" ] && grep -q '^CONFIG_RUST=y' "$CFG"; then
	has_rust=1
fi
if [ "$has_rust" = 1 ] && [ -d "$KDIR" ] && command -v rustc >/dev/null &&
	command -v bindgen >/dev/null; then
	BUILD=$(mktemp -d)
	cp "$HERE/Makefile" "$HERE/hello_rust.rs" "$BUILD/"
	if make -C "$BUILD" KDIR="$KDIR" > "$OUT/build.log" 2>&1; then
		if [ -f "$BUILD/hello_rust.ko" ] && insmod "$BUILD/hello_rust.ko"; then
			dmesg | tail -5 >> "$OUT/build.log"
			rmmod hello_rust && verdict="FEASIBLE"
		fi
	else
		tail -30 "$OUT/build.log"
	fi
	dmesg | tail -20 > "$OUT/dmesg.txt"
	rm -rf "$BUILD"
else
	echo "SKIP build: CONFIG_RUST=y, headers, rustc and bindgen are all required" \
		| tee -a "$OUT/build.log"
fi

echo "verdict=$verdict" | tee "$OUT/verdict.txt"
exit 0
