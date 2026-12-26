#!/bin/bash
set -euo pipefail
dir=$(mktemp -d /var/tmp/create-round.XXXXXXXX)
mkdir measurements "$dir/m"
cleanup() {
    if mountpoint -q "$dir/m"; then umount "$dir/m"; fi
    if [[ -d /sys/module/tmpdskfs ]]; then rmmod tmpdskfs; fi
    rm -f "$dir/backing"
}
trap cleanup EXIT
for rep in 1 2 3; do
    for mode in $(shuf -e base create); do
        truncate -s 1G "$dir/backing"
        insmod "./$mode.ko"
        mount -t tmpdskfs "$dir/backing" "$dir/m"
        ./ns "$dir/m" 1 1024 1,4,16 > "measurements/$mode-$rep.csv"
        if [[ $rep = 3 ]]; then
            echo 1 > /sys/module/tmpdskfs/parameters/tmpdskfs_stats_enable
            NS_COUNTERS=1 ./ns "$dir/m" 1 512 4 > /dev/null 2>"measurements/$mode-locks"
        fi
        cleanup
    done
done
