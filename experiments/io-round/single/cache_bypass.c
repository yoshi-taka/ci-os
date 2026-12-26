#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <time.h>
#include <unistd.h>

/*
 * cache_bypass: compare buffered and O_DIRECT aligned vectored writes to two
 * fresh regular files in one caller-supplied scratch directory.
 *
 * Safety rules:
 *   - never opens a block device or follows a symlink;
 *   - creates each file with O_CREAT|O_EXCL|O_NOFOLLOW;
 *   - requires a regular file on the same device as the scratch directory;
 *   - removes both test files before exit on success or handled error.
 */

#define FILE_BYTES   (64ULL * 1024ULL * 1024ULL)
#define BLOCK_BYTES  4096U
#define IOV_COUNT    32
#define CHUNK_BYTES  (BLOCK_BYTES * IOV_COUNT)

_Static_assert(FILE_BYTES % CHUNK_BYTES == 0, "file size must be chunk-aligned");
_Static_assert(IOV_COUNT <= 1024, "iov count must fit Linux IOV_MAX");

struct sample {
    size_t pages;
    size_t resident;
};

static uint64_t now_ns(void)
{
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) {
        perror("clock_gettime");
        exit(1);
    }
    return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
}

/* Position-dependent 64-bit pattern, so misplaced chunks are detected. */
static void fill_pattern(unsigned char *p, size_t len, uint64_t file_off)
{
    size_t i;
    for (i = 0; i + sizeof(uint64_t) <= len; i += sizeof(uint64_t)) {
        uint64_t v = (file_off + (uint64_t)i) * UINT64_C(0x9e3779b97f4a7c15);
        v ^= v >> 29;
        v *= UINT64_C(0xbf58476d1ce4e5b9);
        v ^= v >> 32;
        memcpy(p + i, &v, sizeof(v));
    }
    for (; i < len; i++) {
        uint64_t v = (file_off + (uint64_t)i) * UINT64_C(0x9e3779b97f4a7c15);
        p[i] = (unsigned char)(v >> 32);
    }
}

static int sample_residency(int fd, size_t file_bytes, struct sample *out)
{
    long ps = sysconf(_SC_PAGESIZE);
    size_t page_size, pages, i;
    unsigned char *map, *vec;
    size_t resident = 0;

    if (ps <= 0) {
        errno = EINVAL;
        return -1;
    }
    page_size = (size_t)ps;
    pages = (file_bytes + page_size - 1) / page_size;

    map = mmap(NULL, file_bytes, PROT_READ, MAP_SHARED, fd, 0);
    if (map == MAP_FAILED)
        return -1;

    vec = calloc(pages, 1);
    if (!vec) {
        munmap(map, file_bytes);
        return -1;
    }

    if (mincore(map, file_bytes, vec) != 0) {
        int saved = errno;
        free(vec);
        munmap(map, file_bytes);
        errno = saved;
        return -1;
    }

    for (i = 0; i < pages; i++) {
        if (vec[i] & 1)
            resident++;
    }
    free(vec);
    if (munmap(map, file_bytes) != 0)
        return -1;

    out->pages = pages;
    out->resident = resident;
    return 0;
}

static ssize_t pwritev_full(int fd, const struct iovec *in, int count, off_t off)
{
    struct iovec work[IOV_COUNT];
    int idx = 0, n = count;
    size_t done = 0;

    if (count < 1 || count > IOV_COUNT) {
        errno = EINVAL;
        return -1;
    }
    memcpy(work, in, (size_t)count * sizeof(*work));

    while (idx < n) {
        ssize_t w = pwritev(fd, work + idx, n - idx, off + (off_t)done);
        size_t rem;
        if (w < 0) {
            if (errno == EINTR)
                continue;
            return -1;
        }
        if (w == 0) {
            errno = EIO;
            return -1;
        }
        done += (size_t)w;
        rem = (size_t)w;
        while (idx < n && rem >= work[idx].iov_len) {
            rem -= work[idx].iov_len;
            idx++;
        }
        if (idx < n && rem > 0) {
            work[idx].iov_base = (unsigned char *)work[idx].iov_base + rem;
            work[idx].iov_len -= rem;
        }
    }
    return (ssize_t)done;
}

