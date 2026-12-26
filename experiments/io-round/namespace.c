/*
 * namespace: parallel namespace-operation benchmark for one mount point.
 *
 * Build:  gcc -O2 -pthread namespace.c -o ns
 * Usage:  ./ns MOUNT [REPS [ITERS [THREADS]]]
 *   MOUNT    existing directory on the filesystem under test
 *   REPS     repetitions per configuration (default 3)
 *   ITERS    operations per thread per sample (default 128)
 *   THREADS  comma-separated list (default 1,2,4,8,16)
 *
 * For every op x dirs mode x thread count x rep, a fresh directory tree
 * below MOUNT is created, measured, and removed. CSV rows go to stdout.
 *
 * Operations (one syscall sequence per iteration, paths precomputed):
 *   stat    stat() of an existing empty file (8-file pool per thread)
 *   lookup  lstat() of a never-existing name (negative lookup, ENOENT)
 *   create  open(O_CREAT|O_EXCL|O_WRONLY) + close of a new file
 *   rename  rename() of a pre-created empty file to a fresh target name
 *
 * dirs=same: all threads use one directory (distinct file names).
 * dirs=diff: thread t uses its own directory.
 *
 * CSV columns:
 *   op,dirs,threads,rep,iters_per_thread,ops,elapsed_ns,ops_per_s,
 *   ns_per_op,p50_ns,p99_ns,errors
 *
 * elapsed_ns is the wall time from the last worker reaching the start
 * barrier to the last worker finishing its timed loop. Per-op latency is
 * sampled with clock_gettime(CLOCK_MONOTONIC) inside the loop. No CPU
 * affinity is pinned, so oversubscription is included at 16 threads.
 */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

#define STAT_POOL 8
#define PARAM "/sys/module/tmpdskfs/parameters/tmpdskfs_"

/* Optional diagnostic pass. Never charge setup/cleanup or sysfs reads to ops. */
static void counters(int reset)
{
	if (!getenv("NS_COUNTERS"))
		return;
	const char *paths[] = {PARAM "data_stats", PARAM "lock_stats"};
	const char *resets[] = {PARAM "data_stats_reset", PARAM "lock_stats_reset"};
	for (int i = 0; i < 2; i++) {
		FILE *f = fopen(reset ? resets[i] : paths[i], reset ? "w" : "r");
		if (!f) { perror("counters"); exit(2); }
		if (reset) {
			fputs("1\n", f);
		} else {
			char line[512];
			if (!fgets(line, sizeof(line), f)) exit(2);
			fprintf(stderr, "%s", line);
		}
		if (fclose(f)) exit(2);
	}
}

enum op { OP_STAT, OP_LOOKUP, OP_CREATE, OP_RENAME, OP_NUM };
static const char *const op_name[OP_NUM] = {
	"stat", "lookup", "create", "rename",
};

enum dmode { DM_SAME, DM_DIFF, DM_NUM };
static const char *const dm_name[DM_NUM] = { "same", "diff" };

static uint64_t now_ns(void)
{
	struct timespec ts;

	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (uint64_t)ts.tv_sec * 1000000000ull + (uint64_t)ts.tv_nsec;
}

static void *xmalloc(size_t n)
{
	void *p = malloc(n ? n : 1);

	if (!p) {
		fprintf(stderr, "ns: out of memory\n");
		exit(2);
	}
	return p;
}

static char *xstrfmt(const char *fmt, ...)
{
	va_list ap;
	int n;
	char *s;

	va_start(ap, fmt);
	n = vsnprintf(NULL, 0, fmt, ap);
	va_end(ap);
	if (n < 0) {
		fprintf(stderr, "ns: path formatting failed\n");
		exit(2);
	}
	s = xmalloc((size_t)n + 1);
	va_start(ap, fmt);
	vsnprintf(s, (size_t)n + 1, fmt, ap);
	va_end(ap);
	return s;
}

