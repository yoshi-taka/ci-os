#!/usr/bin/env bash
# Probe df/statfs and unsupported-operation behavior on ext4 vs tmpdskfs.
set -uo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
OUT=${1:-feature-probe-out}
KO=${TMPDSKFS_KO:-$ROOT/experiments/rust-freestanding/vfs_probe/tmpdskfs.ko}
WORK=${WORK:-/var/tmp/feature-probe-$$}
MNT="$WORK/mnt"
BACKING="$WORK/backing.img"
mkdir -p "$OUT" "$WORK" "$MNT"
: > "$OUT/errors.log"
cleanup(){
	umount "$MNT" 2>/dev/null || true
	rmmod tmpdskfs 2>/dev/null || true
	rm -rf "$WORK" 2>/dev/null || true
}
trap cleanup EXIT

printf 'fs,feature,result,detail\n' > "$OUT/features.csv"

run_py(){
	local fs=$1 root=$2
	python3 - "$fs" "$root" >> "$OUT/features.csv" <<'PY'
import errno, hashlib, mmap, os, sys
fs, root = sys.argv[1:]
def row(feature, ok, detail=''):
    print(f'{fs},{feature},{"OK" if ok else "ERR"},"{str(detail).replace(chr(34), chr(39))[:180]}"')
def run(feature, fn):
    try:
        r = fn(); row(feature, True, r if r is not None else '')
    except OSError as e:
        row(feature, False, f'{e.errno}:{errno.errorcode.get(e.errno, "?")}:{e.strerror}')
    except Exception as e:
        row(feature, False, f'{type(e).__name__}:{e}')

p = os.path.join(root, 'data64m.bin')
def wr():
    data = bytes(range(256)) * 4096
    with open(p, 'wb') as f:
        for i in range(64): f.write(data[:1048576] if i < 64 else data)
        f.flush(); os.fsync(f.fileno())
    h1 = hashlib.sha256()
    with open(p, 'rb') as f:
        while True:
            b = f.read(1048576)
            if not b: break
            h1.update(b)
    st = os.stat(p)
    return f'size={st.st_size} blocks={st.st_blocks} blksize={st.st_blksize} sha={h1.hexdigest()[:16]}'
run('write_64m_fsync_readback', wr)

run('truncate_regrow', lambda: (lambda fd: (os.ftruncate(fd, 0), os.ftruncate(fd, 4096), os.pread(fd, 16, 0).hex()))(os.open(os.path.join(root, 'trunc.bin'), os.O_CREAT|os.O_RDWR|os.O_TRUNC, 0o644)))

def mmap_shared():
    q = os.path.join(root, 'mmap.bin')
    with open(q, 'wb') as f: f.write(b'0' * 4096)
    fd = os.open(q, os.O_RDWR)
    m = mmap.mmap(fd, 4096, mmap.MAP_SHARED, mmap.PROT_READ|mmap.PROT_WRITE)
    m[0:4] = b'abcd'; m.flush(); m.close(); os.close(fd)
    with open(q, 'rb') as f: return f.read(4).decode()
run('mmap_shared_msync', mmap_shared)

def falloc_plain():
    q = os.path.join(root, 'falloc.bin'); fd = os.open(q, os.O_CREAT|os.O_RDWR|os.O_TRUNC, 0o644)
    try: os.posix_fallocate(fd, 0, 65536); return f'size={os.fstat(fd).st_size}'
    finally: os.close(fd)
run('fallocate_alloc', falloc_plain)

def falloc_punch():
    import ctypes
    q = os.path.join(root, 'punch.bin'); fd = os.open(q, os.O_CREAT|os.O_RDWR|os.O_TRUNC, 0o644)
    try:
        os.write(fd, b'x' * 65536)
        libc = ctypes.CDLL(None, use_errno=True)
        FALLOC_FL_KEEP_SIZE = 0x01; FALLOC_FL_PUNCH_HOLE = 0x02
        r = libc.fallocate(fd, FALLOC_FL_KEEP_SIZE | FALLOC_FL_PUNCH_HOLE, 0, 4096)
        if r != 0:
            e = ctypes.get_errno(); raise OSError(e, os.strerror(e))
        return f'read0={os.pread(fd, 4, 0).hex()}'
    finally: os.close(fd)
run('fallocate_punch_hole', falloc_punch)

def odirect():
    q = os.path.join(root, 'odirect.bin');
    with open(q, 'wb') as f: f.write(b'x' * 8192)
    fd = os.open(q, os.O_RDONLY | getattr(os, 'O_DIRECT', 0))
    try:
        import ctypes
        buf = ctypes.create_string_buffer(4096)
        n = libc_read = ctypes.CDLL(None).read(fd, buf, 4096)
        return f'bytes={n}'
    finally: os.close(fd)
run('o_direct_read', odirect)

def xattr():
    q = os.path.join(root, 'xattr.bin')
    open(q, 'wb').write(b'x')
    os.setxattr(q, b'user.test', b'value')
    return os.getxattr(q, b'user.test').decode()
run('xattr_user', xattr)

def links():
    q = os.path.join(root, 'link-a'); open(q, 'wb').write(b'x')
    h = os.path.join(root, 'link-b'); os.link(q, h)
    s = os.path.join(root, 'sym-a'); os.symlink('link-a', s)
    return f'hardlinks={os.stat(q).st_nlink} symlink={os.readlink(s)}'
run('hardlink_symlink', links)

def rename_unlink():
    a = os.path.join(root, 'ren-a'); b = os.path.join(root, 'ren-b')
    open(a, 'wb').write(b'x'); os.rename(a, b); os.unlink(b); return 'ok'
run('rename_unlink', rename_unlink)

st = os.statvfs(root)
print(f'{fs},statfs,INFO,"bsize={st.f_bsize} frsize={st.f_frsize} blocks={st.f_blocks} bfree={st.f_bfree} bavail={st.f_bavail} files={st.f_files} ffree={st.f_ffree}"')
import shutil
du = shutil.disk_usage(root)
print(f'{fs},disk_usage,INFO,"total={du.total} used={du.used} free={du.free}"')
PY
}

