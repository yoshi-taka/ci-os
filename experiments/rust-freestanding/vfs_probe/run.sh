#!/usr/bin/env bash
# Two data cache paths through the VFS: direct pass-through and bounded LRU.
# Must run as root (insmod/mount). Usage: sudo bash run.sh [outdir]
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
OUT="${1:-$HERE/vfs-probe-results}"
MNT="${MNT:-/tmp/rustfs-mnt}"
RIMG=/tmp/rustfs-backing.img
SECTIONS=${SECTIONS:-all}
STOP_AFTER=${STOP_AFTER:-}

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }

stop_here() {
	[ "$STOP_AFTER" = "$1" ] || return 1
	echo "STOP_AFTER=$1"
	return 0
}

section() {
	[ "$SECTIONS" = all ] && return 0
	case " $SECTIONS " in
	*" $1 "*) return 0 ;;
	esac
	return 1
}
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
timeout 600 make -j"$(nproc)" -C "$HERE" > "$OUT/build.log" 2>&1 || {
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

if section modes; then
for mode in ${MODES:-direct lru4 lru16}; do
	case $mode in
	direct) run_mode direct rustfs_mem_blocks=0 ;;
	lru4) run_mode lru4 rustfs_mem_blocks=4 ;;
	lru16) run_mode lru16 rustfs_mem_blocks=16 ;;
	*) fail "unknown mode $mode" ;;
	esac
done
fi

# Checkpoint: mount 1 creates and saves. Later mounts are clones: they see the
# saved state, may change it privately, and never write the base back.
if section checkpoint || section clone; then
stamp "== checkpoint: mount 1 (create) =="
CIMG=/tmp/rustfs-ckpt.img
CKBACK=/tmp/rustfs-ckpt-backing.img
rm -f "$CIMG" "$CKBACK"
truncate -s 256M "$CKBACK"
insmod "$HERE/rustfs_probe.ko" rustfs_mem_blocks=0 rustfs_checkpoint="$CIMG" || fail "checkpoint insmod"
# Build the image directly from a directory through a tar stream: no VFS
# inode/dentry is created per source entry.
BSRC=/tmp/rustfs-build-src
BTAR=/tmp/rustfs-build.tar
rm -rf "$BSRC" "$BTAR"
mkdir -p "$BSRC/d/e" || fail "checkpoint mkdir"
printf 'hello checkpoint\n' > "$BSRC/d/e/f" || fail "checkpoint write f"
printf 'second\n' > "$BSRC/g" || fail "checkpoint write g"
ln "$BSRC/g" "$BSRC/g2" || fail "checkpoint link"
chmod 640 "$BSRC/g" || fail "checkpoint chmod"
python3 - "$BSRC/big" "$BSRC/mm" <<'PY' || fail "checkpoint big"
import sys
with open(sys.argv[1], "wb") as f:
    f.write(bytes(range(256)) * 4096)          # 1 MiB
with open(sys.argv[2], "wb") as f:
    f.write(b"mm-base\n" + b"m" * (65536 - 8))
PY
tar -cf "$BTAR" -C "$BSRC" . || fail "checkpoint tar"
BIGSUM=$(sha256sum "$BSRC/big" | cut -d' ' -f1)
MMSUM=$(sha256sum "$BSRC/mm" | cut -d' ' -f1)
mount -t rustfs -o build="$BTAR" "$CKBACK" "$MNT" || fail "checkpoint mount1"
sync
umount "$MNT" || fail "checkpoint umount1"
rm -rf "$BSRC" "$BTAR"
if stop_here cp1; then
	rmmod rustfs_probe
	rm -f "$CIMG" "$CKBACK"
	exit 0
