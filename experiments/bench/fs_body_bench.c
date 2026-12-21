/*
 * fs_body_bench: filesystem-body microbenchmark for ext4/tmpfs/tmpdskfs.
 *
 * Measures normal file and directory operations without any checkpoint or
 * clone concept.  Paths are deterministic so create and read/write phases can
 * be run in separate invocations.
 *
 * Build:  cc -O2 -pthread -o fs_body_bench fs_body_bench.c
 * Usage:  fs_body_bench -d ROOT [-n FILES_PER_THREAD] [-t THREADS]
 *                        [-s FILE_BYTES] [--dirs DIRS_PER_THREAD]
 *                        [--layout tree|flat] [--shared] [--ops LIST]
 *                        [--io-buf BYTES]
 */
#define _POSIX_C_SOURCE 200809L

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <limits.h>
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
#define IO_BATCH 128
#define DIAG_LIMIT 5

enum op {
	OP_CREATE = 0,
	OP_STAT,
	OP_OPEN,
	OP_READ,
	OP_READ_PATH,
	OP_WRITE,
	OP_READDIR,
	OP_RENAME,
	OP_UNLINK,
	NUM_OPS
};

static const char *const op_name[NUM_OPS] = {
	"create", "stat", "open", "read", "read_path",
	"write", "readdir", "rename", "unlink",
};

struct hist {
	uint64_t bucket[HIST_BUCKETS];
	uint64_t count;
	uint64_t sum_ns;
	uint64_t max_ns;
	uint64_t bytes;
	uint64_t errors;
	uint64_t entries;
	uint64_t cycles;
};

struct barrier {
	pthread_mutex_t m;
	pthread_cond_t c;
	int n;
	int count;
	unsigned long generation;
	int aborted;
};

struct worker {
	int tid;
	uint64_t nfiles;
	uint64_t file_size;
	size_t chunk;
	int layout; /* 1 = tree, 0 = flat */
	uint64_t dirs;
	int shared;
	const char *root;
	size_t path_len;
	unsigned int op_mask;
	struct barrier *barrier;
	struct hist *h;
	unsigned char *payload;
	unsigned char *readbuf;
	char *path;
	char *path2;
};

static uint64_t opt_n = 10000;
static int opt_t = 1;
static uint64_t opt_size = 4096;
static uint64_t opt_dirs = 64;
static int opt_layout = 1; /* tree */
static int opt_shared = 0;
static uint64_t opt_io_buf = 1048576;
static const char *opt_root = NULL;
static unsigned int opt_mask =
	((1u << NUM_OPS) - 1u) & ~(1u << OP_READ_PATH);

static pthread_mutex_t diag_mu = PTHREAD_MUTEX_INITIALIZER;
static int diag_counts[NUM_OPS];

static void usage(FILE *fp)
{
	fprintf(fp,
		"usage: fs_body_bench -d ROOT [-n FILES_PER_THREAD] "
		"[-t THREADS] [-s FILE_BYTES]\n"
		"                     [--dirs DIRS_PER_THREAD] "
		"[--layout tree|flat] [--shared]\n"
		"                     [--ops LIST] [--io-buf BYTES]\n"
		"ops: create,stat,open,read,read_path,write,readdir,rename,unlink\n");
}

static uint64_t now_ns(void)
{
	struct timespec ts;

	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (uint64_t)ts.tv_sec * 1000000000ull + (uint64_t)ts.tv_nsec;
}

static inline uint64_t rdtsc_now(void)
{
#if defined(__x86_64__) || defined(_M_X64)
	uint32_t lo, hi;

	__asm__ __volatile__("rdtsc" : "=a"(lo), "=d"(hi) : : "memory");
	return ((uint64_t)hi << 32) | (uint64_t)lo;
#else
	return 0;
#endif
}

static unsigned hist_idx(uint64_t ns)
{
	unsigned l, sub;

	if (ns == 0)
		return 0;
	l = 63u - (unsigned)__builtin_clzll(ns);
	sub = (l >= 2) ? (unsigned)((ns >> (l - 2)) & 3u) :
			 (unsigned)(ns & 3u);
	if (l * 4 + sub >= HIST_BUCKETS)
		return HIST_BUCKETS - 1;
	return l * 4 + sub;
}

static void hist_add(struct hist *h, uint64_t ns, uint64_t cycles)
{
	h->bucket[hist_idx(ns)]++;
	h->count++;
	h->sum_ns += ns;
	h->cycles += cycles;
	if (ns > h->max_ns)
		h->max_ns = ns;
}

