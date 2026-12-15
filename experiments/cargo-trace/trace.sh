#!/usr/bin/env bash
# cargo new / git init / fsync syscall profile on kfs vs ext4. Run as root.
# Usage: cargo_trace.sh [outdir]
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
KO="$HERE/../kfs/kfs.ko"
OUT="${1:-$HERE/cargo-trace-results}"
MNT=/tmp/kfs-trace-mnt
IMG=/tmp/kfs-trace.img
EXT4=/tmp/kfs-trace-ext4

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }
mkdir -p "$OUT" "$MNT" "$EXT4"
rm -f "$IMG"
truncate -s 2G "$IMG"
insmod "$KO" log_mode=1 buf_kb=64 || exit 1
mount -t kfs "$IMG" "$MNT" || { rmmod kfs; exit 1; }
printf 'label,elapsed,user,sys,maxrss\n' > "$OUT/times.csv"

trace_cargo() { # fs base
	local fs=$1 base=$2
	strace -f -c -w -o "$OUT/$fs-cargo-new.strace" \
		cargo new --vcs none "$base/app-new" >/dev/null 2>&1
	strace -f -T -e trace=openat,newfstatat,fsync,fdatasync,flock,fcntl,mmap,munmap,write,close \
		-o "$OUT/$fs-cargo-new.detail" \
		cargo new --vcs none "$base/app-detail" >/dev/null 2>&1
	strace -f -c -w -o "$OUT/$fs-git-init.strace" \
		sh -c "mkdir -p '$base/g' && cd '$base/g' && git init -q" >/dev/null 2>&1
	strace -f -c -w -o "$OUT/$fs-fsync.strace" \
		python3 -c "import os,sys; f=open(sys.argv[1],'w'); f.write('x'*4096); f.flush(); os.fsync(f.fileno()); f.close()" \
		"$base/syncfile" >/dev/null 2>&1
	/usr/bin/time -f "$fs-cargo-new,%e,%U,%S,%M" -a -o "$OUT/times.csv" \
		cargo new --vcs none "$base/app-time" >/dev/null 2>&1
	/usr/bin/time -f "$fs-git-init,%e,%U,%S,%M" -a -o "$OUT/times.csv" \
		sh -c "mkdir -p '$base/g2' && cd '$base/g2' && git init -q" >/dev/null 2>&1
}

trace_cargo kfs "$MNT"
trace_cargo ext4 "$EXT4/t"

trace_npm() { # fs base
	local fs=$1 base=$2 d
	for d in npm1 npm2; do
		mkdir -p "$base/$d"
		printf '{"name":"x","version":"1.0.0","dependencies":{"typescript":"^5","lodash":"^4"}}' \
			> "$base/$d/package.json"
	done
	strace -f -c -w -o "$OUT/$fs-npm.strace" \
		sh -c "cd '$base/npm1' && npm install --no-audit --no-fund" >/dev/null 2>&1
	strace -f -c -w -e trace=openat,newfstatat,fsync,fdatasync,flock,fcntl,mmap,munmap,getdents64 \
		-o "$OUT/$fs-npm.filtered" \
		sh -c "cd '$base/npm2' && npm install --no-audit --no-fund" >/dev/null 2>&1
	/usr/bin/time -f "$fs-npm,%e,%U,%S,%M" -a -o "$OUT/times.csv" \
		sh -c "cd '$base/npm2' && npm install --no-audit --no-fund" >/dev/null 2>&1
}

trace_build() { # fs base
	local fs=$1 base=$2
	mkdir -p "$base"
	( cd "$base" && cargo new -q app --vcs none )
	strace -f -c -w -o "$OUT/$fs-cargo-build.strace" \
		sh -c "cd '$base/app' && cargo build" >/dev/null 2>&1
	touch "$base/app/src/main.rs"
	/usr/bin/time -f "$fs-cargo-build,%e,%U,%S,%M" -a -o "$OUT/times.csv" \
		sh -c "cd '$base/app' && cargo build" >/dev/null 2>&1
}

trace_npm kfs "$MNT"
trace_npm ext4 "$EXT4/t"
trace_build kfs "$MNT"
trace_build ext4 "$EXT4/t"

umount "$MNT"
rmmod kfs
dmesg | tail -20 > "$OUT/dmesg.txt"
cat "$OUT/times.csv"
