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
			"r:iterr rustfs_write_iter" \
			"p:lock kfs_lock" \
			"r:lockr kfs_lock" \
			"p:unl kfs_unlock" \
			"r:unlr kfs_unlock" \
			"p:st kfs_stat_extent" \
			"p:copy kfs_stat_copy" \
			"p:back kfs_stat_backing_call" \
			"p:alloc kfs_chunk_alloc" \
			"p:wp rustfs_write_prepare" \
			"p:wc rustfs_write_commit"; do
			echo "$spec" >> "$tr/kprobe_events" 2>> /tmp/kprobe.err || echo "kprobe fail: $spec" >> /tmp/kprobe.err
		done
		echo 1 > "$tr/events/kprobes/enable" 2>/dev/null || true
		echo 1 > "$tr/tracing_on" 2>/dev/null || true
	fi
fi
case "$variant" in
python5)
	python3 -c 'import os; os.setsid(); open("/tmp/rf-m/f", "w").write("hello")' </dev/null > /tmp/w.out 2> /tmp/w.err &
	;;
python6)
	python3 -c 'import os; os.setsid(); open("/tmp/rf-m/f", "w").write("hello\n")' </dev/null > /tmp/w.out 2> /tmp/w.err &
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
	timeout -k 1 1 cat /sys/module/rustfs_probe/parameters/rustfs_diag_stage 2>/dev/null || echo NA
}
for i in 1 2 3; do
	sleep 1
	if [ -e "/proc/$p" ]; then
		state=$(awk '/^State:/{print $2,$3}' "/proc/$p/status" 2>/dev/null || echo gone)
		wchan=$(timeout -k 1 1 cat "/proc/$p/wchan" 2>/dev/null || echo NA)
	else
		state=gone
		wchan=NA
	fi
	echo "stage_t$i=$(stage) variant=$variant pid=$p state=$state wchan=$wchan"
done
echo "w.err:"
cat /tmp/w.err 2>/dev/null || true
echo "file_size=$(timeout -k 1 2 stat -c %s /tmp/rf-m/f 2>/dev/null || echo NA)"
if [ -e "/proc/$p" ]; then
	echo SECTION_syscall
	timeout -k 1 2 cat "/proc/$p/syscall" 2>&1 || echo "syscall_rc=$?"
	echo "status:"
	timeout -k 1 2 cat "/proc/$p/status" 2>&1 || echo "status_rc=$?"
	echo "stat:"
	timeout -k 1 2 cat "/proc/$p/stat" 2>&1 || echo "stat_rc=$?"
	echo SECTION_kprobe_err
	timeout -k 1 2 cat /tmp/kprobe.err 2>/dev/null || true
	echo SECTION_trace_tail
	if [ -r "$tr/trace" ]; then
		timeout -k 1 2 cat "$tr/trace" > /tmp/diag-trace-full.txt 2>&1 || true
		tail -200 /tmp/diag-trace-full.txt 2>/dev/null || true
	fi
	echo SECTION_kprobe_profile
	timeout -k 1 2 cat "$tr/kprobe_profile" 2>/dev/null || true
	echo SECTION_error_log
	timeout -k 1 2 cat "$tr/error_log" 2>/dev/null || true
	echo SECTION_kallsyms
	timeout -k 1 2 grep -E "rustfs_write|kfs_|rustfs_backing" /proc/kallsyms > /tmp/diag-kallsyms.txt 2>&1 || true
	cat /tmp/diag-kallsyms.txt 2>/dev/null || true
fi
echo DIAG_DONE
exit 0