fi
[ -s "$CIMG" ] || fail "checkpoint file not written"
stamp "== checkpoint: mount 2 (clone, private changes) =="
CKHASH=$(sha256sum "$CIMG" | cut -d' ' -f1)
# Production restores after a fresh module load; reload so this test does not
# depend on state left behind by the writer mount.
rmmod rustfs_probe || fail "checkpoint rmmod before mount2"
insmod "$HERE/rustfs_probe.ko" rustfs_mem_blocks=0 rustfs_checkpoint="$CIMG" || fail "checkpoint insmod2"
mount -t rustfs "$CKBACK" "$MNT" || fail "checkpoint mount2"
if stop_here m2mount; then exit 0; fi
cat "$MNT/d/e/f" > /dev/null || fail "checkpoint tiny read"
if stop_here m2tiny; then exit 0; fi
sha256sum "$MNT/mm" > /dev/null || fail "checkpoint mm first"
if stop_here m2mmfirst; then exit 0; fi
stat -c %s "$MNT/big" > /dev/null || fail "checkpoint stat big"
if stop_here m2statbig; then exit 0; fi
head -c 1 "$MNT/big" > /dev/null || fail "checkpoint read big 1"
if stop_here m2head1; then exit 0; fi
head -c 4096 "$MNT/big" > /dev/null || fail "checkpoint read big 4k"
if stop_here m2read4k; then exit 0; fi
[ "$(sha256sum "$MNT/big" | cut -d' ' -f1)" = "$BIGSUM" ] || fail "checkpoint restored big"
if stop_here m2big; then exit 0; fi
[ "$(sha256sum "$MNT/mm" | cut -d' ' -f1)" = "$MMSUM" ] || fail "checkpoint restored mm"
if stop_here m2mm; then exit 0; fi
cat "$MNT/d/e/f" > /dev/null || fail "checkpoint cat f"
if stop_here m2catf; then exit 0; fi
[ "$(cat "$MNT/d/e/f")" = "hello checkpoint" ] || fail "checkpoint restored content"
if stop_here m2f; then exit 0; fi
[ "$(stat -c %a "$MNT/g")" = 640 ] || fail "checkpoint restored mode"
[ "$(stat -c %h "$MNT/g")" = 2 ] || fail "checkpoint restored nlink"
if stop_here m2read; then exit 0; fi
printf 'updated\n' >> "$MNT/d/e/f" || fail "checkpoint update"
if stop_here m2append; then exit 0; fi
rm "$MNT/g2" || fail "checkpoint unlink"
if stop_here m2unlink; then exit 0; fi
printf 'new\n' > "$MNT/new" || fail "checkpoint create"
if stop_here m2create; then exit 0; fi
[ "$(cat "$MNT/d/e/f")" = "$(printf 'hello checkpoint\nupdated')" ] || fail "checkpoint private update visible"
[ ! -e "$MNT/g2" ] || fail "checkpoint private unlink visible"
umount "$MNT" || fail "checkpoint umount2"
[ "$(sha256sum "$CIMG" | cut -d' ' -f1)" = "$CKHASH" ] || fail "checkpoint image changed by clone"
if stop_here cp2; then
	rmmod rustfs_probe
	rm -f "$CIMG" "$CKBACK"
	exit 0
fi
stamp "== checkpoint: mount 3 (verify isolation) =="
rmmod rustfs_probe || fail "checkpoint rmmod before mount3"
insmod "$HERE/rustfs_probe.ko" rustfs_mem_blocks=0 rustfs_checkpoint="$CIMG" || fail "checkpoint insmod3"
mount -t rustfs "$CKBACK" "$MNT" || fail "checkpoint mount3"
[ "$(cat "$MNT/d/e/f")" = "hello checkpoint" ] || fail "checkpoint base content changed"
[ -e "$MNT/g2" ] || fail "checkpoint base entry deleted"
[ ! -e "$MNT/new" ] || fail "checkpoint clone entry leaked"
[ "$(stat -c %h "$MNT/g")" = 2 ] || fail "checkpoint nlink changed"
umount "$MNT" || fail "checkpoint umount3"
if stop_here cp3; then
	rmmod rustfs_probe
	rm -f "$CIMG" "$CKBACK"
	exit 0
fi

# ---- simultaneous clone mounts on one base image ----
if section clone; then
CLONES=${CLONES:-4}
[ "$CLONES" -ge 4 ] || fail "CLONES must be >= 4"
CKBACKSUM=$(sha256sum "$CKBACK" | cut -d' ' -f1)
stamp "== clone: $CLONES simultaneous mounts =="
CMNT=/tmp/rustfs-clones
rm -rf "$CMNT"
mkdir -p "$CMNT"
for i in $(seq 0 $((CLONES - 1))); do
	mkdir -p "$CMNT/$i"
	mount -t rustfs "$CKBACK" "$CMNT/$i" || fail "clone mount $i"
done
# The context table is fixed: one past it must fail the mount, not crash.
if [ "$CLONES" -ge 64 ]; then
	mkdir -p "$CMNT/overflow"
	if mount -t rustfs "$CKBACK" "$CMNT/overflow" 2> /dev/null; then
		umount "$CMNT/overflow"
		fail "ctx overflow mount succeeded"
	fi
