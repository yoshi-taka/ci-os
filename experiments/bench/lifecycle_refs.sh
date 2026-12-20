#!/usr/bin/env bash
# Reference-lifetime and rollback tests for rustfs_probe:
#   open fd / dirty mmap / open dir fd across lazy umount, concurrent clone
#   operations, failed-mount rollback, and module unload with a pending
#   retired workspace.
#
# Must run as root (insmod/mount). Usage: lifecycle_refs.sh [outdir]
# Env: WORK, RUSTFS_KO, WAIT_BOUND_S
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
OUT=${1:-$HERE/lifecycle-refs}

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }
dmesg -c > /dev/null 2>&1 || true
KO=${RUSTFS_KO:-$ROOT/experiments/rust-freestanding/vfs_probe/rustfs_probe.ko}
[ -f "$KO" ] || { echo "missing module $KO" >&2; exit 2; }

mkdir -p "$OUT" || exit 2
OUT=$(cd "$OUT" && pwd)
WORK=${WORK:-/tmp/rustfs-lifecycle-refs}
WAIT_BOUND_S=${WAIT_BOUND_S:-15}
case "$WAIT_BOUND_S" in
''|*[!0-9]*) echo "WAIT_BOUND_S must be a non-negative integer" >&2; exit 2 ;;
esac

PROGRESS=$OUT/progress.txt
DMESG_FINAL=$OUT/dmesg-final.txt
KERNEL_ERR=$OUT/kernel-errors.txt
EXPECTED_LOG=$OUT/expected-mount-errors.log
: > "$PROGRESS"
: > "$EXPECTED_LOG"

now() { date +%s%N; }
stamp() {
	local m="[$(date -u +%H:%M:%S)] $*"
	echo "$m"
	echo "$m" >> "$PROGRESS"
}
fail() {
	local m="FAILED: $*"
	echo "$m" | tee -a "$PROGRESS" >&2
	exit 1
}

# ---------------- work paths ----------------
rm -rf "$WORK" || exit 1
mkdir -p "$WORK/mnt/ckpt" "$WORK/mnt/fd" "$WORK/mnt/mmap" "$WORK/mnt/conc-a" \
	"$WORK/mnt/conc-b" "$WORK/mnt/dirfd" "$WORK/mnt/fail" \
	"$WORK/mnt/valid" "$WORK/mnt/shut" || exit 1
CKPT=$WORK/checkpoint.img
BACK=$WORK/backing.img
SRC=$WORK/src
TAR=$WORK/src.tar
M_CK=$WORK/mnt/ckpt
M_FD=$WORK/mnt/fd
M_MMAP=$WORK/mnt/mmap
M_CONCA=$WORK/mnt/conc-a
M_CONCB=$WORK/mnt/conc-b
M_DIRFD=$WORK/mnt/dirfd
M_FAIL=$WORK/mnt/fail
M_VALID=$WORK/mnt/valid
M_SHUT=$WORK/mnt/shut
LP=/sys/module/rustfs_probe/parameters
BG_PIDS=()
CKPT_SHA=
LIVE_CTX_BASE=0
LIVE_CHUNKS_BASE=0

