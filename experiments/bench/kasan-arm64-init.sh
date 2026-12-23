#!/bin/busybox sh
# Minimal tmpdskfs smoke test for the arm64 KASAN guest.
BB=/bin/busybox
$BB mount -t proc proc /proc
$BB mount -t sysfs sys /sys
$BB mount -t devtmpfs dev /dev 2>/dev/null
echo 8 > /proc/sys/kernel/printk

$BB insmod /tmpdskfs.ko || { echo SMOKE_FAIL_INSMOD; $BB poweroff -f; }
$BB mkdir -p /mnt
$BB dd if=/dev/zero of=/backing.img bs=1M count=64 2>/dev/null
$BB mount -t tmpdskfs /backing.img /mnt || {
	echo SMOKE_FAIL_MOUNT; $BB poweroff -f; }
echo hello > /mnt/a
[ "$($BB cat /mnt/a)" = hello ] || echo SMOKE_FAIL_READ
$BB dd if=/dev/zero of=/mnt/b bs=1M count=8 2>/dev/null
$BB dd if=/mnt/b of=/dev/null bs=1M 2>/dev/null
$BB mkdir /mnt/d
$BB ln -s a /mnt/d/l
[ "$($BB cat /mnt/d/l)" = hello ] || echo SMOKE_FAIL_LINK
$BB rm -rf /mnt/d /mnt/b /mnt/a
$BB sync
$BB umount /mnt || echo SMOKE_FAIL_UMOUNT
$BB rmmod tmpdskfs
echo SMOKE_OK
$BB poweroff -f