static ssize_t preadv_full(int fd, const struct iovec *in, int count, off_t off)
{
    struct iovec work[IOV_COUNT];
    int idx = 0, n = count;
    size_t done = 0;

    if (count < 1 || count > IOV_COUNT) {
        errno = EINVAL;
        return -1;
    }
    memcpy(work, in, (size_t)count * sizeof(*work));

    while (idx < n) {
        ssize_t r = preadv(fd, work + idx, n - idx, off + (off_t)done);
        size_t rem;
        if (r < 0) {
            if (errno == EINTR)
                continue;
            return -1;
        }
        if (r == 0)
            return (ssize_t)done;
        done += (size_t)r;
        rem = (size_t)r;
        while (idx < n && rem >= work[idx].iov_len) {
            rem -= work[idx].iov_len;
            idx++;
        }
        if (idx < n && rem > 0) {
            work[idx].iov_base = (unsigned char *)work[idx].iov_base + rem;
            work[idx].iov_len -= rem;
        }
    }
    return (ssize_t)done;
}

static void make_iov(struct iovec *iov, unsigned char *base)
{
    unsigned int j;
    for (j = 0; j < IOV_COUNT; j++) {
        iov[j].iov_base = base + (size_t)j * BLOCK_BYTES;
        iov[j].iov_len = BLOCK_BYTES;
    }
}

static int verify_file(int fd, unsigned char *src, unsigned char *readback)
{
    uint64_t off;
    struct iovec iov[IOV_COUNT];

    for (off = 0; off < FILE_BYTES; off += CHUNK_BYTES) {
        ssize_t r;
        fill_pattern(src, CHUNK_BYTES, off);
        make_iov(iov, readback);
        r = preadv_full(fd, iov, IOV_COUNT, (off_t)off);
        if (r < 0) {
            fprintf(stderr, "verify preadv: %s\n", strerror(errno));
            return -1;
        }
        if ((uint64_t)r != CHUNK_BYTES) {
            fprintf(stderr, "verify: short read at offset %" PRIu64 " (%zd bytes)\n",
                    off, r);
            return -1;
        }
        if (memcmp(src, readback, CHUNK_BYTES) != 0) {
            size_t k;
            for (k = 0; k < CHUNK_BYTES; k++) {
                if (src[k] != readback[k]) {
                    fprintf(stderr, "verify: mismatch at offset %" PRIu64 "\n",
                            off + (uint64_t)k);
                    break;
                }
            }
            return -1;
        }
    }
    return 0;
}