static void hist_merge(struct hist *dst, const struct hist *src)
{
	int i;

	for (i = 0; i < HIST_BUCKETS; i++)
		dst->bucket[i] += src->bucket[i];
	dst->count += src->count;
	dst->sum_ns += src->sum_ns;
	if (src->max_ns > dst->max_ns)
		dst->max_ns = src->max_ns;
	dst->bytes += src->bytes;
	dst->errors += src->errors;
	dst->entries += src->entries;
	dst->cycles += src->cycles;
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
		cum += h->bucket[i];
		if (cum >= want) {
			unsigned l = (unsigned)i / 4u;
			uint64_t low = l ? (1ull << (l - 1)) : 0;
			uint64_t high = l ? (1ull << l) : 1;

			return low + (high - low) / 2;
		}
	}
	return h->max_ns;
}

static void diag_error(int op, const char *path, int err)
{
	int c;

	pthread_mutex_lock(&diag_mu);
	c = diag_counts[op]++;
	if (c < DIAG_LIMIT) {
		fprintf(stderr, "fs_body_bench: %s failed for %s: %s\n",
			op_name[op], path, strerror(err));
	} else if (c == DIAG_LIMIT) {
		fprintf(stderr,
			"fs_body_bench: %s: further errors suppressed\n",
			op_name[op]);
	}
	pthread_mutex_unlock(&diag_mu);
}

static void record_error(struct hist *h, int op, const char *path, int err)
{
	h->errors++;
	diag_error(op, path, err);
}

static int barrier_init(struct barrier *b, int n)
{
	int rc;

	rc = pthread_mutex_init(&b->m, NULL);
	if (rc != 0)
		return rc;
	rc = pthread_cond_init(&b->c, NULL);
	if (rc != 0) {
		pthread_mutex_destroy(&b->m);
		return rc;
	}
	b->n = n;
	b->count = 0;
	b->generation = 0;
	b->aborted = 0;
	return 0;
}

static void barrier_abort(struct barrier *b)
{
	pthread_mutex_lock(&b->m);
	b->aborted = 1;
	b->generation++;
	pthread_cond_broadcast(&b->c);
	pthread_mutex_unlock(&b->m);
}

static int barrier_wait(struct barrier *b)
{
	unsigned long gen;
	int rc = 0;

	pthread_mutex_lock(&b->m);
	if (b->aborted) {
		pthread_mutex_unlock(&b->m);
		return -1;
	}
	gen = b->generation;
	if (++b->count == b->n) {
		b->count = 0;
		b->generation++;
		pthread_cond_broadcast(&b->c);
	} else {
		while (gen == b->generation && !b->aborted)
			pthread_cond_wait(&b->c, &b->m);
		if (b->aborted)
			rc = -1;
	}
	pthread_mutex_unlock(&b->m);
	return rc;
}

static void barrier_destroy(struct barrier *b)
{
	pthread_mutex_destroy(&b->m);
	pthread_cond_destroy(&b->c);
}

static int make_dir(const char *path)
{
	struct stat st;

	if (mkdir(path, 0755) == 0)
		return 0;
	if (errno == EEXIST) {
		if (stat(path, &st) == 0 && S_ISDIR(st.st_mode))
			return 0;
		fprintf(stderr,
			"fs_body_bench: %s exists but is not a directory\n",
			path);
		return -1;
	}
	fprintf(stderr, "fs_body_bench: mkdir %s failed: %s\n", path,
		strerror(errno));
	return -1;
}

static int fill_file_path(const struct worker *w, char *buf, size_t len,
			  uint64_t i)
{
	int td = w->shared ? 0 : w->tid;
	uint64_t idx = w->shared ?
		(uint64_t)w->tid * w->nfiles + i : i;
	int n;

	if (w->layout) {
		n = snprintf(buf, len, "%s/t%02d/d%03" PRIu64 "/f%07" PRIu64,
			     w->root, td, i % w->dirs, idx);
	} else {
		n = snprintf(buf, len, "%s/t%02d/f%07" PRIu64,
			     w->root, td, idx);
	}
	if (n < 0 || (size_t)n >= len) {
		errno = ENAMETOOLONG;
		return -1;
	}
	return 0;
}

static int fill_dir_path(const struct worker *w, char *buf, size_t len,
			 uint64_t d)
{
	int td = w->shared ? 0 : w->tid;
	int n;

	if (w->layout) {
		n = snprintf(buf, len, "%s/t%02d/d%03" PRIu64, w->root, td, d);
	} else {
		(void)d;
		n = snprintf(buf, len, "%s/t%02d", w->root, td);
	}
	if (n < 0 || (size_t)n >= len) {
		errno = ENAMETOOLONG;
		return -1;
	}
	return 0;
}