struct sync {
	pthread_mutex_t mu;
	pthread_cond_t cv;
	int n;
	int arrived;
	int finished;
	int released;
	uint64_t t0;
	uint64_t t1;
};

static void sync_init(struct sync *s, int n)
{
	int rc;

	memset(s, 0, sizeof(*s));
	rc = pthread_mutex_init(&s->mu, NULL);
	if (rc != 0) {
		fprintf(stderr, "ns: pthread_mutex_init: %s\n", strerror(rc));
		exit(2);
	}
	rc = pthread_cond_init(&s->cv, NULL);
	if (rc != 0) {
		fprintf(stderr, "ns: pthread_cond_init: %s\n", strerror(rc));
		exit(2);
	}
	s->n = n;
}

static void sync_destroy(struct sync *s)
{
	pthread_cond_destroy(&s->cv);
	pthread_mutex_destroy(&s->mu);
}

static void sync_start(struct sync *s)
{
	pthread_mutex_lock(&s->mu);
	if (!s->released) {
		s->arrived++;
		if (s->arrived == s->n) {
			counters(1);
			s->t0 = now_ns();
			s->released = 1;
			pthread_cond_broadcast(&s->cv);
		} else {
			while (!s->released)
				pthread_cond_wait(&s->cv, &s->mu);
		}
	}
	pthread_mutex_unlock(&s->mu);
}

static void sync_end(struct sync *s)
{
	pthread_mutex_lock(&s->mu);
	s->finished++;
	if (s->finished == s->n) {
		s->t1 = now_ns();
		counters(0);
		pthread_cond_broadcast(&s->cv);
	} else {
		while (s->finished < s->n)
			pthread_cond_wait(&s->cv, &s->mu);
	}
	pthread_mutex_unlock(&s->mu);
}

struct worker {
	int tid;
	int threads;
	enum op op;
	uint64_t iters;
	const char *dir;
	struct sync *sync;
	uint64_t *lat;
	uint64_t errors;
};

static int create_empty(const char *path)
{
	int fd = open(path, O_CREAT | O_EXCL | O_WRONLY, 0644);

	if (fd < 0)
		return -1;
	if (close(fd) != 0)
		return -1;
	return 0;
}

static void worker_setup(struct worker *w, char **p1)
{
	uint64_t i;

	if (w->op == OP_STAT) {
		uint64_t np = w->iters < STAT_POOL ? w->iters : STAT_POOL;

		for (i = 0; i < np; i++) {
			if (create_empty(p1[i]) != 0)
				w->errors++;
		}
	} else if (w->op == OP_RENAME) {
		for (i = 0; i < w->iters; i++) {
			if (create_empty(p1[i]) != 0)
				w->errors++;
		}
	}
}

static void worker_cleanup(struct worker *w, char **p1, char **p2)
{
	uint64_t i;

	if (w->op == OP_STAT) {
		uint64_t np = w->iters < STAT_POOL ? w->iters : STAT_POOL;

		for (i = 0; i < np; i++) {
			if (unlink(p1[i]) != 0 && errno != ENOENT)
				w->errors++;
		}
	} else if (w->op == OP_CREATE) {
		for (i = 0; i < w->iters; i++) {
			if (unlink(p1[i]) != 0 && errno != ENOENT)
				w->errors++;
		}
	} else if (w->op == OP_RENAME) {
		for (i = 0; i < w->iters; i++) {
			if (unlink(p2[i]) != 0 && errno != ENOENT)
				w->errors++;
			if (unlink(p1[i]) != 0 && errno != ENOENT)
				w->errors++;
		}
	}
}

