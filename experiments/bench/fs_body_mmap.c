/*
 * fs_body_mmap: measure the mmap page-cache path (read_folio / writepages).
 *
 * Usage: fs_body_mmap -d ROOT --op prepare|read|write [-n FILES] [-s SIZE]
 * Output: CSV rows op,files,size,pages,bytes,ns,ns_per_page,errors
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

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
	const char *op = NULL;
	uint64_t files = 64, size = 65536;
	int i;
	char path[512 + 64];
	unsigned char *fill = NULL;
	uint64_t errs = 0;

	for (i = 1; i < argc; i++) {
		if (strcmp(argv[i], "-d") == 0 && i + 1 < argc) {
			root = argv[++i];
		} else if (strcmp(argv[i], "--op") == 0 && i + 1 < argc) {
			op = argv[++i];
		} else if (strcmp(argv[i], "-n") == 0 && i + 1 < argc) {
			if (parse_u64(argv[++i], &files) != 0 || files < 1 ||
			    files > 100000)
				return 2;
		} else if (strcmp(argv[i], "-s") == 0 && i + 1 < argc) {
			if (parse_u64(argv[++i], &size) != 0 || size < 1 ||
			    size > (1ull << 28))
				return 2;
		} else {
			fprintf(stderr, "usage: %s -d ROOT --op prepare|read|write "
				"[-n FILES] [-s SIZE]\n", argv[0]);
			return 2;
		}
	}
	if (!op)
		return 2;
	if (strcmp(op, "anon") == 0) {
		uint64_t pages = (size + 4095) / 4096;
		uint64_t total_pages = files * pages;
		uint64_t bytes = total_pages * 4096;
		volatile unsigned char sink = 0;
		uint64_t t0, t1;
		unsigned char *m;

		if (bytes == 0)
			return 2;
		printf("op,files,size,pages,bytes,ns,ns_per_page,errors\n");
		m = mmap(NULL, (size_t)bytes, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS,
			 -1, 0);
		if (m == MAP_FAILED)
			return 1;
		t0 = now_ns();
		for (uint64_t p = 0; p < total_pages; p++)
			sink ^= m[p * 4096];
		t1 = now_ns();
		printf("anon_read_fault,%" PRIu64 ",%" PRIu64 ",%" PRIu64
		       ",%" PRIu64 ",%" PRIu64 ",%.2f,0\n",
		       files, size, total_pages, bytes, t1 - t0,
		       total_pages ? (double)(t1 - t0) / (double)total_pages :
		       0.0);
		munmap(m, (size_t)bytes);
		(void)sink;
		m = mmap(NULL, (size_t)bytes, PROT_READ | PROT_WRITE,
			 MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
		if (m == MAP_FAILED)
			return 1;
		t0 = now_ns();
		for (uint64_t p = 0; p < total_pages; p++) {
			m[p * 4096] = (unsigned char)(p + 1);
			sink ^= m[p * 4096];
		}
		t1 = now_ns();
		printf("anon_write_fault,%" PRIu64 ",%" PRIu64 ",%" PRIu64
		       ",%" PRIu64 ",%" PRIu64 ",%.2f,0\n",
		       files, size, total_pages, bytes, t1 - t0,
		       total_pages ? (double)(t1 - t0) / (double)total_pages :
		       0.0);
		munmap(m, (size_t)bytes);
		(void)sink;
		return 0;
	}
	if (!root || mkdir_p(root) != 0)
		return 2;

	if (strcmp(op, "prepare") == 0) {
		fill = malloc((size_t)size);
		if (!fill)
			return 1;
		memset(fill, 0x5a, (size_t)size);
		for (uint64_t f = 0; f < files; f++) {
			int fd;

			snprintf(path, sizeof(path), "%s/f%05" PRIu64, root, f);
			fd = open(path, O_CREAT | O_TRUNC | O_RDWR, 0644);
			if (fd < 0) {
				errs++;
				continue;
			}
			uint64_t done = 0;

			while (done < size) {
				ssize_t n = write(fd, fill, (size_t)(size - done));

				if (n <= 0)
					break;
				done += (uint64_t)n;
			}
			if (done != size || close(fd) < 0)
				errs++;
		}
		free(fill);
		printf("op,files,size,pages,bytes,ns,ns_per_page,errors\n");
		printf("prepare,%" PRIu64 ",%" PRIu64 ",0,0,0,0,%" PRIu64 "\n",
		       files, size, errs);
		return errs ? 1 : 0;
	}

	{
		uint64_t pages = (size + 4095) / 4096;
		uint64_t total_ns = 0, touch_ns = 0, sync_ns = 0;
		uint64_t bytes = files * size;
		volatile unsigned char sink = 0;

		for (uint64_t f = 0; f < files; f++) {
			int fd;
			unsigned char *m;

			snprintf(path, sizeof(path), "%s/f%05" PRIu64, root, f);
			fd = open(path, O_RDWR);
			if (fd < 0) {
				errs++;
				continue;
			}
			m = mmap(NULL, (size_t)size,
				 (strcmp(op, "read") == 0) ? PROT_READ :
				 (PROT_READ | PROT_WRITE),
				 MAP_SHARED, fd, 0);
			if (m == MAP_FAILED) {
				close(fd);
				errs++;
				continue;
			}
			if (strcmp(op, "read") == 0) {
				uint64_t t0 = now_ns();

				for (uint64_t p = 0; p < pages; p++)
					sink ^= m[p * 4096];
				total_ns += now_ns() - t0;
			} else {
				uint64_t t0 = now_ns();
				unsigned char v = (unsigned char)(f + 1);

				for (uint64_t p = 0; p < pages; p++) {
					m[p * 4096] = v;
					sink ^= m[p * 4096];
				}
				touch_ns += now_ns() - t0;
				t0 = now_ns();
				if (msync(m, (size_t)size, MS_SYNC) != 0)
					errs++;
				sync_ns += now_ns() - t0;
			}
			munmap(m, (size_t)size);
			close(fd);
		}
		(void)sink;
		printf("op,files,size,pages,bytes,ns,ns_per_page,errors\n");
		if (strcmp(op, "read") == 0) {
			printf("read,%" PRIu64 ",%" PRIu64 ",%" PRIu64
			       ",%" PRIu64 ",%" PRIu64 ",%.2f,%" PRIu64 "\n",
			       files, size, pages, bytes, total_ns,
			       pages ? (double)total_ns / (double)(files * pages) :
			       0.0, errs);
		} else if (strcmp(op, "write") == 0) {
			printf("write_touch,%" PRIu64 ",%" PRIu64 ",%" PRIu64
			       ",%" PRIu64 ",%" PRIu64 ",%.2f,%" PRIu64 "\n",
			       files, size, pages, bytes, touch_ns,
			       pages ? (double)touch_ns / (double)(files * pages) :
			       0.0, errs);
			printf("write_msync,%" PRIu64 ",%" PRIu64 ",%" PRIu64
			       ",%" PRIu64 ",%" PRIu64 ",%.2f,%" PRIu64 "\n",
			       files, size, pages, bytes, sync_ns,
			       pages ? (double)sync_ns / (double)(files * pages) :
			       0.0, errs);
		} else {
			return 2;
		}
	}
	return errs ? 1 : 0;
}
