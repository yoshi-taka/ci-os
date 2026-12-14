/*
 * meta_bench: metadata-operation microbenchmark for CI-OS.
 *
 * Measures create, stat, open/close, read/close, readdir, rename and unlink
 * on a configurable file-set (flat or tree layout, multi-threaded).
 * Reports mean and p50/p95/p99/p99.9 per operation as CSV.
 *
 * Build:  cc -O2 -pthread -o meta_bench meta_bench.c
 * Usage:  ./meta_bench -n 100000 -t 4 -d /path/to/scratch --layout tree
 */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <time.h>
#include <unistd.h>

#define HIST_BUCKETS 256
#define NUM_OPS 7

enum op { OP_CREATE, OP_STAT, OP_OPEN, OP_READ, OP_READDIR, OP_RENAME,
	  OP_UNLINK };

static const char *const op_name[NUM_OPS] = {
	"create", "stat", "open_close", "read_close", "readdir_dir",
	"rename", "unlink",
};

struct hist {
	uint64_t b[HIST_BUCKETS];
	uint64_t count;
	uint64_t sum;
	uint64_t max;
};

struct barrier {
	pthread_mutex_t m;
	pthread_cond_t c;
	int n;
	int count;
	int generation;
};

static void barrier_init(struct barrier *b, int n)
{
	pthread_mutex_init(&b->m, NULL);
	pthread_cond_init(&b->c, NULL);
	b->n = n;
	b->count = 0;
	b->generation = 0;
}

static void barrier_wait(struct barrier *b)
{
	int gen;
	pthread_mutex_lock(&b->m);
	gen = b->generation;
	if (++b->count == b->n) {
		b->count = 0;
		b->generation++;
		pthread_cond_broadcast(&b->c);
	} else {
		while (gen == b->generation)
			pthread_cond_wait(&b->c, &b->m);
	}
	pthread_mutex_unlock(&b->m);
}

static void barrier_destroy(struct barrier *b)
{
	pthread_mutex_destroy(&b->m);
	pthread_cond_destroy(&b->c);
}

struct args {
	int tid;
	int nfiles;
	int file_size;
	int layout; /* 0 flat, 1 tree */
	int shared;
	const char *root;
	struct barrier *barrier;
	struct hist *h;
};

static int opt_n = 100000;
static int opt_t = 1;
static int opt_size = 4096;
static int opt_layout = 1;
static int opt_shared = 0;
static const char *opt_root = "/tmp/ci-os-bench";

static uint64_t now_ns(void)
{
	struct timespec ts;
	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (uint64_t)ts.tv_sec * 1000000000ull + (uint64_t)ts.tv_nsec;
}

static unsigned hist_idx(uint64_t ns)
{
	unsigned l, sub;
	if (ns == 0)
		return 0;
	l = 63u - (unsigned)__builtin_clzll(ns);
	sub = (l >= 2) ? (unsigned)((ns >> (l - 2)) & 3u) : (unsigned)(ns & 3u);
	if (l * 4 + sub >= HIST_BUCKETS)
		return HIST_BUCKETS - 1;
	return l * 4 + sub;
}

static void hist_add(struct hist *h, uint64_t ns)
{
	h->b[hist_idx(ns)]++;
	h->count++;
	h->sum += ns;
	if (ns > h->max)
		h->max = ns;
}

static uint64_t hist_pct(const struct hist *h, double p)
{
	uint64_t want, cum = 0;
	int i;
	if (!h->count)
		return 0;
	want = (uint64_t)(p * (double)h->count);
	if (want == 0)
		want = 1;
	for (i = 0; i < HIST_BUCKETS; i++) {
		cum += h->b[i];
		if (cum >= want) {
			unsigned l = (unsigned)i / 4;
			uint64_t low = l ? (1ull << (l - 1)) : 0;
			uint64_t high = l ? (1ull << l) : 1;
			return low + (high - low) / 2;
		}
	}
	return h->max;
}