static void *worker_main(void *arg)
{
	struct worker *w = arg;
	size_t plen = strlen(w->dir) + 64;
	size_t npath = w->iters * (w->op == OP_RENAME ? 2u : 1u);
	char *buf = xmalloc(plen * npath);
	char **p1 = xmalloc((size_t)w->iters * sizeof(*p1));
	char **p2 = NULL;
	uint64_t i;

	if (w->op == OP_RENAME)
		p2 = xmalloc((size_t)w->iters * sizeof(*p2));

	for (i = 0; i < w->iters; i++) {
		p1[i] = buf + (size_t)i * plen;
		switch (w->op) {
		case OP_STAT:
			snprintf(p1[i], plen, "%s/s%03d_%u", w->dir, w->tid,
				 (unsigned)(i % STAT_POOL));
			break;
		case OP_LOOKUP:
			snprintf(p1[i], plen, "%s/l%03d_%" PRIu64, w->dir,
				 w->tid, i);
			break;
		case OP_CREATE:
			snprintf(p1[i], plen, "%s/c%03d_%" PRIu64, w->dir,
				 w->tid, i);
			break;
		case OP_RENAME:
			snprintf(p1[i], plen, "%s/f%03d_%" PRIu64, w->dir,
				 w->tid, i);
			p2[i] = buf + (size_t)(w->iters + i) * plen;
			snprintf(p2[i], plen, "%s/g%03d_%" PRIu64, w->dir,
				 w->tid, i);
			break;
		default:
			break;
		}
	}

	worker_setup(w, p1);
	sync_start(w->sync);

	if (w->op == OP_STAT) {
		for (i = 0; i < w->iters; i++) {
			struct stat st;
			uint64_t t0 = now_ns();
			int rc = stat(p1[i], &st);

			w->lat[i] = now_ns() - t0;
			if (rc != 0)
				w->errors++;
		}
	} else if (w->op == OP_LOOKUP) {
		for (i = 0; i < w->iters; i++) {
			struct stat st;
			uint64_t t0;
			int rc, e;

			errno = 0;
			t0 = now_ns();
			rc = lstat(p1[i], &st);
			e = errno;
			w->lat[i] = now_ns() - t0;
			if (rc != -1 || e != ENOENT)
				w->errors++;
		}
	} else if (w->op == OP_CREATE) {
		for (i = 0; i < w->iters; i++) {
			uint64_t t0 = now_ns();
			int fd = open(p1[i], O_CREAT | O_EXCL | O_WRONLY, 0644);
			int crc = fd < 0 ? -1 : close(fd);

			w->lat[i] = now_ns() - t0;
			if (fd < 0 || crc != 0)
				w->errors++;
		}
	} else if (w->op == OP_RENAME) {
		for (i = 0; i < w->iters; i++) {
			uint64_t t0 = now_ns();
			int rc = rename(p1[i], p2[i]);

			w->lat[i] = now_ns() - t0;
			if (rc != 0)
				w->errors++;
		}
	}

	sync_end(w->sync);
	worker_cleanup(w, p1, p2);

	free(p2);
	free(p1);
	free(buf);
	return NULL;
}

static int cmp_u64(const void *a, const void *b)
{
	uint64_t va = *(const uint64_t *)a;
	uint64_t vb = *(const uint64_t *)b;

	return (va > vb) - (va < vb);
}

static int run_sample(const char *base, unsigned *seq, enum op op,
		      enum dmode dm, int threads, uint64_t iters, uint64_t rep)
{
	char *root = xstrfmt("%s/s%05u_%s_%s_t%02d_r%02" PRIu64, base, (*seq)++,
			     op_name[op], dm_name[dm], threads, rep);
	int n_dirs = dm == DM_SAME ? 1 : threads;
	char **dirs = xmalloc((size_t)n_dirs * sizeof(*dirs));
	struct sync sync;
	struct worker *ws;
	pthread_t *th;
	uint64_t *all = NULL;
	int created = 0, t, d, rc = 0;

	memset(dirs, 0, (size_t)n_dirs * sizeof(*dirs));
	if (mkdir(root, 0755) != 0) {
		fprintf(stderr, "ns: mkdir %s: %s\n", root, strerror(errno));
		free(root);
		free(dirs);
		return 1;
	}
	for (d = 0; d < n_dirs; d++) {
		dirs[d] = xstrfmt("%s/d%02d", root, d);
		if (mkdir(dirs[d], 0755) != 0) {
			fprintf(stderr, "ns: mkdir %s: %s\n", dirs[d],
				strerror(errno));
			rc = 1;
			d++;
			goto out_dirs;
		}
	}

