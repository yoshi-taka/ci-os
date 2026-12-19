#!/usr/bin/env bash
# Restore a prepared cache tree with each candidate method and record the
# lifecycle costs. Must run as root.
# Usage: bash cache_restore.sh [outdir]
# Env: SRC (prepared tree), N_FILES, MEM_LIMIT (per method cgroup limit).
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
OUT=${1:-$HERE/cache-restore-results}
SRC=${SRC:-/tmp/cache-src}
MNT=${MNT:-/tmp/cache-mnt}
WORK=${WORK:-/tmp/cache-work}
MEM_LIMIT=${MEM_LIMIT:-4G}
N_FILES=${N_FILES:-10000}
RUSTFS_KO=${RUSTFS_KO:-$ROOT/experiments/rust-freestanding/vfs_probe/rustfs_probe.ko}

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }

# One method per invocation so memrun can charge it separately.
if [ "${1:-}" = "--one" ]; then
	method=$2
	rd=$3
	mkdir -p "$rd"
	now() { date +%s%N; }
	ms() { echo $(( ($2 - $1) / 1000000 )); }
	T=/usr/bin/time
	t0=0
	t1=0
	: > "$rd/time.txt"
	# time_cmd <name> <cmd...>: appends name,elapsed,user,sys,rss,in,out
	time_cmd() {
		local name=$1
		shift
		$T -f "$name,%e,%U,%S,%M,%I,%O" -o "$rd/time.txt" -a "$@"
	}
	scan_cmd() { # full read of every file, no path lookup shortcuts
		find "$1" -type f -print0 | xargs -0 -r cat > /dev/null
	}
	prepare_tree() {
		if [ -d "$SRC" ]; then
			return
		fi
		mkdir -p "$SRC"
		python3 - "$SRC" "$N_FILES" <<'PY'
import os, random, sys
root, n = sys.argv[1], int(sys.argv[2])
rnd = random.Random(11)
made = 0
for d in range(max(1, n // 100)):
    dp = os.path.join(root, f"pkg/d{d:04d}")
    os.makedirs(dp, exist_ok=True)
    for i in range(100):
        if made >= n:
            break
        size = rnd.choice([0, 64, 256, 1024, 4096, 16384, 65536])
        with open(os.path.join(dp, f"f{i:04d}.bin"), "wb") as f:
            f.write((f"{d}-{i}-".encode() * 512)[:size].ljust(size, b"x"))
        made += 1
PY
	}
	mount_img() { # <img> <fs type or loop>
		rm -f "$1"
		truncate -s 3G "$1"
		if [ "$2" = loop ]; then
			mkfs.ext4 -q -F "$1" && mount -o loop "$1" "$MNT"
		else
			mount -t "$2" -o loop "$1" "$MNT"
		fi
	}
	measure_writable() { # <mnt> <extract cmd...>
		local m=$1
		shift
			t0=$(now)
		time_cmd restore "$@" || return 1
		t1=$(now)
		echo "mount_ready_ms,0" >> "$rd/result.csv"
		echo "restore_ms,$((t1 - t0))" >> "$rd/result.csv"
		t0=$(now)
		time_cmd first_access cat "$m/$(cd "$m" && find . -type f | head -1)" || true
		t1=$(now)
		echo "first_access_ms,$((t1 - t0))" >> "$rd/result.csv"
		t0=$(now)
		time_cmd scan bash -c "find '$m' -type f -print0 | xargs -0 -r cat > /dev/null"
		t1=$(now)
		echo "scan_ms,$((t1 - t0))" >> "$rd/result.csv"
		t0=$(now)
		time_cmd update bash -c "echo update >> '$m/$(cd "$m" && find . -type f | head -1)'; mkdir -p '$m/newdir'; for i in \$(seq 1 100); do echo x > '$m/newdir/n\$i'; done"
		t1=$(now)
		echo "update_ms,$((t1 - t0))" >> "$rd/result.csv"
		sync
	}
	: > "$rd/result.csv"
	prepare_tree
	mkdir -p "$MNT" "$WORK"
	case $method in
	ext4-tar)
		[ -f "$WORK/cache.tar" ] || tar -cf "$WORK/cache.tar" -C "$SRC" .
		echo "image_bytes,$(stat -c %s "$WORK/cache.tar")" >> "$rd/result.csv"
		mount_img "$WORK/ext4-tar.img" loop || exit 1
		echo "mount_ready_ms,0" >> "$rd/result.csv"
		measure_writable "$MNT" tar -xf "$WORK/cache.tar" -C "$MNT"
		umount "$MNT"
		rm -f "$WORK/ext4-tar.img"
		;;
	ext4-zstd)
		[ -f "$WORK/cache.tar" ] || tar -cf "$WORK/cache.tar" -C "$SRC" .
		[ -f "$WORK/cache.tar.zst" ] || zstd -q -T0 -3 "$WORK/cache.tar" -o "$WORK/cache.tar.zst"
		echo "image_bytes,$(stat -c %s "$WORK/cache.tar.zst")" >> "$rd/result.csv"
		mount_img "$WORK/ext4-zstd.img" loop || exit 1
		echo "mount_ready_ms,0" >> "$rd/result.csv"
		measure_writable "$MNT" bash -c "zstd -d -c '$WORK/cache.tar.zst' | tar -xf - -C '$MNT'"
		umount "$MNT"
		rm -f "$WORK/ext4-zstd.img"
		;;
	erofs)
		command -v mkfs.erofs > /dev/null || { echo "unavailable" > "$rd/result.csv"; exit 2; }
		[ -f "$WORK/cache.erofs" ] || mkfs.erofs -q "$WORK/cache.erofs" "$SRC"
		echo "image_bytes,$(stat -c %s "$WORK/cache.erofs")" >> "$rd/result.csv"
		rm -f "$WORK/erofs.img"
		cp "$WORK/cache.erofs" "$WORK/erofs.img"
		modprobe erofs 2> /dev/null || true
		t0=$(now)
		mount -t erofs -o loop "$WORK/erofs.img" "$MNT" || exit 1
		t1=$(now)
		echo "mount_ready_ms,$((t1 - t0))" >> "$rd/result.csv"
		t0=$(now)
		time_cmd first_access cat "$MNT/$(cd "$MNT" && find . -type f | head -1)"
		t1=$(now)
		echo "first_access_ms,$((t1 - t0))" >> "$rd/result.csv"
		t0=$(now)
		time_cmd scan bash -c "find '$MNT' -type f -print0 | xargs -0 -r cat > /dev/null"
		t1=$(now)
		echo "scan_ms,$((t1 - t0))" >> "$rd/result.csv"
		umount "$MNT"
		rm -f "$WORK/erofs.img"
		;;
	erofs-overlay)
		command -v mkfs.erofs > /dev/null || { echo "unavailable" > "$rd/result.csv"; exit 2; }
		[ -f "$WORK/cache.erofs" ] || mkfs.erofs -q "$WORK/cache.erofs" "$SRC"
		echo "image_bytes,$(stat -c %s "$WORK/cache.erofs")" >> "$rd/result.csv"
		rm -rf "$WORK/upper" "$WORK/ovl"
		mkdir -p "$WORK/upper/work" "$WORK/ovl" "$WORK/erofs-lower"
		modprobe erofs 2> /dev/null || true
		mount -t erofs -o loop "$WORK/cache.erofs" "$WORK/erofs-lower" || exit 1
			t0=$(now)
		mount -t overlay overlay -o "lowerdir=$WORK/erofs-lower,upperdir=$WORK/upper,workdir=$WORK/upper/work" "$WORK/ovl" || exit 1
		t1=$(now)
		echo "mount_ready_ms,$((t1 - t0))" >> "$rd/result.csv"
		time_cmd scan bash -c "find '$WORK/ovl' -type f -print0 | xargs -0 -r cat > /dev/null"
		umount "$WORK/ovl"
		umount "$WORK/erofs-lower"
		;;
	rustfs-checkpoint)
		CKPT=$WORK/rustfs.ckpt
		BACK=$WORK/rustfs.backing
		insmod "$RUSTFS_KO" rustfs_mem_blocks=0 rustfs_checkpoint="$CKPT" || exit 1
		if [ ! -s "$CKPT" ]; then
			# Prepare once: populate the FS, then unmount writes the image.
			p0=0
			p1=0
			p0=$(now)
			rm -f "$BACK"
			truncate -s 3G "$BACK"
			mount -t rustfs "$BACK" "$MNT" || exit 1
			tar -cf - -C "$SRC" . | tar -xf - -C "$MNT" || true
			umount "$MNT"
			p1=$(now)
			echo "prepare_ms,$((p1 - p0))" >> "$rd/result.csv"
			cp "$CKPT" "$CKPT.orig"
		fi
		# Every measured mount starts from the same prepared image.
		cp "$CKPT.orig" "$CKPT"
			t0=$(now)
		mount -t rustfs "$BACK" "$MNT" || exit 1
		t1=$(now)
		echo "mount_ready_ms,$((t1 - t0))" >> "$rd/result.csv"
		echo "image_bytes,$(stat -c %s "$CKPT")" >> "$rd/result.csv"
		t0=$(now)
		time_cmd first_access cat "$MNT/$(cd "$MNT" && find . -type f | head -1)"
		t1=$(now)
		echo "first_access_ms,$((t1 - t0))" >> "$rd/result.csv"
		t0=$(now)
		time_cmd scan bash -c "find '$MNT' -type f -print0 | xargs -0 -r cat > /dev/null"
		t1=$(now)
		echo "scan_ms,$((t1 - t0))" >> "$rd/result.csv"
		t0=$(now)
		time_cmd update bash -c "echo update >> '$MNT/$(cd "$MNT" && find . -type f | head -1)'; mkdir -p '$MNT/newdir'; for i in \$(seq 1 100); do echo x > '$MNT/newdir/n\$i'; done"
		t1=$(now)
		echo "update_ms,$((t1 - t0))" >> "$rd/result.csv"
		umount "$MNT"
		rmmod rustfs_probe
		;;
	*)
		echo "unknown method $method" >&2
		exit 2
		;;
	esac
	exit 0
