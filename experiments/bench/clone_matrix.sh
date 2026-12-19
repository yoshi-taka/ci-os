#!/usr/bin/env bash
# Workspace generation comparison for instant clone.
#
# One base tree is materialized W times with each method; a parallel agent
# workload then reads and rewrites a fraction of every workspace. Timings,
# cgroup peak memory, extra disk, COW amplification and physical I/O are
# recorded per configuration.
#
# Must run as root. Usage: clone_matrix.sh [outdir]
# Env: FILES CLONES PCTS PATTERNS METHODS MEM_LIMIT RUSTFS_KO
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
OUT=${1:-$HERE/clone-matrix-results}
WORK=${WORK:-/tmp/clone-matrix-work}
MEM_LIMIT=${MEM_LIMIT:-8G}
FILES=${FILES:-"10000"}
CLONES=${CLONES:-"1 4"}
PCTS=${PCTS:-"0 10"}
PATTERNS=${PATTERNS:-"concentrated random"}
METHODS=${METHODS:-"rustfs ext4-copy erofs-overlay reflink"}
RUSTFS_KO=${RUSTFS_KO:-$ROOT/experiments/rust-freestanding/vfs_probe/rustfs_probe.ko}
EXT4_SIZE=${EXT4_SIZE:-32G}
RUSTFS_BUILD=${RUSTFS_BUILD:-vfs}

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }
mkdir -p "$OUT" "$WORK"

now() { date +%s%N; }
elapsed_ms() { echo $(( ($2 - $1) / 1000000 )); }

tree_bytes() { du -sb "$1" | cut -f1; }

prepare_src() {
	local n=$1

	if [ -n "${OSS_REPO:-}" ]; then
		# Real OSS repository instead of a generated tree.
		SRC=$WORK/oss-src
		if [ -f "$WORK/oss-src.done" ]; then
			return 0
		fi
		echo "preparing OSS repo $OSS_REPO" >&2
		rm -rf "$SRC"
		git clone --depth 1 "$OSS_REPO" "$SRC" || return 1
		git -C "$SRC" rev-parse HEAD > "$WORK/oss-src.commit"
		# Fetch dependencies once into the shared CARGO_HOME.
		( cd "$SRC" && cargo fetch -q ) || true
		touch "$WORK/oss-src.done"
		return 0
	fi
	SRC=$WORK/src-$n
	if [ -f "$WORK/src-$n.done" ]; then
		return 0
	fi
	echo "preparing $n files" >&2
	rm -rf "$SRC"
	mkdir -p "$SRC"
	python3 - "$SRC" "$n" <<'PY' || return 1
import os, random, sys
root, n = sys.argv[1], int(sys.argv[2])
rnd = random.Random(7)
made = 0
dirs = max(1, min(10000, n // 100))
# At 1M files the metadata is the point; keep the tree small so the kernel
# probe's inodes and page cache fit a 16 GiB runner.
sizes = [0, 64, 256, 1024] if n >= 1000000 else [0, 64, 256, 1024, 4096, 8192, 16384]
for d in range(dirs):
    dp = os.path.join(root, "pkg", f"d{d:04d}")
    os.makedirs(dp, exist_ok=True)
    for i in range(100):
        if made >= n:
            break
        size = rnd.choice(sizes)
        with open(os.path.join(dp, f"f{i:04d}.bin"), "wb") as f:
            f.write((f"{d}-{i}-".encode() * 1024)[:size].ljust(size, b"x"))
        made += 1
PY
	touch "$WORK/src-$n.done"
}

DROP_CACHES=${DROP_CACHES:-1}

drop_caches() {
	[ "$DROP_CACHES" = 1 ] || return 0
	sync
	echo 3 > /proc/sys/vm/drop_caches 2> /dev/null || true
}

# One checkpoint per (file count, build mode); the last listed mode is the one
# later configurations mount. RUSTFS_BUILD may be "vfs tar dir".
prepare_rustfs() {
	local n=$1 mode

	for mode in ${RUSTFS_BUILD:-vfs}; do
		prepare_rustfs_one "$n" "$mode" || return 1
	done
}

prepare_rustfs_one() {
	local n=$1 mode=$2
	local ck=$WORK/rustfs-$n-$mode.ckpt
	local back=$WORK/rustfs-$n-$mode.back
	local tar=$WORK/src-$n.tar
	local t0 t1 t2 t3

	if [ -s "$ck" ]; then
		cp "$ck" "$WORK/rustfs-$n.ckpt"
		return 0
	fi
	echo "preparing rustfs checkpoint for $n files ($mode)" >&2
	# The preparation mount is not measured; start each mode from a clean
	# cache so the comparison is not decided by page cache warmth.
	drop_caches
	rm -f "$ck" "$back"
	truncate -s 8G "$back"
	insmod "$RUSTFS_KO" rustfs_mem_blocks=0 rustfs_checkpoint="$ck" || return 1
	mkdir -p "$WORK/prep-mnt"
	t0=$(now)
	case $mode in
	tar)
		tar -cf "$tar" -C "$SRC" . || { rmmod rustfs_probe; return 1; }
		t1=$(now)
		mount -t rustfs -o build="$tar" "$back" "$WORK/prep-mnt" || {
			rmmod rustfs_probe
			return 1
		}
		t2=$(now)
		echo "rustfs-tar,$n,$(( (t1 - t0) / 1000000 )),$(stat -c %s "$tar")" >> "$OUT/prepare.csv"
		;;
	dir)
		mount -t rustfs -o build_dir="$SRC" "$back" "$WORK/prep-mnt" || {
			rmmod rustfs_probe
			return 1
		}
		t2=$(now)
		;;
	*)
		mount -t rustfs "$back" "$WORK/prep-mnt" || { rmmod rustfs_probe; return 1; }
		t1=$(now)
		cp -a "$SRC/." "$WORK/prep-mnt/" || {
			umount "$WORK/prep-mnt"
			rmmod rustfs_probe
			return 1
		}
		t2=$(now)
		;;
	esac
	sync
	umount "$WORK/prep-mnt" || { rmmod rustfs_probe; return 1; }
	t3=$(now)
	rmmod rustfs_probe
	echo "rustfs-prepare-$mode,$n,$(( (t2 - t0) / 1000000 )),$(stat -c %s "$ck")" >> "$OUT/prepare.csv"
	echo "rustfs-save-$mode,$n,$(( (t3 - t2) / 1000000 )),$(stat -c %s "$ck")" >> "$OUT/prepare.csv"
	cp "$ck" "$WORK/rustfs-$n.ckpt"
}