	ws = xmalloc((size_t)threads * sizeof(*ws));
	th = xmalloc((size_t)threads * sizeof(*th));
	memset(ws, 0, (size_t)threads * sizeof(*ws));
	sync_init(&sync, threads);
	if (getenv("NS_COUNTERS"))
		fprintf(stderr, "%s %s %d\n", op_name[op], dm_name[dm], threads);
	for (t = 0; t < threads; t++) {
		ws[t].tid = t;
		ws[t].threads = threads;
		ws[t].op = op;
		ws[t].iters = iters;
		ws[t].dir = dm == DM_SAME ? dirs[0] : dirs[t];
		ws[t].sync = &sync;
		ws[t].lat = xmalloc((size_t)iters * sizeof(uint64_t));
	}
	for (t = 0; t < threads; t++) {
		int err = pthread_create(&th[t], NULL, worker_main, &ws[t]);

		if (err != 0) {
			fprintf(stderr, "ns: pthread_create: %s\n",
				strerror(err));
			break;
		}
		created++;
	}
	if (created < threads) {
		/* Wake any workers already waiting at the start barrier. */
		pthread_mutex_lock(&sync.mu);
		sync.n = created;
		sync.released = 1;
		sync.t0 = now_ns();
		pthread_cond_broadcast(&sync.cv);
		pthread_mutex_unlock(&sync.mu);
		rc = 1;
	}
	for (t = 0; t < created; t++)
		pthread_join(th[t], NULL);

	if (created == threads) {
		uint64_t errors = 0, ops = (uint64_t)created * iters;
		uint64_t elapsed, p50 = 0, p99 = 0;
		double ops_per_s, ns_per_op;
		size_t k = 0;

		for (t = 0; t < created; t++)
			errors += ws[t].errors;
		elapsed = sync.t1 >= sync.t0 ? sync.t1 - sync.t0 : 0;
		ops_per_s = elapsed ? (double)ops * 1e9 / (double)elapsed : 0.0;
		ns_per_op = ops ? (double)elapsed / (double)ops : 0.0;

		all = xmalloc((size_t)ops * sizeof(uint64_t));
		for (t = 0; t < created; t++) {
			memcpy(all + k, ws[t].lat,
			       (size_t)iters * sizeof(uint64_t));
			k += (size_t)iters;
		}
		if (k) {
			qsort(all, k, sizeof(uint64_t), cmp_u64);
			p50 = all[(k - 1) * 50 / 100];
			p99 = all[(k - 1) * 99 / 100];
		}
		printf("%s,%s,%d,%" PRIu64 ",%" PRIu64 ",%" PRIu64
		       ",%" PRIu64 ",%.1f,%.1f,%" PRIu64 ",%" PRIu64
		       ",%" PRIu64 "\n",
		       op_name[op], dm_name[dm], threads, rep, iters, ops,
		       elapsed, ops_per_s, ns_per_op, p50, p99, errors);
		fflush(stdout);
		if (errors != 0)
			rc = 1;
	}

	for (t = 0; t < created; t++)
		free(ws[t].lat);
	free(ws);
	free(th);
	free(all);
	sync_destroy(&sync);

out_dirs:
	for (d = n_dirs - 1; d >= 0; d--) {
		if (!dirs[d])
			continue;
		if (rmdir(dirs[d]) != 0) {
			fprintf(stderr, "ns: rmdir %s: %s\n", dirs[d],
				strerror(errno));
			rc = 1;
		}
		free(dirs[d]);
	}
	if (rmdir(root) != 0) {
		fprintf(stderr, "ns: rmdir %s: %s\n", root, strerror(errno));
		rc = 1;
	}
	free(dirs);
	free(root);
	return rc;
}

