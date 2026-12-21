#!/usr/bin/env bash
# Lifecycle benchmark: mount / artifact export / destroy for kfs, ext4,
# tmpfs and (when TMPDSKFS_KO is set) the Rust FS.
# Must run as root (insmod/mount). Usage: sudo bash lifecycle.sh [outdir] [reps]
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
KO="$HERE/kfs.ko"
IMG="${KFS_IMG:-/tmp/kfs-life.img}"
MNT="${KFS_MNT:-/tmp/kfs-life-mnt}"
EXT4_IMG="${EXT4_IMG:-/tmp/ext4-life.img}"
TMPDSKFS_IMG="${TMPDSKFS_IMG:-/tmp/tmpdskfs-life.img}"
EXT4_MNT="${EXT4_MNT:-/tmp/ext4-life-mnt}"
TMPFS_MNT="${TMPFS_MNT:-/tmp/tmpfs-life-mnt}"
OUT="${1:-$HERE/kfs-life-results}"
REPS="${2:-5}"
N="${N:-5000}"
IMG_MB="${IMG_MB:-2048}"

# Optional: run the whole suite under a cgroup memory budget (same-budget CI).
if [ -n "${MEM_LIMIT:-}" ] && [ -z "${MEM_WRAPPED:-}" ]; then
	export MEM_WRAPPED=1
	exec bash "$HERE/memrun.sh" "$MEM_LIMIT" "life-$$" "$OUT" -- bash "$0" "$@"
fi

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }
# Ignore boot-time noise (e.g. SRSO mitigation warnings) in error checks.
dmesg -c > /dev/null 2>&1 || true
mkdir -p "$OUT" "$MNT" "$EXT4_MNT" "$TMPFS_MNT"
echo "start $(date -u) host=$(uname -m) kernel=$(uname -r) reps=$REPS n=$N img_mb=$IMG_MB" \
	> "$OUT/status.txt"
findmnt -no SOURCE,FSTYPE,OPTIONS -T "$OUT" >> "$OUT/status.txt" 2>&1 || true

now_ms() { echo $(( $(date +%s%N) / 1000000 )); }

# Representative artifact tree: N small files over 100 dirs plus 8 MiB of data.
SRC=/tmp/kfs-life-src
rm -rf "$SRC"
mkdir -p "$SRC"
per_dir=$(( N / 100 ))
[ "$per_dir" -gt 0 ] || per_dir=1
for d in $(seq 1 100); do
	mkdir -p "$SRC/d$d"
	for f in $(seq 1 "$per_dir"); do
		printf 'file %d/%d payload\n' "$d" "$f" > "$SRC/d$d/f$f"
	done
done
dd if=/dev/urandom of="$SRC/blob.bin" bs=1M count=8 status=none

CSV="$OUT/lifecycle.csv"
printf 'fs,rep,mount_ms,populate_ms,export_ms,destroy_ms,total_ms\n' > "$CSV"

record() { # fs rep t0 t1 t2 t3 t4
	echo "$1,$2,$(( $4 - $3 )),$(( $5 - $4 )),$(( $6 - $5 )),$(( $7 - $6 )),$(( $7 - $3 ))" >> "$CSV"
}

insmod "$KO" ${KFS_PARAMS:-} || { dmesg | tail -20; exit 1; }
for rep in $(seq 1 "$REPS"); do
	rm -f "$IMG"
	truncate -s "${IMG_MB}M" "$IMG"
	t0=$(now_ms)
	mount -t kfs "$IMG" "$MNT" || { dmesg | tail -20; rmmod kfs; exit 1; }
	t1=$(now_ms)
	cp -a "$SRC/." "$MNT/"
	t2=$(now_ms)
	tar -C "$MNT" -cf /dev/null .
	t3=$(now_ms)
	sync
	umount "$MNT"
	rm -f "$IMG"
	t4=$(now_ms)
	record kfs "$rep" "$t0" "$t1" "$t2" "$t3" "$t4"
done
rmmod kfs
dmesg | tail -40 > "$OUT/dmesg-kfs.txt"
dmesg | grep -E 'WARNING:|BUG:|Oops|general protection|Unable to handle' \
	> "$OUT/kernel-errors.txt" || true

for rep in $(seq 1 "$REPS"); do
	rm -f "$EXT4_IMG"
	truncate -s "${IMG_MB}M" "$EXT4_IMG"
	mkfs.ext4 -q -F "$EXT4_IMG"
	t0=$(now_ms)
	mount -o loop "$EXT4_IMG" "$EXT4_MNT" || exit 1
	t1=$(now_ms)
	cp -a "$SRC/." "$EXT4_MNT/"
	t2=$(now_ms)
	tar -C "$EXT4_MNT" -cf /dev/null .
	t3=$(now_ms)
	sync
	umount "$EXT4_MNT"
	rm -f "$EXT4_IMG"
	t4=$(now_ms)
	record ext4 "$rep" "$t0" "$t1" "$t2" "$t3" "$t4"
done

for rep in $(seq 1 "$REPS"); do
	t0=$(now_ms)
	mount -t tmpfs tmpfs "$TMPFS_MNT" || exit 1
	t1=$(now_ms)
	cp -a "$SRC/." "$TMPFS_MNT/"
	t2=$(now_ms)
	tar -C "$TMPFS_MNT" -cf /dev/null .
	t3=$(now_ms)
	sync
	umount "$TMPFS_MNT"
	t4=$(now_ms)
	record tmpfs "$rep" "$t0" "$t1" "$t2" "$t3" "$t4"
done

if [ -n "${TMPDSKFS_KO:-}" ]; then
	insmod "$TMPDSKFS_KO" ${TMPDSKFS_PARAMS:-tmpdskfs_mem_blocks=0} || exit 1
	for rep in $(seq 1 "$REPS"); do
		rm -f "$TMPDSKFS_IMG"
		truncate -s "${IMG_MB}M" "$TMPDSKFS_IMG"
		t0=$(now_ms)
		mount -t tmpdskfs "$TMPDSKFS_IMG" "$MNT" || exit 1
		t1=$(now_ms)
		cp -a "$SRC/." "$MNT/"
		t2=$(now_ms)
		tar -C "$MNT" -cf /dev/null .
		t3=$(now_ms)
		sync
		umount "$MNT"
		rm -f "$TMPDSKFS_IMG"
		t4=$(now_ms)
		record tmpdskfs "$rep" "$t0" "$t1" "$t2" "$t3" "$t4"
	done
	rmmod tmpdskfs
fi

rm -rf "$SRC"
cat "$CSV"
echo "== mean per fs (ms) =="
awk -F, 'NR > 1 {
	k[$1]++; m[$1]+=$3; p[$1]+=$4; x[$1]+=$5; d[$1]+=$6; t[$1]+=$7
}
END {
	printf "%-5s %6s %9s %11s %10s %9s %9s\n", "fs", "reps", "mount", "populate", "export", "destroy", "total"
	for (f in k)
		printf "%-5s %6d %9.1f %11.1f %10.1f %9.1f %9.1f\n",
			f, k[f], m[f]/k[f], p[f]/k[f], x[f]/k[f], d[f]/k[f], t[f]/k[f]
}' "$CSV" | tee "$OUT/summary.txt"
echo "done $(date -u)" >> "$OUT/status.txt"
[ -s "$OUT/kernel-errors.txt" ] && { echo "KERNEL ERRORS:"; cat "$OUT/kernel-errors.txt"; exit 1; }
exit 0
