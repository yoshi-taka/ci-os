/*
 * io_probe: focused sequential-read / write / fsync / dirty-scope probe.
 *
 * This is an evaluation instrument, not part of the filesystem product.
 * It reports wall time, process CPU (user/sys), syscall counts, and bytes.
 * Compile: cc -O2 -Wall -Wextra -o io_probe io_probe.c
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <time.h>
#include <unistd.h>

static uint64_t now_ns(void)
{
	struct timespec ts;
	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (uint64_t)ts.tv_sec * 1000000000ull + (uint64_t)ts.tv_nsec;
}

static void cpu_ns(uint64_t *user, uint64_t *sys)
{
	struct rusage r;
	getrusage(RUSAGE_SELF, &r);
	*user = (uint64_t)r.ru_utime.tv_sec * 1000000000ull + (uint64_t)r.ru_utime.tv_usec * 1000ull;
	*sys = (uint64_t)r.ru_stime.tv_sec * 1000000000ull + (uint64_t)r.ru_stime.tv_usec * 1000ull;
}

static long long meminfo_dirty_kb(void)
{
	FILE *f = fopen("/proc/meminfo", "r");
	char line[256];
	long long v = -1;
	if (!f) return -1;
	while (fgets(line, sizeof(line), f)) {
		long long x;
		if (sscanf(line, "Dirty: %lld kB", &x) == 1) { v = x; break; }
	}
	fclose(f);
	return v;
}

static long long disk_write_bytes(void)
{
	FILE *f = fopen("/proc/diskstats", "r");
	char line[512];
	long long total = 0;
	if (!f) return -1;
	while (fgets(line, sizeof(line), f)) {
		char dev[64];
		unsigned long long rd, rdm, rds, rdt, wr, wrm, wrs, wrt, inflight, ioms, wms;
		if (sscanf(line, "%*d %*d %63s %llu %llu %llu %llu %llu %llu %llu %llu %llu %llu %llu",
			   dev, &rd, &rdm, &rds, &rdt, &wr, &wrm, &wrs, &wrt, &inflight, &ioms, &wms) >= 12) {
			total += (long long)wrs * 512;
		}
	}
	fclose(f);
	return total;
}

static void *xalloc(size_t n)
{
	void *p = NULL;
	if (posix_memalign(&p, 4096, n) != 0 || !p) {
		fprintf(stderr, "allocation failed\n");
		exit(2);
	}
	memset(p, 0x5a, n);
	return p;
}

static int write_all(int fd, const unsigned char *buf, size_t len, off_t off,
		     int use_pread, uint64_t *calls)
{
	size_t done = 0;
	while (done < len) {
		size_t want = len - done;
		ssize_t n = use_pread ? pwrite(fd, buf, want, off + (off_t)done)
					  : write(fd, buf, want);
		if (calls) (*calls)++;
		if (n < 0) {
			if (errno == EINTR) continue;
			return -1;
		}
		if (n == 0) { errno = EIO; return -1; }
		done += (size_t)n;
	}
	return 0;
}

static int cmd_prepare(int argc, char **argv)
{
	const char *path = NULL;
	uint64_t size = 0, chunk = 1048576;
	int do_sync = 0;
	for (int i = 0; i < argc; i++) {
		if (!strcmp(argv[i], "--path") && i + 1 < argc) path = argv[++i];
		else if (!strcmp(argv[i], "--size") && i + 1 < argc) size = strtoull(argv[++i], NULL, 10);
		else if (!strcmp(argv[i], "--chunk") && i + 1 < argc) chunk = strtoull(argv[++i], NULL, 10);
		else if (!strcmp(argv[i], "--fsync")) do_sync = 1;
	}
	if (!path || !size) { fprintf(stderr, "prepare needs --path and --size\n"); return 2; }
	if (chunk > size) chunk = size;
	unsigned char *buf = xalloc((size_t)chunk);
	int fd = open(path, O_CREAT | O_TRUNC | O_RDWR, 0644);
	if (fd < 0) { perror("open"); return 1; }
	uint64_t calls = 0, t0 = now_ns(), u0, s0, u1, s1;
	cpu_ns(&u0, &s0);
	int rc = 0;
	for (uint64_t off = 0; off < size; off += chunk) {
		size_t len = (size - off < chunk) ? (size_t)(size - off) : (size_t)chunk;
		if (write_all(fd, buf, len, (off_t)off, 1, &calls) != 0) { rc = 1; break; }
	}
	cpu_ns(&u1, &s1);
	uint64_t t1 = now_ns();
	int sync_rc = 0;
	if (!rc && do_sync && fsync(fd) != 0) sync_rc = 1;
	close(fd);
	printf("mode=prepare,bytes=%" PRIu64 ",calls=%" PRIu64 ",rc=%d,sync_rc=%d,wall_ns=%" PRIu64 ",user_ns=%" PRIu64 ",sys_ns=%" PRIu64 "\n",
	       size, calls, rc, sync_rc, t1 - t0, u1 - u0, s1 - s0);
	free(buf);
	return rc || sync_rc;
}

static int cmd_seqread(int argc, char **argv)
{
	const char *path = NULL;
	uint64_t buf_sz = 1048576, reps = 1, warm = 0;
	for (int i = 0; i < argc; i++) {
		if (!strcmp(argv[i], "--path") && i + 1 < argc) path = argv[++i];
		else if (!strcmp(argv[i], "--buf") && i + 1 < argc) buf_sz = strtoull(argv[++i], NULL, 10);
		else if (!strcmp(argv[i], "--reps") && i + 1 < argc) reps = strtoull(argv[++i], NULL, 10);
		else if (!strcmp(argv[i], "--warm") && i + 1 < argc) warm = strtoull(argv[++i], NULL, 10);
	}
	if (!path || !buf_sz || !reps) { fprintf(stderr, "seqread needs --path --buf --reps\n"); return 2; }
	unsigned char *buf = xalloc((size_t)buf_sz);
	int fd = open(path, O_RDONLY);
	if (fd < 0) { perror("open"); return 1; }
	struct stat st;
	if (fstat(fd, &st) != 0) { perror("fstat"); return 1; }
	uint64_t size = (uint64_t)st.st_size;
	uint64_t bytes = 0, calls = 0, errors = 0;
	int rc = 0;
	for (uint64_t w = 0; w < warm; w++) {
		if (lseek(fd, 0, SEEK_SET) < 0) { rc = 1; break; }
		uint64_t off = 0;
		while (off < size) {
			size_t want = (size - off < buf_sz) ? (size_t)(size - off) : (size_t)buf_sz;
			ssize_t n = read(fd, buf, want);
			if (n < 0) { if (errno == EINTR) continue; errors++; rc = 1; break; }
			if (n == 0) { errors++; rc = 1; break; }
			off += (uint64_t)n;
		}
		if (rc) break;
	}
	uint64_t t0 = now_ns(), u0, s0, u1, s1;
	cpu_ns(&u0, &s0);
	for (uint64_t r = 0; r < reps && !rc; r++) {
		if (lseek(fd, 0, SEEK_SET) < 0) { rc = 1; errors++; break; }
		uint64_t off = 0;
		while (off < size) {
			size_t want = (size - off < buf_sz) ? (size_t)(size - off) : (size_t)buf_sz;
			ssize_t n = read(fd, buf, want);
			calls++;
			if (n < 0) { if (errno == EINTR) continue; errors++; rc = 1; break; }
			if (n == 0) { errors++; rc = 1; break; }
			off += (uint64_t)n;
			bytes += (uint64_t)n;
		}
	}
	cpu_ns(&u1, &s1);
	uint64_t t1 = now_ns();
	double mb_s = (t1 > t0) ? ((double)bytes * 1e9 / (double)(t1 - t0)) / (1024.0 * 1024.0) : 0.0;
	printf("mode=seqread,bytes=%" PRIu64 ",calls=%" PRIu64 ",reps=%" PRIu64 ",errors=%" PRIu64 ",rc=%d,wall_ns=%" PRIu64 ",user_ns=%" PRIu64 ",sys_ns=%" PRIu64 ",mb_s=%.3f\n",
	       bytes, calls, reps, errors, rc, t1 - t0, u1 - u0, s1 - s0, mb_s);
	close(fd);
	free(buf);
	return rc;
}

static int cmd_write_phase(int argc, char **argv)
{
	const char *path = NULL, *sync_mode = "none";
	uint64_t size = 0, chunk = 1048576;
	for (int i = 0; i < argc; i++) {
		if (!strcmp(argv[i], "--path") && i + 1 < argc) path = argv[++i];
		else if (!strcmp(argv[i], "--size") && i + 1 < argc) size = strtoull(argv[++i], NULL, 10);
		else if (!strcmp(argv[i], "--chunk") && i + 1 < argc) chunk = strtoull(argv[++i], NULL, 10);
		else if (!strcmp(argv[i], "--sync") && i + 1 < argc) sync_mode = argv[++i];
	}
	if (!path || !size) { fprintf(stderr, "write_phase needs --path --size\n"); return 2; }
	if (chunk > size) chunk = size;
	unsigned char *buf = xalloc((size_t)chunk);
	int fd = open(path, O_CREAT | O_TRUNC | O_RDWR, 0644);
	if (fd < 0) { perror("open"); return 1; }
	uint64_t calls = 0, t0 = now_ns(), u0, s0, u1, s1;
	cpu_ns(&u0, &s0);
	int rc = 0;
	for (uint64_t off = 0; off < size; off += chunk) {
		size_t len = (size - off < chunk) ? (size_t)(size - off) : (size_t)chunk;
		if (write_all(fd, buf, len, (off_t)off, 1, &calls) != 0) { rc = 1; break; }
	}
	cpu_ns(&u1, &s1);
	uint64_t t1 = now_ns();
	printf("mode=write_phase,phase=write,bytes=%" PRIu64 ",calls=%" PRIu64 ",errors=%d,wall_ns=%" PRIu64 ",user_ns=%" PRIu64 ",sys_ns=%" PRIu64 ",dirty_kb=%lld\n",
	       size, calls, rc, t1 - t0, u1 - u0, s1 - s0, meminfo_dirty_kb());
	if (!rc && strcmp(sync_mode, "none") != 0) {
		uint64_t s0n = now_ns();
		cpu_ns(&u0, &s0);
		int src = 0;
		if (!strcmp(sync_mode, "fsync")) src = fsync(fd);
		else if (!strcmp(sync_mode, "fdatasync")) src = fdatasync(fd);
		else if (!strcmp(sync_mode, "sync")) { sync(); src = 0; }
		else { fprintf(stderr, "unknown sync mode %s\n", sync_mode); return 2; }
		cpu_ns(&u1, &s1);
		uint64_t s1n = now_ns();
		printf("mode=write_phase,phase=sync,kind=%s,errors=%d,wall_ns=%" PRIu64 ",user_ns=%" PRIu64 ",sys_ns=%" PRIu64 ",dirty_kb=%lld\n",
		       sync_mode, src != 0, s1n - s0n, u1 - u0, s1 - s0, meminfo_dirty_kb());
		if (src) rc = 1;
	}
	close(fd);
	free(buf);
	return rc;
}

static int cmp_u64(const void *a, const void *b)
{
	uint64_t x = *(const uint64_t *)a, y = *(const uint64_t *)b;
	return (x > y) - (x < y);
}

static int cmd_sync_loop(int argc, char **argv)
{
	const char *path = NULL, *op = "pwrite_fsync", *pattern = "same";
	uint64_t size = 0, iters = 0, chunk = 4096;
	for (int i = 0; i < argc; i++) {
		if (!strcmp(argv[i], "--path") && i + 1 < argc) path = argv[++i];
		else if (!strcmp(argv[i], "--size") && i + 1 < argc) size = strtoull(argv[++i], NULL, 10);
		else if (!strcmp(argv[i], "--iters") && i + 1 < argc) iters = strtoull(argv[++i], NULL, 10);
		else if (!strcmp(argv[i], "--chunk") && i + 1 < argc) chunk = strtoull(argv[++i], NULL, 10);
		else if (!strcmp(argv[i], "--op") && i + 1 < argc) op = argv[++i];
		else if (!strcmp(argv[i], "--pattern") && i + 1 < argc) pattern = argv[++i];
	}
	if (!path || !iters || !chunk) { fprintf(stderr, "sync_loop needs --path --iters\n"); return 2; }
	unsigned char *buf = xalloc((size_t)chunk);
	int fd = open(path, O_RDWR);
	if (fd < 0) { perror("open"); return 1; }
	struct stat st;
	if (fstat(fd, &st) != 0) { perror("fstat"); return 1; }
	if (size == 0) size = (uint64_t)st.st_size;
	uint64_t *lat = calloc((size_t)iters, sizeof(uint64_t));
	if (!lat) return 2;
	int do_write = !strncmp(op, "pwrite", 6);
	int do_fsync = strstr(op, "fsync") != NULL;
	int do_fdatasync = strstr(op, "fdatasync") != NULL;
	uint64_t t0 = now_ns(), u0, s0, u1, s1, calls = 0, errors = 0;
	cpu_ns(&u0, &s0);
	int rc = 0;
	for (uint64_t i = 0; i < iters; i++) {
		uint64_t a = now_ns();
		if (do_write) {
			off_t off;
			if (!strcmp(pattern, "append")) off = (off_t)(i * chunk);
			else if (!strcmp(pattern, "cyclic") && size > 0) off = (off_t)((i * chunk) % size);
			else off = 0;
			if (write_all(fd, buf, (size_t)chunk, off, 1, &calls) != 0) { errors++; rc = 1; break; }
		}
		if (do_fsync) { if (fsync(fd) != 0) { errors++; rc = 1; } }
		else if (do_fdatasync) { if (fdatasync(fd) != 0) { errors++; rc = 1; } }
		lat[i] = now_ns() - a;
		if (rc) break;
	}
	cpu_ns(&u1, &s1);
	uint64_t t1 = now_ns();
	uint64_t done = 0;
	for (uint64_t i = 0; i < iters; i++) if (lat[i]) done = i + 1;
	if (done) qsort(lat, (size_t)done, sizeof(uint64_t), cmp_u64);
	double wall_s = (double)(t1 - t0) / 1e9;
	double iops = wall_s > 0 ? (double)done / wall_s : 0.0;
	printf("mode=sync_loop,op=%s,pattern=%s,iters=%" PRIu64 ",done=%" PRIu64 ",calls=%" PRIu64 ",errors=%" PRIu64 ",rc=%d,wall_ns=%" PRIu64 ",user_ns=%" PRIu64 ",sys_ns=%" PRIu64 ",iops=%.2f,p50_ns=%" PRIu64 ",p95_ns=%" PRIu64 ",p99_ns=%" PRIu64 ",max_ns=%" PRIu64 "\n",
	       op, pattern, iters, done, calls, errors, rc, t1 - t0, u1 - u0, s1 - s0, iops,
	       done ? lat[(done - 1) / 2] : 0,
	       done ? lat[(uint64_t)((double)(done - 1) * 0.95)] : 0,
	       done ? lat[(uint64_t)((double)(done - 1) * 0.99)] : 0,
	       done ? lat[done - 1] : 0);
	close(fd);
	free(lat);
	free(buf);
	return rc;
}

static int cmd_dirty_scope(int argc, char **argv)
{
	const char *dir = NULL, *sync_mode = "fsync";
	uint64_t nfiles = 32, size = 4096;
	for (int i = 0; i < argc; i++) {
		if (!strcmp(argv[i], "--dir") && i + 1 < argc) dir = argv[++i];
		else if (!strcmp(argv[i], "--nfiles") && i + 1 < argc) nfiles = strtoull(argv[++i], NULL, 10);
		else if (!strcmp(argv[i], "--size") && i + 1 < argc) size = strtoull(argv[++i], NULL, 10);
		else if (!strcmp(argv[i], "--sync") && i + 1 < argc) sync_mode = argv[++i];
	}
	if (!dir || !nfiles) { fprintf(stderr, "dirty_scope needs --dir --nfiles\n"); return 2; }
	unsigned char *buf = xalloc((size_t)size);
	char paths[1024][512];
	if (nfiles > 1024) nfiles = 1024;
	int *fds = calloc((size_t)nfiles, sizeof(int));
	if (!fds) return 2;
	for (uint64_t i = 0; i < nfiles; i++) {
		snprintf(paths[i], sizeof(paths[i]), "%s/dirty-%04" PRIu64, dir, i);
		int fd = open(paths[i], O_CREAT | O_TRUNC | O_RDWR, 0644);
		if (fd < 0) { perror("open dirty"); return 1; }
		buf[0] = (unsigned char)i;
		if (write_all(fd, buf, (size_t)size, 0, 1, NULL) != 0) return 1;
		fsync(fd);
		close(fd);
	}
	sync();
	long long dirty0 = meminfo_dirty_kb();
	for (uint64_t i = 0; i < nfiles; i++) {
		fds[i] = open(paths[i], O_RDWR);
		if (fds[i] < 0) { perror("open dirty rewrite"); return 1; }
		buf[0] = (unsigned char)(i ^ 0x5a);
		if (write_all(fds[i], buf, (size_t)size, 0, 1, NULL) != 0) return 1;
	}
	long long dirty1 = meminfo_dirty_kb();
	uint64_t t0 = now_ns();
	int src = 0;
	if (!strcmp(sync_mode, "fsync")) src = fsync(fds[0]);
	else if (!strcmp(sync_mode, "fdatasync")) src = fdatasync(fds[0]);
	else if (!strcmp(sync_mode, "sync")) { sync(); src = 0; }
	uint64_t t1 = now_ns();
	long long dirty2 = meminfo_dirty_kb();
	printf("mode=dirty_scope,nfiles=%" PRIu64 ",file_bytes=%" PRIu64 ",sync=%s,errors=%d,dirty_before_kb=%lld,dirty_after_writes_kb=%lld,dirty_after_sync_kb=%lld,sync_wall_ns=%" PRIu64 "\n",
	       nfiles, size, sync_mode, src != 0, dirty0, dirty1, dirty2, t1 - t0);
	for (uint64_t i = 0; i < nfiles; i++) if (fds[i] >= 0) close(fds[i]);
	free(fds);
	free(buf);
	return src != 0;
}

static int cmd_dirty_split(int argc, char **argv)
{
	const char *dir = NULL, *sync_mode = "fsync";
	uint64_t size = 1048576;
	for (int i = 0; i < argc; i++) {
		if (!strcmp(argv[i], "--dir") && i + 1 < argc) dir = argv[++i];
		else if (!strcmp(argv[i], "--size") && i + 1 < argc) size = strtoull(argv[++i], NULL, 10);
		else if (!strcmp(argv[i], "--sync") && i + 1 < argc) sync_mode = argv[++i];
	}
	if (!dir || !size) { fprintf(stderr, "dirty_split needs --dir --size\n"); return 2; }
	char pa[512], pb[512];
	snprintf(pa, sizeof(pa), "%s/split-a", dir);
	snprintf(pb, sizeof(pb), "%s/split-b", dir);
	unsigned char *buf = xalloc((size_t)size);
	int fa = open(pa, O_CREAT | O_TRUNC | O_RDWR, 0644);
	int fb = open(pb, O_CREAT | O_TRUNC | O_RDWR, 0644);
	if (fa < 0 || fb < 0) { perror("open dirty_split"); return 1; }
	if (write_all(fa, buf, (size_t)size, 0, 1, NULL) != 0 || fsync(fa) != 0) return 1;
	if (write_all(fb, buf, (size_t)size, 0, 1, NULL) != 0 || fsync(fb) != 0) return 1;
	if (write_all(fa, buf, (size_t)size, (off_t)size, 1, NULL) != 0 || fsync(fa) != 0) return 1;
	sync();
	/* A now has extents separated by B in the backing allocator. */
	buf[0] = 0xa1; if (write_all(fa, buf, (size_t)size, 0, 1, NULL) != 0) return 1;
	buf[0] = 0xb2; if (write_all(fb, buf, (size_t)size, 0, 1, NULL) != 0) return 1;
	long long dw0 = disk_write_bytes();
	long long dirty0 = meminfo_dirty_kb();
	uint64_t t0 = now_ns();
	int src = 0;
	if (!strcmp(sync_mode, "fsync")) src = fsync(fa);
	else if (!strcmp(sync_mode, "fdatasync")) src = fdatasync(fa);
	else if (!strcmp(sync_mode, "sync")) { sync(); src = 0; }
	uint64_t t1 = now_ns();
	long long dw1 = disk_write_bytes();
	long long dirty1 = meminfo_dirty_kb();
	printf("mode=dirty_split,file_bytes=%" PRIu64 ",sync=%s,errors=%d,dirty_before_kb=%lld,dirty_after_kb=%lld,disk_write_before=%lld,disk_write_after=%lld,disk_write_delta=%lld,sync_wall_ns=%" PRIu64 "\n",
	       size, sync_mode, src != 0, dirty0, dirty1, dw0, dw1, dw1 - dw0, t1 - t0);
	close(fa); close(fb); free(buf);
	return src != 0;
}