static int parse_u64(const char *s, uint64_t *out)
{
	uint64_t v = 0;
	const unsigned char *p = (const unsigned char *)s;

	if (!s || !*s)
		return -1;
	for (; *p; p++) {
		unsigned d;

		if (*p < '0' || *p > '9')
			return -1;
		d = (unsigned)(*p - '0');
		if (v > (UINT64_MAX - d) / 10u)
			return -1;
		v = v * 10u + d;
	}
	*out = v;
	return 0;
}

static int parse_threads(const char *s, int *out, int max_out)
{
	const char *p = s;
	int n = 0;

	while (*p) {
		char *end = NULL;
		unsigned long v;

		if (*p < '0' || *p > '9')
			return -1;
		errno = 0;
		v = strtoul(p, &end, 10);
		if (errno != 0 || end == p || v < 1 || v > 256)
			return -1;
		if (n >= max_out)
			return -1;
		out[n++] = (int)v;
		if (*end == ',') {
			p = end + 1;
			if (!*p)
				return -1;
		} else if (*end == '\0') {
			break;
		} else {
			return -1;
		}
	}
	return n;
}

static void usage(const char *prog)
{
	fprintf(stderr,
		"usage: %s MOUNT [REPS [ITERS [THREADS]]]\n"
		"  MOUNT must be an existing directory on the target filesystem.\n"
		"  defaults: REPS=3, ITERS=128 per thread, THREADS=1,2,4,8,16\n",
		prog);
}

int main(int argc, char **argv)
{
	int def_threads[5] = { 1, 2, 4, 8, 16 };
	int tvals[64];
	int nt = 5, i;
	uint64_t reps = 3, iters = 128;
	const char *mount;
	struct stat st;
	char *base;
	unsigned seq = 0;
	int rc = 0, oi, di, ti;
	uint64_t rep;

	if (argc < 2 || argc > 5) {
		usage(argv[0]);
		return 2;
	}
	mount = argv[1];
	if (argc >= 3 && (parse_u64(argv[2], &reps) != 0 || reps < 1 ||
			  reps > 1000)) {
		usage(argv[0]);
		return 2;
	}
	if (argc >= 4 && (parse_u64(argv[3], &iters) != 0 || iters < 1 ||
			  iters > 100000)) {
		usage(argv[0]);
		return 2;
	}
	if (argc >= 5) {
		nt = parse_threads(argv[4], tvals, 64);
		if (nt < 1) {
			usage(argv[0]);
			return 2;
		}
	} else {
		for (i = 0; i < 5; i++)
			tvals[i] = def_threads[i];
	}

	if (stat(mount, &st) != 0) {
		fprintf(stderr, "ns: stat %s: %s\n", mount, strerror(errno));
		return 2;
	}
	if (!S_ISDIR(st.st_mode)) {
		fprintf(stderr, "ns: %s is not a directory\n", mount);
		return 2;
	}

	base = xstrfmt("%s/nsbench.%ld.%llu", mount, (long)getpid(),
		       (unsigned long long)now_ns());
	if (mkdir(base, 0755) != 0) {
		fprintf(stderr, "ns: mkdir %s: %s\n", base, strerror(errno));
		free(base);
		return 1;
	}

	printf("op,dirs,threads,rep,iters_per_thread,ops,elapsed_ns,ops_per_s,"
	       "ns_per_op,p50_ns,p99_ns,errors\n");
	fflush(stdout);

	for (oi = 0; oi < OP_NUM; oi++) {
		for (di = 0; di < DM_NUM; di++) {
			for (ti = 0; ti < nt; ti++) {
				for (rep = 0; rep < reps; rep++) {
					if (run_sample(base, &seq, (enum op)oi,
						       (enum dmode)di, tvals[ti],
						       iters, rep) != 0)
						rc = 1;
				}
			}
		}
	}

	if (rmdir(base) != 0) {
		fprintf(stderr, "ns: rmdir %s: %s\n", base,
			strerror(errno));
		rc = 1;
	}
	free(base);
	return rc;
}
