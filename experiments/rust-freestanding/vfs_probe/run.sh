#!/usr/bin/env bash
# Two data cache paths through the VFS: direct pass-through and bounded LRU.
# Must run as root (insmod/mount). Usage: sudo bash run.sh [outdir]
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
OUT="${1:-$HERE/vfs-probe-results}"
MNT="${MNT:-/tmp/rustfs-mnt}"
RIMG=/tmp/rustfs-backing.img

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }
dmesg -c > /dev/null 2>&1 || true
mkdir -p "$OUT" "$MNT"

{
	echo "date=$(date -u)"
	uname -a
	rustc --version
} > "$OUT/env.txt" 2>&1

fail() {
	echo "FAILED: $*"
	dmesg > "$OUT/dmesg.txt"
	dmesg | tail -80
	exit 1
}

# Always keep dmesg (a hung phase leaves the last marker as evidence).
trap 'dmesg > "$OUT/dmesg-last.txt" 2>/dev/null || true' EXIT
stamp() {
	echo "[$(date +%H:%M:%S)] $*"
	echo "[$(date +%H:%M:%S)] $*" >> "$OUT/progress.txt"
}

echo "== build =="
timeout 600 make -C "$HERE" > "$OUT/build.log" 2>&1 || {
	echo "BUILD FAILED"
	tail -40 "$OUT/build.log"
	exit 1
}

CSV="$OUT/modes.csv"
printf 'mode,write_ms,read_ms\n' > "$CSV"