prepare_erofs() {
	local n=$1

	EROFS=$WORK/erofs-$n.img
	if [ -s "$EROFS" ]; then
		return 0
	fi
	command -v mkfs.erofs > /dev/null || return 1
	echo "preparing erofs image for $n files" >&2
	drop_caches
	mkfs.erofs --quiet "$EROFS" "$SRC" || return 1
}

prepare_ext4() {
	local n=$1

	EXT4IMG=$WORK/ext4-$n.img
	if [ -s "$EXT4IMG" ]; then
		return 0
	fi
	echo "preparing ext4 image for $n files" >&2
	rm -f "$EXT4IMG"
	truncate -s "$EXT4_SIZE" "$EXT4IMG"
	mkfs.ext4 -q -F "$EXT4IMG" || return 1
}

# Probe whether the work filesystem can reflink.
reflink_ok() {
	local a=$WORK/reflink-a b=$WORK/reflink-b

	echo probe > "$a"
	rm -f "$b"
	if cp --reflink=always "$a" "$b" 2> /dev/null; then
		rm -f "$a" "$b"
		return 0
	fi
	rm -f "$a" "$b"
	return 1
}

agent_build() { # root seed
	local d=$1 seed=$2 f
	cd "$d" || return 1
	# explore
	rg -q "fn " crates > /dev/null 2>&1 || true
	# edit one source file
	f=$(find crates -name '*.rs' | LC_ALL=C sort | head -1)
	[ -n "$f" ] && printf '\n// agent %s\n' "$seed" >> "$f"
	# build
	CARGO_NET_OFFLINE=true cargo build --quiet
}

