/*
 * Host backing-inode serialization probe.
 *
 * Measures pwrite scaling on the host filesystem for disjoint 64 KiB ranges
 * in one inode (same_inode) vs one inode per thread (diff_inode). It isolates
 * the buffered-write inode lock cost of a single backing file from the Rust
 * FS engine lock and VFS adapter.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <pthread.h>
#ifdef __linux__
#include <sched.h>
#endif
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

struct barrier {
	pthread_mutex_t m;
	pthread_cond_t c;
	int n, count;
	unsigned long gen;
};

static void barrier_init(struct barrier *b, int n)
{
	pthread_mutex_init(&b->m, NULL);
	pthread_cond_init(&b->c, NULL);
	b->n = n;
	b->count = 0;
	b->gen = 0;
}

static void barrier_wait(struct barrier *b)
{
	unsigned long gen;

	pthread_mutex_lock(&b->m);
	gen = b->gen;
	if (++b->count == b->n) {
		b->count = 0;
		b->gen++;
		pthread_cond_broadcast(&b->c);
	} else {
		while (gen == b->gen)
			pthread_cond_wait(&b->c, &b->m);
	}
	pthread_mutex_unlock(&b->m);
}

static uint64_t now_ns(void)
{
	struct timespec ts;

	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (uint64_t)ts.tv_sec * 1000000000ull + ts.tv_nsec;
}

static int parse_u64(const char *s, uint64_t *out)
{
	uint64_t v = 0;

	if (!s || !*s)
		return -1;
	for (; *s; s++) {
		if (*s < '0' || *s > '9')
			return -1;
		v = v * 10 + (uint64_t)(*s - '0');
	}
	*out = v;
	return 0;
}

struct worker {
	int tid;
	int same;
	uint64_t iters, size;
	int fd;
	unsigned char *buf;
	struct barrier *start, *end;
	uint64_t total_ns, errors;
	uint64_t *lat;
};

static int cmp_u64(const void *a, const void *b)
{
	uint64_t va = *(const uint64_t *)a;
	uint64_t vb = *(const uint64_t *)b;

	return (va > vb) - (va < vb);
}

static void *worker_main(void *arg)
{
	struct worker *w = arg;
	off_t off = w->same ? (off_t)w->tid * (off_t)w->size : 0;
	uint64_t i;

	memset(w->buf, 0x41 + w->tid, (size_t)w->size);
	barrier_wait(w->start);
	uint64_t t0 = now_ns();
	for (i = 0; i < w->iters; i++) {
		uint64_t t0 = now_ns();
		ssize_t n = pwrite(w->fd, w->buf, (size_t)w->size, off);

		if (w->lat)
			w->lat[i] = now_ns() - t0;
		if (n != (ssize_t)w->size)
			w->errors++;
	}
	w->total_ns = now_ns() - t0;
	barrier_wait(w->end);
	return NULL;
}

int main(int argc, char **argv)
{
	const char *root = NULL, *mode = NULL;
	uint64_t threads = 16, iters = 200, size = 65536;
	int i, rc = 1;
	int same = 0;

	for (i = 1; i < argc; i++) {
		if (!strcmp(argv[i], "-d") && i + 1 < argc)
			root = argv[++i];
		else if (!strcmp(argv[i], "--mode") && i + 1 < argc)
			mode = argv[++i];
		else if (!strcmp(argv[i], "-t") && i + 1 < argc) {
			if (parse_u64(argv[++i], &threads) || threads < 1 || threads > 256)
				return 2;
		} else if (!strcmp(argv[i], "-n") && i + 1 < argc) {
			if (parse_u64(argv[++i], &iters) || iters < 1)
				return 2;
		} else if (!strcmp(argv[i], "-s") && i + 1 < argc) {
			if (parse_u64(argv[++i], &size) || size < 1 || size > (1u << 24))
				return 2;
		} else {
			fprintf(stderr, "usage: %s -d ROOT --mode same_inode|diff_inode [-t T] [-n N] [-s SIZE]\n", argv[0]);
			return 2;
		}
	}
	if (!root || !mode)
		return 2;
	if (!strcmp(mode, "same_inode"))
		same = 1;
	else if (strcmp(mode, "diff_inode") != 0)
		return 2;
	if (mkdir(root, 0755) != 0 && errno != EEXIST)
		return 2;

	pthread_t *th = calloc((size_t)threads, sizeof(*th));
	struct worker *ws = calloc((size_t)threads, sizeof(*ws));
	struct barrier start, end;
	char path[512];
	int *fds = calloc((size_t)threads, sizeof(*fds));
	unsigned char *zero = calloc(1, (size_t)size);

	if (!th || !ws || !fds || !zero)
		return 2;
	for (uint64_t t = 0; t < threads; t++)
		fds[t] = -1;
	for (uint64_t t = 0; t < threads; t++) {
		if (same)
			snprintf(path, sizeof(path), "%s/shared.bin", root);
		else
			snprintf(path, sizeof(path), "%s/f-%02" PRIu64 ".bin", root, t);
		fds[t] = open(path, O_CREAT | O_TRUNC | O_RDWR, 0644);
		if (fds[t] < 0)
			goto out;
		if (same) {
			ssize_t n = pwrite(fds[t], zero, (size_t)size,
					   (off_t)t * (off_t)size);
			if (n != (ssize_t)size)
				goto out;
		} else {
			ssize_t n = pwrite(fds[t], zero, (size_t)size, 0);
			if (n != (ssize_t)size)
				goto out;
		}
	}
	/* Same inode: every thread shares one fd/inode; diff: per-thread file. */
	if (same) {
		for (uint64_t t = 0; t < threads; t++)
			close(fds[t]);
		fds[0] = open(path, O_RDWR);
		if (fds[0] < 0)
			goto out;
	}
	barrier_init(&start, (int)threads);
	barrier_init(&end, (int)threads);
	for (uint64_t t = 0; t < threads; t++) {
		ws[t].tid = (int)t;
		ws[t].same = same;
		ws[t].iters = iters;
		ws[t].size = size;
		ws[t].fd = same ? fds[0] : fds[t];
		ws[t].buf = malloc((size_t)size);
		if (!ws[t].buf)
			goto out;
		ws[t].start = &start;
		ws[t].end = &end;
		ws[t].lat = calloc((size_t)iters, sizeof(uint64_t));
		if (!ws[t].lat)
			goto out;
		if (pthread_create(&th[t], NULL, worker_main, &ws[t]) != 0)
			goto out;
	}
	for (uint64_t t = 0; t < threads; t++)
		pthread_join(th[t], NULL);
	uint64_t total_ns = 0, errs = 0;
	for (uint64_t t = 0; t < threads; t++) {
		total_ns += ws[t].total_ns;
		errs += ws[t].errors;
	}
	uint64_t ops = threads * iters;
	double mean = ops ? (double)total_ns / (double)ops : 0.0;
	double bytes = (double)ops * (double)size;
	double mbps = total_ns ? bytes * 1e9 / (double)total_ns / (1024.0 * 1024.0) : 0.0;
	uint64_t p50 = 0, p95 = 0, p99 = 0;
	uint64_t *all = calloc((size_t)ops, sizeof(uint64_t));
	if (all) {
		uint64_t k = 0;
		for (uint64_t t = 0; t < threads; t++)
			if (ws[t].lat)
				for (uint64_t j = 0; j < iters; j++)
					all[k++] = ws[t].lat[j];
		if (k) {
			qsort(all, (size_t)k, sizeof(uint64_t), cmp_u64);
			p50 = all[(k - 1) * 50 / 100];
			p95 = all[(k - 1) * 95 / 100];
			p99 = all[(k - 1) * 99 / 100];
		}
		free(all);
	}
	printf("mode,threads,ops,size,mean_ns,mb_per_s,errors,p50_ns,p95_ns,p99_ns\n");
	printf("%s,%" PRIu64 ",%" PRIu64 ",%" PRIu64 ",%.3f,%.3f,%" PRIu64
	       ",%" PRIu64 ",%" PRIu64 ",%" PRIu64 "\n",
	       mode, threads, ops, size, mean, mbps, errs, p50, p95, p99);
	rc = 0;
out:
	for (uint64_t t = 0; t < threads; t++) {
		if (ws && ws[t].buf)
			free(ws[t].buf);
		if (ws)
			free(ws[t].lat);
		if (fds && fds[t] >= 0 && (!same || t == 0))
			close(fds[t]);
	}
	free(th);
	free(ws);
	free(fds);
	free(zero);
	return rc;
}