fi
priv_bytes() { stat -c %s "$CKBACK".priv.* 2>/dev/null | awk '{s += $1} END {print s + 0}'; }
[ "$(priv_bytes)" = 0 ] || fail "clone mount wrote private data"

for i in $(seq 0 $((CLONES - 1))); do
	[ "$(sha256sum "$CMNT/$i/big" | cut -d' ' -f1)" = "$BIGSUM" ] || fail "clone $i big read"
	[ "$(sha256sum "$CMNT/$i/mm" | cut -d' ' -f1)" = "$MMSUM" ] || fail "clone $i mm read"
	[ "$(cat "$CMNT/$i/d/e/f")" = "hello checkpoint" ] || fail "clone $i name read"
done

# A 4 KiB overwrite in one clone copies 4 KiB, not the 1 MiB file.
before=$(priv_bytes)
python3 - "$CMNT/0/big" <<'PY' || fail "clone partial overwrite"
import sys
with open(sys.argv[1], "r+b") as f:
    f.seek(512 * 1024)
    f.write(b"Z" * 4096)
PY
after=$(priv_bytes)
grow=$((after - before))
[ "$grow" -gt 0 ] || fail "partial overwrite wrote nothing"
[ "$grow" -le 8192 ] || fail "partial overwrite copied $grow bytes (file is 1 MiB)"
for i in $(seq 1 $((CLONES - 1))); do
	[ "$(sha256sum "$CMNT/$i/big" | cut -d' ' -f1)" = "$BIGSUM" ] || fail "clone $i saw clone 0 write"
done
python3 - "$CMNT/0/big" <<'PY' || fail "clone partial read"
import sys
with open(sys.argv[1], "rb") as f:
    data = f.read()
expect = bytes(range(256)) * 4096
expect = expect[:512 * 1024] + b"Z" * 4096 + expect[512 * 1024 + 4096:]
assert data == expect, "partial overwrite corrupted neighbours"
PY

# Per-clone namespace and data isolation.
for i in $(seq 0 $((CLONES - 1))); do
	printf 'own-%d\n' "$i" > "$CMNT/$i/own-$i" || fail "clone $i own file"
done
for i in $(seq 0 $((CLONES - 1))); do
	[ "$(cat "$CMNT/$i/own-$i")" = "own-$i" ] || fail "clone $i own read"
	for j in $(seq 0 $((CLONES - 1))); do
		[ "$i" = "$j" ] && continue
		[ ! -e "$CMNT/$j/own-$i" ] || fail "clone $i file leaked into $j"
	done
done

# clone 0: unlink, rename, writable mmap.
rm "$CMNT/0/g2" || fail "clone 0 unlink"
mv "$CMNT/0/d/e/f" "$CMNT/0/d/e/renamed" || fail "clone 0 rename"
python3 - "$CMNT/0/mm" <<'PY' || fail "clone 0 mmap write"
import mmap, os, sys
fd = os.open(sys.argv[1], os.O_RDWR)
m = mmap.mmap(fd, 0)
m[100:110] = b"MMAP0XXXXX"
m.flush()
m.close()
os.close(fd)
PY
[ ! -e "$CMNT/0/g2" ] || fail "clone 0 unlink not visible"
[ -e "$CMNT/0/d/e/renamed" ] || fail "clone 0 rename not visible"
[ ! -e "$CMNT/0/d/e/f" ] || fail "clone 0 old name still there"

# clone 1: hardlink and append.
ln "$CMNT/1/g" "$CMNT/1/g3" || fail "clone 1 hardlink"
printf 'appended-1\n' >> "$CMNT/1/d/e/f" || fail "clone 1 append"

# clone 2: truncate.
truncate -s 8 "$CMNT/2/mm" || fail "clone 2 truncate"