agent() { # root pct pattern seed
	if [ "${AGENT_MODE:-rewrite}" = build ]; then
		agent_build "$1" "$4"
		return
	fi
	python3 - "$1" "$2" "$3" "$4" <<'PY'
import os, random, sys
root, pct, pattern, seed = sys.argv[1], int(sys.argv[2]), sys.argv[3], int(sys.argv[4])
files = []
for dp, dn, fn in os.walk(root):
    for f in fn:
        p = os.path.join(dp, f)
        if os.path.isfile(p):
            files.append(p)
files.sort()
k = len(files) * pct // 100
if pattern == "concentrated":
    sel = files[:k]
else:
    sel = random.Random(seed).sample(files, k)
changed = 0
for p in sel:
    try:
        with open(p, "r+b") as f:
            data = f.read(4096)
            if not data:
                continue
            f.seek(0)
            f.write(bytes([seed & 0xff]) * len(data))
            changed += len(data)
    except OSError:
        pass
# touch a sample for read pressure
for p in files[:: max(1, len(files) // 100)]:
    try:
        with open(p, "rb") as f:
            f.read()
    except OSError:
        pass
print(changed)
PY
}

run_agents() { # pct pattern rd roots...
	local pct=$1 pattern=$2 rd=$3
	local seed=$4
	shift 4
	local t0 t1 i=0 root
	local -a pids=()

	t0=$(now)
	for root in "$@"; do
		agent "$root" "$pct" "$pattern" "$((seed + i))" \
			> "$rd/agent-$i.out" 2> "$rd/agent-$i.err" &
		pids+=($!)
		i=$((i + 1))
	done
	wait "${pids[@]}"
	t1=$(now)
	AGENT_MS=$(elapsed_ms "$t0" "$t1")
	CHANGED=$(cat "$rd"/agent-*.out 2> /dev/null | awk '{s += $1} END {print s + 0}')
}

priv_bytes() {
	stat -c %s "$BACK".priv.* 2> /dev/null | awk '{s += $1} END {print s + 0}'
}

io_snapshot() {
	local cg

	cg=$(awk -F: '$1 == "0" { print $3 }' /proc/self/cgroup 2> /dev/null)
	awk '{ for (i = 2; i <= NF; i++) {
		 split($i, kv, "=")
		 if (kv[1] == "rbytes") r += kv[2]
		 if (kv[1] == "wbytes") w += kv[2]
	 } } END { printf "%d %d", r, w }' \
		"/sys/fs/cgroup$cg/io.stat" 2> /dev/null || echo "0 0"
}