static int run_mode(const char *dir, dev_t dir_dev, int direct)
{
    const char *label = direct ? "direct" : "buffered";
    char path[PATH_MAX];
    int fd = -1, rc = -1, n;
    struct stat st;
    long ps;
    size_t align, page_size;
    unsigned char *src = NULL, *readback = NULL;
    uint64_t write_ns = 0, sync_ns = 0, off;
    struct sample before, after_write, after_fsync;
    struct iovec iov[IOV_COUNT];

    ps = sysconf(_SC_PAGESIZE);
    if (ps <= 0) {
        fprintf(stderr, "cannot determine page size\n");
        return -1;
    }
    page_size = (size_t)ps;
    align = page_size > 4096U ? page_size : 4096U;
    if (BLOCK_BYTES % align != 0 || FILE_BYTES % page_size != 0) {
        fprintf(stderr, "unsupported page size %zu for this experiment\n", page_size);
        return -1;
    }

    n = snprintf(path, sizeof(path), "%s/cache-bypass-%ld-%s.bin",
                 dir, (long)getpid(), label);
    if (n < 0 || (size_t)n >= sizeof(path)) {
        fprintf(stderr, "scratch path is too long\n");
        return -1;
    }

    if (posix_memalign((void **)&src, align, CHUNK_BYTES) != 0 ||
        posix_memalign((void **)&readback, align, CHUNK_BYTES) != 0) {
        fprintf(stderr, "aligned allocation failed\n");
        goto out;
    }

    {
        int flags = O_RDWR | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC;
        if (direct)
            flags |= O_DIRECT;
        fd = open(path, flags, 0600);
    }
    if (fd < 0) {
        fprintf(stderr, "%s open(%s): %s%s\n", label, path, strerror(errno),
                (direct && errno == EINVAL) ? " (O_DIRECT unsupported here)" : "");
        goto out;
    }
    if (fstat(fd, &st) != 0) {
        fprintf(stderr, "%s fstat: %s\n", label, strerror(errno));
        goto out;
    }
    if (!S_ISREG(st.st_mode) || st.st_dev != dir_dev) {
        fprintf(stderr, "%s: scratch entry is not a regular file on DIR's device\n",
                label);
        goto out;
    }
    if (ftruncate(fd, (off_t)FILE_BYTES) != 0) {
        fprintf(stderr, "%s ftruncate: %s\n", label, strerror(errno));
        goto out;
    }

    /* Fresh sparse file: avoid carrying unrelated page-cache state into baseline. */
    if (!direct)
        (void)posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED);

    if (sample_residency(fd, FILE_BYTES, &before) != 0) {
        fprintf(stderr, "%s baseline mincore: %s\n", label, strerror(errno));
        goto out;
    }

    for (off = 0; off < FILE_BYTES; off += CHUNK_BYTES) {
        ssize_t w;
        uint64_t t0, t1;
        fill_pattern(src, CHUNK_BYTES, off);
        make_iov(iov, src);
        t0 = now_ns();
        w = pwritev_full(fd, iov, IOV_COUNT, (off_t)off);
        t1 = now_ns();
        if (w < 0) {
            fprintf(stderr, "%s pwritev: %s\n", label, strerror(errno));
            goto out;
        }
        if ((uint64_t)w != CHUNK_BYTES) {
            fprintf(stderr, "%s pwritev: short write at offset %" PRIu64 "\n",
                    label, off);
            goto out;
        }
        write_ns += t1 - t0;
    }

    if (sample_residency(fd, FILE_BYTES, &after_write) != 0) {
        fprintf(stderr, "%s mincore after write: %s\n", label, strerror(errno));
        goto out;
    }

    {
        uint64_t t0 = now_ns();
        if (fsync(fd) != 0) {
            fprintf(stderr, "%s fsync: %s\n", label, strerror(errno));
            goto out;
        }
        sync_ns = now_ns() - t0;
    }

    if (sample_residency(fd, FILE_BYTES, &after_fsync) != 0) {
        fprintf(stderr, "%s mincore after fsync: %s\n", label, strerror(errno));
        goto out;
    }

    if (verify_file(fd, src, readback) != 0) {
        fprintf(stderr, "%s content verification failed\n", label);
        goto out;
    }

    {
        double w_s = (double)write_ns / 1e9;
        double s_s = (double)sync_ns / 1e9;
        double t_s = w_s + s_s;
        double mib = (double)FILE_BYTES / (1024.0 * 1024.0);
        /* Avoid division by zero on coarse clocks (not expected on Linux). */
        if (w_s <= 0.0) w_s = 1e-9;
        if (t_s <= 0.0) t_s = 1e-9;

        printf("mode=%s file_bytes=%" PRIu64 " block_bytes=%u iov_count=%d "
               "write_s=%.6f write_mib_s=%.1f fsync_s=%.6f total_mib_s=%.1f "
               "cache_before=%zu/%zu cache_after_write=%zu/%zu "
               "cache_after_fsync=%zu/%zu verified=yes\n",
               label, (uint64_t)FILE_BYTES, (unsigned)BLOCK_BYTES, IOV_COUNT,
               (double)write_ns / 1e9, mib / w_s,
               (double)sync_ns / 1e9, mib / t_s,
               before.resident, before.pages,
               after_write.resident, after_write.pages,
               after_fsync.resident, after_fsync.pages);
    }
    rc = 0;

out:
    free(src);
    free(readback);
    if (fd >= 0) {
        if (close(fd) != 0 && rc == 0) {
            fprintf(stderr, "%s close: %s\n", label, strerror(errno));
            rc = -1;
        }
        if (unlink(path) != 0) {
            fprintf(stderr, "%s unlink(%s): %s\n", label, path, strerror(errno));
            rc = -1;
        }
    }
    return rc;
}

int main(int argc, char **argv)
{
    struct stat dir_st;
    int rc = 0;

    if (argc != 2) {
        fprintf(stderr, "usage: %s EMPTY_SCRATCH_DIR\n", argv[0]);
        return 2;
    }
    if (stat(argv[1], &dir_st) != 0) {
        fprintf(stderr, "stat(%s): %s\n", argv[1], strerror(errno));
        return 2;
    }
    if (!S_ISDIR(dir_st.st_mode)) {
        fprintf(stderr, "%s is not a directory\n", argv[1]);
        return 2;
    }
    if (access(argv[1], W_OK | X_OK) != 0) {
        fprintf(stderr, "scratch dir is not writable: %s\n", strerror(errno));
        return 2;
    }

    if (run_mode(argv[1], dir_st.st_dev, 0) != 0)
        rc = 1;
    if (run_mode(argv[1], dir_st.st_dev, 1) != 0)
        rc = 1;
    return rc;
}