static int cmd_dir_fsync(int argc, char **argv)
{
	const char *dir = NULL, *sync_mode = "fsync";
	uint64_t nfiles = 16, size = 1048576;
	for (int i = 0; i < argc; i++) {
		if (!strcmp(argv[i], "--dir") && i + 1 < argc) dir = argv[++i];
		else if (!strcmp(argv[i], "--nfiles") && i + 1 < argc) nfiles = strtoull(argv[++i], NULL, 10);
		else if (!strcmp(argv[i], "--size") && i + 1 < argc) size = strtoull(argv[++i], NULL, 10);
		else if (!strcmp(argv[i], "--sync") && i + 1 < argc) sync_mode = argv[++i];
	}
	if (!dir || !nfiles) { fprintf(stderr, "dir_fsync needs --dir --nfiles\n"); return 2; }
	unsigned char *buf = xalloc((size_t)size);
	char paths[256][512];
	if (nfiles > 256) nfiles = 256;
	for (uint64_t i = 0; i < nfiles; i++) {
		snprintf(paths[i], sizeof(paths[i]), "%s/file-%04" PRIu64, dir, i);
		int fd = open(paths[i], O_CREAT | O_TRUNC | O_RDWR, 0644);
		if (fd < 0) { perror("open dir_fsync"); return 1; }
		if (write_all(fd, buf, (size_t)size, 0, 1, NULL) != 0 || fsync(fd) != 0) return 1;
		close(fd);
	}
	sync();
	for (uint64_t i = 0; i < nfiles; i++) {
		int fd = open(paths[i], O_RDWR);
		if (fd < 0) return 1;
		buf[0] = (unsigned char)i;
		if (write_all(fd, buf, (size_t)size, 0, 1, NULL) != 0) return 1;
		close(fd);
	}
	long long dw0 = disk_write_bytes();
	long long dirty0 = meminfo_dirty_kb();
	int dfd = open(dir, O_RDONLY | O_DIRECTORY);
	if (dfd < 0) { perror("open dir"); return 1; }
	uint64_t t0 = now_ns();
	int sync_err = 0;
	if (!strcmp(sync_mode, "fsync")) { if (fsync(dfd) != 0) sync_err = errno; }
	else if (!strcmp(sync_mode, "fdatasync")) { if (fdatasync(dfd) != 0) sync_err = errno; }
	else if (!strcmp(sync_mode, "sync")) { sync(); }
	uint64_t t1 = now_ns();
	long long dw1 = disk_write_bytes();
	long long dirty1 = meminfo_dirty_kb();
	printf("mode=dir_fsync,nfiles=%" PRIu64 ",file_bytes=%" PRIu64 ",sync=%s,errors=%d,errno=%d,dirty_before_kb=%lld,dirty_after_kb=%lld,disk_write_delta=%lld,sync_wall_ns=%" PRIu64 "\n",
	       nfiles, size, sync_mode, sync_err != 0, sync_err, dirty0, dirty1, dw1 - dw0, t1 - t0);
	close(dfd);
	free(buf);
	return 0;
}

int main(int argc, char **argv)
{
	if (argc < 2) {
		fprintf(stderr, "usage: io_probe prepare|seqread|write_phase|sync_loop|dirty_scope|dirty_split|dir_fsync ...\n");
		return 2;
	}
	if (!strcmp(argv[1], "prepare")) return cmd_prepare(argc - 2, argv + 2);
	if (!strcmp(argv[1], "seqread")) return cmd_seqread(argc - 2, argv + 2);
	if (!strcmp(argv[1], "write_phase")) return cmd_write_phase(argc - 2, argv + 2);
	if (!strcmp(argv[1], "sync_loop")) return cmd_sync_loop(argc - 2, argv + 2);
	if (!strcmp(argv[1], "dirty_scope")) return cmd_dirty_scope(argc - 2, argv + 2);
	if (!strcmp(argv[1], "dirty_split")) return cmd_dirty_split(argc - 2, argv + 2);
	if (!strcmp(argv[1], "dir_fsync")) return cmd_dir_fsync(argc - 2, argv + 2);
	fprintf(stderr, "unknown mode %s\n", argv[1]);
	return 2;
}