# ---------------- one measured configuration ----------------
if [ "${1:-}" = "--one" ]; then
	method=$2
	n=$3
	w=$4
	pct=$5
	pattern=$6
	rd=$7
	label="$method-n$n-w$w-p$pct-$pattern"
	MNT=$WORK/mnt-$method
	VICTIM=$WORK/victim-$method
	mkdir -p "$rd" "$MNT"
	: > "$rd/result.csv"
	metric() { echo "$1,$2" >> "$rd/result.csv"; }

	if [ -n "${OSS_REPO:-}" ]; then
		SRC=$WORK/oss-src
	else
		SRC=$WORK/src-$n
	fi
	CKPT=$WORK/rustfs-$n.ckpt
	BACK=$WORK/rustfs-$n.back
	EROFS=$WORK/erofs-$n.img
	EXT4IMG=$WORK/ext4-$n.img
	[ -d "$SRC" ] || { echo "missing source $SRC" >&2; exit 1; }

	rm -rf "$VICTIM"
	mkdir -p "$VICTIM"
	# A previous failed configuration may have left mounts behind (an OOM
	# kill skips the teardown).
	for d in "$MNT"/*; do
		[ -d "$d" ] && umount "$d" 2> /dev/null || true
	done
	umount "$MNT" 2> /dev/null || true
	for d in "$VICTIM"/ovl/*; do
		[ -d "$d" ] && umount "$d" 2> /dev/null || true
	done
	rmmod rustfs_probe 2> /dev/null || true
	io0=$(io_snapshot)
	setup0=$(now)
	setup1=$(now)
	gen0=$(now)
	case $method in
	rustfs)
		insmod "$RUSTFS_KO" rustfs_mem_blocks=0 rustfs_checkpoint="$CKPT" || exit 1
		setup1=$(now)
		gen0=$(now)
		for i in $(seq 1 "$w"); do
			mkdir -p "$MNT/$i"
			mount -t rustfs "$BACK" "$MNT/$i" || exit 1
		done
		;;
	ext4-copy)
		mount -o loop "$EXT4IMG" "$MNT" || exit 1
		setup1=$(now)
		gen0=$(now)
		for i in $(seq 1 "$w"); do
			mkdir -p "$MNT/ws$i"
			cp -a "$SRC/." "$MNT/ws$i/" || exit 1
		done
		;;
	erofs-overlay)
		modprobe erofs 2> /dev/null || true
		mount -t erofs -o loop "$EROFS" "$MNT" || exit 1
		mkdir -p "$VICTIM/upper" "$VICTIM/work" "$VICTIM/ovl"
		setup1=$(now)
		gen0=$(now)
		for i in $(seq 1 "$w"); do
			mkdir -p "$VICTIM/upper/$i" "$VICTIM/work/$i" "$VICTIM/ovl/$i"
			mount -t overlay overlay \
				-o "lowerdir=$MNT,upperdir=$VICTIM/upper/$i,workdir=$VICTIM/work/$i" \
				"$VICTIM/ovl/$i" || exit 1
		done
		;;
	reflink)
		reflink_ok || { metric unavailable 1; exit 2; }
		gen0=$(now)
		for i in $(seq 1 "$w"); do
			mkdir -p "$VICTIM/ws$i"
			cp -a --reflink=always "$SRC/." "$VICTIM/ws$i/" || exit 1
		done
		;;
	*)
		echo "unknown method $method" >&2
		exit 2
		;;
	esac
	gen1=$(now)

	case $method in
	rustfs) roots=$(for i in $(seq 1 "$w"); do echo "$MNT/$i"; done) ;;
	ext4-copy) roots=$(for i in $(seq 1 "$w"); do echo "$MNT/ws$i"; done) ;;
	erofs-overlay) roots=$(for i in $(seq 1 "$w"); do echo "$VICTIM/ovl/$i"; done) ;;
	reflink) roots=$(for i in $(seq 1 "$w"); do echo "$VICTIM/ws$i"; done) ;;
	esac

	case $method in
	rustfs) disk0=$(priv_bytes) ;;
	erofs-overlay) disk0=$(tree_bytes "$VICTIM/upper") ;;
	ext4-copy) disk0=$(tree_bytes "$MNT") ;;
	reflink) disk0=$(tree_bytes "$VICTIM") ;;
	esac

	run_agents "$pct" "$pattern" "$rd" 17 $roots || exit 1
	sync0=$(now)
	sync
	sync1=$(now)
	case $method in
	rustfs) disk1=$(priv_bytes) ;;
	erofs-overlay) disk1=$(tree_bytes "$VICTIM/upper") ;;
	ext4-copy) disk1=$(tree_bytes "$MNT") ;;
	reflink) disk1=$(tree_bytes "$VICTIM") ;;
	esac
	io1=$(io_snapshot)
	io_read=$(awk -v a="$io0" -v b="$io1" 'BEGIN { split(a, x, " "); split(b, y, " "); print y[1] - x[1] }')
	io_write=$(awk -v a="$io0" -v b="$io1" 'BEGIN { split(a, x, " "); split(b, y, " "); print y[2] - x[2] }')
	metric gen_ms "$(elapsed_ms "$gen0" "$gen1")"
	metric setup_ms "$(elapsed_ms "$setup0" "$setup1")"
	metric agent_ms "$AGENT_MS"
	metric sync_ms "$(elapsed_ms "$sync0" "$sync1")"
	metric changed_bytes "$CHANGED"
	metric cow_bytes "$((disk1 - disk0))"
	metric disk_bytes "$disk1"
	metric io_read_bytes "$io_read"
	metric io_write_bytes "$io_write"
	case $method in
	rustfs) image=$(stat -c %s "$CKPT") ;;
	erofs-overlay) image=$(stat -c %s "$EROFS") ;;
	*) image=0 ;;
	esac
	metric image_bytes "$image"

	td0=$(now)
	case $method in
	rustfs)
		for i in $(seq 1 "$w"); do umount "$MNT/$i" || exit 1; done
		rmmod rustfs_probe || exit 1
		;;
	ext4-copy)
		for i in $(seq 1 "$w"); do rm -rf "$MNT/ws$i"; done
		umount "$MNT" || exit 1
		;;
	erofs-overlay)
		for i in $(seq 1 "$w"); do umount "$VICTIM/ovl/$i" || exit 1; done
		rm -rf "$VICTIM/upper" "$VICTIM/work" "$VICTIM/ovl"
		umount "$MNT" || exit 1
		;;
	reflink)
		rm -rf "$VICTIM"
		;;
	esac
	td1=$(now)
	metric teardown_ms "$(elapsed_ms "$td0" "$td1")"
	exit 0
fi

# ---------------- matrix driver ----------------
{
	echo "date=$(date -u)"
	uname -a
	nproc
	free -m 2> /dev/null || true
} > "$OUT/meta.txt" 2>&1

ORDER=${ORDER:-fixed}
REPEAT=${REPEAT:-1}
SEED=${SEED:-1}

configs=()
: > "$OUT/prepare.csv"
for n in $FILES; do
	t0=$(now)
	prepare_src "$n" || exit 1
	echo "src,$n,$(( ($(now) - t0) / 1000000 )),$(tree_bytes "$SRC")" >> "$OUT/prepare.csv"
	case " $METHODS " in
	*rustfs*)
		t0=$(now)
		prepare_rustfs "$n" || exit 1
		echo "rustfs-image,$n,$(( ($(now) - t0) / 1000000 )),$(stat -c %s "$WORK/rustfs-$n.ckpt")" >> "$OUT/prepare.csv"
		;;
	esac
	case " $METHODS " in
	*erofs-overlay*)
		t0=$(now)
		prepare_erofs "$n" || exit 1
		echo "erofs-image,$n,$(( ($(now) - t0) / 1000000 )),$(stat -c %s "$WORK/erofs-$n.img")" >> "$OUT/prepare.csv"
		;;
	esac
	case " $METHODS " in
	*ext4-copy*)
		t0=$(now)
		prepare_ext4 "$n" || exit 1
		echo "ext4-image,$n,$(( ($(now) - t0) / 1000000 )),$(du -sb "$WORK/ext4-$n.img" | cut -f1)" >> "$OUT/prepare.csv"
		;;
	esac
	for m in $METHODS; do
		for w in $CLONES; do
			for pct in $PCTS; do
				for pat in $PATTERNS; do
					configs+=("$m $n $w $pct $pat")
				done
			done
		done
	done
done

for r in $(seq 1 "$REPEAT"); do
	list=("${configs[@]}")
	if [ "$ORDER" = random ]; then
		# Fisher-Yates with a reproducible seed per repetition.
		RANDOM=$((SEED + r * 7919))
		for ((i = ${#list[@]} - 1; i > 0; i--)); do
			j=$((RANDOM % (i + 1)))
			t=${list[i]}
			list[i]=${list[j]}
			list[j]=$t
		done
	fi
	for c in "${list[@]}"; do
		read -r m n w pct pat <<< "$c"
		label="$m-n$n-w$w-p$pct-$pat"
		rd="$OUT/r$r/$label"
		mkdir -p "$rd"
		echo "[$(date -u +%H:%M:%S)] r$r $label"
		bash "$ROOT/experiments/kfs/memrun.sh" "$MEM_LIMIT" "$label" \
			"$rd" -- \
			bash "$0" --one "$m" "$n" "$w" "$pct" "$pat" "$rd" \
			|| true
	done
done

{
	echo "method,files,workspaces,pct,pattern,rep,metric,value"
	for d in "$OUT"/r*/*/; do
		[ -f "$d/result.csv" ] || continue
		rd=${d%/}
		label=$(basename "$rd")
		rep=$(basename "$(dirname "$rd")")
		rep=${rep#r}
		rest=${label#*-n}
		m=${label%%-n*}
		n=${rest%%-w*}
		rest=${rest#*-w}
		w=${rest%%-p*}
		rest=${rest#*-p}
		pct=${rest%%-*}
		pat=${rest#*-}
		while IFS=, read -r k v; do
			echo "$m,$n,$w,$pct,$pat,$rep,$k,$v"
		done < "$rd/result.csv"
		if [ -f "$rd/$label.time" ]; then
			while IFS= read -r line; do
				case $line in
				peak_kb=* | oom_kill=* | exit=*)
					echo "$m,$n,$w,$pct,$pat,$rep,${line%%=*},${line#*=}"
					;;
				esac
			done < "$rd/$label.time"
		fi
		# Memory decomposition at the sampled peak (100 ms sampler).
		if [ -f "$rd/$label.series" ]; then
			awk '{ if ($2 + 0 > max) { max = $2; best = $0 } }
			     END {
				 if (!best) exit
				 n = split(best, a, " ")
				 print "peak_current_bytes", max
				 for (i = 3; i <= n; i++) {
					 split(a[i], kv, "=")
					 if (kv[1] ~ /^(anon|file|kernel|slab|file_dirty|file_writeback)$/)
						 print "peak_" kv[1] "_bytes", kv[2]
				 }
			     }' "$rd/$label.series" | while read -r k v; do
				echo "$m,$n,$w,$pct,$pat,$rep,$k,$v"
			done
		fi
	done
} > "$OUT/summary.csv"
cat "$OUT/summary.csv"