run_mode() {
	local label=$1
	local pid t0 t1 w r
	shift
	stamp "== $label: insmod =="
	insmod "$HERE/rustfs_probe.ko" "$@" &
	pid=$!
	for _ in $(seq 1 90); do
		kill -0 "$pid" 2>/dev/null || break
		sleep 1
	done
	if kill -0 "$pid" 2>/dev/null; then
		echo "INSMOD HUNG ($label)"
		cat "/proc/$pid/stack" > "$OUT/stack.txt" 2>&1 || true
		dmesg | tee "$OUT/dmesg.txt"
		kill -9 "$pid" 2>/dev/null || true
		exit 1
	fi
	wait "$pid" 2>/dev/null || fail "insmod $label"
	stamp "== $label: mount =="
	rm -f "$RIMG"
	truncate -s 256M "$RIMG"
	timeout 60 mount -t rustfs "$RIMG" "$MNT" || {
		rmmod rustfs_probe
		fail "mount $label"
	}

	stamp "== $label: create/write =="
	echo "keep-a" > "$MNT/a" || fail "$label write a"
	[ "$(stat -c %o "$MNT/a")" = 4096 ] || fail "$label st_blksize"
	mkdir "$MNT/sub" || fail "$label mkdir"
	echo nested > "$MNT/sub/f" || fail "$label write nested"
	mv "$MNT/sub/f" "$MNT/sub/g" || fail "$label rename"
	[ "$(cat "$MNT/sub/g")" = nested ] || fail "$label read renamed"
	ls "$MNT" > /dev/null || fail "$label readdir"
	python3 - "$MNT/a" "$MNT/sub/g" <<-'PY' || fail "$label mmap"
		import mmap, sys
		def mapped(path):
		    with open(path, "rb") as f:
		        with mmap.mmap(f.fileno(), 0, prot=mmap.PROT_READ) as m:
		            return bytes(m[:])
		assert mapped(sys.argv[1]) == b"keep-a\n", mapped(sys.argv[1])
		assert mapped(sys.argv[2]) == b"nested\n", mapped(sys.argv[2])
	PY
	# mmap coherence: a page cached before a write must not survive it.
	printf 'coh\n' > "$MNT/coh" || fail "$label write coh"
	python3 - "$MNT/coh" <<-'PY' || fail "$label mmap coherence"
		import mmap, sys
		path = sys.argv[1]
		with open(path, "rb") as f:
		    with mmap.mmap(f.fileno(), 0, prot=mmap.PROT_READ) as m:
		        before = bytes(m[:])
		assert before == b"coh\n", before
		with open(path, "ab") as f:
		    f.write(b"appended")
		with open(path, "rb") as f:
		    plain = f.read()
		assert plain == b"coh\nappended", plain
		with open(path, "rb") as f:
		    with mmap.mmap(f.fileno(), 0, prot=mmap.PROT_READ) as m:
		        after = bytes(m[:])
		assert after == b"coh\nappended", after
	PY
	# Writable MAP_SHARED: page cache writes must reach read() and the data
	# path writes must reach mmap, in both directions, with and without an
	# explicit msync, across a ftruncate gap.
	stamp "== $label: writable mmap =="
	python3 - "$MNT/wm" <<-'PY' || fail "$label writable mmap"
		import mmap, os, sys
		path = sys.argv[1]
		with open(path, "wb") as f:
		    f.write(b"0123456789" * 100)          # 1000 bytes
		fd = os.open(path, os.O_RDWR)
		m = mmap.mmap(fd, 0, prot=mmap.PROT_READ | mmap.PROT_WRITE)
		m[100:110] = b"ABCDEFGHIJ"
		# no msync: read() must flush the dirty page first
		with open(path, "rb") as f:
		    data = f.read()
		assert data[90:120] == b"0123456789ABCDEFGHIJ0123456789", \
		    data[90:120]
		# explicit msync must also reach the data path
		m[200:210] = b"klmnopqrst"
		m.flush()
		with open(path, "rb") as f:
		    msynced = f.read()
		assert msynced[190:220] == b"0123456789klmnopqrst0123456789", \
		    msynced[190:220]
		# reverse direction: write() then mmap read
		with open(path, "r+b") as f:
		    f.seek(500)
		    f.write(b"w" * 20)
		assert m[500:520] == b"w" * 20, m[500:520]
		# explicit msync
		m[0:5] = b"sync!"
		m.flush()
		with open(path, "rb") as f:
		    assert f.read(5) == b"sync!"
		m.close()
		os.close(fd)
		# ftruncate grows the file, mmap writes into the hole and the tail
		with open(path, "r+b") as f:
		    f.truncate(8192 + 3)
		    with mmap.mmap(f.fileno(), 0,
				   prot=mmap.PROT_READ | mmap.PROT_WRITE) as m2:
		        m2[8000:8010] = b"tail-page!"
		        m2[8192:8195] = b"end"
		got = open(path, "rb").read()
		assert len(got) == 8192 + 3, len(got)
		assert got[8000:8010] == b"tail-page!", got[8000:8010]
		assert got[1000:8000] == b"\0" * 7000, "hole not zero"
		assert got[8192:8195] == b"end"
		open("/tmp/wm-expected", "wb").write(got)
	PY
	# Executables: cargo runs build scripts it just compiled, so the create
	# mode must reach the inode, and chmod must update it.
	stamp "== $label: executable mode =="
	printf '#!/bin/sh\necho exec-ok\n' > "$MNT/x" || fail "$label write x"
	chmod 755 "$MNT/x" || fail "$label chmod x"
	[ "$("$MNT/x")" = exec-ok ] || fail "$label exec x"
	python3 - "$MNT/y" <<-'PY' || fail "$label create mode"
		import os, sys
		fd = os.open(sys.argv[1], os.O_CREAT | os.O_WRONLY, 0o755)
		os.write(fd, b"#!/bin/sh\necho create-ok\n")
		os.close(fd)
	PY
	[ "$("$MNT/y")" = create-ok ] || fail "$label exec y"
	# Hard links: cargo hard-links build artifacts and falls back to
	# copying files when link() is unsupported.
	stamp "== $label: hard link =="
	printf 'linked\n' > "$MNT/l1" || fail "$label write l1"
	ln "$MNT/l1" "$MNT/l2" || fail "$label ln"
	[ "$(stat -c %h "$MNT/l1")" = 2 ] || fail "$label link count"
	[ "$(cat "$MNT/l2")" = linked ] || fail "$label link read"
	rm "$MNT/l1" || fail "$label unlink l1"
	# Symlinks: pnpm links node_modules entries to its virtual store.
	stamp "== $label: symlink =="
	printf 'target\n' > "$MNT/t1" || fail "$label write t1"
	ln -s t1 "$MNT/s1" || fail "$label symlink"
	[ "$(readlink "$MNT/s1")" = t1 ] || fail "$label readlink"
	[ "$(cat "$MNT/s1")" = target ] || fail "$label follow symlink"
	long=$(printf 'd%.0s' $(seq 1 200))
	ln -s "$long" "$MNT/s2" || fail "$label long symlink"
	[ "$(readlink "$MNT/s2")" = "$long" ] || fail "$label long readlink"
	# Drop dentries and inodes: names and inode metadata must come back from
	# the Rust namespace, not from the VFS cache.
	stamp "== $label: drop caches =="
	echo 3 > /proc/sys/vm/drop_caches || fail "$label drop caches"
	[ "$(cat "$MNT/a")" = "keep-a" ] || fail "$label a after drop"
	[ "$(cat "$MNT/sub/g")" = nested ] || fail "$label nested after drop"
	[ "$("$MNT/x")" = exec-ok ] || fail "$label exec mode after drop"
	[ "$(stat -c %h "$MNT/l2")" = 1 ] || fail "$label link count after drop"
	[ "$(cat "$MNT/l2")" = linked ] || fail "$label link after drop"
	rm "$MNT/l2" || fail "$label unlink l2"
	[ "$(readlink "$MNT/s1")" = t1 ] || fail "$label symlink after drop"
	cmp /tmp/wm-expected "$MNT/wm" || fail "$label mmap file after drop"
	rm -f /tmp/wm-expected
	stamp "== $label: big file =="
	dd if=/dev/urandom of=/tmp/rustfs-big bs=4096 count=256 status=none
	t0=$(date +%s%N)
	cp /tmp/rustfs-big "$MNT/huge" || fail "$label write huge"
	t1=$(date +%s%N)
	w=$(((t1 - t0) / 1000000))
	stamp "== $label: cp huge done (${w}ms) =="
	t0=$(date +%s%N)
	cmp /tmp/rustfs-big "$MNT/huge" || fail "$label cmp huge"
	t1=$(date +%s%N)
	r=$(((t1 - t0) / 1000000))
	stamp "== $label: cmp huge done (${r}ms) =="
	[ "$(cat "$MNT/a")" = "keep-a" ] || fail "$label cross-file isolation"
	printf '%s,%d,%d\n' "$label" "$w" "$r" >> "$CSV"
	rm -f /tmp/rustfs-big
	stamp "== $label: unlink =="
	# Concurrent creates/writes/unlinks in a shared directory.
	for c in 1 2 3 4 5 6 7 8; do
		(
			for i in $(seq 1 50); do
				printf 'c%s-%s\n' "$c" "$i" > "$MNT/par-$c-$i" || exit 1
				[ "$(cat "$MNT/par-$c-$i")" = "c$c-$i" ] || exit 1
				rm "$MNT/par-$c-$i" || exit 1
			done
		) &
	done
	wait || fail "$label concurrent"
	rm "$MNT/a" "$MNT/coh" "$MNT/huge" "$MNT/sub/g" "$MNT/x" "$MNT/y" "$MNT/t1" "$MNT/s1" "$MNT/s2" || fail "$label unlink"
	rmdir "$MNT/sub" || fail "$label rmdir"
	stamp "== $label: umount =="
	timeout 120 umount "$MNT" || fail "$label umount"
	stamp "== $label: rmmod =="
	timeout 120 rmmod rustfs_probe || fail "$label rmmod"
	rm -f "$RIMG"
}