# Cross-checks: nothing above is visible in the other clones.
[ -e "$CMNT/1/g2" ] || fail "clone 0 unlink leaked"
[ -e "$CMNT/2/d/e/f" ] || fail "clone 0 rename leaked"
[ "$(cat "$CMNT/1/d/e/f")" = "$(printf 'hello checkpoint\nappended-1')" ] || fail "clone 1 append read"
[ "$(cat "$CMNT/2/d/e/f")" = "hello checkpoint" ] || fail "clone 1 append leaked"
[ "$(stat -c %h "$CMNT/1/g")" = 3 ] || fail "clone 1 nlink"
[ "$(stat -c %h "$CMNT/2/g")" = 2 ] || fail "clone 1 hardlink leaked"
[ "$(stat -c %s "$CMNT/2/mm")" = 8 ] || fail "clone 2 truncate read"
[ "$(stat -c %s "$CMNT/3/mm")" = 65536 ] || fail "clone 2 truncate leaked"
[ "$(sha256sum "$CMNT/3/mm" | cut -d' ' -f1)" = "$MMSUM" ] || fail "clone 3 mm changed"
[ "$(cat "$CMNT/2/d/e/f")" = "hello checkpoint" ] || fail "clone 2 base changed"

# Unmount in a mixed order; the survivors keep working.
stamp "== clone: unmount half =="
for i in $(seq 0 2 $((CLONES - 1))); do
	umount "$CMNT/$i" || fail "clone umount $i"
done
for i in $(seq 1 2 $((CLONES - 1))); do
	printf 'after-%d\n' "$i" >> "$CMNT/$i/d/e/f" || fail "clone $i after sibling unmount"
	[ "$(tail -1 "$CMNT/$i/d/e/f")" = "after-$i" ] || fail "clone $i after read"
done
for i in $(seq 1 2 $((CLONES - 1))); do
	umount "$CMNT/$i" || fail "clone umount $i (second)"
done
if compgen -G "$CKBACK.priv.*" > /dev/null; then
	fail "private backing left after unmount"
fi
[ "$(sha256sum "$CIMG" | cut -d' ' -f1)" = "$CKHASH" ] || fail "base image changed"
[ "$(sha256sum "$CKBACK" | cut -d' ' -f1)" = "$CKBACKSUM" ] || fail "base backing changed"
rm -rf "$CMNT"
fi # clone
rmmod rustfs_probe || fail "checkpoint rmmod"
rm -f "$CIMG" "$CKBACK"
fi # checkpoint

# COW allocation failure: with the private backing full, one overwrite must
# fail and the old base data must still read back unchanged.
if section cow; then
stamp "== COW failure: private backing full =="
SMALL=/tmp/rustfs-small
umount "$SMALL" 2>/dev/null || true
rm -rf "$SMALL"
mkdir -p "$SMALL"
mount -t tmpfs -o size=2m tmpfs "$SMALL" || fail "small tmpfs mount"
SMBACK=$SMALL/backing.img
SMCKPT=$SMALL/ckpt.img
insmod "$HERE/rustfs_probe.ko" rustfs_mem_blocks=0 rustfs_checkpoint="$SMCKPT" || fail "small insmod"
DSRC=/tmp/rustfs-small-src
rm -rf "$DSRC"
mkdir -p "$DSRC"
python3 - "$DSRC/keep" <<'PY' || fail "small source"
import sys
with open(sys.argv[1], "wb") as f:
    f.write(bytes(range(256)) * 256)	# 64 KiB
PY
KEEPSUM=$(sha256sum "$DSRC/keep" | cut -d' ' -f1)
mount -t rustfs -o build_dir="$DSRC" "$SMBACK" "$MNT" || fail "small mount1"
umount "$MNT" || fail "small umount1"
mount -t rustfs "$SMBACK" "$MNT" || fail "small clone mount"
[ "$(sha256sum "$MNT/keep" | cut -d' ' -f1)" = "$KEEPSUM" ] || fail "small restored keep"
# Fill the private backing (how far it gets is not the point).
dd if=/dev/zero of="$MNT/fill" bs=64k count=64 status=none 2> /dev/null || true
if python3 - "$MNT/keep" <<'PY'
import sys
with open(sys.argv[1], "r+b") as f:
    f.seek(4096)
    f.write(b"Q" * 4096)
PY
then
	fail "overwrite succeeded with a full private backing"
fi
[ "$(sha256sum "$MNT/keep" | cut -d' ' -f1)" = "$KEEPSUM" ] || fail "COW failure lost data"
umount "$MNT" || fail "small umount2"
rmmod rustfs_probe || fail "small rmmod"
umount "$SMALL" || fail "small tmpfs umount"
fi # cow

if section modes; then
ev=$(dmesg | grep -o 'evictions=[0-9]*' | tail -1 | cut -d= -f2)
[ "${ev:-0}" -gt 0 ] || fail "no cache evictions in LRU mode"
fi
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
