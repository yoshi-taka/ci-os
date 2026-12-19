#!/usr/bin/env bash
# Restore a prepared cache tree with each candidate method and record the
# lifecycle costs. Must run as root.
# Usage: bash cache_restore.sh [outdir]
# Env: SRC (prepared tree), N_FILES, MEM_LIMIT (per method cgroup limit),
#      METHODS, RUSTFS_KO.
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
	t0=0
	t1=0
	: > "$rd/result.csv"
	: > "$rd/time.txt"

	now() { date +%s%N; }
	ms() { echo $(( ($2 - $1) / 1000000 )); }
	metric() { echo "$1,$2" >> "$rd/result.csv"; }
	time_cmd() { # name cmd...
		local name=$1
		shift
		/usr/bin/time -f "$name,%e,%U,%S,%M,%I,%O" -o "$rd/time.txt" -a "$@"
	}
	time_step() { # name cmd...
		local name=$1 rc
		shift
		t0=$(now)
		time_cmd "$name" "$@"
		rc=$?
		t1=$(now)
		metric "${name}_ms" "$(ms "$t0" "$t1")"
		return $rc
	}
	finish() { # sync + umount, timed
		t0=$(now)
		sync
		umount "$MNT"
		t1=$(now)
		metric umount_ms "$(ms "$t0" "$t1")"
	}
	first_file() { find "$1" -type f | head -1; }
	scan_tree() { find "$1" -type f -print0 | xargs -0 -r cat > /dev/null; }
	prepare_tree() {
		[ -d "$SRC" ] && return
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
	mount_ext4() { # <img>
		rm -f "$1"
		truncate -s 3G "$1"
		mkfs.ext4 -q -F "$1" || return 1
		t0=$(now)
		mount -o loop "$1" "$MNT" || return 1
		t1=$(now)
		metric mount_ready_ms "$(ms "$t0" "$t1")"
	}

	prepare_tree
	mkdir -p "$MNT" "$WORK"
	IMG=$WORK/img

	case $method in
	ext4-tar)
		[ -f "$WORK/cache.tar" ] || tar -cf "$WORK/cache.tar" -C "$SRC" .
		metric image_bytes "$(stat -c %s "$WORK/cache.tar")"
		mount_ext4 "$IMG" || exit 1
		time_step restore tar -xf "$WORK/cache.tar" -C "$MNT"
		time_step first_access cat "$(first_file "$MNT")"
		time_step scan bash -c "find '$MNT' -type f -print0 | xargs -0 -r cat > /dev/null"
		time_step update bash -c "f=\$(find '$MNT' -type f | head -1); echo update >> \$f; mkdir -p '$MNT/newdir'; for i in \$(seq 1 100); do echo x > '$MNT/newdir/n\$i'; done"
		finish
		rm -f "$IMG"
		;;
	ext4-zstd)
		[ -f "$WORK/cache.tar" ] || tar -cf "$WORK/cache.tar" -C "$SRC" .
		[ -f "$WORK/cache.tar.zst" ] || zstd -q -T0 -3 "$WORK/cache.tar" -o "$WORK/cache.tar.zst"
		metric image_bytes "$(stat -c %s "$WORK/cache.tar.zst")"
		mount_ext4 "$IMG" || exit 1
		time_step restore bash -c "zstd -d -c '$WORK/cache.tar.zst' | tar -xf - -C '$MNT'"
		time_step first_access cat "$(first_file "$MNT")"
		time_step scan bash -c "find '$MNT' -type f -print0 | xargs -0 -r cat > /dev/null"
		time_step update bash -c "f=\$(find '$MNT' -type f | head -1); echo update >> \$f; mkdir -p '$MNT/newdir'; for i in \$(seq 1 100); do echo x > '$MNT/newdir/n\$i'; done"
		finish
		rm -f "$IMG"
		;;
	erofs)
		command -v mkfs.erofs > /dev/null || { metric unavailable 1; exit 2; }
		if [ ! -f "$WORK/cache.erofs" ]; then
			mkfs.erofs "$WORK/cache.erofs" "$SRC" > /dev/null 2>&1 || {
				metric mkfs_failed 1
				exit 2
			}
		fi
		metric image_bytes "$(stat -c %s "$WORK/cache.erofs")"
		rm -f "$IMG"
		cp "$WORK/cache.erofs" "$IMG"
		modprobe erofs 2> /dev/null || true
		t0=$(now)
		mount -t erofs -o loop "$IMG" "$MNT" || exit 1
		t1=$(now)
		metric mount_ready_ms "$(ms "$t0" "$t1")"
		time_step first_access cat "$(first_file "$MNT")"
		time_step scan bash -c "find '$MNT' -type f -print0 | xargs -0 -r cat > /dev/null"
		finish
		;;
	erofs-overlay)
		command -v mkfs.erofs > /dev/null || { metric unavailable 1; exit 2; }
		if [ ! -f "$WORK/cache.erofs" ]; then
			mkfs.erofs "$WORK/cache.erofs" "$SRC" > /dev/null 2>&1 || {
				metric mkfs_failed 1
				exit 2
			}
		fi
		metric image_bytes "$(stat -c %s "$WORK/cache.erofs")"
		# overlay upper/work need a real filesystem (tmpfs lacks trusted xattrs)
		UP=${OVL_UPPER:-/var/tmp/cache-upper}
		rm -rf "$UP" "$WORK/ovl" "$WORK/lower"
		mkdir -p "$UP/upper" "$UP/work" "$WORK/ovl" "$WORK/lower"
		modprobe erofs 2> /dev/null || true
		mount -t erofs -o loop "$WORK/cache.erofs" "$WORK/lower" || exit 1
		t0=$(now)
		mount -t overlay overlay \
			-o "lowerdir=$WORK/lower,upperdir=$UP/upper,workdir=$UP/work" \
			"$WORK/ovl" || exit 1
		t1=$(now)
		metric mount_ready_ms "$(ms "$t0" "$t1")"
		time_step first_access cat "$(first_file "$WORK/ovl")"
		time_step scan bash -c "find '$WORK/ovl' -type f -print0 | xargs -0 -r cat > /dev/null"
		time_step update bash -c "f=\$(find '$WORK/ovl' -type f | head -1); echo update >> \$f; mkdir -p '$WORK/ovl/newdir'; for i in \$(seq 1 100); do echo x > '$WORK/ovl/newdir/n\$i'; done"
		finish
		umount "$WORK/lower"
		;;
	rustfs-checkpoint)
		CKPT=$WORK/rustfs.ckpt
		BACK=$WORK/rustfs.backing
		insmod "$RUSTFS_KO" rustfs_mem_blocks=0 rustfs_checkpoint="$CKPT" || exit 1
		if [ ! -s "$CKPT" ]; then
			p0=$(now)
			rm -f "$BACK"
			truncate -s 3G "$BACK"
			mount -t rustfs "$BACK" "$MNT" || exit 1
			tar -cf - -C "$SRC" . | tar -xf - -C "$MNT"
			sync
			umount "$MNT"
			p1=$(now)
			metric prepare_ms "$(ms "$p0" "$p1")"
			cp "$CKPT" "$CKPT.orig"
		fi
		# Every measured mount starts from the same prepared image.
		if [ -f "$CKPT.orig" ]; then cp "$CKPT.orig" "$CKPT"; fi
		metric image_bytes "$(stat -c %s "$CKPT")"
		metric backing_bytes "$(du -s --block-size=1 "$BACK" | cut -f1)"
		t0=$(now)
		mount -t rustfs "$BACK" "$MNT" || exit 1
		t1=$(now)
		metric mount_ready_ms "$(ms "$t0" "$t1")"
		time_step first_access cat "$(first_file "$MNT")"
		time_step scan bash -c "find '$MNT' -type f -print0 | xargs -0 -r cat > /dev/null"
		time_step update bash -c "f=\$(find '$MNT' -type f | head -1); echo update >> \$f; mkdir -p '$MNT/newdir'; for i in \$(seq 1 100); do echo x > '$MNT/newdir/n\$i'; done"
		finish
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
	rustc --version 2> /dev/null || true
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
				peak_kb=* | oom_kill=*) echo "$m,${line%%=*},${line#*=}" ;;
				esac
			done < "$d/$m.time"
		fi
	done
} > "$OUT/summary.csv"
echo "done $(date -u)" >> "$OUT/meta.txt"
cat "$OUT/summary.csv"
