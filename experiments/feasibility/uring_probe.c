/*
 * Raw io_uring probe (no liburing dependency).
 * Reports whether io_uring_setup works and which features the kernel exposes.
 */
#include <errno.h>
#include <linux/io_uring.h>
#include <stdio.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>

int main(void)
{
	struct io_uring_params p;
	long fd;

	memset(&p, 0, sizeof(p));
	fd = syscall(__NR_io_uring_setup, 8, &p);
	if (fd < 0) {
		fprintf(stderr, "io_uring_setup failed: %s\n", strerror(errno));
		return 1;
	}
	printf("io_uring_setup ok fd=%ld features=0x%x sq_entries=%u cq_entries=%u\n",
	       fd, p.features, p.sq_entries, p.cq_entries);
	close((int)fd);
	return 0;
}