static void path_of(char *buf, size_t len, const struct args *a, int i)
{
	/* In shared mode all threads use t00 and the same directories, so the
	 * file index must encode the thread to avoid name collisions. */
	long idx = a->shared ? (long)a->tid * a->nfiles + i : i;
	int td = a->shared ? 0 : a->tid;

	if (a->layout)
		snprintf(buf, len, "%s/t%02d/d%03d/f%07ld", a->root, td, i % 256,
			 idx);
	else
		snprintf(buf, len, "%s/t%02d/f%07ld", a->root, td, idx);
}

static void merge_hist(struct hist *dst, const struct hist *src)
{
	int i;
	for (i = 0; i < HIST_BUCKETS; i++)
		dst->b[i] += src->b[i];
	dst->count += src->count;
	dst->sum += src->sum;
	if (src->max > dst->max)
		dst->max = src->max;
}

static void report_merged(enum op op, int t, const struct hist *h)
{
	struct hist m;
	int i;
	memset(&m, 0, sizeof(m));
	for (i = 0; i < t; i++)
		merge_hist(&m, &h[i * NUM_OPS + op]);
	printf("%s,threads=%d,n=%" PRIu64 ",mean_ns=%.1f,p50_ns=%" PRIu64
	       ",p95_ns=%" PRIu64 ",p99_ns=%" PRIu64 ",p999_ns=%" PRIu64
	       ",max_ns=%" PRIu64 "\n",
	       op_name[op], t, m.count,
	       m.count ? (double)m.sum / (double)m.count : 0.0,
	       hist_pct(&m, 0.50), hist_pct(&m, 0.95), hist_pct(&m, 0.99),
	       hist_pct(&m, 0.999), m.max);
}

static void *worker(void *p)
{
	struct args *a = p;
	char path[512], path2[512];
	char *payload = malloc((size_t)a->file_size);
	struct hist *h = &a->h[a->tid * NUM_OPS];
	int i, fd;

	memset(payload, 'x', (size_t)a->file_size);
	barrier_wait(a->barrier);

	/* create */
	for (i = 0; i < a->nfiles; i++) {
		uint64_t t0, dt;
		path_of(path, sizeof(path), a, i);
		t0 = now_ns();
		fd = open(path, O_CREAT | O_EXCL | O_WRONLY, 0644);
		if (fd >= 0) {
			if (write(fd, payload, (size_t)a->file_size) < 0)
				perror("write");
			close(fd);
		} else {
			perror("create");
		}
		dt = now_ns() - t0;
		hist_add(&h[OP_CREATE], dt);
	}

	/* stat */
	for (i = 0; i < a->nfiles; i++) {
		struct stat st;
		uint64_t t0, dt;
		path_of(path, sizeof(path), a, i);
		t0 = now_ns();
		if (stat(path, &st) < 0)
			perror("stat");
		dt = now_ns() - t0;
		hist_add(&h[OP_STAT], dt);
	}

	/* open/close */
	for (i = 0; i < a->nfiles; i++) {
		uint64_t t0, dt;
		path_of(path, sizeof(path), a, i);
		t0 = now_ns();
		fd = open(path, O_RDONLY);
		if (fd >= 0)
			close(fd);
		dt = now_ns() - t0;
		hist_add(&h[OP_OPEN], dt);
	}

	/* read 4K + close */
	for (i = 0; i < a->nfiles; i++) {
		char buf[4096];
		uint64_t t0, dt;
		path_of(path, sizeof(path), a, i);
		t0 = now_ns();
		fd = open(path, O_RDONLY);
		if (fd >= 0) {
			if (read(fd, buf, sizeof(buf)) < 0)
				perror("read");
			close(fd);
		}
		dt = now_ns() - t0;
		hist_add(&h[OP_READ], dt);
	}

	/* readdir: time per entry across all directories */
	{
		int d;
		for (d = 0; d < (a->layout ? 256 : 1); d++) {
			char dir[256];
			uint64_t t0;
			struct stat st;
			if (a->layout)
				snprintf(dir, sizeof(dir), "%s/t%02d/d%03d", a->root,
					 a->tid, d);
			else
				snprintf(dir, sizeof(dir), "%s/t%02d", a->root, a->tid);
			t0 = now_ns();
			/* count entries via stat loop to make readdir cost visible */
			DIR *dp = opendir(dir);
			if (!dp)
				continue;
			while (readdir(dp))
				;
			closedir(dp);
			(void)st;
			hist_add(&h[OP_READDIR], now_ns() - t0);
		}
	}

	/* rename */
	for (i = 0; i < a->nfiles; i++) {
		uint64_t t0, dt;
		path_of(path, sizeof(path), a, i);
		snprintf(path2, sizeof(path2), "%s.ren", path);
		t0 = now_ns();
		if (rename(path, path2) < 0)
			perror("rename");
		dt = now_ns() - t0;
		hist_add(&h[OP_RENAME], dt);
	}

	/* unlink */
	for (i = 0; i < a->nfiles; i++) {
		uint64_t t0, dt;
		path_of(path, sizeof(path), a, i);
		snprintf(path2, sizeof(path2), "%s.ren", path);
		t0 = now_ns();
		if (unlink(path2) < 0)
			perror("unlink");
		dt = now_ns() - t0;
		hist_add(&h[OP_UNLINK], dt);
	}

	free(payload);
	return NULL;
}