fi

mkdir -p "$OUT"
METHODS=${METHODS:-ext4-tar ext4-zstd erofs erofs-overlay rustfs-checkpoint}
{
	echo "date=$(date -u)"
	uname -a
	rustc --version 2>/dev/null || true
	echo "n_files=$N_FILES mem_limit=$MEM_LIMIT"
} > "$OUT/meta.txt" 2>&1
for m in $METHODS; do
	echo "[$(date -u +%H:%M:%S)] $m"
	bash "$ROOT/experiments/kfs/memrun.sh" "$MEM_LIMIT" "$m" "$OUT/$m" -- \
		bash "$0" --one "$m" "$OUT/$m" || true
done

{
	echo "method,metric,value"
	for d in "$OUT"/*/; do
		m=$(basename "$d")
		[ -f "$d/result.csv" ] || continue
		while IFS=, read -r k v; do
			echo "$m,$k,$v"
		done < "$d/result.csv"
		grep -v '^$' "$d/time.txt" | while IFS=, read -r k e u s rss inb outb; do
			echo "$m,${k}_elapsed_s,$e"
			echo "$m,${k}_user_s,$u"
			echo "$m,${k}_sys_s,$s"
			echo "$m,${k}_maxrss_kb,$rss"
			echo "$m,${k}_fs_in_blocks,$inb"
			echo "$m,${k}_fs_out_blocks,$outb"
		done
		if [ -f "$d/$m.time" ]; then
			while IFS= read -r line; do
				case $line in
				peak_kb=*|oom_kill=*) echo "$m,${line%%=*},${line#*=}" ;;
				esac
			done < "$d/$m.time"
		fi
	done
} > "$OUT/summary.csv"
echo "done $(date -u)" >> "$OUT/meta.txt"
cat "$OUT/summary.csv"
