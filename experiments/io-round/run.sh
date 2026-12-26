#!/bin/bash
set -euo pipefail
export PATH=/usr/sbin:/usr/bin:/sbin:/bin
d=$PWD/experiments/io-round
o=$PWD/measurements
w=$(mktemp -d /var/tmp/io-round.XXXXXXXX)
m=$w/mnt
img=$w/backing
mkdir "$m" "$w/single"
dev=$(findmnt -no SOURCE -T "$w")
uname -a | tee "$o/host"
nproc >> "$o/host"
cat /sys/fs/cgroup/cpu.max >> "$o/host" || true
findmnt -T "$w" >> "$o/host"
lsblk >> "$o/host"
gcc -O2 -Wall "$d/hot.c" -o "$w/hot"
cleanup() {
    if mountpoint -q "$m"; then umount "$m" || return 1; fi
    if [[ -d /sys/module/tmpdskfs ]]; then rmmod tmpdskfs; fi
    if [[ -d /sys/module/rustfs_probe ]]; then rmmod rustfs_probe; fi
    rm -f "$img"
}
trap 'cleanup; dmesg | grep -Ei "Oops|WARNING:|BUG:|tmpdskfs" > "$o/kernel" || true' EXIT
start() {
    echo "start $*"
    case $1 in
        ext4) [[ $(stat -f -c%T "$m") = ext2/ext3 ]] ;;
        tmpfs) mount -t tmpfs -o size=2G tmpfs "$m" ;;
        rc3)
            truncate -s 8G "$img"
            insmod ./rc3.ko
            mount -t rustfs "$img" "$m"
            ;;
        *)
            truncate -s 8G "$img"
            insmod "./$1.ko"
            mount -t tmpdskfs ${2:+-o "$2"} "$img" "$m"
            ;;
    esac
}
if [[ -f $d/lifetime.sh ]]; then
    for mode in base read; do
        for opts in '' fsync_noop; do
            start "$mode" "$opts"
            out=$o/$mode-${opts:-normal}
            mkdir "$out"
            bash "$d/lifetime.sh" "$m" "$img" "$out" | tee "$out/log"
            cleanup
            if [[ $mode = base && -d /run/systemd/system ]]; then
                start "$mode" "$opts"
                systemd-run --wait --pipe --collect -p MemoryMax=768M -p MemorySwapMax=0 \
                    --setenv=PHASES=buffered_delete \
                    /bin/bash "$d/lifetime.sh" "$m" "$img" "$out-pressure"
                cleanup
            fi
        done
    done
fi
for rep in 1 2 3; do
    for mode in $(shuf -e base read); do
        start "$mode"
        "$w/hot" "$m/f" "$img" | tee "$o/hot-$mode-$rep"
        cleanup
    done
done
if [[ -f $d/single/run.sh ]]; then
    bash "$d/single/run.sh" "$w/single" | tee "$o/single.log"
fi
if [[ -x ./ns ]]; then
    for mode in $(shuf -e base ext4 tmpfs rc3); do
        if [[ $mode = rc3 && ! -f rc3.ko ]]; then continue; fi
        start "$mode"
        ./ns "$m" 3 512 > "$o/ns-$mode.csv"
        if [[ $mode = base ]]; then
            echo 1 > /sys/module/tmpdskfs/parameters/tmpdskfs_stats_enable
            NS_COUNTERS=1 ./ns "$m" 1 512 > "$o/diag.csv" 2>"$o/locks"
        fi
        cleanup
    done
fi
tar cf "$w/src.tar" -C experiments/rust-fs/crates/tmpdskfs-engine src
for rep in 1 2 3; do
    for mode in $(shuf -e base read ext4 tmpfs); do
        start "$mode"
        # An edit + compile workload with an actual crate and no registry traffic.
        /usr/bin/time -f '%e %U %S %M' -o "$o/compile-$mode-$rep" \
          bash -ec '
            cd "$1"
            tar xf "$2/src.tar"
            "$3" --edition=2021 --crate-name tmpdskfs_engine --crate-type=lib \
                src/lib.rs -o libengine.rlib
            ar t libengine.rlib | grep -q rmeta
            rm -rf src libengine.rlib
          ' _ "$m" "$w" "$RUST_BIN"
        cleanup
    done
done
if [[ ${SHORT_ONLY:-} = 1 ]]; then exit 0; fi
configs=(base ext4 tmpfs)
for x in rc3 adjacent batch; do
    if [[ -f $x.ko ]]; then configs+=("$x"); fi
done
for rep in 1 2 3; do
    for mode in $(shuf -e "${configs[@]}"); do
        for job in randwrite write; do
            start "$mode"
            prefix=$o/$mode-$job-$rep
            trace=
            if [[ $rep = 1 && $mode != tmpfs && -b $dev ]]; then
                (cd "$w" && exec blktrace -d "$dev" -a issue -o trace) 2>"$prefix.trace-errors" &
                trace=$!
                sleep 0.3
            fi
            fio --name=io --filename="$m/f" --rw="$job" --bs=4k --size=512M \
                --ioengine=psync --fallocate=none --randseed=42 --end_fsync=1 \
                --output-format=json --output="$prefix.json"
            if [[ -n $trace ]]; then
                kill -INT "$trace" || true
                wait "$trace" || true
                (cd "$w" && blkparse -i trace -f '%a %d %n\n') 2>>"$prefix.trace-errors" |
                  awk '$1=="D" && $2~/W/ {n++; s+=$3} END {print n+0,s*512}' > "$prefix.issues" || true
                rm -f "$w"/trace.blktrace.*
            fi
            if [[ -f $img ]]; then stat -c '%b %s' "$img" > "$prefix.blocks"; fi
            jq -e '.jobs[0] | select(.error==0) | .write.iops' "$prefix.json"
            rm "$m/f"
            cleanup
        done
    done
done
