/*
 * fs_body_par: isolate shared-state contention for FS-body evaluation.
 *
 * Modes separate same inode, distinct inodes in one directory, and distinct
 * directories so per-mount locks, directory tables, and the single backing
 * inode can be told apart. Timed loops contain only the syscall of interest.
 *
 * Usage: fs_body_par -d ROOT --mode MODE [-t THREADS] [-n ITERS]
 *                    [-s SIZE]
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

#define STATS_DIR "/sys/module/rustfs_probe/parameters/"
static int opt_stats;
static int opt_pin;
static unsigned long long st_locks, st_extents, st_backing, st_copy_events,
	st_copy_bytes, st_bounce, st_temp, st_wait;
static int st_contended;

static void write_stat_reset(const char *name)
{
	char path[256];
	FILE *f;

	snprintf(path, sizeof(path), "%s%s", STATS_DIR, name);
	f = fopen(path, "w");
	if (f) {
		fputs("1\n", f);
		fclose(f);
	}
}

static void read_stat_params(void)
{
	char path[256], buf[256];
	FILE *f;

	st_locks = st_extents = st_backing = st_copy_events = 0;
	st_copy_bytes = st_bounce = st_temp = st_wait = 0;
	st_contended = 0;
	if (!opt_stats)
		return;
	snprintf(path, sizeof(path), "%srustfs_data_stats", STATS_DIR);
	f = fopen(path, "r");
	if (f) {
		if (fgets(buf, sizeof(buf), f)) {
			sscanf(buf,
			       "locks=%llu extents=%llu backing_calls=%llu copy_events=%llu copy_bytes=%llu bounce_bytes=%llu temp_alloc_bytes=%llu",
			       &st_locks, &st_extents, &st_backing, &st_copy_events,
			       &st_copy_bytes, &st_bounce, &st_temp);
		}
		fclose(f);
	}
	snprintf(path, sizeof(path), "%srustfs_lock_stats", STATS_DIR);
	f = fopen(path, "r");
	if (f) {
		if (fgets(buf, sizeof(buf), f))
			sscanf(buf, "contended=%d wait_ns=%lld", &st_contended,
			       (long long *)&st_wait);
		fclose(f);
	}
}

enum mode {
	M_SAME_FILE_READ,
	M_SAME_FILE_WRITE,
	M_SAME_FILE_WRITE_OFF,
	M_SAME_DIR_INODE_READ,
	M_SAME_DIR_INODE_WRITE,
	M_DIFF_INODE_READ,
	M_DIFF_INODE_WRITE,
	M_SAME_DIR_CREATE,
	M_DIFF_DIR_CREATE,
	M_SAME_DIR_RENAME,
	M_DIFF_DIR_RENAME,
	M_SAME_DIR_UNLINK,
	M_DIFF_DIR_UNLINK,
	M_NUM
};

static const char *const mode_name[M_NUM] = {
	"same_file_read", "same_file_write", "same_file_write_off",
	"same_dir_inode_read", "same_dir_inode_write",
	"diff_inode_read", "diff_inode_write",
	"same_dir_create", "diff_dir_create",
	"same_dir_rename", "diff_dir_rename",
	"same_dir_unlink", "diff_dir_unlink",
};

struct barrier {
	pthread_mutex_t m;
	pthread_cond_t c;
	int n;
	int count;
	unsigned long generation;
};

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
	return 0;
}

static void barrier_wait(struct barrier *b)
{
	unsigned long gen;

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

struct worker {
	int tid;
	int threads;
	uint64_t iters;
	uint64_t size;
	enum mode mode;
	const char *root;
	struct barrier *start;
	struct barrier *end;
	int fd;
	unsigned char *buf;
	char **paths;
	char **paths2;
	uint64_t total_ns;
	uint64_t errors;
};

static uint64_t now_ns(void)
{
	struct timespec ts;

	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (uint64_t)ts.tv_sec * 1000000000ull + (uint64_t)ts.tv_nsec;
}

static int mkdir_p(const char *path)
{
	struct stat st;

	if (mkdir(path, 0755) == 0)
		return 0;
	if (errno == EEXIST && stat(path, &st) == 0 && S_ISDIR(st.st_mode))
		return 0;
	return -1;
}

static int write_full(int fd, const void *buf, size_t len)
{
	const unsigned char *p = buf;
	size_t done = 0;

	while (done < len) {
		ssize_t n = write(fd, p + done, len - done);

		if (n < 0) {
			if (errno == EINTR)
				continue;
			return -1;
		}
		if (n == 0)
			return -1;
		done += (size_t)n;
	}
	return 0;
}

static int pread_full(int fd, void *buf, size_t len, off_t off)
{
	unsigned char *p = buf;
	size_t done = 0;

	while (done < len) {
		ssize_t n = pread(fd, p + done, len - done, off + (off_t)done);

		if (n < 0) {
			if (errno == EINTR)
				continue;
			return -1;
		}
		if (n == 0)
			return -1;
		done += (size_t)n;
	}
	return 0;
}

static int pwrite_full(int fd, const void *buf, size_t len, off_t off)
{
	const unsigned char *p = buf;
	size_t done = 0;

	while (done < len) {
		ssize_t n = pwrite(fd, p + done, len - done, off + (off_t)done);

		if (n < 0) {
			if (errno == EINTR)
				continue;
			return -1;
		}
		if (n == 0)
			return -1;
		done += (size_t)n;
	}
	return 0;
}

static void pin_to_tid(int tid)
{
#ifdef __linux__
	long ncpu = sysconf(_SC_NPROCESSORS_ONLN);
	cpu_set_t set;

	if (ncpu <= 0)
		return;
	CPU_ZERO(&set);
	CPU_SET((size_t)(tid % (int)ncpu), &set);
	(void)pthread_setaffinity_np(pthread_self(), sizeof(set), &set);
#else
	(void)tid;
#endif
}

static void fmt_path(char *dst, size_t len, const char *root, int dir,
		     const char *prefix, int tid, uint64_t i)
{
	if (dir < 0)
		snprintf(dst, len, "%s/%s%d-%" PRIu64, root, prefix, tid, i);
	else
		snprintf(dst, len, "%s/t%02d/%s%02d-%" PRIu64, root, dir,
			 prefix, tid, i);
}

static int mode_is_create(enum mode m)
{
	return m == M_SAME_DIR_CREATE || m == M_DIFF_DIR_CREATE;
}

static int mode_is_rename(enum mode m)
{
	return m == M_SAME_DIR_RENAME || m == M_DIFF_DIR_RENAME;
}

static int mode_is_unlink(enum mode m)
{
	return m == M_SAME_DIR_UNLINK || m == M_DIFF_DIR_UNLINK;
}

static int mode_is_read(enum mode m)
{
	return m == M_SAME_FILE_READ || m == M_SAME_DIR_INODE_READ ||
	       m == M_DIFF_INODE_READ;
}

static int mode_is_write(enum mode m)
{
	return m == M_SAME_FILE_WRITE || m == M_SAME_FILE_WRITE_OFF ||
	       m == M_SAME_DIR_INODE_WRITE || m == M_DIFF_INODE_WRITE;
}

struct setup_file_arg {
	char *path;
	int tid;
	size_t size;
	const unsigned char *zero;
	int err;
};

static void *setup_inode_file(void *arg)
{
	struct setup_file_arg *a = arg;
	int fd;

	if (opt_pin)
		pin_to_tid(a->tid);
	fd = open(a->path, O_CREAT | O_TRUNC | O_RDWR, 0644);
	if (fd < 0 || write_full(fd, a->zero, a->size) != 0 ||
	    close(fd) < 0)
		a->err = 1;
	return NULL;
}

static void *worker_main(void *arg)
{
	struct worker *w = arg;
	uint64_t i;
	int rc = 0;
	int ok = 1;

	if (opt_pin)
		pin_to_tid(w->tid);
	int dir = (w->mode == M_DIFF_INODE_READ ||
		   w->mode == M_DIFF_INODE_WRITE ||
		   w->mode == M_DIFF_DIR_CREATE ||
		   w->mode == M_DIFF_DIR_RENAME ||
		   w->mode == M_DIFF_DIR_UNLINK) ? w->tid : 0;
	size_t plen = strlen(w->root) + 96;

	if (mode_is_read(w->mode) || mode_is_write(w->mode)) {
		char path[512 + 96];
		int fd;

		if (w->mode == M_SAME_FILE_READ || w->mode == M_SAME_FILE_WRITE ||
		    w->mode == M_SAME_FILE_WRITE_OFF)
			snprintf(path, sizeof(path), "%s/shared.bin", w->root);
		else
			snprintf(path, sizeof(path), "%s/t%02d/file%02d", w->root,
				 dir, w->tid);
		fd = open(path, (mode_is_read(w->mode) ? O_RDONLY : O_RDWR));
		if (fd < 0) {
			w->errors++;
			ok = 0;
		} else {
			w->fd = fd;
			w->buf = malloc((size_t)w->size);
			if (!w->buf) {
				w->errors++;
				ok = 0;
			} else {
				memset(w->buf, (int)(0x41 + w->tid), (size_t)w->size);
			}
		}
	} else if (mode_is_create(w->mode) || mode_is_rename(w->mode) ||
		   mode_is_unlink(w->mode)) {
		w->paths = calloc((size_t)w->iters, sizeof(char *));
		w->paths2 = calloc((size_t)w->iters, sizeof(char *));
		if (!w->paths || !w->paths2) {
			w->errors++;
			ok = 0;
		} else {
			for (i = 0; i < w->iters; i++) {
				w->paths[i] = malloc(plen);
				w->paths2[i] = malloc(plen);
				if (!w->paths[i] || !w->paths2[i]) {
					w->errors++;
					ok = 0;
					break;
				}
				fmt_path(w->paths[i], plen, w->root, dir,
					 mode_is_rename(w->mode) ? "f" :
					 mode_is_unlink(w->mode) ? "u" : "c",
					 w->tid, i);
				if (mode_is_rename(w->mode))
					fmt_path(w->paths2[i], plen, w->root, dir,
						 "g", w->tid, i);
			}
		}
	}

	barrier_wait(w->start);
	if (ok) {
		uint64_t t0 = now_ns();

		for (i = 0; i < w->iters; i++) {
			if (w->mode == M_SAME_FILE_READ ||
			    w->mode == M_SAME_DIR_INODE_READ ||
			    w->mode == M_DIFF_INODE_READ) {
				if (pread_full(w->fd, w->buf, (size_t)w->size, 0) < 0)
					w->errors++;
			} else if (w->mode == M_SAME_FILE_WRITE ||
				   w->mode == M_SAME_DIR_INODE_WRITE ||
				   w->mode == M_DIFF_INODE_WRITE) {
				if (pwrite_full(w->fd, w->buf, (size_t)w->size, 0) < 0)
					w->errors++;
			} else if (w->mode == M_SAME_FILE_WRITE_OFF) {
				off_t off = (off_t)w->tid * (off_t)w->size;

				if (pwrite_full(w->fd, w->buf, (size_t)w->size, off) < 0)
					w->errors++;
			} else if (mode_is_create(w->mode)) {
				int fd = open(w->paths[i],
					      O_CREAT | O_EXCL | O_WRONLY, 0644);

				if (fd < 0) {
					w->errors++;
				} else if (close(fd) < 0) {
					w->errors++;
				}
			} else if (mode_is_rename(w->mode)) {
				if (rename(w->paths[i], w->paths2[i]) < 0)
					w->errors++;
			} else if (mode_is_unlink(w->mode)) {
				if (unlink(w->paths[i]) < 0)
					w->errors++;
			}
		}
		w->total_ns = now_ns() - t0;
	}
	barrier_wait(w->end);
	(void)i;
	return rc == 0 && ok ? NULL : (void *)(intptr_t)-1;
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

int main(int argc, char **argv)
{
	const char *root = NULL;
	const char *mode_s = NULL;
	uint64_t threads = 1, iters = 200, size = 65536;
	enum mode mode = M_NUM;
	int i, fd;
	pthread_t *th;
	struct worker *ws;
	struct barrier start, end;
	uint64_t total_ns = 0, total_ops = 0, total_err = 0;
	size_t plen;
	int rc = 1;
	unsigned char *zero;

	for (i = 1; i < argc; i++) {
		if (strcmp(argv[i], "-d") == 0 && i + 1 < argc) {
			root = argv[++i];
		} else if (strcmp(argv[i], "--mode") == 0 && i + 1 < argc) {
			mode_s = argv[++i];
		} else if (strcmp(argv[i], "-t") == 0 && i + 1 < argc) {
			if (parse_u64(argv[++i], &threads) != 0 || threads < 1 ||
			    threads > 256)
				return 2;
		} else if (strcmp(argv[i], "-n") == 0 && i + 1 < argc) {
			if (parse_u64(argv[++i], &iters) != 0 || iters < 1)
				return 2;
		} else if (strcmp(argv[i], "-s") == 0 && i + 1 < argc) {
			if (parse_u64(argv[++i], &size) != 0 || size < 1 ||
			    size > (1ull << 24))
				return 2;
		} else if (strcmp(argv[i], "--stats") == 0) {
			opt_stats = 1;
		} else if (strcmp(argv[i], "--pin") == 0) {
			opt_pin = 1;
		} else {
			fprintf(stderr, "usage: %s -d ROOT --mode MODE [-t T] "
				"[-n ITERS] [-s SIZE] [--stats] [--pin]\n", argv[0]);
			return 2;
		}
	}
	if (!root || !mode_s)
		return 2;
	for (i = 0; i < M_NUM; i++) {
		if (strcmp(mode_s, mode_name[i]) == 0) {
			mode = (enum mode)i;
			break;
		}
	}
	if (mode == M_NUM)
		return 2;
	if (mkdir_p(root) != 0)
		return 2;

	plen = strlen(root) + 96;
	zero = calloc(1, (size_t)size);
	if (!zero)
		return 2;

	/* Setup directories and files outside the timed region. */
	if (mode == M_SAME_DIR_CREATE || mode == M_SAME_DIR_RENAME ||
	    mode == M_SAME_DIR_UNLINK || mode == M_SAME_DIR_INODE_READ ||
	    mode == M_SAME_DIR_INODE_WRITE || mode == M_DIFF_DIR_CREATE ||
	    mode == M_SAME_FILE_READ || mode == M_SAME_FILE_WRITE ||
	    mode == M_SAME_FILE_WRITE_OFF ||
	    mode == M_DIFF_INODE_READ || mode == M_DIFF_INODE_WRITE) {
		char path[512 + 96];

		if (mode == M_DIFF_INODE_READ ||
		    mode == M_DIFF_INODE_WRITE || mode == M_DIFF_DIR_CREATE) {
			for (i = 0; i < (int)threads; i++) {
				snprintf(path, sizeof(path), "%s/t%02d", root, i);
				if (mkdir_p(path) != 0)
					goto out_free_zero;
			}
		} else {
			snprintf(path, sizeof(path), "%s/t00", root);
			if (mkdir_p(path) != 0)
				goto out_free_zero;
		}
	}
	if (mode == M_SAME_FILE_READ || mode == M_SAME_FILE_WRITE ||
	    mode == M_SAME_FILE_WRITE_OFF) {
		char path[512 + 96];
		uint64_t total = (mode == M_SAME_FILE_WRITE_OFF) ?
			size * threads : size;

		snprintf(path, sizeof(path), "%s/shared.bin", root);
		fd = open(path, O_CREAT | O_TRUNC | O_RDWR, 0644);
		if (fd < 0)
			goto out_free_zero;
		for (uint64_t off = 0; off < total; off += size) {
			uint64_t chunk = (total - off < size) ? total - off : size;

			if (write_full(fd, zero, (size_t)chunk) != 0) {
				close(fd);
				goto out_free_zero;
			}
		}
		close(fd);
	}
	if (mode == M_SAME_DIR_INODE_READ || mode == M_SAME_DIR_INODE_WRITE ||
	    mode == M_DIFF_INODE_READ || mode == M_DIFF_INODE_WRITE) {
		if (opt_pin && (mode == M_DIFF_INODE_READ ||
				mode == M_DIFF_INODE_WRITE)) {
			pthread_t *st = calloc((size_t)threads, sizeof(*st));
			struct setup_file_arg *sa = calloc((size_t)threads,
							  sizeof(*sa));
			int bad = !st || !sa;

			if (!bad) {
				for (i = 0; i < (int)threads; i++) {
					sa[i].path = malloc(plen);
					if (!sa[i].path) {
						bad = 1;
						break;
					}
					snprintf(sa[i].path, plen,
						 "%s/t%02d/file%02d", root, i, i);
					sa[i].tid = i;
					sa[i].size = (size_t)size;
					sa[i].zero = zero;
					if (pthread_create(&st[i], NULL,
							   setup_inode_file,
							   &sa[i]) != 0) {
						sa[i].err = 1;
						st[i] = 0;
					}
				}
				for (i = 0; i < (int)threads; i++) {
					if (st[i])
						pthread_join(st[i], NULL);
					if (sa[i].err)
						bad = 1;
					free(sa[i].path);
				}
			}
			free(st);
			free(sa);
			if (bad)
				goto out_free_zero;
		} else {
			for (i = 0; i < (int)threads; i++) {
				char path[512 + 96];
				int d = (mode == M_DIFF_INODE_READ ||
					 mode == M_DIFF_INODE_WRITE) ? i : 0;

				snprintf(path, sizeof(path), "%s/t%02d/file%02d",
					 root, d, i);
				fd = open(path, O_CREAT | O_TRUNC | O_RDWR, 0644);
				if (fd < 0)
					goto out_free_zero;
				if (write_full(fd, zero, (size_t)size) != 0 ||
				    close(fd) < 0)
					goto out_free_zero;
			}
		}
	}
	if (mode_is_rename(mode) || mode_is_unlink(mode)) {
		int dirs = (mode == M_DIFF_DIR_RENAME ||
			    mode == M_DIFF_DIR_UNLINK) ? (int)threads : 1;

		if (dirs == (int)threads) {
			for (i = 0; i < (int)threads; i++) {
				char path[512 + 96];

				snprintf(path, sizeof(path), "%s/t%02d", root, i);
				if (mkdir_p(path) != 0)
					goto out_free_zero;
			}
		}
		for (int t = 0; t < (int)threads; t++) {
			int d = (mode == M_DIFF_DIR_RENAME ||
				 mode == M_DIFF_DIR_UNLINK) ? t : 0;

			for (uint64_t k = 0; k < iters; k++) {
				char p[512 + 96];

				fmt_path(p, sizeof(p), root, d,
					 mode_is_unlink(mode) ? "u" : "f", t, k);
				fd = open(p, O_CREAT | O_TRUNC | O_WRONLY, 0644);
				if (fd < 0)
					goto out_free_zero;
				close(fd);
			}
		}
	}

	if (opt_stats) {
		write_stat_reset("rustfs_data_stats_reset");
		write_stat_reset("rustfs_lock_stats_reset");
	}
	th = calloc((size_t)threads, sizeof(*th));
	ws = calloc((size_t)threads, sizeof(*ws));
	if (!th || !ws)
		goto out_free_zero;
	barrier_init(&start, (int)threads);
	barrier_init(&end, (int)threads);
	for (i = 0; i < (int)threads; i++) {
		ws[i].tid = i;
		ws[i].threads = (int)threads;
		ws[i].iters = iters;
		ws[i].size = size;
		ws[i].mode = mode;
		ws[i].root = root;
		ws[i].start = &start;
		ws[i].end = &end;
		ws[i].fd = -1;
		if (pthread_create(&th[i], NULL, worker_main, &ws[i]) != 0)
			goto out_threads;
	}
	for (i = 0; i < (int)threads; i++)
		pthread_join(th[i], NULL);
	for (i = 0; i < (int)threads; i++) {
		total_ns += ws[i].total_ns;
		total_err += ws[i].errors;
	}
	read_stat_params();
	/* Cleanup stays outside the timed and counted region. */
	for (i = 0; i < (int)threads; i++) {
		struct worker *w = &ws[i];

		if (mode_is_create(mode) && w->paths) {
			for (uint64_t k = 0; k < w->iters; k++)
				if (w->paths[k])
					unlink(w->paths[k]);
		}
		if (mode_is_rename(mode) && w->paths2) {
			for (uint64_t k = 0; k < w->iters; k++)
				if (w->paths2[k])
					unlink(w->paths2[k]);
		}
		if (w->buf)
			free(w->buf);
		if (w->fd >= 0)
			close(w->fd);
		if (w->paths) {
			for (uint64_t k = 0; k < w->iters; k++)
				free(w->paths[k]);
			free(w->paths);
		}
		if (w->paths2) {
			for (uint64_t k = 0; k < w->iters; k++)
				free(w->paths2[k]);
			free(w->paths2);
		}
	}
	total_ops = threads * iters;
	{
		double mean = total_ops ? (double)total_ns / (double)total_ops : 0.0;
		double bytes = (double)threads * (double)iters * (double)size;
		double mbps = total_ns ? bytes * 1e9 / (double)total_ns / (1024.0 * 1024.0) : 0.0;

		printf("mode,threads,ops,bytes,mean_ns,mb_per_s,errors,locks,extents,backing_calls,copy_events,copy_bytes,bounce_bytes,temp_alloc_bytes,lock_contended,lock_wait_ns\n");
		printf("%s,%" PRIu64 ",%" PRIu64 ",%.0f,%.3f,%.3f,%" PRIu64
		       ",%llu,%llu,%llu,%llu,%llu,%llu,%llu,%d,%llu\n",
		       mode_name[mode], threads, total_ops, bytes, mean, mbps,
		       total_err, st_locks, st_extents, st_backing, st_copy_events,
		       st_copy_bytes, st_bounce, st_temp, st_contended, st_wait);
	}
	rc = total_err ? 1 : 0;
out_threads:
	barrier_destroy(&start);
	barrier_destroy(&end);
	free(th);
	free(ws);
out_free_zero:
	free(zero);
	return rc;
}
