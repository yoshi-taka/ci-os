#define _GNU_SOURCE
#include <assert.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

static double now(void)
{
	struct timespec ts;
	assert(!clock_gettime(CLOCK_MONOTONIC, &ts));
	return ts.tv_sec + ts.tv_nsec * 1e-9;
}

int main(int argc, char **argv)
{
	assert(argc == 3);
	size_t n = 1024 * 1024;
	unsigned char *a = malloc(n), *b = malloc(n);
	struct stat st;
	assert(a && b);
	for (size_t j = 0; j < n; j++)
		a[j] = j * 37 + (j >> 12);
	double start = now(), read_s = 0;
	for (unsigned i = 0; i < 400; i++) {
		int fd = open(argv[1], O_CREAT | O_EXCL | O_RDWR, 0600);
		assert(fd >= 0);
		a[1234] = i;
		assert(write(fd, a, n) == (ssize_t)n);
		double t = now();
		assert(pread(fd, b, n, 0) == (ssize_t)n);
		read_s += now() - t;
		assert(!memcmp(a, b, n));
		assert(!close(fd));
		assert(!unlink(argv[1]));
	}
	assert(!stat(argv[2], &st));
	printf("400x1MiB wall=%.6f read=%.6f backing_bytes=%lld\n",
	       now() - start, read_s, (long long)st.st_blocks * 512);
	/* Mixed clean, dirty and sparse, a shared mmap writer, and partial EOF. */
	int fd = open(argv[1], O_CREAT | O_EXCL | O_RDWR, 0600);
	assert(fd >= 0 && write(fd, a, 4096) == 4096 && !fsync(fd));
	memset(a + 4096, 0, n - 4096);
	memcpy(a + n - 7, "xyz", 3);
	assert(pwrite(fd, "xyz", 3, n - 7) == 3);
	unsigned char *p = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
	assert(p != MAP_FAILED);
	p[23] = a[23] = 99;
	assert(pread(fd, b, n, 0) == (ssize_t)n - 4 && !memcmp(a, b, n - 4));
	assert(!munmap(p, 4096));
	assert(!ftruncate(fd, 111) && !ftruncate(fd, n));
	memset(a + 111, 0, n - 111);
	assert(pread(fd, b, n, 0) == (ssize_t)n && !memcmp(a, b, n));
	assert(!close(fd) && !unlink(argv[1]));
	return 0;
}
