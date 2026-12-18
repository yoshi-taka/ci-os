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

{
	echo "== kernel source search =="
	uname -r
	find /usr/src /lib/modules/"$(uname -r)" -name 'filemap.c' 2>/dev/null | head
	grep -rn "mapping_needs_writeback" /usr/src/linux-headers-"$(uname -r)" 2>/dev/null | head
	ls /usr/src | head
	cp "$HERE/rustfs_probe.ko" "$OUT/" 2>/dev/null || true
} > "$OUT/kernel-source.txt" 2>&1 || true

# Temporary: disassemble kernel writeback functions from /proc/kcore.
cat > /tmp/kcore_extract.py <<-'PY'
	import struct, sys
	addr = int(sys.argv[1], 16)
	n = int(sys.argv[2], 0)
	out = sys.argv[3]
	with open('/proc/kcore', 'rb') as f:
	    hdr = f.read(64)
	    if hdr[:4] != b'\x7fELF':
	        sys.exit(1)
	    e_phoff = struct.unpack_from('<Q', hdr, 0x20)[0]
	    e_phentsize = struct.unpack_from('<H', hdr, 0x36)[0]
	    e_phnum = struct.unpack_from('<H', hdr, 0x38)[0]
	    for i in range(e_phnum):
	        f.seek(e_phoff + i * e_phentsize)
	        ph = f.read(e_phentsize)
	        if struct.unpack_from('<I', ph, 0)[0] != 1:
	            continue
	        p_offset, p_vaddr, _paddr, _filesz, p_memsz = \
	            struct.unpack_from('<QQQQQ', ph, 8)
	        if p_vaddr <= addr < p_vaddr + p_memsz:
	            f.seek(p_offset + (addr - p_vaddr))
	            open(out, 'wb').write(f.read(n))
	            sys.exit(0)
	sys.exit(1)
PY
{
	for sym in filemap_write_and_wait_range filemap_fdatawrite_range filemap_fdatawrite_wbc do_writepages; do
		a=$(awk -v s="$sym" '$3 == s { print $1; exit }' /proc/kallsyms)
		echo "== $sym @ $a"
		[ -n "$a" ] || continue
		if python3 /tmp/kcore_extract.py "0x$a" 0x400 "/tmp/$sym.bin"; then
			objdump -D -b binary -m i386:x86-64 --adjust-vma="0x$a" "/tmp/$sym.bin"
		else
			echo "kcore extract failed"
		fi
	done
	# The shared helper below filemap_fdatawrite_range (call target, no symbol).
	a=$(awk '$3 == "filemap_fdatawrite_range" { print $1; exit }' /proc/kallsyms)
	if [ -n "$a" ]; then
		h=$(python3 -c "print(hex(int('$a', 16) - 0x110))")
		echo "== helper @ $h"
		if python3 /tmp/kcore_extract.py "$h" 0x300 /tmp/helper.bin; then
			objdump -D -b binary -m i386:x86-64 --adjust-vma="$h" /tmp/helper.bin
		fi
	fi
} > "$OUT/disasm.txt" 2>&1 || true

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

	# Temporary: call tree of filemap_write_and_wait_range for a dirty
	# MAP_SHARED page, to see which gate skips a_ops->writepages.
	if [ -d /sys/kernel/tracing ]; then
		T=/sys/kernel/tracing
		echo 0 > $T/tracing_on
		echo > $T/trace
		echo function_graph > $T/current_tracer
		echo filemap_write_and_wait_range > $T/set_graph_function
		echo 1 > $T/tracing_on
	fi
	python3 - "$MNT/fg" <<-'PY' || true
		import mmap, os, sys
		p = sys.argv[1]
		with open(p, "wb") as f:
		    f.write(b"x" * 1000)
		fd = os.open(p, os.O_RDWR)
		m = mmap.mmap(fd, 0, prot=mmap.PROT_READ | mmap.PROT_WRITE)
		m[100:110] = b"y" * 10
		open(p, "rb").read()
		m.close()
		os.close(fd)
	PY
	if [ -d /sys/kernel/tracing ]; then
		T=/sys/kernel/tracing
		echo 0 > $T/tracing_on
		cat $T/trace > "$OUT/fgraph-$label.txt" 2>/dev/null || true
		echo nop > $T/current_tracer
		echo > $T/set_graph_function
	fi

	stamp "== $label: create/write =="
	echo "keep-a" > "$MNT/a" || fail "$label write a"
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
		import mmap, os, sys, time
		path = sys.argv[1]
		with open(path, "wb") as f:
		    f.write(b"0123456789" * 100)          # 1000 bytes
		fd = os.open(path, os.O_RDWR)
		m = mmap.mmap(fd, 0, prot=mmap.PROT_READ | mmap.PROT_WRITE)
		m[100:110] = b"ABCDEFGHIJ"
		# no msync: read() must flush the dirty page first
		with open(path, "rb") as f:
		    before = f.read()
		os.sync()
		time.sleep(0.5)
		with open(path, "rb") as f:
		    after = f.read()
		# explicit msync
		m.flush()
		with open(path, "rb") as f:
		    msynced = f.read()
		assert msynced[90:120] == b"0123456789ABCDEFGHIJ0123456789", \
		    ("sync", before[90:120], after[90:120], "msync", msynced[90:120])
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
	# Drop dentries and inodes: names and inode metadata must come back from
	# the Rust namespace, not from the VFS cache.
	stamp "== $label: drop caches =="
	echo 3 > /proc/sys/vm/drop_caches || fail "$label drop caches"
	[ "$(cat "$MNT/a")" = "keep-a" ] || fail "$label a after drop"
	[ "$(cat "$MNT/sub/g")" = nested ] || fail "$label nested after drop"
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
	rm "$MNT/a" "$MNT/coh" "$MNT/huge" "$MNT/sub/g" || fail "$label unlink"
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
