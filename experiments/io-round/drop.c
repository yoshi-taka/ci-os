#define _XOPEN_SOURCE 700
#include <fcntl.h>
#include <ftw.h>
#include <string.h>
#include <unistd.h>

/* Use the same walk and open/close in both controls. Only 'cold' asks
 * for clean page removal. The kernel probe counts pages actually left. */
static int cold;
static int visit(const char *path, const struct stat *st, int kind, struct FTW *ftw)
{
	if (kind != FTW_F)
		return kind == FTW_NS || kind == FTW_DNR;
	int fd = open(path, O_RDONLY | O_NOFOLLOW);
	if (fd < 0)
		return 1;
	int err = cold ? posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED) : 0;
	return close(fd) || err;
}

int main(int argc, char **argv)
{
	if (argc != 3)
		return 2;
	cold = !strcmp(argv[2], "cold");
	return nftw(argv[1], visit, 16, FTW_PHYS | FTW_MOUNT);
}
