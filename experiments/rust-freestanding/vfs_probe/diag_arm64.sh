#!/usr/bin/env bash
set -u
dmesg -c > /dev/null 2>&1 || true
rm -rf /tmp/rf-m /tmp/rf.img /tmp/rf.img.priv.* /tmp/w.out /tmp/w.err
mkdir -p /tmp/rf-m
insmod experiments/rust-freestanding/vfs_probe/rustfs_probe.ko
truncate -s 128M /tmp/rf.img
mount -t rustfs /tmp/rf.img /tmp/rf-m
touch /tmp/rf-m/f
python3 -c 'open("/tmp/rf-m/f", "w").write("hello")' > /tmp/w.out 2> /tmp/w.err &
p=$!
stage() {
	cat /sys/module/rustfs_probe/parameters/rustfs_diag_stage 2>/dev/null || echo NA
}
for i in 1 2 3 4; do
	sleep 1
	state=$(awk '/^State:/{print $2,$3}' "/proc/$p/status" 2>/dev/null || echo gone)
	wchan=$(cat "/proc/$p/wchan" 2>/dev/null || echo NA)
	echo "stage_t$i=$(stage) pid=$p state=$state wchan=$wchan"
done
echo "w.err:"
cat /tmp/w.err 2>/dev/null || true
kill -9 "$p" 2>/dev/null || true
echo "dmesg-tail:"
dmesg | tail -20 2>/dev/null || true
echo DIAG_DONE
exit 0