static int fill_renamed_path(const char *src, char *dst, size_t len)
{
	int n = snprintf(dst, len, "%s.ren", src);

	if (n < 0 || (size_t)n >= len) {
		errno = ENAMETOOLONG;
		return -1;
	}
	return 0;
}

static void report_path_error(struct worker *w, struct hist *h, int op,
			      uint64_t i, int err)
{
	if (fill_file_path(w, w->path, w->path_len, i) == 0)
		record_error(h, op, w->path, err);
	else
		record_error(h, op, "(path)", err);
}

static int write_all_fd(int fd, const unsigned char *buf, size_t cap,
			uint64_t total)
{
	uint64_t done = 0;

	while (done < total) {
		uint64_t rem = total - done;
		size_t want = rem < (uint64_t)cap ? (size_t)rem : cap;
		ssize_t n = write(fd, buf, want);

		if (n < 0) {
			if (errno == EINTR)
				continue;
			return -1;
		}
		if (n == 0) {
			errno = EIO;
			return -1;
		}
		done += (uint64_t)n;
	}
	return 0;
}

static int pread_all_fd(int fd, unsigned char *buf, size_t cap,
			uint64_t total)
{
	uint64_t done = 0;

	while (done < total) {
		uint64_t rem = total - done;
		size_t want = rem < (uint64_t)cap ? (size_t)rem : cap;
		ssize_t n = pread(fd, buf, want, (off_t)done);

		if (n < 0) {
			if (errno == EINTR)
				continue;
			return -1;
		}
		if (n == 0) {
			errno = EIO;
			return -1;
		}
		done += (uint64_t)n;
	}
	return 0;
}

static int pwrite_all_fd(int fd, const unsigned char *buf, size_t cap,
			 uint64_t total)
{
	uint64_t done = 0;

	while (done < total) {
		uint64_t rem = total - done;
		size_t want = rem < (uint64_t)cap ? (size_t)rem : cap;
		ssize_t n = pwrite(fd, buf, want, (off_t)done);

		if (n < 0) {
			if (errno == EINTR)
				continue;
			return -1;
		}
		if (n == 0) {
			errno = EIO;
			return -1;
		}
		done += (uint64_t)n;
	}
	return 0;
}

static void open_batch(struct worker *w, struct hist *h, int op,
		       uint64_t base, uint64_t cnt, int flags, int *fds)
{
	uint64_t j;

	for (j = 0; j < cnt; j++) {
		int fd;

		fds[j] = -1;
		if (fill_file_path(w, w->path, w->path_len, base + j) < 0) {
			record_error(h, op, "(path)", errno);
			continue;
		}
		fd = open(w->path, flags);
		if (fd < 0) {
			int err = errno;

			record_error(h, op, w->path, err);
			continue;
		}
		fds[j] = fd;
	}
}

static void close_batch(struct worker *w, struct hist *h, int op,
			uint64_t base, uint64_t cnt, int *fds)
{
	uint64_t j;

	for (j = 0; j < cnt; j++) {
		if (fds[j] < 0)
			continue;
		if (close(fds[j]) < 0) {
			int err = errno;

			report_path_error(w, h, op, base + j, err);
		}
		fds[j] = -1;
	}
}

static void phase_create(struct worker *w, struct hist *h)
{
	struct hist *hp = &h[OP_CREATE];
	uint64_t i;

	for (i = 0; i < w->nfiles; i++) {
		uint64_t t0, dt, c0, c1;
		int fd, err = 0, failed = 0;

		if (fill_file_path(w, w->path, w->path_len, i) < 0) {
			record_error(hp, OP_CREATE, "(path)", errno);
			continue;
		}
		t0 = now_ns();
		c0 = rdtsc_now();
		fd = open(w->path, O_CREAT | O_EXCL | O_WRONLY, 0644);
		if (fd < 0) {
			err = errno;
			failed = 1;
		} else {
			if (w->file_size > 0 &&
			    write_all_fd(fd, w->payload, w->chunk,
					 w->file_size) < 0) {
				err = errno;
				failed = 1;
			}
			if (close(fd) < 0 && !failed) {
				err = errno;
				failed = 1;
			}
		}
		c1 = rdtsc_now();
		dt = now_ns() - t0;
		if (!failed) {
			hist_add(hp, dt, c1 - c0);
			hp->bytes += w->file_size;
		} else {
			record_error(hp, OP_CREATE, w->path, err);
		}
	}
}

