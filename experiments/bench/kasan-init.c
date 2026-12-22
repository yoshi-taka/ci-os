// Minimal init for the KASAN VM: mount the runner root over 9p, then
// chroot into it and run the probe with the runner's own userland.
#define _GNU_SOURCE
#include <sys/mount.h>
#include <sys/stat.h>
#include <unistd.h>
#include <stdio.h>

int main(void)
{
	mkdir("/proc", 0755);
	mkdir("/sys", 0755);
	mkdir("/dev", 0755);
	mkdir("/host", 0755);
	mount("proc", "/proc", "proc", 0, NULL);
	mount("sysfs", "/sys", "sysfs", 0, NULL);
	mount("devtmpfs", "/dev", "devtmpfs", 0, NULL);
	if (mount("hostshare", "/host", "9p", 0,
		  "trans=virtio,version=9p2000.L,cache=none")) {
		perror("mount 9p");
		return 1;
	}
	mkdir("/host/proc", 0755);
	mkdir("/host/sys", 0755);
	mkdir("/host/dev", 0755);
	mount("proc", "/host/proc", "proc", 0, NULL);
	mount("sysfs", "/host/sys", "sysfs", 0, NULL);
	mount("devtmpfs", "/host/dev", "devtmpfs", 0, NULL);
	if (chroot("/host")) {
		perror("chroot");
		return 1;
	}
	chdir("/");
	execl("/tmp/qemu-init.sh", "/tmp/qemu-init.sh", (char *)NULL);
	perror("exec /tmp/qemu-init.sh");
	return 1;
}
