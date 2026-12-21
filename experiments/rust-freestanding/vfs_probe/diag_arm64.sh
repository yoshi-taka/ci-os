#!/usr/bin/env bash
set -u
variant="${1:-python5}"
dmesg -c > /dev/null 2>&1 || true
rm -rf /tmp/rf-m /tmp/rf.img /tmp/rf.img.priv.* /tmp/w.out /tmp/w.err
mkdir -p /tmp/rf-m
insmod experiments/rust-freestanding/vfs_probe/rustfs_probe.ko
truncate -s 128M /tmp/rf.img
mount -t rustfs /tmp/rf.img /tmp/rf-m
touch /tmp/rf-m/f
case "$variant" in
python5)
	python3 -c 'open("/tmp/rf-m/f", "w").write("hello")' > /tmp/w.out 2> /tmp/w.err &
	;;
python6)
	python3 -c 'open("/tmp/rf-m/f", "w").write("hello\n")' > /tmp/w.out 2> /tmp/w.err &
	;;
echo6)
	sh -c 'echo hello > /tmp/rf-m/f' > /tmp/w.out 2> /tmp/w.err &
	;;
dd)
	dd if=/dev/zero of=/tmp/rf-m/f bs=65536 count=1 > /tmp/w.out 2> /tmp/w.err &
	;;
*)
	echo "unknown variant" >&2
	exit 2
	;;
esac
p=$!
stage() {
	cat /sys/module/rustfs_probe/parameters/rustfs_diag_stage 2>/dev/null || echo NA
}
for i in 1 2 3; do
	sleep 1
	if [ -e "/proc/$p" ]; then
		state=$(awk '/^State:/{print $2,$3}' "/proc/$p/status" 2>/dev/null || echo gone)
		wchan=$(cat "/proc/$p/wchan" 2>/dev/null || echo NA)
	else
		state=gone
		wchan=NA
	fi
	echo "stage_t$i=$(stage) variant=$variant pid=$p state=$state wchan=$wchan"
done
echo "w.err:"
cat /tmp/w.err 2>/dev/null || true
echo "file_size=$(stat -c %s /tmp/rf-m/f 2>/dev/null || echo NA)"
if [ -e "/proc/$p" ]; then
	echo "syscall:"
	cat "/proc/$p/syscall" 2>&1 || true
	echo "status:"
	cat "/proc/$p/status" 2>&1 || true
	echo "stat:"
	cat "/proc/$p/stat" 2>&1 || true
	echo "sysrq=$(cat /proc/sys/kernel/sysrq 2>/dev/null || echo NA)"
	dmesg -c > /dev/null 2>&1 || true
	echo 1 > /proc/sys/kernel/sysrq 2>&1 || true
	echo "sysrq-after=$(cat /proc/sys/kernel/sysrq 2>/dev/null || echo NA)"
	echo TRIGGER_SYSRQ_L
	echo l > /proc/sysrq-trigger 2>&1 || true
	sleep 1
	l_rc=$?
	dmesg -c > /tmp/dm_l 2>/dev/null || true
	echo "sysrq_l_rc=$l_rc dm_l_lines=$(wc -l < /tmp/dm_l 2>/dev/null || echo 0)"
	cat /tmp/dm_l
	echo TRIGGER_SYSRQ_T
	echo t > /proc/sysrq-trigger 2>&1 || true
	sleep 1
	dmesg -c > /tmp/dm_t 2>/dev/null || true
	echo "dm_t_lines=$(wc -l < /tmp/dm_t 2>/dev/null || echo 0)"
	grep -B5 -A80 -E "python3|rustfs" /tmp/dm_t | head -200 || true
fi
echo DIAG_DONE
exit 0