static void phase_stat(struct worker *w, struct hist *h)
{
	struct hist *hp = &h[OP_STAT];
	uint64_t i;

	for (i = 0; i < w->nfiles; i++) {
		struct stat st;
		uint64_t t0, dt, c0, c1;
		int rc, err = 0;

		if (fill_file_path(w, w->path, w->path_len, i) < 0) {
			record_error(hp, OP_STAT, "(path)", errno);
			continue;
		}
		t0 = now_ns();
		c0 = rdtsc_now();
		rc = stat(w->path, &st);
		c1 = rdtsc_now();
		if (rc < 0)
			err = errno;
		dt = now_ns() - t0;
		if (rc == 0)
			hist_add(hp, dt, c1 - c0);
		else
			record_error(hp, OP_STAT, w->path, err);
	}
}

static void phase_open(struct worker *w, struct hist *h)
{
	struct hist *hp = &h[OP_OPEN];
	uint64_t i;

	for (i = 0; i < w->nfiles; i++) {
		uint64_t t0, dt, c0, c1;
		int fd, err = 0, failed = 0;

		if (fill_file_path(w, w->path, w->path_len, i) < 0) {
			record_error(hp, OP_OPEN, "(path)", errno);
			continue;
		}
		t0 = now_ns();
		c0 = rdtsc_now();
		fd = open(w->path, O_RDONLY);
		if (fd < 0) {
			err = errno;
			failed = 1;
		} else if (close(fd) < 0) {
			err = errno;
			failed = 1;
		}
		c1 = rdtsc_now();
		dt = now_ns() - t0;
		if (!failed)
			hist_add(hp, dt, c1 - c0);
		else
			record_error(hp, OP_OPEN, w->path, err);
	}
}

static void phase_read(struct worker *w, struct hist *h)
{
	struct hist *hp = &h[OP_READ];
	int fds[IO_BATCH];
	uint64_t base = 0;

	if (w->file_size == 0)
		return;
	while (base < w->nfiles) {
		uint64_t rem = w->nfiles - base;
		uint64_t cnt = rem < IO_BATCH ? rem : IO_BATCH;
		uint64_t j;

		open_batch(w, hp, OP_READ, base, cnt, O_RDONLY, fds);
		for (j = 0; j < cnt; j++) {
			uint64_t t0, dt, c0, c1;
			int rc, err = 0;

			if (fds[j] < 0)
				continue;
			t0 = now_ns();
			c0 = rdtsc_now();
			rc = pread_all_fd(fds[j], w->readbuf, w->chunk,
					  w->file_size);
			c1 = rdtsc_now();
			if (rc < 0)
				err = errno;
			dt = now_ns() - t0;
			if (rc == 0) {
				hist_add(hp, dt, c1 - c0);
				hp->bytes += w->file_size;
			} else {
				report_path_error(w, hp, OP_READ, base + j,
						  err);
			}
		}
		close_batch(w, hp, OP_READ, base, cnt, fds);
		base += cnt;
	}
}

static void phase_read_path(struct worker *w, struct hist *h)
{
	struct hist *hp = &h[OP_READ_PATH];
	uint64_t i;

	if (w->file_size == 0)
		return;
	for (i = 0; i < w->nfiles; i++) {
		uint64_t t0, dt, c0, c1;
		int fd, err = 0, failed = 0;

		if (fill_file_path(w, w->path, w->path_len, i) < 0) {
			record_error(hp, OP_READ_PATH, "(path)", errno);
			continue;
		}
		t0 = now_ns();
		c0 = rdtsc_now();
		fd = open(w->path, O_RDONLY);
		if (fd < 0) {
			err = errno;
			failed = 1;
		} else {
			if (pread_all_fd(fd, w->readbuf, w->chunk,
					 w->file_size) < 0) {
				err = errno;
				failed = 1;
			}
			if (close(fd) < 0 && !failed) {
				err = errno;
				failed = 1;
			}
		}
		c1 = rdtsc_now();
		dt = now_ns() - t0;
		if (!failed) {
			hist_add(hp, dt, c1 - c0);
			hp->bytes += w->file_size;
		} else {
			record_error(hp, OP_READ_PATH, w->path, err);
		}
	}
}

static void phase_write(struct worker *w, struct hist *h)
{
	struct hist *hp = &h[OP_WRITE];
	int fds[IO_BATCH];
	uint64_t base = 0;

	if (w->file_size == 0)
		return;
	while (base < w->nfiles) {
		uint64_t rem = w->nfiles - base;
		uint64_t cnt = rem < IO_BATCH ? rem : IO_BATCH;
		uint64_t j;

		open_batch(w, hp, OP_WRITE, base, cnt, O_RDWR, fds);
		for (j = 0; j < cnt; j++) {
			uint64_t t0, dt, c0, c1;
			int rc, err = 0;

			if (fds[j] < 0)
				continue;
			t0 = now_ns();
			c0 = rdtsc_now();
			rc = pwrite_all_fd(fds[j], w->payload, w->chunk,
					   w->file_size);
			c1 = rdtsc_now();
			if (rc < 0)
				err = errno;
			dt = now_ns() - t0;
			if (rc == 0) {
				hist_add(hp, dt, c1 - c0);
				hp->bytes += w->file_size;
			} else {
				report_path_error(w, hp, OP_WRITE, base + j,
						  err);
			}
		}
		close_batch(w, hp, OP_WRITE, base, cnt, fds);
		base += cnt;
	}
}

