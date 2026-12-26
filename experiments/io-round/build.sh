#!/bin/bash
set -euo pipefail
d=experiments/io-round
src=experiments/rust-freestanding/vfs_probe
mkdir measurements
if [[ -d rc3/$src ]]; then
    make -C "rc3/$src"
    cp "rc3/$src/rustfs_probe.ko" rc3.ko
fi
for mode in base read adjacent batch; do
    if [[ $mode != base ]]; then
        [[ -f $d/$mode.patch ]] || continue
        git apply "$d/$mode.patch"
    fi
    make -C "$src" clean
    make -C "$src"
    cp "$src/tmpdskfs.ko" "$mode.ko"
    if [[ $mode != base ]]; then
        git apply -R "$d/$mode.patch"
    fi
done
if [[ -f $d/namespace.c ]]; then gcc -O2 -pthread "$d/namespace.c" -o ns; fi
