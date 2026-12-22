// Hardlink microbenchmark: distinct sources linked into a second directory,
// then one inode linked repeatedly into one directory. Audit-only.
//
// cc -O2 -Wall -Wextra -o link_bench link_bench.c
// ./link_bench --dir DIR --n N [--label NAME]
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

static unsigned long long now_ns(void)
{
	struct timespec ts;

	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (unsigned long long)ts.tv_sec * 1000000000ull + ts.tv_nsec;
}

static void path(char *out, size_t cap, const char *dir, const char *pfx, int i)
{
	snprintf(out, cap, "%s/%s%06d", dir, pfx, i);
}

static int make_file(const char *p)
{
	unsigned char buf[64] = { 0 };
	int fd = open(p, O_CREAT | O_WRONLY | O_TRUNC, 0644);

	if (fd < 0) {
		perror(p);
		return -1;
	}
	if (write(fd, buf, sizeof(buf)) != (ssize_t)sizeof(buf)) {
		perror("write");
		close(fd);
		return -1;
	}
	if (close(fd)) {
		perror("close");
		return -1;
	}
	return 0;
}

int main(int argc, char **argv)
{
	const char *dir = NULL, *label = "fs";
	unsigned long n = 1000;
	char src[512], dst[512], p[640];
	unsigned long i, ok, fail;
	unsigned long long t0, t1;

	setvbuf(stdout, NULL, _IONBF, 0);
	for (int a = 1; a < argc; a++) {
		if (!strcmp(argv[a], "--dir") && a + 1 < argc)
			dir = argv[++a];
		else if (!strcmp(argv[a], "--n") && a + 1 < argc)
			n = strtoul(argv[++a], NULL, 10);
		else if (!strcmp(argv[a], "--label") && a + 1 < argc)
			label = argv[++a];
		else {
			fprintf(stderr, "usage: %s --dir DIR --n N [--label NAME]\n",
				argv[0]);
			return 2;
		}
	}
	if (!dir || !n) {
		fprintf(stderr, "need --dir and --n\n");
		return 2;
	}
	snprintf(src, sizeof(src), "%s/src", dir);
	snprintf(dst, sizeof(dst), "%s/dst", dir);
	if (mkdir(src, 0755) && errno != EEXIST)
		return 1;
	if (mkdir(dst, 0755) && errno != EEXIST)
		return 1;

	t0 = now_ns();
	for (i = 0; i < n; i++) {
		path(p, sizeof(p), src, "f", (int)i);
		if (make_file(p)) {
			fprintf(stderr, "create failed at %lu\n", i);
			return 1;
		}
		if (!(i & 0x3ffff))
			fprintf(stderr, "create progress %lu\n", i);
	}
	t1 = now_ns();
	printf("linkbench fs=%s mode=many n=%lu create_ns_op=%llu\n", label, n,
	       (t1 - t0) / n);

	t0 = now_ns();
	for (i = 0, ok = 0, fail = 0; i < n; i++) {
		char s[640];

		path(p, sizeof(p), dst, "l", (int)i);
		path(s, sizeof(s), src, "f", (int)i);
		if (link(s, p) == 0)
			ok++;
		else
			fail++;
	}
	t1 = now_ns();
	printf("linkbench fs=%s mode=many n=%lu link_ns_op=%llu ok=%lu fail=%lu\n",
	       label, n, (t1 - t0) / n, ok, fail);
	if (fail)
		return 1;

	t0 = now_ns();
	for (i = 0; i < n; i++) {
		struct stat st;

		path(p, sizeof(p), dst, "l", (int)i);
		if (stat(p, &st))
			return 1;
	}
	t1 = now_ns();
	printf("linkbench fs=%s mode=many n=%lu stat_ns_op=%llu\n", label, n,
	       (t1 - t0) / n);

	t0 = now_ns();
	for (i = 0; i < n; i++) {
		path(p, sizeof(p), dst, "l", (int)i);
		if (unlink(p))
			return 1;
	}
	t1 = now_ns();
	printf("linkbench fs=%s mode=many n=%lu unlink_ns_op=%llu\n", label, n,
	       (t1 - t0) / n);

	/* One inode, n links, one directory: table growth + nlink churn. */
	path(p, sizeof(p), src, "one", 0);
	if (make_file(p))
		return 1;
	t0 = now_ns();
	{
		int first_errno = 0;

		for (i = 0, ok = 0, fail = 0; i < n; i++) {
			char d[640];

			path(d, sizeof(d), dst, "r", (int)i);
			if (link(p, d) == 0) {
				ok++;
			} else {
				if (!fail)
					first_errno = errno;
				fail++;
			}
		}
		t1 = now_ns();
		printf("linkbench fs=%s mode=same n=%lu link_ns_op=%llu ok=%lu fail=%lu first_errno=%d\n",
		       label, n, (t1 - t0) / n, ok, fail, first_errno);
	}
	if (!fail) {
		struct stat st;

		if (stat(p, &st) || st.st_nlink != (nlink_t)n + 1) {
			fprintf(stderr, "nlink=%lu expected %lu\n",
				(unsigned long)st.st_nlink, n + 1);
			return 1;
		}
	}
	t0 = now_ns();
	for (i = 0; i < n; i++) {
		path(p, sizeof(p), dst, "r", (int)i);
		if (unlink(p))
			return 1;
	}
	t1 = now_ns();
	printf("linkbench fs=%s mode=same n=%lu unlink_ns_op=%llu\n", label, n,
	       (t1 - t0) / n);
	return 0;
}