static void phase_readdir(struct worker *w, struct hist *h)
{
	struct hist *hp = &h[OP_READDIR];
	uint64_t ndirs = w->layout ? w->dirs : 1;
	uint64_t d;

	for (d = 0; d < ndirs; d++) {
		uint64_t t0, dt, c0, c1, entries = 0;
		DIR *dp;
		struct dirent *de;
		int err = 0, failed = 0;

		if (fill_dir_path(w, w->path, w->path_len, d) < 0) {
			record_error(hp, OP_READDIR, "(path)", errno);
			continue;
		}
		t0 = now_ns();
		c0 = rdtsc_now();
		dp = opendir(w->path);
		if (!dp) {
			err = errno;
			failed = 1;
		} else {
			errno = 0;
			while ((de = readdir(dp)) != NULL)
				entries++;
			if (errno != 0) {
				err = errno;
				failed = 1;
			}
			if (closedir(dp) < 0 && !failed) {
				err = errno;
				failed = 1;
			}
		}
		c1 = rdtsc_now();
		dt = now_ns() - t0;
		if (!failed) {
			hist_add(hp, dt, c1 - c0);
			hp->entries += entries;
		} else {
			record_error(hp, OP_READDIR, w->path, err);
		}
	}
}

static void phase_rename(struct worker *w, struct hist *h)
{
	struct hist *hp = &h[OP_RENAME];
	uint64_t i;

	for (i = 0; i < w->nfiles; i++) {
		uint64_t t0, dt, c0, c1;
		int rc, err = 0;

		if (fill_file_path(w, w->path, w->path_len, i) < 0) {
			record_error(hp, OP_RENAME, "(path)", errno);
			continue;
		}
		if (fill_renamed_path(w->path, w->path2, w->path_len) < 0) {
			record_error(hp, OP_RENAME, w->path, errno);
			continue;
		}
		t0 = now_ns();
		c0 = rdtsc_now();
		rc = rename(w->path, w->path2);
		c1 = rdtsc_now();
		if (rc < 0)
			err = errno;
		dt = now_ns() - t0;
		if (rc == 0)
			hist_add(hp, dt, c1 - c0);
		else
			record_error(hp, OP_RENAME, w->path, err);
	}
}

static void phase_unlink(struct worker *w, struct hist *h)
{
	struct hist *hp = &h[OP_UNLINK];
	int after_rename = (w->op_mask & (1u << OP_RENAME)) != 0;
	uint64_t i;

	for (i = 0; i < w->nfiles; i++) {
		const char *target;
		uint64_t t0, dt, c0, c1;
		int rc, err = 0;

		if (fill_file_path(w, w->path, w->path_len, i) < 0) {
			record_error(hp, OP_UNLINK, "(path)", errno);
			continue;
		}
		target = w->path;
		if (after_rename) {
			if (fill_renamed_path(w->path, w->path2,
					      w->path_len) < 0) {
				record_error(hp, OP_UNLINK, w->path, errno);
				continue;
			}
			target = w->path2;
		}
		t0 = now_ns();
		c0 = rdtsc_now();
		rc = unlink(target);
		c1 = rdtsc_now();
		if (rc < 0)
			err = errno;
		dt = now_ns() - t0;
		if (rc == 0)
			hist_add(hp, dt, c1 - c0);
		else
			record_error(hp, OP_UNLINK, target, err);
	}
}

static void *worker_main(void *p)
{
	struct worker *w = p;
	struct hist *h = w->h;
	int op;

	for (op = 0; op < NUM_OPS; op++) {
		if (!(w->op_mask & (1u << op)))
			continue;
		if (barrier_wait(w->barrier) != 0)
			return NULL;
		switch (op) {
		case OP_CREATE:
			phase_create(w, h);
			break;
		case OP_STAT:
			phase_stat(w, h);
			break;
		case OP_OPEN:
			phase_open(w, h);
			break;
		case OP_READ:
			phase_read(w, h);
			break;
		case OP_READ_PATH:
			phase_read_path(w, h);
			break;
		case OP_WRITE:
			phase_write(w, h);
			break;
		case OP_READDIR:
			phase_readdir(w, h);
			break;
		case OP_RENAME:
			phase_rename(w, h);
			break;
		case OP_UNLINK:
			phase_unlink(w, h);
			break;
		}
		if (barrier_wait(w->barrier) != 0)
			return NULL;
	}
	return NULL;
}