static void usage(void)
{
	fprintf(stderr,
		"usage: meta_bench [-n files/thread] [-t threads] [-s bytes] "
		"[-d root] [--layout flat|tree] [--shared]\n");
}

int main(int argc, char **argv)
{
	int i;
	pthread_t *th;
	struct args *args;
	struct hist *hists;
	struct barrier barrier;

	for (i = 1; i < argc; i++) {
		if (!strcmp(argv[i], "-n") && i + 1 < argc)
			opt_n = atoi(argv[++i]);
		else if (!strcmp(argv[i], "-t") && i + 1 < argc)
			opt_t = atoi(argv[++i]);
		else if (!strcmp(argv[i], "-s") && i + 1 < argc)
			opt_size = atoi(argv[++i]);
		else if (!strcmp(argv[i], "-d") && i + 1 < argc)
			opt_root = argv[++i];
		else if (!strcmp(argv[i], "--layout") && i + 1 < argc)
			opt_layout = !strcmp(argv[++i], "tree");
		else if (!strcmp(argv[i], "--shared"))
			opt_shared = 1;
		else {
			usage();
			return 2;
		}
	}

	printf("meta_bench,root=%s,threads=%d,files_per_thread=%d,file_size=%d,"
	       "layout=%s,shared=%d\n",
	       opt_root, opt_t, opt_n, opt_size, opt_layout ? "tree" : "flat",
	       opt_shared);
	mkdir(opt_root, 0755);
	for (i = 0; i < opt_t; i++) {
		char d[512], td[512];
		int j;
		snprintf(td, sizeof(td), "%s/t%02d", opt_root, opt_shared ? 0 : i);
		mkdir(td, 0755);
		for (j = 0; j < (opt_layout ? 256 : 1); j++) {
			if (opt_layout)
				snprintf(d, sizeof(d), "%s/t%02d/d%03d", opt_root,
					 opt_shared ? 0 : i, j);
			else
				snprintf(d, sizeof(d), "%s/t%02d", opt_root,
					 opt_shared ? 0 : i);
			mkdir(d, 0755);
		}
	}

	th = calloc((size_t)opt_t, sizeof(*th));
	args = calloc((size_t)opt_t, sizeof(*args));
	hists = calloc((size_t)opt_t * NUM_OPS, sizeof(*hists));
	barrier_init(&barrier, opt_t);

	for (i = 0; i < opt_t; i++) {
		args[i].tid = i;
		args[i].nfiles = opt_n;
		args[i].file_size = opt_size;
		args[i].layout = opt_layout;
		args[i].shared = opt_shared;
		args[i].root = opt_root;
		args[i].barrier = &barrier;
		args[i].h = hists;
		pthread_create(&th[i], NULL, worker, &args[i]);
	}
	for (i = 0; i < opt_t; i++)
		pthread_join(th[i], NULL);

	for (i = 0; i < NUM_OPS; i++)
		report_merged((enum op)i, opt_t, hists);

	barrier_destroy(&barrier);
	free(th);
	free(args);
	free(hists);
	return 0;
}