# tmpdskfs mount
insmod "$KO" || { echo "insmod failed" >> "$OUT/errors.log"; exit 1; }
truncate -s 512M "$BACKING"
mount -t tmpdskfs "$BACKING" "$MNT" || { echo "mount failed" >> "$OUT/errors.log"; exit 1; }
run_py tmpdskfs "$MNT"
{
	echo '== tmpdskfs df'
	df -B1 --output=source,fstype,size,used,avail,pcent,target "$MNT" 2>&1 || true
	echo '== tmpdskfs statfs'
	stat -f -c 'type=%T bsize=%S blocks=%b bfree=%f bavail=%a files=%c ffree=%d' "$MNT" 2>&1 || true
	echo '== tmpdskfs backing file'
	stat -c 'size=%s blocks=%b blksize=%o' "$BACKING" 2>&1 || true
	du -B1 "$BACKING" "$MNT/data64m.bin" 2>&1 || true
	echo '== tmpdskfs backing df'
	df -B1 --output=source,fstype,size,used,avail,pcent,target "$WORK" 2>&1 || true
} > "$OUT/statfs-tmpdskfs.txt"
umount "$MNT" || true
rmmod tmpdskfs || true
rm -f "$BACKING"

# ext4 root mount
mkdir -p "$MNT"
if [ "$(findmnt -n -o FSTYPE -T "$WORK")" = ext4 ]; then
	run_py ext4 "$MNT"
	{
		echo '== ext4 df'
		df -B1 --output=source,fstype,size,used,avail,pcent,target "$MNT" 2>&1 || true
		echo '== ext4 statfs'
		stat -f -c 'type=%T bsize=%S blocks=%b bfree=%f bavail=%a files=%c ffree=%d' "$MNT" 2>&1 || true
		echo '== ext4 data64m file'
		stat -c 'size=%s blocks=%b blksize=%o' "$MNT/data64m.bin" 2>&1 || true
		du -B1 "$MNT/data64m.bin" 2>&1 || true
	} > "$OUT/statfs-ext4.txt"
fi
rm -rf "$WORK"
(
	cd "$OUT" && find features.csv statfs-tmpdskfs.txt -type f -print0 | sort -z | xargs -0 sha256sum > manifest.sha256
) || true
if [ -s "$OUT/errors.log" ]; then printf 'complete=false\n' > "$OUT/validation.txt"; echo "VALIDATION FAILED" >&2; cat "$OUT/errors.log" >&2; exit 1; fi
printf 'complete=true\n' > "$OUT/validation.txt"
echo "VALIDATION OK"
