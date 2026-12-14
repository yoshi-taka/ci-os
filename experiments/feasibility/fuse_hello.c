/*
 * Minimal FUSE filesystem used by the feasibility probe.
 * Exposes a read-only /hello file. Compile:
 *   cc -O2 -o fuse_hello fuse_hello.c $(pkg-config --cflags --libs fuse3)
 * Run:
 *   ./fuse_hello /mnt -f
 */
#define FUSE_USE_VERSION 31

#include <errno.h>
#include <fcntl.h>
#include <fuse.h>
#include <stdio.h>
#include <string.h>

static const char *hello_path = "/hello";
static const char *hello_str = "hello ci-os\n";

static int h_getattr(const char *path, struct stat *st,
		     struct fuse_file_info *fi)
{
	(void)fi;
	memset(st, 0, sizeof(*st));
	if (!strcmp(path, "/")) {
		st->st_mode = S_IFDIR | 0755;
		st->st_nlink = 2;
		return 0;
	}
	if (!strcmp(path, hello_path)) {
		st->st_mode = S_IFREG | 0444;
		st->st_nlink = 1;
		st->st_size = strlen(hello_str);
		return 0;
	}
	return -ENOENT;
}

static int h_readdir(const char *path, void *buf, fuse_fill_dir_t filler,
		     off_t off, struct fuse_file_info *fi,
		     enum fuse_readdir_flags flags)
{
	(void)off;
	(void)fi;
	(void)flags;
	if (strcmp(path, "/"))
		return -ENOENT;
	filler(buf, ".", NULL, 0, 0);
	filler(buf, "..", NULL, 0, 0);
	filler(buf, "hello", NULL, 0, 0);
	return 0;
}

static int h_open(const char *path, struct fuse_file_info *fi)
{
	if (strcmp(path, hello_path))
		return -ENOENT;
	if ((fi->flags & O_ACCMODE) != O_RDONLY)
		return -EACCES;
	return 0;
}

static int h_read(const char *path, char *buf, size_t size, off_t off,
		  struct fuse_file_info *fi)
{
	size_t len = strlen(hello_str);
	(void)fi;
	if (strcmp(path, hello_path))
		return -ENOENT;
	if ((size_t)off >= len)
		return 0;
	if ((size_t)off + size > len)
		size = len - (size_t)off;
	memcpy(buf, hello_str + off, size);
	return (int)size;
}

static struct fuse_operations ops = {
	.getattr = h_getattr,
	.readdir = h_readdir,
	.open = h_open,
	.read = h_read,
};

int main(int argc, char **argv)
{
	return fuse_main(argc, argv, &ops, NULL);
}
