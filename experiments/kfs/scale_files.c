// SPDX-License-Identifier: GPL-2.0
// Bulk file workload for scaling measurements.
// usage: scale_files create|read|remove DIR N BYTES [DIRS]
// Files are f%08ld under DIR or DIR/d%04ld when DIRS > 1.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static char buf[4096];

static void path_of(char *path, size_t cap, const char *root, long i, long dirs)
{
	if (dirs > 1)
		snprintf(path, cap, "%s/d%04ld/f%08ld", root, i % dirs, i);
	else
		snprintf(path, cap, "%s/f%08ld", root, i);
}

int main(int argc, char **argv)
{
	const char *mode, *root;
	long n, bytes, dirs;
	char path[4096];

	if (argc < 5) {
		fprintf(stderr, "usage: %s create|read|remove DIR N BYTES [DIRS]\n",
			argv[0]);
		return 2;
	}
	mode = argv[1];
	root = argv[2];
	n = atol(argv[3]);
	bytes = atol(argv[4]);
	dirs = argc > 5 ? atol(argv[5]) : 1;
	if (n < 0 || bytes < 0 || dirs < 1)
		return 2;

	for (long i = 0; i < n; i++) {
		if (dirs > 1) {
			snprintf(path, sizeof(path), "%s/d%04ld", root, i % dirs);
			if (mkdir(path, 0755) && errno != EEXIST) {
				perror(path);
				return 1;
			}
		}
		path_of(path, sizeof(path), root, i, dirs);
		if (!strcmp(mode, "create")) {
			int fd = open(path, O_CREAT | O_TRUNC | O_WRONLY, 0644);
			long left = bytes;

			if (fd < 0) {
				perror(path);
				return 1;
			}
			while (left > 0) {
				ssize_t w = write(fd, buf,
					left < (long)sizeof(buf) ? left : (long)sizeof(buf));
				if (w <= 0) {
					perror("write");
					return 1;
				}
				left -= w;
			}
			close(fd);
		} else if (!strcmp(mode, "read")) {
			int fd = open(path, O_RDONLY);
			if (fd < 0) {
				perror(path);
				return 1;
			}
			while (read(fd, buf, sizeof(buf)) > 0)
				;
			close(fd);
		} else if (!strcmp(mode, "remove")) {
			if (unlink(path)) {
				perror(path);
				return 1;
			}
		} else {
			return 2;
		}
	}
	return 0;
}