static int parse_u64(const char *s, uint64_t *out)
{
	uint64_t v = 0;
	const unsigned char *p;

	if (!s || !*s)
		return -1;
	for (p = (const unsigned char *)s; *p; p++) {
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

static int parse_ops(const char *s, unsigned int *mask_out)
{
	unsigned int mask = 0;
	const char *p = s;

	if (!s || !*s) {
		fprintf(stderr, "fs_body_bench: empty --ops list\n");
		return -1;
	}
	for (;;) {
		const char *end = strchr(p, ',');
		size_t len = end ? (size_t)(end - p) : strlen(p);
		int found = -1;
		int i;

		while (len > 0 && (*p == ' ' || *p == '\t')) {
			p++;
			len--;
		}
		while (len > 0 && (p[len - 1] == ' ' || p[len - 1] == '\t'))
			len--;
		if (len == 0) {
			fprintf(stderr,
				"fs_body_bench: empty operation in --ops list\n");
			return -1;
		}
		for (i = 0; i < NUM_OPS; i++) {
			if (strlen(op_name[i]) == len &&
			    strncmp(p, op_name[i], len) == 0) {
				found = i;
				break;
			}
		}
		if (found < 0) {
			fprintf(stderr,
				"fs_body_bench: unknown operation in --ops: %.*s\n",
				(int)len, p);
			return -1;
		}
		mask |= 1u << found;
		if (!end)
			break;
		p = end + 1;
	}
	if (mask == 0) {
		fprintf(stderr, "fs_body_bench: empty --ops list\n");
		return -1;
	}
	*mask_out = mask;
	return 0;
}

static void print_report(int threads, const struct hist *hists,
			 unsigned int mask)
{
	int op, first = 1, tid;

	printf("# fs_body_bench root=%s layout=%s dirs=%" PRIu64
	       " shared=%d ops=",
	       opt_root, opt_layout ? "tree" : "flat", opt_dirs, opt_shared);
	for (op = 0; op < NUM_OPS; op++) {
		if (!(mask & (1u << op)))
			continue;
		printf("%s%s", first ? "" : ",", op_name[op]);
		first = 0;
	}
	printf(" threads=%d files_per_thread=%" PRIu64 " file_size=%" PRIu64
	       " io_buf=%" PRIu64 "\n",
	       threads, opt_n, opt_size, opt_io_buf);
	printf("op,threads,files_per_thread,file_size,bytes_per_op,ops,"
	       "bytes,entries,errors,total_ns,mean_ns,p50_ns,p95_ns,"
	       "p99_ns,p999_ns,max_ns,mb_per_s,total_cycles,cycles_per_op\n");

	for (op = 0; op < NUM_OPS; op++) {
		struct hist m;
		uint64_t bytes = 0, cycles_per_op;
		double mean, mbps;
		int data_op;

		if (!(mask & (1u << op)))
			continue;
		memset(&m, 0, sizeof(m));
		for (tid = 0; tid < threads; tid++)
			hist_merge(&m, &hists[(size_t)tid * NUM_OPS + op]);

		data_op = (op == OP_CREATE || op == OP_READ ||
			   op == OP_READ_PATH || op == OP_WRITE);
		if (data_op) {
			if (opt_size != 0 &&
			    m.count > UINT64_MAX / opt_size)
				bytes = UINT64_MAX;
			else
				bytes = m.count * opt_size;
		}
		mean = m.count ? (double)m.sum_ns / (double)m.count : 0.0;
		mbps = (m.sum_ns != 0 && bytes != 0) ?
			((double)bytes * 1e9 / (double)m.sum_ns) /
				(1024.0 * 1024.0) : 0.0;
		cycles_per_op = m.count ? m.cycles / m.count : 0;
		printf("%s,%d,%" PRIu64 ",%" PRIu64 ",%" PRIu64 ",%" PRIu64
		       ",%" PRIu64 ",%" PRIu64 ",%" PRIu64 ",%" PRIu64
		       ",%.3f,%" PRIu64 ",%" PRIu64 ",%" PRIu64 ",%" PRIu64
		       ",%" PRIu64 ",%.3f,%" PRIu64 ",%" PRIu64 "\n",
		       op_name[op], threads, opt_n, opt_size, opt_size,
		       m.count, bytes, m.entries, m.errors, m.sum_ns, mean,
		       hist_pct(&m, 0.50), hist_pct(&m, 0.95),
		       hist_pct(&m, 0.99), hist_pct(&m, 0.999), m.max_ns,
		       mbps, m.cycles, cycles_per_op);
	}
}

int main(int argc, char **argv)
{
	int i, rc;
	size_t path_len, chunk, hcount;
	uint64_t eff64 = 0;
	int needs_read, needs_payload;
	struct worker *workers = NULL;
	struct hist *hists = NULL;
	pthread_t *th = NULL;
	unsigned char *payload = NULL;
	struct barrier barrier;
	int barrier_ready = 0;
	int created = 0, spawn_error = 0, join_error = 0, op_errors = 0;
	int exit_code = 2;
	char *setup_path = NULL;

	for (i = 1; i < argc; i++) {
		const char *a = argv[i];

		if (strcmp(a, "-d") == 0 && i + 1 < argc) {
			opt_root = argv[++i];
		} else if (strcmp(a, "-n") == 0 && i + 1 < argc) {
			if (parse_u64(argv[++i], &opt_n) != 0) {
				fprintf(stderr, "fs_body_bench: invalid -n\n");
				return 2;
			}
		} else if (strcmp(a, "-t") == 0 && i + 1 < argc) {
			uint64_t v;

			if (parse_u64(argv[++i], &v) != 0 || v < 1 ||
			    v > (uint64_t)INT_MAX) {
				fprintf(stderr, "fs_body_bench: invalid -t\n");
				return 2;
			}
			opt_t = (int)v;
		} else if (strcmp(a, "-s") == 0 && i + 1 < argc) {
			if (parse_u64(argv[++i], &opt_size) != 0 ||
			    opt_size > (uint64_t)INT64_MAX) {
				fprintf(stderr, "fs_body_bench: invalid -s\n");
				return 2;
			}
		} else if (strcmp(a, "--dirs") == 0 && i + 1 < argc) {
			if (parse_u64(argv[++i], &opt_dirs) != 0 ||
			    opt_dirs < 1) {
				fprintf(stderr,
					"fs_body_bench: invalid --dirs\n");
				return 2;
			}
		} else if (strcmp(a, "--layout") == 0 && i + 1 < argc) {
			const char *v = argv[++i];

			if (strcmp(v, "tree") == 0)
				opt_layout = 1;
			else if (strcmp(v, "flat") == 0)
				opt_layout = 0;
			else {
				fprintf(stderr,
					"fs_body_bench: invalid --layout: %s\n",
					v);
				return 2;
			}
		} else if (strcmp(a, "--shared") == 0) {
			opt_shared = 1;
		} else if (strcmp(a, "--ops") == 0 && i + 1 < argc) {
			if (parse_ops(argv[++i], &opt_mask) != 0)
				return 2;
		} else if (strcmp(a, "--io-buf") == 0 && i + 1 < argc) {
			if (parse_u64(argv[++i], &opt_io_buf) != 0 ||
			    opt_io_buf < 1) {
				fprintf(stderr,
					"fs_body_bench: invalid --io-buf\n");
				return 2;
			}
		} else if (strcmp(a, "-h") == 0 ||
			   strcmp(a, "--help") == 0) {
			usage(stdout);
			return 0;
		} else {
			fprintf(stderr,
				"fs_body_bench: invalid or incomplete option: %s\n",
				a);
			usage(stderr);
			return 2;
		}
	}

	if (!opt_root) {
		fprintf(stderr, "fs_body_bench: -d ROOT is required\n");
		usage(stderr);
		return 2;
	}
	if (opt_n > UINT64_MAX / (uint64_t)opt_t) {
		fprintf(stderr,
			"fs_body_bench: files_per_thread * threads overflows\n");
		return 2;
	}

	if (strlen(opt_root) > SIZE_MAX - 160) {
		fprintf(stderr, "fs_body_bench: root path is too long\n");
		return 2;
	}
	path_len = strlen(opt_root) + 160;

	if (opt_size > 0) {
		eff64 = opt_size < opt_io_buf ? opt_size : opt_io_buf;
		if (eff64 > (uint64_t)SIZE_MAX) {
			fprintf(stderr, "fs_body_bench: I/O buffer too large\n");
			return 2;
		}
		chunk = (size_t)eff64;
	} else {
		chunk = 0;
	}
	needs_read = (opt_mask &
		      ((1u << OP_READ) | (1u << OP_READ_PATH))) != 0;
	needs_payload = (opt_mask &
			 ((1u << OP_CREATE) | (1u << OP_WRITE))) != 0;

	/* Create root, thread dirs and layout dirs before any phase. */
	setup_path = malloc(path_len);
	if (!setup_path) {
		fprintf(stderr, "fs_body_bench: malloc failed for setup path\n");
		return 2;
	}
	if (make_dir(opt_root) != 0) {
		free(setup_path);
		return 2;
	}
	{
		int tdirs = opt_shared ? 1 : opt_t;
		uint64_t td, d;

		for (td = 0; td < (uint64_t)tdirs; td++) {
			int n;

			n = snprintf(setup_path, path_len, "%s/t%02d",
				     opt_root, (int)td);
			if (n < 0 || (size_t)n >= path_len ||
			    make_dir(setup_path) != 0) {
				fprintf(stderr,
					"fs_body_bench: cannot create thread dir\n");
				free(setup_path);
				return 2;
			}
			if (!opt_layout)
				continue;
			for (d = 0; d < opt_dirs; d++) {
				n = snprintf(setup_path, path_len,
					     "%s/t%02d/d%03" PRIu64, opt_root,
					     (int)td, d);
				if (n < 0 || (size_t)n >= path_len ||
				    make_dir(setup_path) != 0) {
					fprintf(stderr,
						"fs_body_bench: cannot create layout dir\n");
					free(setup_path);
					return 2;
				}
			}
		}
	}
	free(setup_path);
	setup_path = NULL;

	if ((size_t)opt_t > SIZE_MAX / NUM_OPS / sizeof(*hists)) {
		fprintf(stderr, "fs_body_bench: histogram allocation too big\n");
		return 2;
	}
	hcount = (size_t)opt_t * (size_t)NUM_OPS;
	th = calloc((size_t)opt_t, sizeof(*th));
	workers = calloc((size_t)opt_t, sizeof(*workers));
	hists = calloc(hcount, sizeof(*hists));
	if (!th || !workers || !hists) {
		fprintf(stderr, "fs_body_bench: allocation failed\n");
		goto cleanup;
	}
	if (needs_payload && chunk > 0) {
		payload = malloc(chunk);
		if (!payload) {
			fprintf(stderr,
				"fs_body_bench: allocation failed for payload\n");
			goto cleanup;
		}
		memset(payload, 'x', chunk);
	}
	for (i = 0; i < opt_t; i++) {
		struct worker *w = &workers[i];

		w->tid = i;
		w->nfiles = opt_n;
		w->file_size = opt_size;
		w->chunk = chunk;
		w->layout = opt_layout;
		w->dirs = opt_dirs;
		w->shared = opt_shared;
		w->root = opt_root;
		w->path_len = path_len;
		w->op_mask = opt_mask;
		w->barrier = &barrier;
		w->h = &hists[(size_t)i * NUM_OPS];
		w->payload = payload;
		w->path = malloc(path_len);
		w->path2 = malloc(path_len);
		if (!w->path || !w->path2) {
			fprintf(stderr,
				"fs_body_bench: allocation failed for paths\n");
			goto cleanup;
		}
		if (needs_read && chunk > 0) {
			w->readbuf = malloc(chunk);
			if (!w->readbuf) {
				fprintf(stderr,
					"fs_body_bench: allocation failed for read buffer\n");
				goto cleanup;
			}
		}
	}

	rc = barrier_init(&barrier, opt_t);
	if (rc != 0) {
		fprintf(stderr, "fs_body_bench: barrier init failed: %s\n",
			strerror(rc));
		goto cleanup;
	}
	barrier_ready = 1;

	for (i = 0; i < opt_t; i++) {
		rc = pthread_create(&th[i], NULL, worker_main, &workers[i]);
		if (rc != 0) {
			fprintf(stderr,
				"fs_body_bench: pthread_create failed: %s\n",
				strerror(rc));
			spawn_error = 1;
			barrier_abort(&barrier);
			break;
		}
		created++;
	}
	for (i = 0; i < created; i++) {
		rc = pthread_join(th[i], NULL);
		if (rc != 0) {
			fprintf(stderr,
				"fs_body_bench: pthread_join failed: %s\n",
				strerror(rc));
			join_error = 1;
		}
	}

	for (i = 0; i < opt_t; i++) {
		int op;

		for (op = 0; op < NUM_OPS; op++)
			op_errors += (int)hists[(size_t)i * NUM_OPS + op].errors;
	}

	if (!spawn_error && !join_error) {
		print_report(opt_t, hists, opt_mask);
		exit_code = op_errors != 0 ? 2 : 0;
	} else {
		exit_code = 2;
	}

cleanup:
	if (barrier_ready)
		barrier_destroy(&barrier);
	free(setup_path);
	if (workers) {
		for (i = 0; i < opt_t; i++) {
			free(workers[i].path);
			free(workers[i].path2);
			free(workers[i].readbuf);
		}
	}
	free(payload);
	free(hists);
	free(workers);
	free(th);
	return exit_code;
}
