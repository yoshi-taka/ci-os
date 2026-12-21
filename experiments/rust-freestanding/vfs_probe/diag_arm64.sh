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
tr=/sys/kernel/tracing
if [ -d "$tr" ]; then
	mountpoint -q "$tr" || mount -t tracefs nodev "$tr" 2>/dev/null || true
	if [ -f "$tr/kprobe_events" ]; then
		echo 0 > "$tr/tracing_on" 2>/dev/null || true
		echo > "$tr/trace" 2>/dev/null || true
		echo > "$tr/kprobe_events" 2>/dev/null || true
		for spec in \
			"p:iter rustfs_write_iter" \
			"p:wp rustfs_write_prepare" \
			"r:wpr rustfs_write_prepare" \
			"p:wc rustfs_write_commit" \
			"r:wcr rustfs_write_commit" \
			"p:lock kfs_lock" \
			"p:copy kfs_stat_copy" \
			"p:back kfs_stat_backing_call"; do
			echo "$spec" >> "$tr/kprobe_events" 2>> /tmp/kprobe.err || echo "kprobe fail: $spec" >> /tmp/kprobe.err
		done
		echo 1 > "$tr/events/kprobes/enable" 2>/dev/null || true
		echo 1 > "$tr/tracing_on" 2>/dev/null || true
	fi
fi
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
	echo "kprobe_err:"
	cat /tmp/kprobe.err 2>/dev/null || true
	echo "trace_tail:"
	if [ -r "$tr/trace" ]; then
		tail -120 "$tr/trace" 2>&1 | head -240
	fi
	echo "kprobe_profile:"
	cat "$tr/kprobe_profile" 2>/dev/null || true
	echo "stack_try:"
	timeout 2 cat "/proc/$p/stack" 2>&1 || echo "stack_rc=$?"
	echo "sysrq=$(cat /proc/sys/kernel/sysrq 2>/dev/null || echo NA)"
	dmesg -c > /dev/null 2>&1 || true
	echo 1 > /proc/sys/kernel/sysrq 2>&1 || true
	echo TRIGGER_SYSRQ_T
	echo t > /proc/sysrq-trigger 2>&1 || true
	sleep 1
	dmesg -c > /tmp/dm_t 2>/dev/null || true
	echo "dm_t_lines=$(wc -l < /tmp/dm_t 2>/dev/null || echo 0)"
	grep -B2 -A80 "pid:$p " /tmp/dm_t | head -120 || true
fi
echo DIAG_DONE
exit 0