# ---------------- cleanup ----------------
cleanup() {
	local rc=$?
	local d p
	trap - EXIT INT TERM
	set +e
	dmesg > "$OUT/dmesg-at-exit.txt" 2>/dev/null || true
	for p in "${BG_PIDS[@]:-}"; do
		[ -n "$p" ] || continue
		kill "$p" 2>/dev/null || true
	done
	sleep 0.05
	for p in "${BG_PIDS[@]:-}"; do
		[ -n "$p" ] || continue
		kill -9 "$p" 2>/dev/null || true
		wait "$p" 2>/dev/null || true
	done
	for d in "$WORK"/mnt/*; do
		[ -d "$d" ] || continue
		timeout 10 umount "$d" > /dev/null 2>&1 || true
	done
	if [ -d /sys/module/rustfs_probe ]; then
		timeout 30 rmmod rustfs_probe > /dev/null 2>&1 || true
	fi
	dmesg > "$DMESG_FINAL" 2>/dev/null || true
	if [ "$rc" -eq 0 ]; then
		rm -rf "$WORK" 2>/dev/null || true
	fi
	exit "$rc"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

check_dmesg() {
	if dmesg 2>/dev/null | grep -E 'WARNING:|BUG:|Oops|general protection|Unable to handle' > "$KERNEL_ERR"; then
		cat "$KERNEL_ERR" >&2
		fail "kernel error detected in dmesg"
	fi
	: > "$KERNEL_ERR"
}

priv_files() {
	local c=0 f
	for f in "$BACK".priv.*; do
		[ -f "$f" ] || continue
		c=$((c + 1))
	done
	echo "$c"
}

priv_bytes() {
	local s=0 f sz
	for f in "$BACK".priv.*; do
		[ -f "$f" ] || continue
		sz=$(stat -c %s "$f" 2>/dev/null || echo 0)
		s=$((s + sz))
	done
	echo "$s"
}

wait_file() {
	local f=$1 lim=${2:-10} start t
	start=$(date +%s)
	while [ ! -e "$f" ]; do
		t=$(date +%s)
		if [ $((t - start)) -ge "$lim" ]; then
			fail "timed out after ${lim}s waiting for $f"
		fi
		sleep 0.02
	done
}

wait_pid() {
	local pid=$1 lim=${2:-15} start t rc=0
	start=$(date +%s)
	while kill -0 "$pid" 2>/dev/null; do
		t=$(date +%s)
		if [ $((t - start)) -ge "$lim" ]; then
			kill -9 "$pid" 2>/dev/null || true
			wait "$pid" 2>/dev/null || true
			fail "process $pid did not exit within ${lim}s"
		fi
		sleep 0.02
	done
	wait "$pid" || rc=$?
	[ "$rc" = 0 ] || fail "background process $pid failed (rc=$rc)"
}

wait_release() {
	local deadline_ns i p t
	deadline_ns=$(( $(now) + WAIT_BOUND_S * 1000000000 ))
	i=0
	while :; do
		read -r p < "$LP/rustfs_release_pending" 2>/dev/null || p=0
		p=${p:-0}
		if [ "$p" = 0 ]; then
			return 0
		fi
		i=$((i + 1))
		if [ $((i % 100)) -eq 0 ]; then
			t=$(now)
			if [ "$t" -ge "$deadline_ns" ]; then
				fail "deferred release stuck: pending=$p after ${WAIT_BOUND_S}s"
			fi
		fi
		sleep 0.01
	done
}

wait_pending_one() {
	local deadline_ns i p t
	deadline_ns=$(( $(now) + WAIT_BOUND_S * 1000000000 ))
	i=0
	while :; do
		read -r p < "$LP/rustfs_release_pending" 2>/dev/null || p=0
		p=${p:-0}
		if [ "$p" = 1 ]; then
			return 0
		fi
		if [ "$p" -gt 1 ]; then
			fail "release_pending=$p while observing a single retired workspace"
		fi
		i=$((i + 1))
		if [ $((i % 100)) -eq 0 ]; then
			t=$(now)
			if [ "$t" -ge "$deadline_ns" ]; then
				fail "release_pending did not become 1 within ${WAIT_BOUND_S}s"
			fi
		fi
		sleep 0.01
	done
}

set_delay() {
	echo "$1" > "$LP/rustfs_release_delay_ms" || fail "set release_delay_ms=$1"
}

assert_idle() {
	local where=$1 p lc lk pf
	read -r p < "$LP/rustfs_release_pending" 2>/dev/null || p=0
	[ "${p:-0}" = 0 ] || fail "$where: release_pending=$p"
	read -r lc < "$LP/rustfs_live_ctx" 2>/dev/null || lc=0
	read -r lk < "$LP/rustfs_live_chunks" 2>/dev/null || lk=0
	[ "${lc:-0}" = "$LIVE_CTX_BASE" ] || fail "$where: live_ctx=$lc baseline=$LIVE_CTX_BASE"
	[ "${lk:-0}" = "$LIVE_CHUNKS_BASE" ] || fail "$where: live_chunks=$lk baseline=$LIVE_CHUNKS_BASE"
	pf=$(priv_files)
	[ "$pf" = 0 ] || fail "$where: $pf private backing file(s) left"
}

assert_clean() {
	local where=$1 sha
	assert_idle "$where"
	sha=$(sha256sum "$CKPT" | cut -d' ' -f1)
	[ "$sha" = "$CKPT_SHA" ] || fail "$where: checkpoint sha changed ($sha != $CKPT_SHA)"
}

load_module() {
	local ckpt=$1
	if [ -d /sys/module/rustfs_probe ]; then
		timeout 30 rmmod rustfs_probe || fail "rmmod before load"
	fi
	insmod "$KO" rustfs_mem_blocks=0 rustfs_checkpoint="$ckpt" || fail "insmod $ckpt"
	LP=/sys/module/rustfs_probe/parameters
	read -r LIVE_CTX_BASE < "$LP/rustfs_live_ctx" 2>/dev/null || LIVE_CTX_BASE=0
	read -r LIVE_CHUNKS_BASE < "$LP/rustfs_live_chunks" 2>/dev/null || LIVE_CHUNKS_BASE=0
	LIVE_CTX_BASE=${LIVE_CTX_BASE:-0}
	LIVE_CHUNKS_BASE=${LIVE_CHUNKS_BASE:-0}
	[ "$LIVE_CTX_BASE" = 0 ] || fail "live_ctx baseline=$LIVE_CTX_BASE (expected 0)"
	[ "$LIVE_CHUNKS_BASE" = 0 ] || fail "live_chunks baseline=$LIVE_CHUNKS_BASE (expected 0)"
	echo 1 > "$LP/rustfs_defer_release" || fail "set rustfs_defer_release=1"
	echo 0 > "$LP/rustfs_release_delay_ms" || fail "set rustfs_release_delay_ms=0"
	wait_release
}

unload_module() {
	timeout 30 rmmod rustfs_probe || fail "rmmod rustfs_probe"
	[ ! -d /sys/module/rustfs_probe ] || fail "module still present after rmmod"
}

# ---------------- checkpoint creation via tar ingest ----------------
create_checkpoint() {
	rm -f "$CKPT" "$BACK"
	truncate -s 256M "$BACK" || fail "truncate backing"
	mkdir -p "$SRC" || fail "mkdir src"
	stamp "creating small checkpoint (about 200 files) via tar ingest"
	timeout 300 python3 - "$SRC" <<'PY' || fail "generate source tree"
import os, random, sys
root = sys.argv[1]
rnd = random.Random(7)
sizes = [0, 64, 256, 1024]
for d in range(2):
    dp = os.path.join(root, "pkg", f"d{d:04d}")
    os.makedirs(dp, exist_ok=True)
    for i in range(100):
        size = rnd.choice(sizes)
        payload = (f"{d}-{i}-".encode() * 1024)[:size]
        with open(os.path.join(dp, f"f{i:04d}.bin"), "wb") as f:
            f.write(payload.ljust(size, b"x"))
with open(os.path.join(root, "fd.bin"), "wb") as f:
    f.write(b"fd-original\n")
with open(os.path.join(root, "mmap.bin"), "wb") as f:
    f.write(bytes(range(256)) * 32)
with open(os.path.join(root, "shared.bin"), "wb") as f:
    f.write(b"shared-base\n")
PY
	timeout 300 tar -cf "$TAR" -C "$SRC" . || fail "tar source tree"
	insmod "$KO" rustfs_mem_blocks=0 rustfs_checkpoint="$CKPT" || fail "insmod checkpoint creator"
	timeout 300 mount -t rustfs -o build="$TAR" "$BACK" "$M_CK" || fail "checkpoint build mount"
	timeout 300 umount "$M_CK" || fail "checkpoint umount/save"
	timeout 30 rmmod rustfs_probe || fail "rmmod checkpoint creator"
	[ -s "$CKPT" ] || fail "checkpoint file missing or empty"
	[ "$(stat -c %s "$CKPT")" -ge 32 ] || fail "checkpoint too small"
	CKPT_SHA=$(sha256sum "$CKPT" | cut -d' ' -f1)
	rm -rf "$SRC" "$TAR" || fail "remove src/tar"
	check_dmesg
	stamp "checkpoint ready: bytes=$(stat -c %s "$CKPT") sha=$CKPT_SHA"
}

create_checkpoint

BAD64=$WORK/corrupt64.ckpt
BAD16=$WORK/trunc16.ckpt
BADTAR=$WORK/bad-build.tar
BADBUILD_CKPT=$WORK/badbuild.ckpt
head -c 64 "$CKPT" > "$BAD64" || fail "create corrupt checkpoint"
head -c 16 "$CKPT" > "$BAD16" || fail "create truncated checkpoint"
python3 - "$BADTAR" <<'PY' || fail "create invalid build tar"
import sys
h = bytearray(512)
h[0:7] = b"badfile"
h[100:108] = b"0000644\0"
h[124:136] = b"00000002000\0"
h[156:157] = b"0"
with open(sys.argv[1], "wb") as f:
    f.write(h)
PY

# ---------------- test 1: open file fd across lazy umount ----------------
stamp "refs test 1: open file fd + lazy umount"
load_module "$CKPT"
timeout 120 mount -t rustfs "$BACK" "$M_FD" || fail "fd test mount"
FD_READY=$WORK/fd.ready
FD_GO=$WORK/fd.go
FD_DONE=$WORK/fd.done
FD_CLOSE=$WORK/fd.close
rm -f "$FD_READY" "$FD_GO" "$FD_DONE" "$FD_CLOSE"
python3 - "$M_FD/fd.bin" "$FD_READY" "$FD_GO" "$FD_DONE" "$FD_CLOSE" <<'PY' &
import os, sys, time
path, ready, go, done, close = sys.argv[1:6]
def wait(p):
    while not os.path.exists(p):
        time.sleep(0.005)
fd = os.open(path, os.O_RDWR)
os.lseek(fd, 0, os.SEEK_END)
os.write(fd, b"while-open\n")
os.lseek(fd, 0, 0)
data = os.read(fd, 4096)
assert data.startswith(b"fd-original\n") and b"while-open" in data, data
open(ready, "w").write("ok")
wait(go)
os.lseek(fd, 0, os.SEEK_END)
os.write(fd, b"after-go\n")
os.lseek(fd, 0, 0)
data = os.read(fd, 8192)
assert b"fd-original" in data and b"while-open" in data and b"after-go" in data, data
open(done, "w").write("ok")
wait(close)
os.close(fd)
PY
FD_PID=$!
BG_PIDS+=("$FD_PID")
wait_file "$FD_READY" 10
timeout 30 umount -l "$M_FD" || fail "fd test lazy umount"
sleep 0.1
read -r pending < "$LP/rustfs_release_pending" 2>/dev/null || pending=0
[ "${pending:-0}" = 0 ] || fail "fd test: pending=$pending while fd held"
[ "$(priv_files)" -ge 1 ] || fail "fd test: private backing disappeared while fd held"
: > "$FD_GO"
wait_file "$FD_DONE" 10
read -r pending < "$LP/rustfs_release_pending" 2>/dev/null || pending=0
[ "${pending:-0}" = 0 ] || fail "fd test: pending=$pending after fd I/O"
set_delay 1000
: > "$FD_CLOSE"
wait_pid "$FD_PID" 10
wait_pending_one
[ "$(priv_files)" -ge 1 ] || fail "fd test: private backing removed before Release"
wait_release
set_delay 0
assert_clean "fd test after Release"
timeout 120 mount -t rustfs "$BACK" "$M_FD" || fail "fd fresh mount"
[ "$(cat "$M_FD/fd.bin")" = "fd-original" ] || fail "fd test: base fd.bin changed"
timeout 120 umount "$M_FD" || fail "fd fresh umount"
wait_release
assert_clean "fd test fresh clone"
unload_module
check_dmesg
stamp "refs test 1 OK: pending stayed 0 while fd held, then drained after close; base intact"

# ---------------- test 2: dirty mmap + writeback across lazy umount ----------------
stamp "refs test 2: dirty mmap + msync/writeback + lazy umount"
load_module "$CKPT"
timeout 120 mount -t rustfs "$BACK" "$M_MMAP" || fail "mmap test mount"
MM_READY=$WORK/mmap.ready
MM_GO=$WORK/mmap.go
MM_DONE=$WORK/mmap.done
rm -f "$MM_READY" "$MM_GO" "$MM_DONE"
python3 - "$M_MMAP/mmap.bin" "$MM_READY" "$MM_GO" "$MM_DONE" <<'PY' &
import mmap, os, sys, time
path, ready, go, done = sys.argv[1:5]
def wait(p):
    while not os.path.exists(p):
        time.sleep(0.005)
fd = os.open(path, os.O_RDWR)
m = mmap.mmap(fd, 8192, prot=mmap.PROT_READ | mmap.PROT_WRITE)
m[0:11] = b"dirty-first"
m[4096:4103] = b"dirty-2"
assert bytes(m[0:11]) == b"dirty-first"
assert bytes(m[4096:4103]) == b"dirty-2"
open(ready, "w").write("ok")
wait(go)
assert bytes(m[0:11]) == b"dirty-first"
m[16:28] = b"after-lazy!!"
m.flush()
data = os.pread(fd, 8192, 0)
assert data[0:11] == b"dirty-first", data[:32]
assert data[16:28] == b"after-lazy!!", data[16:32]
assert data[4096:4103] == b"dirty-2", data[4096:4110]
m[32:40] = b"second!!"
m.flush()
assert os.pread(fd, 8, 32) == b"second!!"
m.close()
os.close(fd)
open(done, "w").write("ok")
PY
MM_PID=$!
BG_PIDS+=("$MM_PID")
wait_file "$MM_READY" 10
timeout 30 umount -l "$M_MMAP" || fail "mmap test lazy umount"
sleep 0.1
read -r pending < "$LP/rustfs_release_pending" 2>/dev/null || pending=0
[ "${pending:-0}" = 0 ] || fail "mmap test: pending=$pending while mapping alive"
[ "$(priv_files)" -ge 1 ] || fail "mmap test: private backing disappeared while mapping alive"
set_delay 1000
: > "$MM_GO"
wait_file "$MM_DONE" 10
wait_pid "$MM_PID" 10
wait_pending_one
[ "$(priv_files)" -ge 1 ] || fail "mmap test: private backing removed before Release"
wait_release
set_delay 0
assert_clean "mmap test after Release"
timeout 120 mount -t rustfs "$BACK" "$M_MMAP" || fail "mmap fresh mount"
python3 - "$M_MMAP/mmap.bin" <<'PY' || fail "mmap test: base mmap.bin changed"
import sys
got = open(sys.argv[1], "rb").read()
assert got == bytes(range(256)) * 32, (len(got), got[:32])
PY
timeout 120 umount "$M_MMAP" || fail "mmap fresh umount"
wait_release
assert_clean "mmap test fresh clone"
unload_module
check_dmesg
stamp "refs test 2 OK: dirty mapping and msync/writeback survived lazy umount, base unchanged"

# ---------------- test 3a: concurrent clone operations during A clear/release ----------------
stamp "refs test 3a: concurrent A clear/release while B churns"
load_module "$CKPT"
timeout 120 mount -t rustfs "$BACK" "$M_CONCA" || fail "conc A mount"
timeout 120 mount -t rustfs "$BACK" "$M_CONCB" || fail "conc B mount"
printf 'from-A\n' > "$M_CONCA/a-only" || fail "conc A write a-only"
printf 'from-B\n' > "$M_CONCB/b-only" || fail "conc B write b-only"
[ ! -e "$M_CONCB/a-only" ] || fail "conc: A file visible in B"
[ ! -e "$M_CONCA/b-only" ] || fail "conc: B file visible in A"
printf 'A-private-change\n' > "$M_CONCA/shared.bin" || fail "conc A modify shared.bin"
[ "$(cat "$M_CONCB/shared.bin")" = "shared-base" ] || fail "conc: A change visible in B"
CONC_STOP=$WORK/conc.stop
CONC_READY=$WORK/conc.ready
rm -f "$CONC_STOP" "$CONC_READY"
python3 - "$M_CONCB" "$CONC_STOP" "$CONC_READY" <<'PY' &
import os, sys, time
root, stop, ready = sys.argv[1:4]
wdir = os.path.join(root, "churn")
os.makedirs(wdir, exist_ok=True)
open(ready, "w").write("ok")
i = 0
while not os.path.exists(stop):
    p = os.path.join(wdir, f"c{i}")
    payload = f"b-{i}\n".encode()
    with open(p, "wb") as f:
        f.write(payload)
    with open(p, "rb") as f:
        assert f.read() == payload
    r = os.path.join(wdir, f"r{i}")
    os.rename(p, r)
    with open(r, "rb") as f:
        assert f.read() == payload
    q = os.path.join(root, f"top{i % 5}")
    with open(q, "wb") as f:
        f.write(payload)
    os.unlink(q)
    os.unlink(r)
    i += 1
    time.sleep(0.001)
assert i > 0
print(f"conc churn iterations={i}")
PY
CONC_PID=$!
BG_PIDS+=("$CONC_PID")
wait_file "$CONC_READY" 10
timeout 120 umount "$M_CONCA" || fail "conc A umount"
wait_release
[ "$(priv_files)" = 1 ] || fail "conc: expected only B private backing, got $(priv_files)"
kill -0 "$CONC_PID" 2>/dev/null || fail "conc: B churn exited early"
[ "$(cat "$M_CONCB/b-only")" = "from-B" ] || fail "conc: B data corrupted/lost"
[ ! -e "$M_CONCB/a-only" ] || fail "conc: A file leaked into B"
[ "$(cat "$M_CONCB/shared.bin")" = "shared-base" ] || fail "conc: B shared.bin changed"
: > "$CONC_STOP"
wait_pid "$CONC_PID" 20
[ "$(cat "$M_CONCB/b-only")" = "from-B" ] || fail "conc: B b-only changed after churn"
timeout 120 umount "$M_CONCB" || fail "conc B umount"
wait_release
assert_clean "conc after B release"
timeout 120 mount -t rustfs "$BACK" "$M_CONCA" || fail "conc fresh mount"
[ "$(cat "$M_CONCA/shared.bin")" = "shared-base" ] || fail "conc: base shared.bin changed"
[ ! -e "$M_CONCA/a-only" ] && [ ! -e "$M_CONCA/b-only" ] || fail "conc: clone files leaked to fresh base"
timeout 120 umount "$M_CONCA" || fail "conc fresh umount"
wait_release
assert_clean "conc fresh clone"
unload_module
check_dmesg
stamp "refs test 3a OK: B operations succeeded, A released cleanly, isolation held"

# ---------------- test 3b: open directory fd across lazy umount ----------------
stamp "refs test 3b: open dir fd operations across lazy umount"
load_module "$CKPT"
timeout 120 mount -t rustfs "$BACK" "$M_DIRFD" || fail "dirfd test mount"
DF_READY=$WORK/dirfd.ready
DF_GO=$WORK/dirfd.go
DF_DONE=$WORK/dirfd.done
DF_CLOSE=$WORK/dirfd.close
rm -f "$DF_READY" "$DF_GO" "$DF_DONE" "$DF_CLOSE"
python3 - "$M_DIRFD/pkg/d0000" "$DF_READY" "$DF_GO" "$DF_DONE" "$DF_CLOSE" <<'PY' &
import os, sys, time
dirpath, ready, go, done, close = sys.argv[1:6]
def wait(p):
    while not os.path.exists(p):
        time.sleep(0.005)
dfd = os.open(dirpath, os.O_RDONLY | os.O_DIRECTORY)
fd = os.open("before.bin", os.O_CREAT | os.O_RDWR, 0o600, dir_fd=dfd)
os.write(fd, b"before")
os.close(fd)
assert "f0000.bin" in os.listdir(dfd)
open(ready, "w").write("ok")
wait(go)
fd = os.open("new-via-dir.bin", os.O_CREAT | os.O_RDWR | os.O_TRUNC, 0o600, dir_fd=dfd)
os.write(fd, b"dirfd-data\n")
os.lseek(fd, 0, 0)
assert os.read(fd, 64) == b"dirfd-data\n"
os.close(fd)
os.rename("new-via-dir.bin", "renamed-via-dir.bin", src_dir_fd=dfd, dst_dir_fd=dfd)
fd = os.open("renamed-via-dir.bin", os.O_RDONLY, dir_fd=dfd)
assert os.read(fd, 64) == b"dirfd-data\n"
os.close(fd)
fd = os.open("f0000.bin", os.O_RDONLY, dir_fd=dfd)
os.read(fd, 16)
os.close(fd)
os.unlink("renamed-via-dir.bin", dir_fd=dfd)
assert "renamed-via-dir.bin" not in os.listdir(dfd)
open(done, "w").write("ok")
wait(close)
os.close(dfd)
PY
DF_PID=$!
BG_PIDS+=("$DF_PID")
wait_file "$DF_READY" 10
timeout 30 umount -l "$M_DIRFD" || fail "dirfd test lazy umount"
sleep 0.1
read -r pending < "$LP/rustfs_release_pending" 2>/dev/null || pending=0
[ "${pending:-0}" = 0 ] || fail "dirfd test: pending=$pending while dirfd held"
set_delay 1000
: > "$DF_GO"
wait_file "$DF_DONE" 10
read -r pending < "$LP/rustfs_release_pending" 2>/dev/null || pending=0
[ "${pending:-0}" = 0 ] || fail "dirfd test: pending=$pending while dirfd operations ran"
: > "$DF_CLOSE"
wait_pid "$DF_PID" 10
wait_pending_one
wait_release
set_delay 0
assert_clean "dirfd test after Release"
timeout 120 mount -t rustfs "$BACK" "$M_DIRFD" || fail "dirfd fresh mount"
[ ! -e "$M_DIRFD/pkg/d0000/new-via-dir.bin" ] || fail "dirfd: private file leaked to base"
[ ! -e "$M_DIRFD/pkg/d0000/before.bin" ] || fail "dirfd: before.bin leaked to base"
[ -f "$M_DIRFD/pkg/d0000/f0000.bin" ] || fail "dirfd: base f0000.bin missing"
timeout 120 umount "$M_DIRFD" || fail "dirfd fresh umount"
wait_release
assert_clean "dirfd fresh clone"
unload_module
check_dmesg
stamp "refs test 3b OK: dir_fd create/read/rename/unlink across lazy umount, base intact"

# ---------------- test 4: setup failure rollback ----------------
stamp "refs test 4a: corrupt checkpoint (64-byte truncation), 20 failed clone mounts"
load_module "$BAD64"
for i in $(seq 1 20); do
	if timeout 30 mount -t rustfs "$BACK" "$M_FAIL" 2>> "$EXPECTED_LOG"; then
		timeout 30 umount "$M_FAIL" 2>/dev/null || true
		fail "corrupt checkpoint mount unexpectedly succeeded (attempt $i)"
	fi
	assert_idle "corrupt checkpoint attempt $i"
done
unload_module
check_dmesg
stamp "refs test 4a OK: 20/20 corrupt-checkpoint mounts failed and rolled back"

stamp "refs test 4b: truncated checkpoint (<32 bytes), 5 failed clone mounts"
load_module "$BAD16"
for i in $(seq 1 5); do
	if timeout 30 mount -t rustfs "$BACK" "$M_FAIL" 2>> "$EXPECTED_LOG"; then
		timeout 30 umount "$M_FAIL" 2>/dev/null || true
		fail "truncated checkpoint mount unexpectedly succeeded (attempt $i)"
	fi
	assert_idle "truncated checkpoint attempt $i"
done
unload_module
check_dmesg
stamp "refs test 4b OK: 5/5 truncated-checkpoint mounts failed and rolled back"

stamp "refs test 4c: valid checkpoint loaded, 20 failed clones (missing backing), then valid clone"
load_module "$CKPT"
for i in $(seq 1 20); do
	if timeout 30 mount -t rustfs "$WORK/missing-backing.img" "$M_FAIL" 2>> "$EXPECTED_LOG"; then
		timeout 30 umount "$M_FAIL" 2>/dev/null || true
		fail "missing-backing clone mount unexpectedly succeeded (attempt $i)"
	fi
	assert_idle "missing-backing clone attempt $i"
done
assert_clean "after 20 failed clones with valid checkpoint"
timeout 120 mount -t rustfs "$BACK" "$M_VALID" || fail "valid clone after failed mounts"
[ "$(cat "$M_VALID/fd.bin")" = "fd-original" ] || fail "valid clone content after failed mounts"
timeout 120 umount "$M_VALID" || fail "valid clone umount after failed mounts"
wait_release
assert_clean "valid clone after failed mounts"
unload_module
check_dmesg
stamp "refs test 4c OK: 20/20 failed mounts rolled back; valid clone still works"

stamp "refs test 4d: invalid build tar, 5 failed mounts, then valid clone"
rm -f "$BADBUILD_CKPT"
load_module "$BADBUILD_CKPT"
for i in $(seq 1 5); do
	if timeout 60 mount -t rustfs -o build="$BADTAR" "$BACK" "$M_FAIL" 2>> "$EXPECTED_LOG"; then
		timeout 30 umount "$M_FAIL" 2>/dev/null || true
		fail "invalid build tar mount unexpectedly succeeded (attempt $i)"
	fi
	assert_idle "invalid build tar attempt $i"
done
[ ! -e "$BADBUILD_CKPT" ] || fail "failed build mount created a checkpoint file"
unload_module
check_dmesg
load_module "$CKPT"
timeout 120 mount -t rustfs "$BACK" "$M_VALID" || fail "valid clone after invalid build tar"
[ "$(cat "$M_VALID/fd.bin")" = "fd-original" ] || fail "valid clone content after invalid build tar"
timeout 120 umount "$M_VALID" || fail "valid clone umount after invalid build tar"
wait_release
assert_clean "valid clone after invalid build tar"
unload_module
check_dmesg
stamp "refs test 4d OK: 5/5 invalid-build-tar mounts failed and rolled back"

# ---------------- test 5: shutdown with pending retired workspace ----------------
stamp "refs test 5: rmmod with pending retired workspace (delay=200ms)"
load_module "$CKPT"
set_delay 200
timeout 120 mount -t rustfs "$BACK" "$M_SHUT" || fail "shutdown test mount"
printf 'shutdown-pending\n' > "$M_SHUT/shut.txt" || fail "shutdown test write"
timeout 120 umount "$M_SHUT" || fail "shutdown test umount"
read -r pending < "$LP/rustfs_release_pending" 2>/dev/null || pending=0
[ "${pending:-0}" = 1 ] || fail "shutdown test: pending=$pending right after umount (expected 1)"
[ "$(priv_files)" -ge 1 ] || fail "shutdown test: private backing removed before rmmod"
t0=$(now)
timeout 15 rmmod rustfs_probe || fail "rmmod with pending retired workspace hung/failed"
t1=$(now)
rmmod_ms=$(( (t1 - t0) / 1000000 ))
[ ! -d /sys/module/rustfs_probe ] || fail "module still loaded after rmmod"
[ "$(priv_files)" = 0 ] || fail "shutdown test: private backing left after rmmod ($(priv_files) files)"
check_dmesg
stamp "refs test 5: rmmod drained retired workspace and unloaded in ${rmmod_ms}ms"

load_module "$CKPT"
timeout 120 mount -t rustfs "$BACK" "$M_SHUT" || fail "valid clone after shutdown/reload"
[ "$(cat "$M_SHUT/fd.bin")" = "fd-original" ] || fail "valid clone content after reload"
timeout 120 umount "$M_SHUT" || fail "valid clone umount after reload"
wait_release
assert_clean "valid clone after shutdown/reload"
unload_module
check_dmesg
stamp "refs test 5 OK: reloaded module and valid clone works"

# ---------------- test 6: Release cleanup failure (-EROFS) ----------------
stamp "refs test 6: Release unlink failure on read-only backing directory"
ROFS=$WORK/mnt/rofs
M_RO=$WORK/mnt/ro
rm -rf "$ROFS"
mkdir -p "$ROFS" "$M_RO" || fail "mkdir rofs"
timeout 30 mount -t tmpfs -o size=64m tmpfs "$ROFS" || fail "mount tmpfs for release failure"
truncate -s 16M "$ROFS/backing.img" || fail "truncate rofs backing"
load_module "$CKPT"
set_delay 0
timeout 120 mount -t rustfs "$ROFS/backing.img" "$M_RO" || fail "release failure clone mount"
printf 'release-failure\n' > "$M_RO/left-behind.txt" || fail "release failure write"
read -r rel_before < "$LP/rustfs_release_total_ns" 2>/dev/null || rel_before=0
timeout 30 mount -o remount,ro "$ROFS" || fail "remount tmpfs read-only"
timeout 120 umount "$M_RO" || fail "release failure umount (Clear)"
wait_release
read -r rel_after < "$LP/rustfs_release_total_ns" 2>/dev/null || rel_after=0
[ "${rel_after:-0}" != "${rel_before:-0}" ] || fail "release failure: Release did not run"
assert_idle "release failure after Release"
left=$(compgen -G "$ROFS/backing.img.priv.*" | wc -l | tr -d ' ')
[ "${left:-0}" -ge 1 ] || fail "release failure injection did not leave a private file"
stamp "refs test 6: Release completed after unlink -EROFS; pending=0 and $left orphan private file(s) remain"
timeout 30 mount -o remount,rw "$ROFS" || fail "remount tmpfs read-write"
rm -f "$ROFS"/backing.img.priv.* || fail "remove orphan private file"
timeout 30 umount "$ROFS" || fail "umount rofs"
unload_module
check_dmesg
stamp "refs test 6 OK: cleanup failure did not hang Clear/Release or leak ctx/chunks; orphan private removed after rw remount"

check_dmesg
{
	echo "checkpoint_sha=$CKPT_SHA"
	echo "rmmod_pending_ms=$rmmod_ms"
	echo "release_failure_orphans=$left"
	echo "status=OK"
} > "$OUT/summary.txt"
echo "LIFECYCLE_REFS_OK"
exit 0