for mode in ${MODES:-direct lru4 lru16}; do
	case $mode in
	direct) run_mode direct rustfs_mem_blocks=0 ;;
	lru4) run_mode lru4 rustfs_mem_blocks=4 ;;
	lru16) run_mode lru16 rustfs_mem_blocks=16 ;;
	*) fail "unknown mode $mode" ;;
	esac
done

# Checkpoint: mount 1 creates and saves, mount 2 restores, mount 3 sees the
# updates made after the restore.
stamp "== checkpoint: mount 1 (create) =="
CIMG=/tmp/rustfs-ckpt.img
CKBACK=/tmp/rustfs-ckpt-backing.img
rm -f "$CIMG" "$CKBACK"
truncate -s 256M "$CKBACK"
insmod "$HERE/rustfs_probe.ko" rustfs_mem_blocks=0 rustfs_checkpoint="$CIMG" || fail "checkpoint insmod"
mount -t rustfs "$CKBACK" "$MNT" || fail "checkpoint mount1"
mkdir -p "$MNT/d/e" || fail "checkpoint mkdir"
printf 'hello checkpoint\n' > "$MNT/d/e/f" || fail "checkpoint write f"
printf 'second\n' > "$MNT/g" || fail "checkpoint write g"
ln -s ../d/e/f "$MNT/s" || fail "checkpoint symlink"
ln "$MNT/g" "$MNT/g2" || fail "checkpoint link"
chmod 640 "$MNT/g" || fail "checkpoint chmod"
[ "$(cat "$MNT/s")" = "hello checkpoint" ] || fail "checkpoint pre-read"
umount "$MNT" || fail "checkpoint umount1"
[ -s "$CIMG" ] || fail "checkpoint file not written"
stamp "== checkpoint: mount 2 (restore) =="
mount -t rustfs "$CKBACK" "$MNT" || fail "checkpoint mount2"
[ "$(cat "$MNT/d/e/f")" = "hello checkpoint" ] || fail "checkpoint restored content"
[ "$(cat "$MNT/s")" = "hello checkpoint" ] || fail "checkpoint restored symlink"
[ "$(stat -c %a "$MNT/g")" = 640 ] || fail "checkpoint restored mode"
[ "$(stat -c %h "$MNT/g")" = 2 ] || fail "checkpoint restored nlink"
printf 'updated\n' >> "$MNT/d/e/f" || fail "checkpoint update"
rm "$MNT/g2" || fail "checkpoint unlink"
printf 'new\n' > "$MNT/new" || fail "checkpoint create"
umount "$MNT" || fail "checkpoint umount2"
stamp "== checkpoint: mount 3 (verify) =="
mount -t rustfs "$CKBACK" "$MNT" || fail "checkpoint mount3"
[ "$(cat "$MNT/d/e/f")" = "$(printf 'hello checkpoint\nupdated')" ] || fail "checkpoint updated content"
[ ! -e "$MNT/g2" ] || fail "checkpoint deleted entry"
[ "$(cat "$MNT/new")" = new ] || fail "checkpoint new file"
[ "$(stat -c %h "$MNT/g")" = 1 ] || fail "checkpoint nlink after unlink"
umount "$MNT" || fail "checkpoint umount3"
rmmod rustfs_probe || fail "checkpoint rmmod"
rm -f "$CIMG" "$CKBACK"

ev=$(dmesg | grep -o 'evictions=[0-9]*' | tail -1 | cut -d= -f2)
[ "${ev:-0}" -gt 0 ] || fail "no cache evictions in LRU mode"
cat "$CSV"

dmesg | grep -E "rustfs" | tee "$OUT/dmesg.txt"
grep -E 'WARNING:|BUG:|Oops|general protection|Unable to handle' "$OUT/dmesg.txt" \
	> "$OUT/kernel-errors.txt" || true
if [ -s "$OUT/kernel-errors.txt" ]; then
	echo "KERNEL ERRORS:"
	cat "$OUT/kernel-errors.txt"
	exit 1
fi
echo "RUSTFS_VFS_OK"
