// SPDX-License-Identifier: GPL-2.0
// Minimal VFS shim for the freestanding Rust data path.
//
// C owns the VFS objects (superblock, inode, dentry, file operations) and the
// kernel memory registry; Rust owns the namespace (names, inodes, directory
// entries), file data extents and blocks. Kernel memory is charged to the
// job's memory cgroup (GFP_KERNEL_ACCOUNT).
//
// Each mount owns one Rust context (namespace, file table, extent arena and
// data path). A checkpoint image is shared by every clone mount through a
// module-wide refcount; clone writes go to a per-mount private backing file.
#include <linux/kthread.h>
#include <linux/delay.h>
#include <linux/list.h>
#include <linux/wait.h>
#include <linux/cred.h>
#include <linux/atomic.h>
#include <linux/dcache.h>
#include <linux/fs.h>
#include <linux/fs_context.h>
#include <linux/init.h>
#include <linux/kernel.h>
#include <linux/module.h>
#include <linux/mount.h>
#include <linux/namei.h>
#include <linux/pagevec.h>
#include <linux/pagemap.h>
#include <linux/sched.h>
#include <linux/slab.h>
#include <linux/statfs.h>
#include <linux/types.h>
#include <linux/uaccess.h>
#include <linux/uio.h>
#include <linux/vmalloc.h>
#include <linux/writeback.h>
#include <linux/xarray.h>
#include <linux/highmem.h>
#include <linux/mm.h>
#include <linux/smp.h>
#include <linux/kstrtox.h>

#define RUSTFS_MAX_CTX 64
#define RUSTFS_CHUNKS_MAX 131072
#define RUSTFS_NO_HANDLE ((u32)~0U)
/* Keep in sync with BASE_LIMIT in vfs_probe_rust.rs. */
#define RUSTFS_BASE_LIMIT (1ULL << 40)
#define RUSTFS_IO_SEGS 64
#define RUSTFS_BACKEND_MAX 16
#define RUSTFS_SHARD_SHIFT 16
#define RUSTFS_SHARD_BYTES (1UL << RUSTFS_SHARD_SHIFT)

extern bool rustfs_ctx_create(u32 id, u64 mem_blocks, bool clone);
extern void rustfs_ctx_destroy(u32 id);
extern u32 rustfs_restore(u32 id, const u8 *src, size_t len);
extern ssize_t rustfs_checkpoint(u32 id, u8 *dst, size_t cap);
extern u64 rustfs_ctx_size(void);
extern u64 rustfs_ctx_max(void);
extern u32 rustfs_ctx_live(void);
extern void rustfs_exit(void);
extern void rustfs_stats(void);
extern u32 rustfs_new_file(u32 ctx);
extern void rustfs_drop_file(u32 ctx, u32 h, u64 size);
extern ssize_t rustfs_read(u32 ctx, u32 h, u8 *buf, size_t n, u64 pos);
extern ssize_t rustfs_write(u32 ctx, u32 h, const u8 *buf, size_t n, u64 pos);
extern s64 rustfs_read_segments(u32 ctx, u32 h, u64 pos, u64 len,
				u64 *doffs, u64 *lens, u32 max, u32 *count);
extern s64 rustfs_write_prepare(u32 ctx, u32 h, u64 pos, u64 len,
				u64 *doffs, u64 *lens, u8 *is_new, u32 max,
				u32 *count);
extern s64 rustfs_write_commit(u32 ctx, u32 h, u64 pos, u64 doff, u64 len);
extern s64 rustfs_file_fsync_range(u32 ctx, u32 h, u64 *off, u64 *len);
extern s64 rustfs_extent_run(u32 ctx, u32 h, u64 pos, u64 *out_off, u64 *out_len);
extern void rustfs_truncate_file(u32 ctx, u32 h, u64 size);

extern u64 rustfs_ns_root(u32 ctx);
extern u64 rustfs_ns_lookup(u32 ctx, u64 parent, const u8 *name, size_t len);
extern s64 rustfs_ns_create(u32 ctx, u64 parent, const u8 *name, size_t len,
			   bool dir);
extern s64 rustfs_ns_symlink(u32 ctx, u64 parent, const u8 *name, size_t len);
extern s64 rustfs_ns_create_file(u32 ctx, u64 parent, const u8 *name,
				 size_t len, u32 mode, u64 *out_aux);
extern s64 rustfs_ns_unlink(u32 ctx, u64 parent, const u8 *name, size_t len,
			   bool dir);
extern s64 rustfs_ns_rename(u32 ctx, u64 op, const u8 *on, size_t ol, u64 np,
			   const u8 *nn, size_t nl);
extern s64 rustfs_ns_stat(u32 ctx, u64 ino, u32 *kind, u32 *nlink, u64 *size,
			 u32 *mode);
extern s64 rustfs_ns_set_mode(u32 ctx, u64 ino, u32 mode);
extern s64 rustfs_ns_link(u32 ctx, u64 parent, const u8 *name, size_t len,
			 u64 ino);
extern s64 rustfs_ns_set_size(u32 ctx, u64 ino, u64 size);
extern s64 rustfs_ns_open(u32 ctx, u64 ino);
extern s64 rustfs_ns_close(u32 ctx, u64 ino);
extern s64 rustfs_ns_set_aux(u32 ctx, u64 ino, u64 aux);
extern u64 rustfs_ns_aux(u32 ctx, u64 ino);
extern s64 rustfs_file_hist(u32 ctx, u64 *counts, u32 n);

typedef bool (*rustfs_emit_fn)(void *ctx, u64 slot, u64 ino, u32 kind,
			       const u8 *name, size_t len);
extern s64 rustfs_ns_readdir(u32 ctx, u64 ino, u64 start, void *emit_ctx,
			    rustfs_emit_fn emit);

/* namespace kinds, as returned by rustfs_ns_stat */
#define RUSTFS_KIND_DIR 0
#define RUSTFS_KIND_REG 1
#define RUSTFS_KIND_LNK 2

enum rustfs_backend_kind {
	RUSTFS_BE_SINGLE = 0,
	RUSTFS_BE_MULTI,
	RUSTFS_BE_CPU,
	RUSTFS_BE_MEM,
	RUSTFS_BE_BLOCK,
	RUSTFS_BE_DIRECT,
};

/* One mount's storage backend. The engine only sees byte offsets through
 * kfs_base_* / kfs_priv_*; a mount can use one file, striped files, per-CPU
 * owned files, a memory page store, or a dedicated block device. */
struct rustfs_backend {
	enum rustfs_backend_kind kind;
	u32 shards;
	struct file *base[RUSTFS_BACKEND_MAX];
	struct file *priv[RUSTFS_BACKEND_MAX];
	char *priv_paths[RUSTFS_BACKEND_MAX];
	u32 nbase;
	u32 npriv;
	u64 mem_len;
	struct xarray pages;
	bool mmap_direct;
	bool pagecache;
	struct mutex direct_lock;
	u8 *direct_rbuf;
	u8 *direct_wbuf;
	struct file *direct_rfile;
	struct file *direct_wfile;
	u64 direct_roff;
	u64 direct_woff;
	u16 direct_wmask;
	u16 direct_wloaded;
	bool direct_rvalid;
	bool direct_wvalid;
};

/* Mount-private state. The Rust side only knows the numeric context id. */
struct rustfs_mount {
	u32 ctx;
	bool clone;
	struct rustfs_backend *be;
	struct list_head node;
};

struct rustfs_fs_context {
	char *build_path;
	char *build_dir;
	char *priv_dir;
	char *backend;
	int shards;
	bool mmap_direct;
	bool mem_pagecache;
};

static struct rustfs_mount *rustfs_mounts[RUSTFS_MAX_CTX];
/* Context ids whose mount was cleared but not released yet. */
static bool rustfs_reserved[RUSTFS_MAX_CTX];

static struct rustfs_mount *rustfs_mount_of(u32 ctx)
{
	if (ctx >= RUSTFS_MAX_CTX)
		return NULL;
	return READ_ONCE(rustfs_mounts[ctx]);
}

static inline u32 rustfs_ctx(struct super_block *sb)
{
	struct rustfs_mount *m = sb->s_fs_info;

	return m ? m->ctx : 0;
}

static const struct inode_operations rustfs_dir_inode_operations;
static const struct inode_operations rustfs_file_inode_operations;
static const struct inode_operations rustfs_symlink_inode_operations;
static const struct file_operations rustfs_file_operations;
static const struct file_operations rustfs_dir_operations;
static const struct super_operations rustfs_super_operations;

void *kfs_chunk_alloc(size_t bytes);
void kfs_chunk_free(void *p, size_t bytes);
u64 kfs_base_len(u32 ctx);
ssize_t kfs_base_read(u32 ctx, u64 off, void *buf, size_t len);
ssize_t kfs_base_write(u32 ctx, u64 off, const void *buf, size_t len);
u64 kfs_priv_len(u32 ctx);
ssize_t kfs_priv_read(u32 ctx, u64 off, void *buf, size_t len);
ssize_t kfs_priv_write(u32 ctx, u64 off, const void *buf, size_t len);
void kfs_report(u64 reloads, u64 evictions, u64 writeback, u64 written, u64 read);
void kfs_lock(u32 ctx);
void kfs_unlock(u32 ctx);
void kfs_report_data(u64 write_calls, u64 write_bytes, u64 read_calls,
		     u64 read_bytes, u64 data_alloc, u64 extents);
void kfs_report_extents(u64 files, u64 extents, u64 spilled, u64 arena_used,
			u64 arena_live, const u64 *hist, u32 n,
			const u64 *size_hist, u32 sn);
void kfs_trace(u32 step, u64 a, u64 b);

void kfs_trace(u32 step, u64 a, u64 b)
{
	pr_info("rustfs: trace step=%u a=%llu b=%llu\n", step, a, b);
}

/*
 * One lock per mount context: independent Ctx values share nothing mutable
 * except the chunk registry and the base image, which have their own locks.
 * Time spent waiting is recorded only on the contended path so the
 * uncontended fast path stays a single trylock.
 */
static struct mutex rustfs_ctx_locks[RUSTFS_MAX_CTX];
static DEFINE_MUTEX(rustfs_chunk_lock);
static atomic64_t rustfs_lock_wait_ns = ATOMIC64_INIT(0);
static atomic_t rustfs_lock_contended = ATOMIC_INIT(0);
/* Protects the shared image refcount and the ctx -> mount table. */
static DEFINE_MUTEX(rustfs_global_lock);

/*
 * Data-path accounting for FS-body A/B evaluation. Counters are read through
 * the rustfs_data_stats module parameter and reset by writing
 * rustfs_data_stats_reset. They do not affect behavior.
 */
static atomic64_t rustfs_stat_locks = ATOMIC64_INIT(0);
static atomic64_t rustfs_stat_extents = ATOMIC64_INIT(0);
static atomic64_t rustfs_stat_backing_calls = ATOMIC64_INIT(0);
static atomic64_t rustfs_stat_copy_events = ATOMIC64_INIT(0);
static atomic64_t rustfs_stat_copy_bytes = ATOMIC64_INIT(0);
static atomic64_t rustfs_stat_bounce_bytes = ATOMIC64_INIT(0);
static atomic64_t rustfs_stat_temp_alloc_bytes = ATOMIC64_INIT(0);
static atomic64_t rustfs_stat_mmap_read_folios = ATOMIC64_INIT(0);
static atomic64_t rustfs_stat_mmap_read_bytes = ATOMIC64_INIT(0);
static atomic64_t rustfs_stat_mmap_wp_folios = ATOMIC64_INIT(0);
static atomic64_t rustfs_stat_mmap_wp_bytes = ATOMIC64_INIT(0);

/*
 * Evaluation counters are compiled in but disabled on the normal hot path.
 * The stat functions are called only when this switch is set so ordinary
 * benchmarks do not pay global atomic traffic or alter lock timing.
 */
int rustfs_stats_enabled;
module_param_named(rustfs_stats_enable, rustfs_stats_enabled, int, 0644);
MODULE_PARM_DESC(rustfs_stats_enable, "enable data/lock statistics counters");

void kfs_stat_extent(void)
{
	if (unlikely(!rustfs_stats_enabled))
		return;
	atomic64_inc(&rustfs_stat_extents);
}
void kfs_stat_backing_call(void)
{
	if (unlikely(!rustfs_stats_enabled))
		return;
	atomic64_inc(&rustfs_stat_backing_calls);
}
void kfs_stat_copy(unsigned long events, unsigned long bytes)
{
	if (unlikely(!rustfs_stats_enabled))
		return;
	atomic64_add(events, &rustfs_stat_copy_events);
	atomic64_add(bytes, &rustfs_stat_copy_bytes);
}
void kfs_stat_bounce(unsigned long bytes)
{
	if (unlikely(!rustfs_stats_enabled))
		return;
	atomic64_add(bytes, &rustfs_stat_bounce_bytes);
}
void kfs_stat_temp_alloc(unsigned long bytes)
{
	if (unlikely(!rustfs_stats_enabled))
		return;
	atomic64_add(bytes, &rustfs_stat_temp_alloc_bytes);
}

static int rustfs_data_stats_get(char *buf, const struct kernel_param *kp)
{
	(void)kp;
	return scnprintf(buf, PAGE_SIZE,
			 "locks=%llu extents=%llu backing_calls=%llu copy_events=%llu copy_bytes=%llu bounce_bytes=%llu temp_alloc_bytes=%llu\n",
			 (unsigned long long)atomic64_read(&rustfs_stat_locks),
			 (unsigned long long)atomic64_read(&rustfs_stat_extents),
			 (unsigned long long)atomic64_read(&rustfs_stat_backing_calls),
			 (unsigned long long)atomic64_read(&rustfs_stat_copy_events),
			 (unsigned long long)atomic64_read(&rustfs_stat_copy_bytes),
			 (unsigned long long)atomic64_read(&rustfs_stat_bounce_bytes),
			 (unsigned long long)atomic64_read(&rustfs_stat_temp_alloc_bytes));
}

static const struct kernel_param_ops rustfs_data_stats_ops = {
	.get = rustfs_data_stats_get,
};
module_param_cb(rustfs_data_stats, &rustfs_data_stats_ops, NULL, 0444);

static int rustfs_data_stats_reset_set(const char *val,
				       const struct kernel_param *kp)
{
	(void)val;
	(void)kp;
	atomic64_set(&rustfs_stat_locks, 0);
	atomic64_set(&rustfs_stat_extents, 0);
	atomic64_set(&rustfs_stat_backing_calls, 0);
	atomic64_set(&rustfs_stat_copy_events, 0);
	atomic64_set(&rustfs_stat_copy_bytes, 0);
	atomic64_set(&rustfs_stat_bounce_bytes, 0);
	atomic64_set(&rustfs_stat_temp_alloc_bytes, 0);
	atomic64_set(&rustfs_stat_mmap_read_folios, 0);
	atomic64_set(&rustfs_stat_mmap_read_bytes, 0);
	atomic64_set(&rustfs_stat_mmap_wp_folios, 0);
	atomic64_set(&rustfs_stat_mmap_wp_bytes, 0);
	return 0;
}

static const struct kernel_param_ops rustfs_data_stats_reset_ops = {
	.set = rustfs_data_stats_reset_set,
};
module_param_cb(rustfs_data_stats_reset, &rustfs_data_stats_reset_ops, NULL,
		0200);

void kfs_lock(u32 ctx)
{
	u64 t0;
	bool stats = READ_ONCE(rustfs_stats_enabled);

	if (stats)
		atomic64_inc(&rustfs_stat_locks);
	if (ctx >= RUSTFS_MAX_CTX)
		return;
	if (likely(mutex_trylock(&rustfs_ctx_locks[ctx])))
		return;
	if (stats) {
		atomic_inc(&rustfs_lock_contended);
		t0 = ktime_get_ns();
	}
	mutex_lock(&rustfs_ctx_locks[ctx]);
	if (stats)
		atomic64_add(ktime_get_ns() - t0, &rustfs_lock_wait_ns);
}

void kfs_unlock(u32 ctx)
{
	if (ctx < RUSTFS_MAX_CTX)
		mutex_unlock(&rustfs_ctx_locks[ctx]);
}

static void rustfs_report_lock(void)
{
	pr_info("rustfs: lock contended=%d wait_ns=%lld\n",
		atomic_read(&rustfs_lock_contended),
		(long long)atomic64_read(&rustfs_lock_wait_ns));
}

static int rustfs_lock_stats_get(char *buf, const struct kernel_param *kp)
{
	(void)kp;
	return scnprintf(buf, PAGE_SIZE, "contended=%d wait_ns=%lld\n",
			 atomic_read(&rustfs_lock_contended),
			 (long long)atomic64_read(&rustfs_lock_wait_ns));
}

static const struct kernel_param_ops rustfs_lock_stats_ops = {
	.get = rustfs_lock_stats_get,
};
module_param_cb(rustfs_lock_stats, &rustfs_lock_stats_ops, NULL, 0444);

static int rustfs_lock_stats_reset_set(const char *val,
				       const struct kernel_param *kp)
{
	(void)val;
	(void)kp;
	atomic_set(&rustfs_lock_contended, 0);
	atomic64_set(&rustfs_lock_wait_ns, 0);
	return 0;
}

static const struct kernel_param_ops rustfs_lock_stats_reset_ops = {
	.set = rustfs_lock_stats_reset_set,
};
module_param_cb(rustfs_lock_stats_reset, &rustfs_lock_stats_reset_ops, NULL,
		0200);


#define RUSTFS_FILE_HIST_N 16
static int rustfs_file_hist_get(char *buf, const struct kernel_param *kp)
{
	u64 counts[RUSTFS_FILE_HIST_N] = {0};
	unsigned long long files = 0;
	int len, i;

	(void)kp;
	for (i = 0; i < RUSTFS_MAX_CTX; i++) {
		s64 f;

		if (!READ_ONCE(rustfs_mounts[i]))
			continue;
		f = rustfs_file_hist((u32)i, counts, RUSTFS_FILE_HIST_N);
		if (f > 0)
			files += (unsigned long long)f;
	}
	len = scnprintf(buf, PAGE_SIZE, "%llu", files);
	for (i = 0; i < RUSTFS_FILE_HIST_N; i++)
		len += scnprintf(buf + len, PAGE_SIZE - len, ",%llu",
				 (unsigned long long)counts[i]);
	return len;
}

static const struct kernel_param_ops rustfs_file_hist_ops = {
	.get = rustfs_file_hist_get,
};
module_param_cb(rustfs_file_hist, &rustfs_file_hist_ops, NULL, 0444);
MODULE_PARM_DESC(rustfs_file_hist,
		 "non-empty file extent-count histogram (evaluation)");

static int rustfs_mmap_stats_get(char *buf, const struct kernel_param *kp)
{
	(void)kp;
	return scnprintf(buf, PAGE_SIZE, "%llu,%llu,%llu,%llu",
			 (unsigned long long)atomic64_read(
				 &rustfs_stat_mmap_read_folios),
			 (unsigned long long)atomic64_read(
				 &rustfs_stat_mmap_read_bytes),
			 (unsigned long long)atomic64_read(
				 &rustfs_stat_mmap_wp_folios),
			 (unsigned long long)atomic64_read(
				 &rustfs_stat_mmap_wp_bytes));
}

static const struct kernel_param_ops rustfs_mmap_stats_ops = {
	.get = rustfs_mmap_stats_get,
};
module_param_cb(rustfs_mmap_stats, &rustfs_mmap_stats_ops, NULL, 0444);

static int rustfs_mem_blocks = 64;
module_param(rustfs_mem_blocks, int, 0444);
MODULE_PARM_DESC(rustfs_mem_blocks, "resident data blocks in memory");

#define RUSTFS_CHECKPOINT_MAX (1UL << 30)

static char *rustfs_ckpt;
module_param_named(rustfs_checkpoint, rustfs_ckpt, charp, 0444);
MODULE_PARM_DESC(rustfs_checkpoint,
		 "namespace checkpoint file: restored on mount, saved on unmount");

/*
 * One immutable image, vmalloc'd once and shared by every clone mount. The
 * last context to detach frees it. Sections are referenced in place; each
 * mount's stores copy a chunk on first change.
 */
static u8 *rustfs_image;
static size_t rustfs_image_len;
static unsigned int rustfs_image_refs;
/* A mount that may still write the checkpoint is exclusive per module. */
static int rustfs_writer_mounts;
static atomic_t rustfs_priv_seq = ATOMIC_INIT(0);

static int rustfs_load_image(void)
{
	struct file *f;
	loff_t pos = 0;
	loff_t size;
	ssize_t n;
	u8 *img;
	int err = 0;

	f = filp_open(rustfs_ckpt, O_RDONLY, 0);
	if (IS_ERR(f)) {
		if (PTR_ERR(f) == -ENOENT)
			return 0;
		return PTR_ERR(f);
	}
	size = i_size_read(file_inode(f));
	if (size < 32 || size > (loff_t)RUSTFS_CHECKPOINT_MAX) {
		err = -EINVAL;
		goto out;
	}
	img = vmalloc((size_t)size);
	if (!img) {
		err = -ENOMEM;
		goto out;
	}
	n = kernel_read(f, img, size, &pos);
	if (n != size) {
		vfree(img);
		err = -EIO;
		goto out;
	}
	rustfs_image = img;
	rustfs_image_len = size;
out:
	filp_close(f, NULL);
	return err;
}

/* Attach this mount to the shared image, or reserve the single writer. */
static int rustfs_attach_image(bool *clone)
{
	int err = 0;

	mutex_lock(&rustfs_global_lock);
	if (!rustfs_ckpt) {
		*clone = false;
		goto out;
	}
	if (!rustfs_image) {
		err = rustfs_load_image();
		if (err)
			goto out;
	}
	if (rustfs_image) {
		rustfs_image_refs++;
		*clone = true;
		goto out;
	}
	if (rustfs_writer_mounts) {
		err = -EBUSY;
		goto out;
	}
	rustfs_writer_mounts++;
	*clone = false;
out:
	mutex_unlock(&rustfs_global_lock);
	return err;
}

static void rustfs_detach_image(bool clone)
{
	mutex_lock(&rustfs_global_lock);
	if (clone) {
		if (rustfs_image_refs)
			rustfs_image_refs--;
		if (!rustfs_image_refs && rustfs_image) {
			vfree(rustfs_image);
			rustfs_image = NULL;
			rustfs_image_len = 0;
		}
	} else if (rustfs_ckpt && rustfs_writer_mounts) {
		rustfs_writer_mounts--;
	}
	mutex_unlock(&rustfs_global_lock);
}

static void rustfs_save_checkpoint(u32 ctx)
{
	struct file *f;
	loff_t pos = 0;
	ssize_t need;
	u8 *buf;

	if (!rustfs_ckpt)
		return;
	need = rustfs_checkpoint(ctx, NULL, 0);
	if (need <= 0 || need > (ssize_t)RUSTFS_CHECKPOINT_MAX) {
		pr_info("rustfs: checkpoint size %zd\n", need);
		return;
	}
	buf = vmalloc(need);
	if (!buf)
		return;
	{
		ssize_t got = rustfs_checkpoint(ctx, buf, (size_t)need);

		if (got != need) {
			pr_info("rustfs: checkpoint serialize failed: %zd != %zd\n",
				got, need);
			vfree(buf);
			return;
		}
	}
	f = filp_open(rustfs_ckpt, O_WRONLY | O_CREAT | O_TRUNC, 0600);
	if (IS_ERR(f)) {
		pr_info("rustfs: checkpoint open failed: %ld\n", PTR_ERR(f));
		vfree(buf);
		return;
	}
	if (kernel_write(f, buf, need, &pos) != need)
		pr_info("rustfs: checkpoint write failed\n");
	filp_close(f, NULL);
	vfree(buf);
}

/* ---------------- storage backends ---------------- */

static const char *rustfs_be_name(enum rustfs_backend_kind kind)
{
	switch (kind) {
	case RUSTFS_BE_MULTI: return "multi";
	case RUSTFS_BE_CPU: return "cpu";
	case RUSTFS_BE_MEM: return "mem";
	case RUSTFS_BE_BLOCK: return "block";
	case RUSTFS_BE_DIRECT: return "direct";
	default: return "single";
	}
}

static int rustfs_be_kind(const char *s, enum rustfs_backend_kind *out)
{
	if (!s || !strcmp(s, "single"))
		*out = RUSTFS_BE_SINGLE;
	else if (!strcmp(s, "multi"))
		*out = RUSTFS_BE_MULTI;
	else if (!strcmp(s, "cpu"))
		*out = RUSTFS_BE_CPU;
	else if (!strcmp(s, "mem"))
		*out = RUSTFS_BE_MEM;
	else if (!strcmp(s, "block"))
		*out = RUSTFS_BE_BLOCK;
	else if (!strcmp(s, "direct"))
		*out = RUSTFS_BE_DIRECT;
	else
		return -EINVAL;
	return 0;
}

static char *rustfs_be_path(const char *base, u32 shards, u32 idx)
{
	if (shards <= 1)
		return kstrdup(base, GFP_KERNEL);
	return kasprintf(GFP_KERNEL, "%s.b%u", base, idx);
}

struct rustfs_be_dest {
	struct file *f;
	u64 off;
	size_t contig;
};

/* Resolve a backend byte offset to a file/shard-local offset. Striped modes
 * keep 64 KiB chunks across shards; a range may split at a stripe boundary. */
static int rustfs_be_resolve(struct rustfs_mount *m, bool priv, u64 off,
			     struct rustfs_be_dest *d)
{
	struct rustfs_backend *be = m ? m->be : NULL;

	if (!be)
		return -EIO;
	if (be->kind == RUSTFS_BE_MEM) {
		if (priv)
			return -EIO;
		d->f = NULL;
		d->off = off;
		d->contig = SIZE_MAX;
		return 0;
	}
	if (be->kind == RUSTFS_BE_SINGLE || be->kind == RUSTFS_BE_BLOCK ||
	    be->kind == RUSTFS_BE_DIRECT || be->shards <= 1) {
		d->f = priv ? be->priv[0] : be->base[0];
		if (!d->f)
			return -EIO;
		d->off = off;
		d->contig = SIZE_MAX;
		return 0;
	}
	{
		u64 chunk = off >> RUSTFS_SHARD_SHIFT;
		u32 sub = (u32)(off & (RUSTFS_SHARD_BYTES - 1));
		u32 idx = (u32)(chunk % be->shards);
		u64 local_chunk = chunk / be->shards;

		d->f = priv ? be->priv[idx] : be->base[idx];
		if (!d->f)
			return -EIO;
		d->off = (local_chunk << RUSTFS_SHARD_SHIFT) | sub;
		d->contig = RUSTFS_SHARD_BYTES - sub;
		return 0;
	}
}

static struct page *rustfs_be_mem_page(struct rustfs_backend *be,
				       unsigned long idx, bool create)
{
	struct page *page, *np, *old;

	page = xa_load(&be->pages, idx);
	if (page || !create)
		return page;
	np = alloc_page(GFP_KERNEL_ACCOUNT | __GFP_ZERO);
	if (!np)
		return NULL;
	old = xa_cmpxchg(&be->pages, idx, NULL, np, GFP_KERNEL);
	if (xa_is_err(old)) {
		__free_page(np);
		return NULL;
	}
	if (old) {
		__free_page(np);
		return old;
	}
	return np;
}

static ssize_t rustfs_be_mem_read_kbuf(struct rustfs_backend *be, u64 off,
				       void *buf, size_t len)
{
	size_t done = 0;

	if (off >= be->mem_len)
		return 0;
	if (len > be->mem_len - off)
		len = (size_t)(be->mem_len - off);
	while (done < len) {
		u64 pos = off + done;
		unsigned long idx = (unsigned long)(pos >> PAGE_SHIFT);
		size_t po = (size_t)(pos & (PAGE_SIZE - 1));
		size_t take = min_t(size_t, len - done, PAGE_SIZE - po);
		struct page *page = rustfs_be_mem_page(be, idx, false);

		if (!page) {
			memset((u8 *)buf + done, 0, take);
		} else {
			u8 *src = kmap_local_page(page);

			memcpy((u8 *)buf + done, src + po, take);
			kunmap_local(src);
		}
		done += take;
	}
	if (done) {
		kfs_stat_backing_call();
		kfs_stat_copy(1, (unsigned long)done);
	}
	return (ssize_t)done;
}

static ssize_t rustfs_be_mem_write_kbuf(struct rustfs_backend *be, u64 off,
					const void *buf, size_t len)
{
	size_t done = 0;

	while (done < len) {
		u64 pos = off + done;
		unsigned long idx = (unsigned long)(pos >> PAGE_SHIFT);
		size_t po = (size_t)(pos & (PAGE_SIZE - 1));
		size_t take = min_t(size_t, len - done, PAGE_SIZE - po);
		struct page *page = rustfs_be_mem_page(be, idx, true);
		u8 *dst;

		if (!page)
			return done ? (ssize_t)done : -ENOMEM;
		dst = kmap_local_page(page);
		memcpy(dst + po, (const u8 *)buf + done, take);
		kunmap_local(dst);
		done += take;
	}
	if (off + done > be->mem_len)
		be->mem_len = off + done;
	kfs_stat_backing_call();
	kfs_stat_copy(1, (unsigned long)done);
	return (ssize_t)done;
}

static ssize_t rustfs_be_mem_read_iov(struct rustfs_backend *be, u64 off,
				      struct iov_iter *to, size_t len)
{
	size_t done = 0;

	if (off >= be->mem_len)
		return 0;
	if (len > be->mem_len - off)
		len = (size_t)(be->mem_len - off);
	if (len > iov_iter_count(to))
		len = iov_iter_count(to);
	kfs_stat_backing_call();
	while (done < len) {
		u64 pos = off + done;
		unsigned long idx = (unsigned long)(pos >> PAGE_SHIFT);
		size_t po = (size_t)(pos & (PAGE_SIZE - 1));
		size_t take = min_t(size_t, len - done, PAGE_SIZE - po);
		struct page *page = rustfs_be_mem_page(be, idx, false);

		if (!page) {
			size_t z = iov_iter_zero(take, to);

			done += z;
			if (z < take)
				break;
		} else {
			u8 *src = kmap_local_page(page);
			size_t c = copy_to_iter(src + po, take, to);

			kunmap_local(src);
			done += c;
			if (c < take)
				break;
		}
	}
	if (done)
		kfs_stat_copy(1, (unsigned long)done);
	return (ssize_t)done;
}

static ssize_t rustfs_be_mem_write_iov(struct rustfs_backend *be, u64 off,
				       struct iov_iter *from, size_t len)
{
	size_t done = 0;

	if (len > iov_iter_count(from))
		len = iov_iter_count(from);
	kfs_stat_backing_call();
	while (done < len) {
		u64 pos = off + done;
		unsigned long idx = (unsigned long)(pos >> PAGE_SHIFT);
		size_t po = (size_t)(pos & (PAGE_SIZE - 1));
		size_t take = min_t(size_t, len - done, PAGE_SIZE - po);
		struct page *page = rustfs_be_mem_page(be, idx, true);
		u8 *dst;
		size_t c;

		if (!page)
			return done ? (ssize_t)done : -ENOMEM;
		dst = kmap_local_page(page);
		c = copy_from_iter(dst + po, take, from);
		kunmap_local(dst);
		done += c;
		if (c < take)
			break;
	}
	if (off + done > be->mem_len)
		be->mem_len = off + done;
	if (done)
		kfs_stat_copy(1, (unsigned long)done);
	return (ssize_t)done;
}

/* Page-cache-bypassing backing I/O candidate. Backing file is O_DIRECT;
 * arbitrary dense offsets/lengths keep their layout via one-page aligned
 * bounce + read-modify-write. No backing page cache is created; only the VFS
 * folio cache exists on the mmap path. */
static int rustfs_be_direct_read_raw(struct file *f, u64 off, void *dst, size_t len)
{
	const size_t bs = PAGE_SIZE;
	size_t done = 0;

	while (done < len) {
		u64 pos = off + done;
		u64 block = pos & ~(u64)(bs - 1);
		size_t bo = (size_t)(pos - block);
		size_t want = min_t(size_t, len - done, bs - bo);
		unsigned long pg = __get_free_page(GFP_KERNEL_ACCOUNT);
		loff_t rp = block;
		ssize_t n;
		u8 *p;

		if (!pg)
			return done ? (int)done : -ENOMEM;
		p = (u8 *)pg;
		memset(p, 0, bs);
		n = kernel_read(f, p, bs, &rp);
		if (n < 0) {
			free_page(pg);
			return done ? (int)done : (int)n;
		}
		{
			size_t avail = 0;

			if (n > (ssize_t)bo) {
				avail = min_t(size_t, want, (size_t)n - bo);
				memcpy((u8 *)dst + done, p + bo, avail);
			}
			if (avail < want)
				memset((u8 *)dst + done + avail, 0,
				       want - avail);
		}
		free_page(pg);
		done += want;
	}
	return (int)done;
}

static int rustfs_be_direct_write_raw(struct file *f, u64 off, const void *src,
				      size_t len)
{
	const size_t bs = PAGE_SIZE;
	size_t done = 0;

	while (done < len) {
		u64 pos = off + done;
		u64 block = pos & ~(u64)(bs - 1);
		size_t bo = (size_t)(pos - block);
		size_t want = min_t(size_t, len - done, bs - bo);
		unsigned long pg = __get_free_page(GFP_KERNEL_ACCOUNT);
		loff_t rp = block;
		ssize_t n;
		u8 *p;

		if (!pg)
			return done ? (int)done : -ENOMEM;
		p = (u8 *)pg;
		memset(p, 0, bs);
		if (bo || want < bs) {
			n = kernel_read(f, p, bs, &rp);
			if (n < 0) {
				free_page(pg);
				return done ? (int)done : (int)n;
			}
		}
		memcpy(p + bo, (const u8 *)src + done, want);
		rp = block;
		n = kernel_write(f, p, bs, &rp);
		free_page(pg);
		if (n != (ssize_t)bs)
			return done ? (int)done : (int)(n < 0 ? n : -EIO);
		done += want;
	}
	return (int)done;
}


/* Batched direct I/O candidate: a 32 KiB aligned read window and a 32 KiB
 * write-back window per direct backend. Sequential mmap read_folio/writepages
 * requests then become one aligned O_DIRECT call per 8 pages instead of one
 * RMW per page, while dense 8-byte data placement stays unchanged. */
#define RUSTFS_DIRECT_BATCH (8 * PAGE_SIZE)
#define RUSTFS_DIRECT_SLOTS 8

static u8 *rustfs_direct_alloc_buf(void)
{
	return (u8 *)__get_free_pages(GFP_KERNEL_ACCOUNT | __GFP_ZERO,
				      get_order(RUSTFS_DIRECT_BATCH));
}

static void rustfs_direct_free_buf(u8 *p)
{
	if (p)
		free_pages((unsigned long)p, get_order(RUSTFS_DIRECT_BATCH));
}

static int rustfs_direct_read_page(struct file *f, u64 pos, u8 *dst)
{
	loff_t rp = pos;
	ssize_t n;

	memset(dst, 0, PAGE_SIZE);
	n = kernel_read(f, dst, PAGE_SIZE, &rp);
	if (n < 0)
		return (int)n;
	if ((size_t)n < PAGE_SIZE)
		memset(dst + n, 0, PAGE_SIZE - (size_t)n);
	return 0;
}

static int rustfs_direct_flush_locked(struct rustfs_backend *be)
{
	u8 *buf = be->direct_wbuf;
	struct file *f = be->direct_wfile;
	u64 base = be->direct_woff;
	u16 mask = be->direct_wmask;
	int s;

	if (!be->direct_wvalid || !buf || !f)
		return 0;
	if (!mask) {
		be->direct_wvalid = false;
		return 0;
	}
	s = 0;
	while (s < RUSTFS_DIRECT_SLOTS) {
		int e;
		loff_t pos;
		ssize_t n;
		size_t len;
		int k;

		if (!(mask & (u16)(1u << s))) {
			s++;
			continue;
		}
		e = s + 1;
		while (e < RUSTFS_DIRECT_SLOTS && (mask & (u16)(1u << e)))
			e++;
		pos = base + (u64)s * PAGE_SIZE;
		len = (size_t)(e - s) * PAGE_SIZE;
		n = kernel_write(f, buf + (size_t)s * PAGE_SIZE, len, &pos);
		if (n != (ssize_t)len)
			return n < 0 ? (int)n : -EIO;
		for (k = s; k < e; k++)
			be->direct_wmask &= (u16)~(1u << k);
		s = e;
		mask = be->direct_wmask;
	}
	be->direct_wvalid = false;
	return 0;
}

static int rustfs_be_direct_flush(struct rustfs_backend *be)
{
	int err;

	if (!be || !be->direct_wbuf || be->kind != RUSTFS_BE_DIRECT)
		return 0;
	mutex_lock(&be->direct_lock);
	err = rustfs_direct_flush_locked(be);
	mutex_unlock(&be->direct_lock);
	return err;
}

static int rustfs_be_direct_read_buf(struct rustfs_backend *be, struct file *f,
				     u64 off, void *dst, size_t len)
{
	u8 *rbuf = be->direct_rbuf;
	size_t done = 0;
	int err = 0;

	if (!rbuf || len > RUSTFS_DIRECT_BATCH)
		return rustfs_be_direct_read_raw(f, off, dst, len);
	mutex_lock(&be->direct_lock);
	if (be->direct_wvalid && be->direct_wfile == f) {
		err = rustfs_direct_flush_locked(be);
		if (err) {
			mutex_unlock(&be->direct_lock);
			return err;
		}
		be->direct_rvalid = false;
	}
	while (done < len) {
		u64 pos = off + done;
		u64 base = pos & ~((u64)RUSTFS_DIRECT_BATCH - 1);
		size_t in, take;

		if (!be->direct_rvalid || be->direct_rfile != f ||
		    be->direct_roff != base) {
			loff_t rp = base;
			ssize_t n;

			memset(rbuf, 0, RUSTFS_DIRECT_BATCH);
			n = kernel_read(f, rbuf, RUSTFS_DIRECT_BATCH, &rp);
			if (n < 0) {
				err = (int)n;
				break;
			}
			if ((size_t)n < RUSTFS_DIRECT_BATCH)
				memset(rbuf + n, 0,
				       RUSTFS_DIRECT_BATCH - (size_t)n);
			be->direct_rfile = f;
			be->direct_roff = base;
			be->direct_rvalid = true;
		}
		in = (size_t)(pos - base);
		take = min_t(size_t, len - done, RUSTFS_DIRECT_BATCH - in);
		memcpy((u8 *)dst + done, rbuf + in, take);
		done += take;
	}
	mutex_unlock(&be->direct_lock);
	if (err)
		return done ? (int)done : err;
	return (int)done;
}

static int rustfs_be_direct_write_buf(struct rustfs_backend *be, struct file *f,
				      u64 off, const void *src, size_t len)
{
	u8 *wbuf = be->direct_wbuf;
	size_t done = 0;
	int err = 0;

	if (!wbuf || len > RUSTFS_DIRECT_BATCH) {
		mutex_lock(&be->direct_lock);
		err = rustfs_direct_flush_locked(be);
		mutex_unlock(&be->direct_lock);
		if (err)
			return err;
		return rustfs_be_direct_write_raw(f, off, src, len);
	}
	mutex_lock(&be->direct_lock);
	if (be->direct_rvalid && be->direct_rfile == f)
		be->direct_rvalid = false;
	while (done < len) {
		u64 pos = off + done;
		u64 base = pos & ~((u64)RUSTFS_DIRECT_BATCH - 1);
		size_t in = (size_t)(pos - base);
		size_t slot = in / PAGE_SIZE;
		size_t bo = in % PAGE_SIZE;
		size_t take = min_t(size_t, len - done, PAGE_SIZE - bo);
		u16 bit = (u16)(1u << slot);
		u8 *block;

		if (!be->direct_wvalid || be->direct_wfile != f ||
		    be->direct_woff != base) {
			err = rustfs_direct_flush_locked(be);
			if (err)
				break;
			be->direct_wfile = f;
			be->direct_woff = base;
			be->direct_wmask = 0;
			be->direct_wloaded = 0;
			be->direct_wvalid = true;
		}
		block = wbuf + slot * PAGE_SIZE;
		if (!(be->direct_wloaded & bit)) {
			if (bo != 0 || take != PAGE_SIZE) {
				err = rustfs_direct_read_page(
					f, base + slot * PAGE_SIZE, block);
				if (err)
					break;
			}
			be->direct_wloaded |= bit;
		}
		memcpy(block + bo, (const u8 *)src + done, take);
		be->direct_wmask |= bit;
		done += take;
		if (be->direct_wmask == 0xffff) {
			err = rustfs_direct_flush_locked(be);
			if (err)
				break;
		}
	}
	mutex_unlock(&be->direct_lock);
	if (err)
		return done ? (int)done : err;
	return (int)done;
}

static ssize_t rustfs_be_read_kbuf(struct rustfs_mount *m, bool priv, u64 off,
				   void *buf, size_t len)
{
	struct rustfs_backend *be = m ? m->be : NULL;
	size_t done = 0;

	if (!be)
		return -EIO;
	if (be->kind == RUSTFS_BE_MEM) {
		if (priv)
			return -EIO;
		return rustfs_be_mem_read_kbuf(be, off, buf, len);
	}
	if (be->kind == RUSTFS_BE_DIRECT) {
		struct rustfs_be_dest d;
		int r;

		if (rustfs_be_resolve(m, priv, off, &d))
			return -EIO;
		kfs_stat_backing_call();
		r = rustfs_be_direct_read_buf(be, d.f, d.off, buf, len);
		if (r > 0)
			kfs_stat_copy(1, (unsigned long)r);
		return r;
	}
	while (done < len) {
		struct rustfs_be_dest d;
		loff_t pos;
		size_t l;
		ssize_t n;

		if (rustfs_be_resolve(m, priv, off + done, &d))
			return done ? (ssize_t)done : -EIO;
		l = min_t(size_t, len - done, d.contig);
		pos = d.off;
		kfs_stat_backing_call();
		n = kernel_read(d.f, (u8 *)buf + done, l, &pos);
		if (n > 0)
			kfs_stat_copy(1, (unsigned long)n);
		if (n < 0)
			return done ? (ssize_t)done : n;
		if (!n)
			break;
		done += (size_t)n;
		if ((size_t)n < l)
			break;
	}
	return (ssize_t)done;
}

static ssize_t rustfs_be_write_kbuf(struct rustfs_mount *m, bool priv,
				    u64 off, const void *buf, size_t len)
{
	struct rustfs_backend *be = m ? m->be : NULL;
	size_t done = 0;

	if (!be)
		return -EIO;
	if (be->kind == RUSTFS_BE_MEM) {
		if (priv)
			return -EIO;
		return rustfs_be_mem_write_kbuf(be, off, buf, len);
	}
	if (be->kind == RUSTFS_BE_DIRECT) {
		struct rustfs_be_dest d;
		int r;

		if (rustfs_be_resolve(m, priv, off, &d))
			return -EIO;
		kfs_stat_backing_call();
		r = rustfs_be_direct_write_buf(be, d.f, d.off, buf, len);
		if (r > 0)
			kfs_stat_copy(1, (unsigned long)r);
		return r;
	}
	while (done < len) {
		struct rustfs_be_dest d;
		loff_t pos;
		size_t l;
		ssize_t n;

		if (rustfs_be_resolve(m, priv, off + done, &d))
			return done ? (ssize_t)done : -EIO;
		l = min_t(size_t, len - done, d.contig);
		pos = d.off;
		kfs_stat_backing_call();
		n = kernel_write(d.f, (const u8 *)buf + done, l, &pos);
		if (n > 0)
			kfs_stat_copy(1, (unsigned long)n);
		if (n < 0)
			return done ? (ssize_t)done : n;
		if (!n)
			return done ? (ssize_t)done : -EIO;
		done += (size_t)n;
		if ((size_t)n < l)
			return (ssize_t)done;
	}
	return (ssize_t)done;
}

static ssize_t rustfs_be_read_iov(struct rustfs_mount *m, bool priv, u64 off,
				  struct iov_iter *to, size_t len)
{
	struct rustfs_backend *be = m ? m->be : NULL;
	size_t total = min_t(size_t, len, iov_iter_count(to));
	size_t done = 0;

	if (!be)
		return -EIO;
	if (be->kind == RUSTFS_BE_MEM) {
		if (priv)
			return -EIO;
		return rustfs_be_mem_read_iov(be, off, to, total);
	}
	if (be->kind == RUSTFS_BE_DIRECT) {
		struct rustfs_be_dest d;
		unsigned long pg;
		u8 *tmp;
		size_t left = total;

		if (rustfs_be_resolve(m, priv, off, &d))
			return -EIO;
		pg = __get_free_page(GFP_KERNEL_ACCOUNT);
		if (!pg)
			return -ENOMEM;
		tmp = (u8 *)pg;
		kfs_stat_backing_call();
		while (left) {
			size_t chunk = min_t(size_t, left, PAGE_SIZE);
			int r = rustfs_be_direct_read_buf(be, d.f, d.off + done,
							  tmp, chunk);

			if (r < 0)
				break;
			if (!r)
				break;
			done += (size_t)copy_to_iter(tmp, (size_t)r, to);
			left -= (size_t)r;
			if ((size_t)r < chunk)
				break;
		}
		free_page(pg);
		if (done)
			kfs_stat_copy(1, (unsigned long)done);
		return done ? (ssize_t)done : -EIO;
	}
	while (done < total) {
		struct rustfs_be_dest d;
		struct iov_iter sub = *to;
		loff_t pos;
		size_t l;
		ssize_t n;

		if (rustfs_be_resolve(m, priv, off + done, &d))
			return done ? (ssize_t)done : -EIO;
		l = min_t(size_t, total - done, d.contig);
		iov_iter_truncate(&sub, l);
		pos = d.off;
		kfs_stat_backing_call();
		n = vfs_iter_read(d.f, &sub, &pos, 0);
		if (n > 0) {
			kfs_stat_copy(1, (unsigned long)n);
			iov_iter_advance(to, n);
			done += (size_t)n;
		}
		if (n <= 0)
			return done ? (ssize_t)done : n;
		if ((size_t)n < l)
			break;
	}
	return (ssize_t)done;
}

static ssize_t rustfs_be_write_iov(struct rustfs_mount *m, bool priv, u64 off,
				   struct iov_iter *from, size_t len)
{
	struct rustfs_backend *be = m ? m->be : NULL;
	size_t total = min_t(size_t, len, iov_iter_count(from));
	size_t done = 0;

	if (!be)
		return -EIO;
	if (be->kind == RUSTFS_BE_MEM) {
		if (priv)
			return -EIO;
		return rustfs_be_mem_write_iov(be, off, from, total);
	}
	if (be->kind == RUSTFS_BE_DIRECT) {
		struct rustfs_be_dest d;
		unsigned long pg;
		u8 *tmp;
		size_t left = total;

		if (rustfs_be_resolve(m, priv, off, &d))
			return -EIO;
		pg = __get_free_page(GFP_KERNEL_ACCOUNT);
		if (!pg)
			return -ENOMEM;
		tmp = (u8 *)pg;
		kfs_stat_backing_call();
		while (left) {
			size_t chunk = min_t(size_t, left, PAGE_SIZE);
			size_t got = copy_from_iter(tmp, chunk, from);
			int r;

			if (!got)
				break;
			r = rustfs_be_direct_write_buf(be, d.f, d.off + done, tmp, got);
			if (r <= 0)
				break;
			done += (size_t)r;
			left -= (size_t)r;
			if ((size_t)r < got)
				break;
		}
		if (done) {
			int fe = rustfs_be_direct_flush(be);

			if (fe && !done)
				done = fe;
		}
		free_page(pg);
		if (done)
			kfs_stat_copy(1, (unsigned long)done);
		return done ? (ssize_t)done : -EIO;
	}
	while (done < total) {
		struct rustfs_be_dest d;
		struct iov_iter sub = *from;
		loff_t pos;
		size_t l;
		ssize_t n;

		if (rustfs_be_resolve(m, priv, off + done, &d))
			return done ? (ssize_t)done : -EIO;
		l = min_t(size_t, total - done, d.contig);
		iov_iter_truncate(&sub, l);
		pos = d.off;
		kfs_stat_backing_call();
		n = vfs_iter_write(d.f, &sub, &pos, 0);
		if (n > 0) {
			kfs_stat_copy(1, (unsigned long)n);
			iov_iter_advance(from, n);
			done += (size_t)n;
		}
		if (n <= 0)
			return done ? (ssize_t)done : n;
		if ((size_t)n < l)
			return (ssize_t)done;
	}
	return (ssize_t)done;
}

static u64 rustfs_be_len(struct rustfs_mount *m, bool priv)
{
	struct rustfs_backend *be = m ? m->be : NULL;
	u64 end = 0;
	u32 i;

	if (!be)
		return 0;
	if (be->kind == RUSTFS_BE_MEM)
		return priv ? 0 : be->mem_len;
	if (be->kind == RUSTFS_BE_SINGLE || be->kind == RUSTFS_BE_BLOCK ||
	    be->kind == RUSTFS_BE_DIRECT || be->shards <= 1) {
		struct file *f = priv ? be->priv[0] : be->base[0];

		return f ? (u64)i_size_read(file_inode(f)) : 0;
	}
	for (i = 0; i < be->shards; i++) {
		struct file *f = priv ? be->priv[i] : be->base[i];
		u64 sz, last_local, logical_chunk, logical_end;

		if (!f)
			continue;
		sz = (u64)i_size_read(file_inode(f));
		if (!sz)
			continue;
		last_local = (sz - 1) >> RUSTFS_SHARD_SHIFT;
		logical_chunk = last_local * be->shards + i;
		logical_end = (logical_chunk << RUSTFS_SHARD_SHIFT) +
			      ((sz - 1) & (RUSTFS_SHARD_BYTES - 1)) + 1;
		if (logical_end > end)
			end = logical_end;
	}
	return end;
}

u64 kfs_base_len(u32 ctx)
{
	return rustfs_be_len(rustfs_mount_of(ctx), false);
}

ssize_t kfs_base_read(u32 ctx, u64 off, void *buf, size_t len)
{
	return rustfs_be_read_kbuf(rustfs_mount_of(ctx), false, off, buf, len);
}

ssize_t kfs_base_write(u32 ctx, u64 off, const void *buf, size_t len)
{
	return rustfs_be_write_kbuf(rustfs_mount_of(ctx), false, off, buf, len);
}

u64 kfs_priv_len(u32 ctx)
{
	return rustfs_be_len(rustfs_mount_of(ctx), true);
}

ssize_t kfs_priv_read(u32 ctx, u64 off, void *buf, size_t len)
{
	return rustfs_be_read_kbuf(rustfs_mount_of(ctx), true, off, buf, len);
}

ssize_t kfs_priv_write(u32 ctx, u64 off, const void *buf, size_t len)
{
	return rustfs_be_write_kbuf(rustfs_mount_of(ctx), true, off, buf, len);
}

/* Allocation hints for the VFS adapter: striped/CPU-owned modes give each
 * dense extent its own 64 KiB region; CPU mode also picks the shard owned by
 * the current CPU so concurrent writers stay on separate backing inodes. */
u64 kfs_data_align(u32 ctx)
{
	struct rustfs_mount *m = rustfs_mount_of(ctx);

	if (m && m->be && (m->be->kind == RUSTFS_BE_MULTI ||
			   m->be->kind == RUSTFS_BE_CPU))
		return RUSTFS_SHARD_BYTES;
	if (m && m->be && m->be->mmap_direct &&
	    m->be->kind == RUSTFS_BE_SINGLE)
		return PAGE_SIZE;
	return 8;
}

u32 kfs_data_shards(u32 ctx)
{
	struct rustfs_mount *m = rustfs_mount_of(ctx);

	if (m && m->be && (m->be->kind == RUSTFS_BE_MULTI ||
			   m->be->kind == RUSTFS_BE_CPU))
		return m->be->shards;
	return 1;
}

u64 kfs_data_owner(u32 ctx)
{
	struct rustfs_mount *m = rustfs_mount_of(ctx);

	if (m && m->be && m->be->kind == RUSTFS_BE_CPU)
		return raw_smp_processor_id() % m->be->shards;
	return ~0ULL;
}

static void rustfs_be_close_all(struct rustfs_backend *be)
{
	u32 i;

	if (!be)
		return;
	for (i = 0; i < be->nbase && i < RUSTFS_BACKEND_MAX; i++) {
		if (be->base[i]) {
			filp_close(be->base[i], NULL);
			be->base[i] = NULL;
		}
	}
	for (i = 0; i < be->npriv && i < RUSTFS_BACKEND_MAX; i++) {
		if (be->priv[i]) {
			filp_close(be->priv[i], NULL);
			be->priv[i] = NULL;
		}
	}
	be->nbase = 0;
	be->npriv = 0;
}

static void rustfs_be_destroy(struct rustfs_mount *m)
{
	struct rustfs_backend *be = m ? m->be : NULL;
	u32 i;

	if (!be)
		return;
	rustfs_be_direct_flush(be);
	rustfs_direct_free_buf(be->direct_rbuf);
	rustfs_direct_free_buf(be->direct_wbuf);
	rustfs_be_close_all(be);
	for (i = 0; i < RUSTFS_BACKEND_MAX; i++) {
		kfree(be->priv_paths[i]);
		be->priv_paths[i] = NULL;
	}
	if (be->kind == RUSTFS_BE_MEM) {
		struct page *page;
		unsigned long idx;

		xa_for_each(&be->pages, idx, page) {
			if (!xa_is_value(page))
				__free_page(page);
		}
		xa_destroy(&be->pages);
	}
	kfree(be);
	m->be = NULL;
}

static int rustfs_be_open(struct rustfs_mount *m, struct fs_context *fc,
			  struct rustfs_fs_context *fctx, bool clone)
{
	struct rustfs_backend *be;
	enum rustfs_backend_kind kind = RUSTFS_BE_SINGLE;
	u32 shards = 1, i;
	char *privbase = NULL;
	int err = 0;

	if (fctx && fctx->backend) {
		err = rustfs_be_kind(fctx->backend, &kind);
		if (err)
			return err;
	}
	if (kind == RUSTFS_BE_MULTI || kind == RUSTFS_BE_CPU) {
		int n = (fctx && fctx->shards > 0) ? fctx->shards : 4;

		if (n < 1 || n > RUSTFS_BACKEND_MAX)
			return -EINVAL;
		shards = (u32)n;
	}
	if (clone && (kind == RUSTFS_BE_MEM || kind == RUSTFS_BE_BLOCK))
		return -EINVAL;
	be = kzalloc(sizeof(*be), GFP_KERNEL);
	if (!be)
		return -ENOMEM;
	be->kind = kind;
	be->shards = shards;
	mutex_init(&be->direct_lock);
	if (kind == RUSTFS_BE_DIRECT) {
		be->direct_rbuf = rustfs_direct_alloc_buf();
		be->direct_wbuf = rustfs_direct_alloc_buf();
	}
	m->be = be;
	be->mmap_direct = fctx && fctx->mmap_direct;
	be->pagecache = kind == RUSTFS_BE_MEM && fctx && fctx->mem_pagecache;
	if (kind == RUSTFS_BE_MEM)
		xa_init(&be->pages);
	if (be->mmap_direct &&
	    !(kind == RUSTFS_BE_SINGLE || kind == RUSTFS_BE_MULTI ||
	      kind == RUSTFS_BE_CPU)) {
		err = -EINVAL;
		goto fail;
	}
	if (be->pagecache && clone) {
		err = -EINVAL;
		goto fail;
	}
	if (kind != RUSTFS_BE_MEM) {
		for (i = 0; i < shards; i++) {
			char *path = rustfs_be_path(fc->source, shards, i);
			struct file *f;

			if (!path) {
				err = -ENOMEM;
				goto fail;
			}
			if (kind == RUSTFS_BE_BLOCK)
				f = filp_open(path, O_RDWR | O_LARGEFILE, 0);
			else if (clone)
				f = filp_open(path, O_RDONLY | O_LARGEFILE |
					      (kind == RUSTFS_BE_DIRECT ? O_DIRECT : 0),
					      0);
			else
				f = filp_open(path, O_RDWR | O_CREAT | O_LARGEFILE |
					      (kind == RUSTFS_BE_DIRECT ? O_DIRECT : 0),
					      0600);
			kfree(path);
			if (IS_ERR(f)) {
				err = PTR_ERR(f);
				goto fail;
			}
			be->base[i] = f;
			be->nbase++;
		}
	}
	if (clone) {
		if (fctx && fctx->priv_dir)
			privbase = kasprintf(GFP_KERNEL, "%s/priv.%u",
					     fctx->priv_dir,
					     atomic_inc_return(&rustfs_priv_seq));
		else
			privbase = kasprintf(GFP_KERNEL, "%s.priv.%u", fc->source,
					     atomic_inc_return(&rustfs_priv_seq));
		if (!privbase) {
			err = -ENOMEM;
			goto fail;
		}
		for (i = 0; i < shards; i++) {
			char *path = rustfs_be_path(privbase, shards, i);
			struct file *f;

			if (!path) {
				err = -ENOMEM;
				goto fail;
			}
			f = filp_open(path, O_RDWR | O_CREAT | O_TRUNC | O_LARGEFILE |
				      (kind == RUSTFS_BE_DIRECT ? O_DIRECT : 0),
				      0600);
			if (IS_ERR(f)) {
				kfree(path);
				err = PTR_ERR(f);
				goto fail;
			}
			be->priv_paths[i] = path;
			be->priv[i] = f;
			be->npriv++;
		}
		kfree(privbase);
	}
	return 0;
fail:
	kfree(privbase);
	rustfs_be_destroy(m);
	return err;
}

static int rustfs_be_fsync_range(struct rustfs_mount *m, bool priv, u64 off,
				  size_t len, int datasync)
{
	struct rustfs_backend *be = m ? m->be : NULL;
	int err = 0;

	if (!be || be->kind == RUSTFS_BE_MEM)
		return 0;
	err = rustfs_be_direct_flush(be);
	if (err)
		return err;
	while (len) {
		struct rustfs_be_dest d;
		size_t l;
		int r;

		if (rustfs_be_resolve(m, priv, off, &d))
			return err ? err : -EIO;
		l = min_t(size_t, len, d.contig);
		r = vfs_fsync_range(d.f, d.off, d.off + (loff_t)l - 1,
				    datasync);
		if (r && !err)
			err = r;
		off += l;
		len -= l;
	}
	return err;
}

static int rustfs_be_fsync(struct rustfs_mount *m)
{
	struct rustfs_backend *be = m ? m->be : NULL;
	u32 i, n;
	int first = 0;

	if (!be || be->kind == RUSTFS_BE_MEM)
		return 0;
	first = rustfs_be_direct_flush(be);
	n = be->npriv ? be->npriv : be->nbase;
	for (i = 0; i < n && i < RUSTFS_BACKEND_MAX; i++) {
		struct file *f = be->npriv ? be->priv[i] : be->base[i];
		int err;

		if (!f)
			continue;
		err = vfs_fsync(f, 0);
		if (err && !first)
			first = err;
	}
	return first;
}

/* ---------------- reports ---------------- */

void kfs_report_data(u64 write_calls, u64 write_bytes, u64 read_calls,
		     u64 read_bytes, u64 data_alloc, u64 extents)
{
	pr_info("rustfs: data write_calls=%llu write_bytes=%llu read_calls=%llu read_bytes=%llu alloc_bytes=%llu extents=%llu\n",
		write_calls, write_bytes, read_calls, read_bytes, data_alloc,
		extents);
}

void kfs_report(u64 reloads, u64 evictions, u64 writeback, u64 written, u64 read)
{
	pr_info("rustfs: cache reloads=%llu evictions=%llu writeback=%llu written=%llu read=%llu\n",
		reloads, evictions, writeback, written, read);
}

/*
 * Chunk registry. Chunks are allocated from the kernel and registered so a
 * module unload can release anything still live. Each allocation carries a
 * small header with its registry index, so a free is O(1): clear the slot and
 * push the index on a reuse list. Context destruction relies on this to
 * release its private COW chunks while other mounts keep running.
 */
struct rustfs_chunk_hdr {
	u32 magic;
	u32 index;
};

#define RUSTFS_CHUNK_MAGIC 0x4b465343u /* "KFS C" */

static void *rustfs_chunks[RUSTFS_CHUNKS_MAX];
static u32 rustfs_chunk_reuse[RUSTFS_CHUNKS_MAX];
static u32 rustfs_nchunks;
static u32 rustfs_nreuse;
static unsigned int rustfs_live_chunks;
module_param(rustfs_live_chunks, uint, 0444);
MODULE_PARM_DESC(rustfs_live_chunks, "live kernel chunks owned by the module");

void *kfs_chunk_alloc(size_t bytes)
{
	struct rustfs_chunk_hdr *h;
	u32 i;

	h = kmalloc(bytes + sizeof(*h), GFP_KERNEL_ACCOUNT);
	if (!h)
		return NULL;
	mutex_lock(&rustfs_chunk_lock);
	if (rustfs_nreuse) {
		i = rustfs_chunk_reuse[--rustfs_nreuse];
	} else {
		if (rustfs_nchunks >= RUSTFS_CHUNKS_MAX) {
			mutex_unlock(&rustfs_chunk_lock);
			kfree(h);
			return NULL;
		}
		i = rustfs_nchunks++;
	}
	h->magic = RUSTFS_CHUNK_MAGIC;
	h->index = i;
	rustfs_chunks[i] = h;
	rustfs_live_chunks++;
	mutex_unlock(&rustfs_chunk_lock);
	return h + 1;
}

void kfs_chunk_free(void *p, size_t bytes)
{
	struct rustfs_chunk_hdr *h, *dead = NULL;
	u32 i;

	(void)bytes;
	if (!p)
		return;
	mutex_lock(&rustfs_chunk_lock);
	h = (struct rustfs_chunk_hdr *)p - 1;
	if (h->magic == RUSTFS_CHUNK_MAGIC) {
		i = h->index;
		h->magic = 0;
		rustfs_chunks[i] = NULL;
		if (rustfs_nreuse < RUSTFS_CHUNKS_MAX)
			rustfs_chunk_reuse[rustfs_nreuse++] = i;
		if (rustfs_live_chunks)
			rustfs_live_chunks--;
		dead = h;
	}
	mutex_unlock(&rustfs_chunk_lock);
	kfree(dead);
}

void kfs_report_extents(u64 files, u64 extents, u64 spilled, u64 arena_used,
			u64 arena_live, const u64 *hist, u32 n,
			const u64 *size_hist, u32 sn)
{
	char buf[160];
	u32 i;
	int len = 0;

	pr_info("rustfs: extents files=%llu extents=%llu spilled=%llu arena_used=%llu arena_live=%llu\n",
		files, extents, spilled, arena_used, arena_live);
	for (i = 0; i < n && len < (int)sizeof(buf); i++) {
		if (!hist[i])
			continue;
		len += scnprintf(buf + len, sizeof(buf) - len, "%s%u:%llu",
				 len ? " " : "", i, hist[i]);
	}
	pr_info("rustfs: extent histogram (per file, last bucket = %u+): %s\n",
		n - 1, buf);
	if (sn >= 8)
		pr_info("rustfs: size histogram <4K:%llu <64K:%llu <1M:%llu <16M:%llu <256M:%llu <4G:%llu <64G:%llu 64G+:%llu\n",
			size_hist[0], size_hist[1], size_hist[2], size_hist[3],
			size_hist[4], size_hist[5], size_hist[6], size_hist[7]);
}

static inline bool rustfs_has_handle(struct inode *inode)
{
	return inode->i_private != NULL;
}

/* i_private holds aux = handle + 1, so handle 0 is a valid file. */
static inline u32 rustfs_handle(struct inode *inode)
{
	return (u32)(unsigned long)inode->i_private - 1;
}

/* ---------------- file data path ---------------- */

/*
 * MAP_SHARED writes live in the page cache until writeback. The direct data
 * path is the source of truth for read()/write(), so flush dirty mmap pages
 * for a range before either direction touches the data path. Only the tags
 * are inspected here; the range scan itself happens in the flush.
 */
static bool rustfs_range_needs_writeback(struct inode *inode, loff_t start,
					 loff_t end)
{
	struct address_space *mapping = inode->i_mapping;

	(void)start;
	(void)end;
	if (mapping_empty(mapping))
		return false;
	return mapping_tagged(mapping, PAGECACHE_TAG_DIRTY) ||
	       mapping_tagged(mapping, PAGECACHE_TAG_WRITEBACK);
}

static int rustfs_flush_range(struct inode *inode, loff_t start, loff_t end)
{
	int err;

	if (!rustfs_range_needs_writeback(inode, start, end))
		return 0;
	err = filemap_write_and_wait_range(inode->i_mapping, start, end);
	/* A writeback error can arrive as a positive errno; callers return
	 * this value from read()/write(), where positive means "bytes". */
	return err > 0 ? -err : err;
}

static ssize_t rustfs_backing_read(struct rustfs_mount *m, u64 doff,
				   struct iov_iter *to, size_t len)
{
	bool priv = doff >= RUSTFS_BASE_LIMIT;

	return rustfs_be_read_iov(m, priv,
				  priv ? doff - RUSTFS_BASE_LIMIT : doff,
				  to, len);
}

static ssize_t rustfs_backing_write(struct rustfs_mount *m, u64 doff,
				    struct iov_iter *from, size_t len)
{
	bool priv = doff >= RUSTFS_BASE_LIMIT;

	return rustfs_be_write_iov(m, priv,
				   priv ? doff - RUSTFS_BASE_LIMIT : doff,
				   from, len);
}

/* Kernel-buffer variants for the mmap page-cache path. */
static ssize_t rustfs_backing_read_kbuf(struct rustfs_mount *m, u64 doff,
					void *buf, size_t len)
{
	bool priv = doff >= RUSTFS_BASE_LIMIT;

	return rustfs_be_read_kbuf(m, priv,
				   priv ? doff - RUSTFS_BASE_LIMIT : doff,
				   buf, len);
}

static ssize_t rustfs_backing_write_kbuf(struct rustfs_mount *m, u64 doff,
					 const void *buf, size_t len)
{
	bool priv = doff >= RUSTFS_BASE_LIMIT;

	return rustfs_be_write_kbuf(m, priv,
				    priv ? doff - RUSTFS_BASE_LIMIT : doff,
				    buf, len);
}

/*
 * Read a file range into a kernel buffer using the range snapshot API. The
 * engine lock is released before backing I/O; holes and short backing reads
 * are zero-filled without pre-zeroing mapped bytes. Returns -EOPNOTSUPP
 * (before touching the buffer) for the legacy LRU store.
 */
static ssize_t rustfs_read_kbuf_direct(struct rustfs_mount *m, u32 ctx,
				       u32 h, u64 pos, void *buf, size_t len)
{
	size_t done = 0;

	while (done < len) {
		u64 doffs[RUSTFS_IO_SEGS], lens[RUSTFS_IO_SEGS];
		u32 cnt = 0, i;
		s64 cov;

		cov = rustfs_read_segments(ctx, h, pos + done, len - done,
					   doffs, lens, RUSTFS_IO_SEGS, &cnt);
		if (cov == -95)
			return -EOPNOTSUPP;
		if (cov < 0)
			return cov;
		if (!cnt)
			break;
		for (i = 0; i < cnt && done < len; i++) {
			size_t l = lens[i];
			u8 *dst = (u8 *)buf + done;

			if (l > len - done)
				l = len - done;
			if (doffs[i] == ~0ULL) {
				memset(dst, 0, l);
			} else {
				ssize_t n = rustfs_backing_read_kbuf(m, doffs[i],
								     dst, l);

				if (n < 0)
					return n;
				if ((size_t)n < l)
					memset(dst + n, 0, l - (size_t)n);
			}
			done += l;
		}
	}
	return (ssize_t)done;
}

/*
 * Write a kernel buffer range through the direct extent path without holding
 * the engine lock across backing I/O. Returns -EOPNOTSUPP before mutation
 * for the legacy LRU store.
 */
static ssize_t rustfs_write_kbuf_direct(struct rustfs_mount *m, u32 ctx,
					u32 h, u64 pos, const void *buf,
					size_t len)
{
	size_t done = 0;

	while (done < len) {
		u64 doffs[RUSTFS_IO_SEGS], lens[RUSTFS_IO_SEGS];
		u8 is_new[RUSTFS_IO_SEGS];
		u32 cnt = 0, i;
		s64 cov;

		cov = rustfs_write_prepare(ctx, h, pos + done, len - done,
					   doffs, lens, is_new,
					   RUSTFS_IO_SEGS, &cnt);
		if (cov == -95)
			return done ? (ssize_t)done : -EOPNOTSUPP;
		if (cov < 0)
			return done ? (ssize_t)done : cov;
		if (!cnt)
			break;
		for (i = 0; i < cnt && done < len; i++) {
			size_t l = lens[i];
			const u8 *src = (const u8 *)buf + done;
			ssize_t n, cr;

			if (l > len - done)
				l = len - done;
			n = rustfs_backing_write_kbuf(m, doffs[i], src, l);
			if (n < 0)
				return done ? (ssize_t)done : n;
			if (!n)
				return done ? (ssize_t)done : -EIO;
			if (is_new[i]) {
				cr = rustfs_write_commit(ctx, h, pos + done,
							 doffs[i], (u64)n);
				if (cr < 0)
					return done ? (ssize_t)done : cr;
			}
			done += (size_t)n;
			if ((size_t)n < l)
				return done ? (ssize_t)done : -EIO;
		}
	}
	return (ssize_t)done;
}

/*
 * Direct range read: take a segment snapshot under the ctx lock, then copy
 * directly from the backing file page cache into the caller's iov without a
 * bounce buffer or lock held across I/O. Returns -EOPNOTSUPP before any data
 * is consumed when the mount uses the legacy LRU path.
 */
static ssize_t rustfs_read_iter_direct(struct inode *inode,
				       struct iov_iter *to, loff_t *ppos,
				       size_t left)
{
	struct rustfs_mount *m = inode->i_sb->s_fs_info;
	u32 ctx = rustfs_ctx(inode->i_sb);
	u32 h = rustfs_handle(inode);
	loff_t pos = *ppos;
	ssize_t done = 0;

	while (left) {
		u64 doffs[RUSTFS_IO_SEGS], lens[RUSTFS_IO_SEGS];
		u32 cnt = 0, i;
		s64 cov;

		cov = rustfs_read_segments(ctx, h, (u64)pos, (u64)left,
					   doffs, lens, RUSTFS_IO_SEGS, &cnt);
		if (cov == -95)
			return done ? done : -EOPNOTSUPP;
		if (cov < 0) {
			if (!done)
				return cov;
			break;
		}
		if (!cnt)
			break;
		for (i = 0; i < cnt && left; i++) {
			u64 l = lens[i];
			u64 d = doffs[i];
			ssize_t n;

			if (l > left)
				l = left;
			if (d == ~0ULL) {
				size_t z = iov_iter_zero(l, to);

				if (z != l) {
					pos += z;
					done += z;
					left -= z;
					goto out;
				}
			} else {
				n = rustfs_backing_read(m, d, to, l);
				if (n < 0) {
					if (!done) {
						*ppos = pos;
						return n;
					}
					goto out;
				}
				if ((u64)n < l) {
					size_t z = iov_iter_zero(l - (u64)n, to);

					if (z != l - (u64)n) {
						done += n + z;
						pos += n + z;
						goto out;
					}
				}
			}
			pos += l;
			done += l;
			left -= l;
		}
	}
out:
	*ppos = pos;
	return done;
}

static ssize_t rustfs_read_iter(struct kiocb *iocb, struct iov_iter *to)
{
	struct inode *inode = file_inode(iocb->ki_filp);
	u32 ctx = rustfs_ctx(inode->i_sb);
	u8 kbuf[4096];
	ssize_t done = 0;
	size_t left = iov_iter_count(to);
	loff_t pos = iocb->ki_pos;
	loff_t size = i_size_read(inode);

	if (pos < 0 || pos >= size)
		return 0;
	if (left > (size_t)(size - pos))
		left = size - pos;
	if (left) {
		int err = rustfs_flush_range(inode, pos, pos + left - 1);

		if (err)
			return err;
	}
	if (left) {
		ssize_t d = rustfs_read_iter_direct(inode, to, &pos, left);

		if (d != -EOPNOTSUPP) {
			iocb->ki_pos = pos;
			return d;
		}
	}
	while (left) {
		size_t chunk = min_t(size_t, left, sizeof(kbuf));
		ssize_t n = rustfs_read(ctx,
				       rustfs_handle(inode),
				       kbuf, chunk, (u64)pos);
		size_t copied;

		if (n <= 0)
			break;
		kfs_stat_copy(1, (unsigned long)n);
		kfs_stat_bounce(chunk);
		copied = copy_to_iter(kbuf, n, to);
		done += copied;
		pos += copied;
		left -= copied;
		if (copied < (size_t)n)
			break;
	}
	iocb->ki_pos = pos;
	return done;
}

static ssize_t rustfs_write_iter_direct(struct kiocb *iocb,
					struct iov_iter *from, loff_t *ppos,
					size_t *leftp, ssize_t *done_out,
					ssize_t *err_out)
{
	struct inode *inode = file_inode(iocb->ki_filp);
	struct rustfs_mount *m = inode->i_sb->s_fs_info;
	u32 ctx = rustfs_ctx(inode->i_sb);
	u32 h = rustfs_handle(inode);
	loff_t pos = *ppos;
	ssize_t done = *done_out;
	size_t left = *leftp;

	while (left) {
		u64 doffs[RUSTFS_IO_SEGS], lens[RUSTFS_IO_SEGS];
		u8 is_new[RUSTFS_IO_SEGS];
		u32 cnt = 0, i;
		s64 cov;

		cov = rustfs_write_prepare(ctx, h, (u64)pos, (u64)left,
					   doffs, lens, is_new, RUSTFS_IO_SEGS,
					   &cnt);
		if (cov == -95) {
			if (done)
				break;
			*leftp = left;
			*ppos = pos;
			*done_out = done;
			*err_out = -EOPNOTSUPP;
			return -EOPNOTSUPP;
		}
		if (cov < 0) {
			*err_out = cov;
			break;
		}
		if (!cnt)
			break;
		for (i = 0; i < cnt && left; i++) {
			u64 l = lens[i];
			ssize_t n, cr;

			if (l > left)
				l = left;
			n = rustfs_backing_write(m, doffs[i], from, l);
			if (n < 0) {
				*err_out = n;
				*ppos = pos;
				*done_out = done;
				*leftp = left;
				return n;
			}
			if (is_new[i] && n > 0) {
				cr = rustfs_write_commit(ctx, h, (u64)pos,
							 doffs[i], (u64)n);
				if (cr < 0) {
					*err_out = cr;
					*ppos = pos;
					*done_out = done;
					*leftp = left;
					return cr;
				}
			}
			pos += n;
			done += n;
			left -= (size_t)n;
			if ((u64)n < l) {
				*ppos = pos;
				*done_out = done;
				*leftp = left;
				return 0;
			}
		}
	}
	*ppos = pos;
	*done_out = done;
	*leftp = left;
	return 0;
}

static ssize_t rustfs_write_iter(struct kiocb *iocb, struct iov_iter *from)
{
	struct inode *inode = file_inode(iocb->ki_filp);
	u32 ctx = rustfs_ctx(inode->i_sb);
	u8 kbuf[4096];
	ssize_t ret = generic_write_checks(iocb, from);
	loff_t start = iocb->ki_pos;
	loff_t pos = iocb->ki_pos;
	ssize_t done = 0;
	size_t left;
	bool legacy = false;

	if (ret <= 0)
		return ret;
	/* mtime/ctime must move on write: cargo and make use them to decide
	 * whether an incremental rebuild is needed. */
	ret = file_modified(iocb->ki_filp);
	if (ret)
		return ret;
	left = iov_iter_count(from);
	/* Dirty mmap pages must reach the data path before this write can
	 * overwrite or invalidate them. */
	if (left) {
		int err = rustfs_flush_range(inode, start, start + left - 1);

		if (err)
			return err;
	}
	while (left) {
		if (!legacy) {
			ssize_t derr = 0, r;

			r = rustfs_write_iter_direct(iocb, from, &pos, &left,
						     &done, &derr);
			if (r != -EOPNOTSUPP) {
				if (derr < 0)
					ret = derr;
				break;
			}
			legacy = true;
			continue;
		}
		{
			size_t chunk = min_t(size_t, left, sizeof(kbuf));
			size_t got = copy_from_iter(kbuf, chunk, from);
			ssize_t n;

			if (!got)
				break;
			kfs_stat_copy(1, (unsigned long)got);
			kfs_stat_bounce(got);
			n = rustfs_write(ctx, rustfs_handle(inode),
					 kbuf, got, (u64)pos);
			if (n <= 0) {
				ret = n;
				break;
			}
			pos += n;
			done += n;
			left -= n;
			if ((size_t)n < got)
				break;
		}
	}
	if (pos > i_size_read(inode)) {
		i_size_write(inode, pos);
		rustfs_ns_set_size(ctx, inode->i_ino, (u64)pos);
	}
	/* mmap readers must not see a page cached before this write. */
	if (done && !mapping_empty(inode->i_mapping)) {
		long r = invalidate_inode_pages2_range(
			inode->i_mapping, start >> PAGE_SHIFT,
			(pos - 1) >> PAGE_SHIFT);

		if (r == -EBUSY) {
			/* A concurrent mmap write redirtied the range. */
			filemap_write_and_wait_range(inode->i_mapping, start,
						     pos - 1);
			r = invalidate_inode_pages2_range(
				inode->i_mapping, start >> PAGE_SHIFT,
				(pos - 1) >> PAGE_SHIFT);
		}
	}
	if (done) {
		struct rustfs_mount *wm = inode->i_sb->s_fs_info;

		if (wm && wm->be && wm->be->mmap_direct)
			unmap_mapping_range(inode->i_mapping, start,
					    pos - start, 1);
	}
	iocb->ki_pos = pos;
	return done ? done : ret;
}

static int rustfs_fsync(struct file *file, loff_t start, loff_t end, int datasync)
{
	struct super_block *sb = file_inode(file)->i_sb;
	struct rustfs_mount *m = sb->s_fs_info;
	int err;

	(void)datasync;
	/* msync/fsync must first push dirty mmap pages into the data path. */
	err = filemap_write_and_wait_range(file->f_mapping, start, end);
	if (err)
		return err;
	if (!m)
		return 0;
	if (m->be && m->be->kind != RUSTFS_BE_MEM &&
	    rustfs_has_handle(file_inode(file))) {
		u64 off = 0, len = 0;
		s64 r = rustfs_file_fsync_range(rustfs_ctx(sb),
					       rustfs_handle(file_inode(file)),
					       &off, &len);

		if (r == 0) {
			bool priv = off >= RUSTFS_BASE_LIMIT;

			if (!len)
				return 0;
			return rustfs_be_fsync_range(m, priv,
						     priv ? off - RUSTFS_BASE_LIMIT : off,
						     (size_t)len, datasync);
		}
		if (r != -95)
			return (int)r;
	}
	return rustfs_be_fsync(m);
}

/*
 * Read-only direct mmap: map the backing file's page-cache page directly
 * into the process PTE when the file range is a single page-aligned dense
 * extent. No RustFS folio cache copy exists for those pages. Anything else
 * (small files, partial last page, multi-extent splits, holes, writable
 * mappings) falls back to generic_file_mmap / filemap_fault and the normal
 * folio path. Only files whose allocation is page-aligned (large files under
 * mmap_direct) qualify; small files keep their dense 8-byte placement.
 */
extern vm_fault_t filemap_fault(struct vm_fault *vmf);
extern vm_fault_t filemap_page_mkwrite(struct vm_fault *vmf);

#define RUSTFS_DIRECT_AROUND 16UL /* pages in an aligned fault-around window */

static vm_fault_t rustfs_direct_fault(struct vm_fault *vmf);
static vm_fault_t rustfs_direct_single(struct vm_fault *vmf);

/* Resolve one file page to a backing page, optionally only when already
 * uptodate in the backing page cache (fault-around uses that for neighbours
 * so cold faults do not trigger extra disk reads). */
static struct page *rustfs_direct_page(struct rustfs_mount *m, u64 doff,
				       bool might_read)
{
	struct rustfs_be_dest d;
	struct page *page;
	bool priv = doff >= RUSTFS_BASE_LIMIT;

	if (rustfs_be_resolve(m, priv, priv ? doff - RUSTFS_BASE_LIMIT : doff,
			      &d) || !d.f || (d.off & (PAGE_SIZE - 1)) ||
	    d.contig < PAGE_SIZE)
		return ERR_PTR(-EIO);
	if (might_read)
		page = read_mapping_page(file_inode(d.f)->i_mapping,
					 d.off >> PAGE_SHIFT, NULL);
	else {
		page = find_get_page(file_inode(d.f)->i_mapping,
				     d.off >> PAGE_SHIFT);
		if (page && !PageUptodate(page)) {
			put_page(page);
			page = NULL;
		}
		if (!page)
			return ERR_PTR(-EAGAIN);
	}
	return page;
}

/* Read-only fault-around: map an aligned 16-page window of backing pages
 * directly. Pages absent from the backing cache are left for their own
 * faults (no synchronous extra I/O in the read-only fault path). */
static vm_fault_t rustfs_direct_fault_around(struct vm_fault *vmf)
{
	struct file *file = vmf->vma->vm_file;
	struct inode *inode = file_inode(file);
	struct rustfs_mount *m = inode->i_sb->s_fs_info;
	u32 ctx = rustfs_ctx(inode->i_sb);
	u32 h = rustfs_handle(inode);
	u64 fsz = (u64)i_size_read(inode);
	unsigned long vstart = vmf->vma->vm_pgoff;
	unsigned long vend = vstart + vma_pages(vmf->vma);
	unsigned long fend = (unsigned long)(fsz >> PAGE_SHIFT);
	unsigned long start = vmf->pgoff & ~(RUSTFS_DIRECT_AROUND - 1);
	unsigned long end = start + RUSTFS_DIRECT_AROUND;
	unsigned long p;
	bool mapped_current = false;
	vm_fault_t err = 0;

	if (start < vstart)
		start = vstart;
	if (end > vstart + vma_pages(vmf->vma))
		end = vstart + vma_pages(vmf->vma);
	if (end > fend)
		end = fend;
	p = start;
	while (p < end) {
		u64 off = (u64)p << PAGE_SHIFT;
		u64 doff = 0, avail = 0;
		unsigned long run;
		s64 r = rustfs_extent_run(ctx, h, off, &doff, &avail);

		if (r) {
			p++;
			continue;
		}
		run = (unsigned long)(avail >> PAGE_SHIFT);
		if (!run)
			run = 1;
		if (run > end - p)
			run = end - p;
		while (run) {
			struct page *page;
			unsigned long addr;

			page = rustfs_direct_page(m, doff, p == vmf->pgoff);
			if (IS_ERR(page)) {
				if (PTR_ERR(page) != -EAGAIN &&
				    p == vmf->pgoff && !err)
					err = PTR_ERR(page) == -ENOMEM ?
						VM_FAULT_OOM : VM_FAULT_SIGBUS;
				goto next;
			}
			addr = vmf->vma->vm_start +
			       ((p - vmf->vma->vm_pgoff) << PAGE_SHIFT);
			if (vmf_insert_page(vmf->vma, addr, page) &
			    (VM_FAULT_OOM | VM_FAULT_SIGBUS)) {
				if (p == vmf->pgoff && !err)
					err = VM_FAULT_SIGBUS;
			} else if (p == vmf->pgoff) {
				mapped_current = true;
			}
			put_page(page);
next:
			p++;
			doff += PAGE_SIZE;
			run--;
		}
	}
	if (err)
		return err;
	if (mapped_current)
		return VM_FAULT_NOPAGE;
	/* Current page was not cached (or not mapped): fall back to one-page
	 * fault handling so the page is read from backing. */
	return rustfs_direct_single(vmf);
}

static vm_fault_t rustfs_direct_single(struct vm_fault *vmf)
{
	struct file *file = vmf->vma->vm_file;
	struct inode *inode = file_inode(file);
	struct rustfs_mount *m = inode->i_sb->s_fs_info;
	u32 ctx = rustfs_ctx(inode->i_sb);
	loff_t pos = (loff_t)vmf->pgoff << PAGE_SHIFT;
	u64 doff = 0, avail = 0;
	struct page *page;
	s64 r;

	r = rustfs_extent_run(ctx, rustfs_handle(inode), (u64)pos, &doff,
			       &avail);
	if (r || avail < PAGE_SIZE)
		return filemap_fault(vmf);
	page = rustfs_direct_page(m, doff, true);
	if (IS_ERR(page))
		return PTR_ERR(page) == -ENOMEM ? VM_FAULT_OOM : VM_FAULT_SIGBUS;
	vmf->page = page;
	return 0;
}

static vm_fault_t rustfs_direct_fault(struct vm_fault *vmf)
{
	struct inode *inode = file_inode(vmf->vma->vm_file);
	struct rustfs_mount *m = inode->i_sb->s_fs_info;
	loff_t pos = (loff_t)vmf->pgoff << PAGE_SHIFT;
	loff_t size = i_size_read(inode);

	if (!m || !m->be || !m->be->mmap_direct || !rustfs_has_handle(inode))
		return VM_FAULT_SIGBUS;
	if (pos >= size)
		return VM_FAULT_SIGBUS;
	if ((u64)(size - pos) < PAGE_SIZE)
		return filemap_fault(vmf);
	if (!(vmf->vma->vm_flags & VM_WRITE)) {
		u64 doff = 0, avail = 0;
		s64 r = rustfs_extent_run(rustfs_ctx(inode->i_sb),
					  rustfs_handle(inode), (u64)pos,
					  &doff, &avail);

		if (r || avail < PAGE_SIZE)
			return filemap_fault(vmf);
		return rustfs_direct_fault_around(vmf);
	}
	return rustfs_direct_single(vmf);
}

static vm_fault_t rustfs_direct_page_mkwrite(struct vm_fault *vmf)
{
	struct file *file = vmf->vma->vm_file;
	struct inode *inode = file_inode(file);
	struct folio *folio = page_folio(vmf->page);

	if (!folio || !folio->mapping)
		return VM_FAULT_NOPAGE;
	/* Partial/last or unaligned pages use the VFS folio fallback. */
	if (folio->mapping == inode->i_mapping)
		return filemap_page_mkwrite(vmf);
	file_update_time(file);
	folio_lock(folio);
	folio_wait_stable(folio);
	return VM_FAULT_LOCKED;
}

static const struct vm_operations_struct rustfs_direct_vm_ops = {
	.fault = rustfs_direct_fault,
	.page_mkwrite = rustfs_direct_page_mkwrite,
};

static int rustfs_mmap(struct file *file, struct vm_area_struct *vma)
{
	struct inode *inode = file_inode(file);
	struct rustfs_mount *m = inode->i_sb->s_fs_info;

	if (S_ISREG(inode->i_mode) && m && m->be && m->be->mmap_direct &&
	    rustfs_has_handle(inode) &&
	    !((vma->vm_flags & VM_SHARED) && (vma->vm_flags & VM_WRITE) &&
	      m->clone)) {
		file_accessed(file);
		vm_flags_set(vma, VM_MIXEDMAP);
		vma->vm_ops = &rustfs_direct_vm_ops;
		return 0;
	}
	return generic_file_mmap(file, vma);
}

static const struct file_operations rustfs_file_operations = {
	.read_iter = rustfs_read_iter,
	.write_iter = rustfs_write_iter,
	.splice_read = filemap_splice_read,
	.splice_write = iter_file_splice_write,
	.mmap = rustfs_mmap,
	.fsync = rustfs_fsync,
	.llseek = generic_file_llseek,
};

/* ---------------- page cache (mmap) ---------------- */

/*
 * Page cache path for mmap.
 *
 * Read-only mappings (git maps config, index and pack files) only need
 * read_folio. Writable MAP_SHARED mappings additionally need dirty_folio on
 * the write fault and writepages to push the dirty folio back into the data
 * path; without them folio_mark_dirty() oopses on a NULL a_ops->dirty_folio.
 *
 * write_begin/write_end are deliberately absent: buffered writes go through
 * rustfs_write_iter, not generic_perform_write, so nothing calls them. The
 * mmap fault path calls read_folio, dirty_folio and writepages only.
 */
static int rustfs_read_folio(struct file *file, struct folio *folio)
{
	struct inode *inode = folio->mapping->host;
	struct rustfs_mount *m = inode->i_sb->s_fs_info;
	u32 ctx = rustfs_ctx(inode->i_sb);
	loff_t pos = folio_pos(folio);
	size_t len = folio_size(folio);
	size_t want;
	u8 *dst = kmap_local_folio(folio, 0);
	ssize_t n = 0;

	(void)file;
	if (READ_ONCE(rustfs_stats_enabled)) {
		atomic64_inc(&rustfs_stat_mmap_read_folios);
		atomic64_add(len, &rustfs_stat_mmap_read_bytes);
	}
	want = (size_t)min_t(loff_t, len,
			     max_t(loff_t, i_size_read(inode) - pos, 0));
	if (!want) {
		memset(dst, 0, len);
	} else {
		n = rustfs_read_kbuf_direct(m, ctx, rustfs_handle(inode),
					    (u64)pos, dst, want);
		if (n == -EOPNOTSUPP) {
			memset(dst, 0, len);
			n = rustfs_read(ctx, rustfs_handle(inode), dst, want,
					(u64)pos);
			if (n < 0) {
				kunmap_local(dst);
				folio_unlock(folio);
				return (int)n;
			}
		} else if (n < 0) {
			kunmap_local(dst);
			folio_unlock(folio);
			return (int)n;
		}
		if ((size_t)n < want)
			memset(dst + n, 0, want - (size_t)n);
		if (want < len)
			memset(dst + want, 0, len - want);
	}
	flush_dcache_folio(folio);
	kunmap_local(dst);
	folio_mark_uptodate(folio);
	folio_unlock(folio);
	return 0;
}

static int rustfs_writepages(struct address_space *mapping,
			     struct writeback_control *wbc)
{
	struct inode *inode = mapping->host;
	struct rustfs_mount *m = inode->i_sb->s_fs_info;
	u32 ctx = rustfs_ctx(inode->i_sb);
	u32 h = rustfs_handle(inode);
	struct folio *folio = NULL;
	int err = 0;

	if (!rustfs_has_handle(inode))
		return -EIO;
	/*
	 * Reclaim can call writepages while this task already holds the
	 * engine lock (rustfs_write allocates under it), which would
	 * deadlock. iomap treats reclaim writeback as a VM bug and refuses
	 * it; leave the folios dirty for normal writeback instead.
	 */
	if (current->flags & PF_MEMALLOC)
		return 0;
	while ((folio = writeback_iter(mapping, wbc, folio, &err))) {
		loff_t pos = folio_pos(folio);
		loff_t isize = i_size_read(inode);
		size_t len = folio_size(folio);
		u8 *kaddr;
		ssize_t n;

		if (!folio_test_uptodate(folio) || pos >= isize) {
			/* Whole folio past EOF: never file data. */
			folio_unlock(folio);
			continue;
		}
		if ((u64)len > (u64)(isize - pos))
			len = isize - pos;
		if (READ_ONCE(rustfs_stats_enabled)) {
			atomic64_inc(&rustfs_stat_mmap_wp_folios);
			atomic64_add(len, &rustfs_stat_mmap_wp_bytes);
		}
		folio_start_writeback(folio);
		kaddr = kmap_local_folio(folio, 0);
		n = rustfs_write_kbuf_direct(m, ctx, h, (u64)pos, kaddr, len);
		if (n == -EOPNOTSUPP)
			n = rustfs_write(ctx, h, kaddr, len, (u64)pos);
		kunmap_local(kaddr);
		folio_end_writeback(folio);
		if (n != (ssize_t)len) {
			/* filemap_dirty_folio refuses while writeback is set,
			 * so redirty after end_writeback. */
			err = n < 0 ? (int)n : -EIO;
			folio_redirty_for_writepage(wbc, folio);
		}
		folio_unlock(folio);
	}
	return err;
}

static const struct address_space_operations rustfs_aops = {
	.read_folio = rustfs_read_folio,
	.dirty_folio = filemap_dirty_folio,
	.writepages = rustfs_writepages,
};

/* ---------------- inode bridge ---------------- */

/* Minimal dedicated-memory layout: the VFS page cache itself is storage.
 * Regular files use generic page-cache read/write (ram_aops read_folio
 * zero-fills misses and write_begin/write_end keep data only in folios).
 * No backend pages or extents hold data. This is an evaluation prototype:
 * inode eviction/reclaim drops the data, and checkpoint/build ingest is
 * rejected for this mode. */
static ssize_t rustfs_pc_write_iter(struct kiocb *iocb, struct iov_iter *from)
{
	struct inode *inode = file_inode(iocb->ki_filp);
	ssize_t n = generic_file_write_iter(iocb, from);

	if (n > 0) {
		u32 ctx = rustfs_ctx(inode->i_sb);

		rustfs_ns_set_size(ctx, inode->i_ino,
				   (u64)i_size_read(inode));
	}
	return n;
}

static int rustfs_pc_fsync(struct file *file, loff_t start, loff_t end,
			   int datasync)
{
	(void)file;
	(void)start;
	(void)end;
	(void)datasync;
	return 0;
}

static const struct file_operations rustfs_pc_file_operations = {
	.read_iter = generic_file_read_iter,
	.write_iter = rustfs_pc_write_iter,
	.mmap = generic_file_mmap,
	.fsync = rustfs_pc_fsync,
	.llseek = generic_file_llseek,
};

static umode_t rustfs_mode(u32 kind)
{
	switch (kind) {
	case RUSTFS_KIND_DIR:
		return S_IFDIR | 0755;
	case RUSTFS_KIND_LNK:
		return S_IFLNK | 0777;
	default:
		return S_IFREG | 0644;
	}
}

/* One inode per namespace ino; the namespace node is held open while the
 * inode exists and closed on eviction. Regular-file data handles live in the
 * node's aux field, so an icache miss can reattach to the same data. */
static struct inode *rustfs_iget(struct super_block *sb, u64 ino)
{
	struct inode *inode = iget_locked(sb, ino);
	u32 ctx = rustfs_ctx(sb);
	u32 kind = RUSTFS_KIND_REG, nlink = 1;
	u32 mode = 0;
	u64 size = 0;
	s64 err;

	if (!inode)
		return ERR_PTR(-ENOMEM);
	if (!(inode_state_read_once(inode) & I_NEW))
		return inode;
	err = rustfs_ns_stat(ctx, ino, &kind, &nlink, &size, &mode);
	if (err) {
		iget_failed(inode);
		return ERR_PTR((int)err);
	}
	err = rustfs_ns_open(ctx, ino);
	if (err) {
		iget_failed(inode);
		return ERR_PTR((int)err);
	}
	inode->i_mode = rustfs_mode(kind);
	if (mode)
		inode->i_mode = (inode->i_mode & S_IFMT) | (mode & 07777);
	set_nlink(inode, nlink);
	i_size_write(inode, (loff_t)size);
	inode->i_blocks = (size + 511) >> 9;
	simple_inode_init_ts(inode);
	inode->i_uid = current_fsuid();
	inode->i_gid = current_fsgid();
	if (kind == RUSTFS_KIND_DIR) {
		inode->i_op = &rustfs_dir_inode_operations;
		inode->i_fop = &rustfs_dir_operations;
	} else {
		struct rustfs_mount *m = sb->s_fs_info;
		bool pc = kind == RUSTFS_KIND_REG && m && m->be &&
			  m->be->pagecache;

		inode->i_op = kind == RUSTFS_KIND_LNK ?
			&rustfs_symlink_inode_operations :
			&rustfs_file_inode_operations;
		if (pc) {
			inode->i_fop = &rustfs_pc_file_operations;
			inode->i_mapping->a_ops = &ram_aops;
		} else {
			inode->i_fop = &rustfs_file_operations;
			inode->i_mapping->a_ops = &rustfs_aops;
		}
		if (kind == RUSTFS_KIND_REG || kind == RUSTFS_KIND_LNK) {
			u64 aux = rustfs_ns_aux(ctx, ino);

			if (!aux) {
				rustfs_ns_close(ctx, ino);
				iget_failed(inode);
				return ERR_PTR(-EIO);
			}
			inode->i_private = (void *)(unsigned long)aux;
		}
	}
	unlock_new_inode(inode);
	return inode;
}

/*
 * Ino reuse is safe because the namespace handle is only freed here, during
 * eviction: a concurrent iget_locked() on the reused number finds this inode
 * with I_FREEING and waits in __wait_on_freeing_inode() until the VFS removes
 * it from the hash (evict() wakes __I_NEW afterwards). Freeing a handle
 * earlier would break that protocol. The engine/store calls themselves still
 * assume one writer; the shim does not serialize them yet.
 */
static void rustfs_evict_inode(struct inode *inode)
{
	u32 ctx = rustfs_ctx(inode->i_sb);

	truncate_inode_pages_final(inode->i_mapping);
	/* A still-linked file keeps its data; aux reattaches it on re-iget. */
	if ((S_ISREG(inode->i_mode) || S_ISLNK(inode->i_mode)) &&
	    rustfs_has_handle(inode) && inode->i_nlink == 0) {
		u32 h = rustfs_handle(inode);
		u64 size = (u64)i_size_read(inode);

		rustfs_drop_file(ctx, h, size);
		inode->i_private = NULL;
	}
	rustfs_ns_close(ctx, inode->i_ino);
	/* The VFS requires I_FREEING|I_CLEAR after evict_inode. */
	clear_inode(inode);
}

/* ---------------- directory operations ---------------- */

static struct dentry *rustfs_lookup(struct inode *dir, struct dentry *dentry,
				   unsigned int flags)
{
	struct inode *inode = NULL;
	u32 ctx = rustfs_ctx(dir->i_sb);
	u64 ino;

	(void)flags;
	if (dentry->d_name.len > 255)
		return ERR_PTR(-ENAMETOOLONG);
	ino = rustfs_ns_lookup(ctx, dir->i_ino,
			      (const u8 *)dentry->d_name.name,
			      dentry->d_name.len);
	if (ino) {
		inode = rustfs_iget(dir->i_sb, ino);
		if (IS_ERR(inode))
			return ERR_CAST(inode);
	}
	return d_splice_alias(inode, dentry);
}

static struct inode *rustfs_new_file_inode(struct super_block *sb, u64 ino,
					   umode_t mode, u64 aux)
{
	struct inode *inode = iget_locked(sb, ino);
	struct rustfs_mount *m = sb->s_fs_info;
	bool pc = m && m->be && m->be->pagecache;

	if (!inode)
		return ERR_PTR(-ENOMEM);
	if (!(inode_state_read_once(inode) & I_NEW))
		return inode;
	inode->i_mode = S_IFREG | (mode & 07777);
	set_nlink(inode, 1);
	i_size_write(inode, 0);
	inode->i_blocks = 0;
	simple_inode_init_ts(inode);
	inode->i_uid = current_fsuid();
	inode->i_gid = current_fsgid();
	inode->i_op = &rustfs_file_inode_operations;
	if (pc) {
		inode->i_fop = &rustfs_pc_file_operations;
		inode->i_mapping->a_ops = &ram_aops;
	} else {
		inode->i_fop = &rustfs_file_operations;
		inode->i_mapping->a_ops = &rustfs_aops;
	}
	inode->i_private = (void *)(unsigned long)aux;
	unlock_new_inode(inode);
	return inode;
}

static int rustfs_create(struct mnt_idmap *idmap, struct inode *dir,
			 struct dentry *dentry, umode_t mode, bool excl)
{
	const u8 *name = (const u8 *)dentry->d_name.name;
	size_t len = dentry->d_name.len;
	struct inode *inode;
	u32 ctx = rustfs_ctx(dir->i_sb);
	u64 aux = 0;
	s64 ino;

	(void)idmap;
	(void)excl;
	ino = rustfs_ns_create_file(ctx, dir->i_ino, name, len, mode, &aux);
	if (ino < 0)
		return (int)ino;
	inode = rustfs_new_file_inode(dir->i_sb, (u64)ino, mode, aux);
	if (IS_ERR(inode)) {
		u32 h = (u32)aux - 1;
		s64 err = PTR_ERR(inode);

		rustfs_drop_file(ctx, h, 0);
		rustfs_ns_close(ctx, (u64)ino);
		rustfs_ns_unlink(ctx, dir->i_ino, name, len, false);
		return (int)err;
	}
	d_instantiate(dentry, inode);
	return 0;
}

static struct dentry *rustfs_mkdir(struct mnt_idmap *idmap, struct inode *dir,
				  struct dentry *dentry, umode_t mode)
{
	const u8 *name = (const u8 *)dentry->d_name.name;
	size_t len = dentry->d_name.len;
	struct inode *inode;
	u32 ctx = rustfs_ctx(dir->i_sb);
	s64 ino, err;

	(void)idmap;
	ino = rustfs_ns_create(ctx, dir->i_ino, name, len, true);
	if (ino < 0)
		return ERR_PTR((int)ino);
	err = rustfs_ns_set_mode(ctx, ino, mode);
	if (err) {
		rustfs_ns_unlink(ctx, dir->i_ino, name, len, true);
		return ERR_PTR((int)err);
	}
	inode = rustfs_iget(dir->i_sb, ino);
	if (IS_ERR(inode)) {
		rustfs_ns_unlink(ctx, dir->i_ino, name, len, true);
		return ERR_CAST(inode);
	}
	inc_nlink(dir);
	d_instantiate(dentry, inode);
	return NULL;
}

static int rustfs_unlink(struct inode *dir, struct dentry *dentry)
{
	u32 ctx = rustfs_ctx(dir->i_sb);
	s64 err = rustfs_ns_unlink(ctx, dir->i_ino,
				  (const u8 *)dentry->d_name.name,
				  dentry->d_name.len, false);

	if (err)
		return (int)err;
	__simple_unlink(dir, dentry);
	return 0;
}

static int rustfs_link(struct dentry *old_dentry, struct inode *dir,
		       struct dentry *dentry)
{
	struct inode *inode = d_inode(old_dentry);
	u32 ctx = rustfs_ctx(dir->i_sb);
	s64 err;

	err = rustfs_ns_link(ctx, dir->i_ino,
			     (const u8 *)dentry->d_name.name,
			     dentry->d_name.len, inode->i_ino);
	if (err)
		return (int)err;
	inc_nlink(inode);
	ihold(inode);
	d_instantiate(dentry, inode);
	return 0;
}

/*
 * A symlink target is just file data: the node has Kind::Symlink, a data
 * handle in aux, and the target bytes in the normal data path. That keeps
 * one storage mechanism and lets the target survive eviction.
 */
static void rustfs_free_link(void *p)
{
	kfree(p);
}

static const char *rustfs_get_link(struct dentry *dentry, struct inode *inode,
				  struct delayed_call *done)
{
	size_t size = (size_t)i_size_read(inode);
	u32 ctx = rustfs_ctx(inode->i_sb);
	char *buf;
	ssize_t n;

	if (!dentry)
		return ERR_PTR(-ECHILD);
	if (!rustfs_has_handle(inode))
		return ERR_PTR(-EIO);
	buf = kmalloc(size + 1, GFP_KERNEL);
	if (!buf)
		return ERR_PTR(-ENOMEM);
	n = rustfs_read(ctx, rustfs_handle(inode), (u8 *)buf,
			size, 0);
	if (n != (ssize_t)size) {
		kfree(buf);
		return ERR_PTR(-EIO);
	}
	buf[size] = '\0';
	set_delayed_call(done, rustfs_free_link, buf);
	return buf;
}

static int rustfs_symlink(struct mnt_idmap *idmap, struct inode *dir,
			  struct dentry *dentry, const char *target)
{
	const u8 *name = (const u8 *)dentry->d_name.name;
	size_t len = dentry->d_name.len;
	size_t tlen = strlen(target);
	struct inode *inode;
	u32 ctx = rustfs_ctx(dir->i_sb);
	s64 ino, err;
	u32 fh;

	(void)idmap;
	ino = rustfs_ns_symlink(ctx, dir->i_ino, name, len);
	if (ino < 0)
		return (int)ino;
	fh = rustfs_new_file(ctx);
	if (fh == RUSTFS_NO_HANDLE) {
		rustfs_ns_unlink(ctx, dir->i_ino, name, len, false);
		return -ENOMEM;
	}
	err = rustfs_ns_set_aux(ctx, ino, (u64)fh + 1);
	if (err)
		goto fail;
	err = rustfs_write(ctx, fh, (const u8 *)target, tlen, 0);
	if (err != (s64)tlen) {
		err = err < 0 ? err : -EIO;
		goto fail;
	}
	rustfs_ns_set_size(ctx, ino, tlen);
	inode = rustfs_iget(dir->i_sb, ino);
	if (IS_ERR(inode)) {
		err = PTR_ERR(inode);
		goto fail;
	}
	d_instantiate(dentry, inode);
	return 0;
fail:
	rustfs_drop_file(ctx, fh, 0);
	rustfs_ns_unlink(ctx, dir->i_ino, name, len, false);
	return (int)err;
}

static int rustfs_rename(struct mnt_idmap *idmap, struct inode *old_dir,
			 struct dentry *old_dentry, struct inode *new_dir,
			 struct dentry *new_dentry, unsigned int flags)
{
	struct inode *moved = d_inode(old_dentry);
	struct inode *target = d_inode(new_dentry);
	bool moved_is_dir = S_ISDIR(moved->i_mode);
	u32 ctx = rustfs_ctx(old_dir->i_sb);
	s64 err;

	(void)idmap;
	if (flags & ~(unsigned int)RENAME_NOREPLACE)
		return -EINVAL;
	if (target && (flags & RENAME_NOREPLACE))
		return -EEXIST;
	err = rustfs_ns_rename(ctx, old_dir->i_ino,
			       (const u8 *)old_dentry->d_name.name,
			       old_dentry->d_name.len, new_dir->i_ino,
			       (const u8 *)new_dentry->d_name.name,
			       new_dentry->d_name.len);
	if (err)
		return (int)err;
	/* Mirror the reference implementation's VFS link bookkeeping. */
	if (target) {
		drop_nlink(target);
		if (moved_is_dir) {
			drop_nlink(target);
			drop_nlink(old_dir);
		}
	} else if (moved_is_dir) {
		drop_nlink(old_dir);
		inc_nlink(new_dir);
	}
	simple_rename_timestamp(old_dir, old_dentry, new_dir, new_dentry);
	return 0;
}

static int rustfs_rmdir(struct inode *dir, struct dentry *dentry)
{
	u32 ctx = rustfs_ctx(dir->i_sb);
	s64 err = rustfs_ns_unlink(ctx, dir->i_ino,
				  (const u8 *)dentry->d_name.name,
				  dentry->d_name.len, true);

	if (err)
		return (int)err;
	__simple_rmdir(dir, dentry);
	return 0;
}

static bool rustfs_dir_emit(void *ctx, u64 slot, u64 ino, u32 kind,
			    const u8 *name, size_t len)
{
	struct dir_context *dctx = ctx;
	u64 pos = 2 + slot;
	unsigned char dtype = kind == RUSTFS_KIND_DIR ? DT_DIR :
			      kind == RUSTFS_KIND_LNK ? DT_LNK : DT_REG;

	if (pos < dctx->pos)
		return true; /* already returned */
	dctx->pos = pos;
	if (!dir_emit(dctx, (const char *)name, len, ino, dtype))
		return false;
	dctx->pos = pos + 1;
	return true;
}

static int rustfs_iterate_shared(struct file *file, struct dir_context *ctx)
{
	struct inode *inode = file_inode(file);
	u64 start;
	s64 err;

	if (ctx->pos == 0) {
		if (!dir_emit_dot(file, ctx))
			return 0;
		ctx->pos = 1;
	}
	if (ctx->pos == 1) {
		if (!dir_emit_dotdot(file, ctx))
			return 0;
		ctx->pos = 2;
	}
	/* dctx->pos = 2 + slot + 1 after an entry, or 2 + slot while an
	 * entry did not fit. Resume at that slot instead of rescanning 0. */
	start = ctx->pos > 2 ? ctx->pos - 2 : 0;
	err = rustfs_ns_readdir(rustfs_ctx(inode->i_sb), inode->i_ino, start,
				ctx, rustfs_dir_emit);
	return err < 0 ? (int)err : 0;
}

static const struct file_operations rustfs_dir_operations = {
	.iterate_shared = rustfs_iterate_shared,
	.llseek = generic_file_llseek,
};

/*
 * simple_setattr truncates the page cache but would leave the Rust extent map
 * and the namespace size behind, so an eviction or a later extend could
 * resurrect old data. ftruncate is part of the writable-mmap workflow
 * (linkers size the output before mapping it).
 */
static int rustfs_setattr(struct mnt_idmap *idmap, struct dentry *dentry,
			  struct iattr *iattr)
{
	struct inode *inode = d_inode(dentry);
	u32 ctx = rustfs_ctx(inode->i_sb);
	int err;

	err = setattr_prepare(idmap, dentry, iattr);
	if (err)
		return err;
	if (iattr->ia_valid & ATTR_SIZE) {
		loff_t size = iattr->ia_size;
		loff_t old_size = i_size_read(inode);
		struct rustfs_mount *m = inode->i_sb->s_fs_info;

		truncate_setsize(inode, size);
		if (S_ISREG(inode->i_mode)) {
			if (rustfs_has_handle(inode))
				rustfs_truncate_file(ctx,
					rustfs_handle(inode),
					(u64)size);
			rustfs_ns_set_size(ctx, inode->i_ino, (u64)size);
			if (m && m->be && m->be->mmap_direct &&
			    old_size > size)
				unmap_mapping_range(inode->i_mapping,
						    size & PAGE_MASK, 0, 1);
		}
	}
	setattr_copy(idmap, inode, iattr);
	if (iattr->ia_valid & ATTR_MODE)
		rustfs_ns_set_mode(ctx, inode->i_ino, inode->i_mode & 07777);
	mark_inode_dirty(inode);
	return 0;
}

static const struct inode_operations rustfs_dir_inode_operations = {
	.lookup = rustfs_lookup,
	.create = rustfs_create,
	.mkdir = rustfs_mkdir,
	.link = rustfs_link,
	.symlink = rustfs_symlink,
	.unlink = rustfs_unlink,
	.rmdir = rustfs_rmdir,
	.rename = rustfs_rename,
	.setattr = simple_setattr,
};

static const struct inode_operations rustfs_file_inode_operations = {
	.setattr = rustfs_setattr,
};

static const struct inode_operations rustfs_symlink_inode_operations = {
	.get_link = rustfs_get_link,
};

/* ---------------- direct image generation ---------------- */

/*
 * Ingest a tar stream straight into the namespace and data path, without
 * creating a VFS inode or dentry per entry. `mount -o build=<tar>` turns an
 * existing directory (`tar -cf - dir`) or a tar artifact into the normal
 * checkpoint image, which is written on unmount. The engine calls are the
 * same ones the VFS bridge uses; only the per-entry VFS layer is skipped.
 */

static u64 rustfs_tar_number(const u8 *p, size_t n)
{
	u64 v = 0;
	size_t i = 0;

	if (n && (p[0] & 0x80)) {	/* GNU base-256 */
		v = p[0] & 0x7f;
		for (i = 1; i < n; i++)
			v = (v << 8) | p[i];
		return v;
	}
	while (i < n && (p[i] == ' ' || p[i] == 0))
		i++;
	for (; i < n && p[i] >= '0' && p[i] <= '7'; i++)
		v = (v << 3) + (p[i] - '0');
	return v;
}

static void rustfs_tar_string(char *dst, size_t cap, const u8 *src, size_t n)
{
	size_t len = strnlen((const char *)src, n);

	if (len >= cap)
		len = cap - 1;
	memcpy(dst, src, len);
	dst[len] = 0;
}

/* Resolve `path` from the root, optionally creating missing directories. */
static u64 rustfs_tar_walk(u32 ctx, const char *path, bool create, u32 mode)
{
	u64 cur = rustfs_ns_root(ctx);
	const char *p = path;

	while (*p == '/')
		p++;
	while (*p) {
		const char *s = p;
		size_t len;
		u64 ino;

		while (*p && *p != '/')
			p++;
		len = p - s;
		while (*p == '/')
			p++;
		if (!len || (len == 1 && s[0] == '.'))
			continue;
		if (len > 255)
			return 0;
		ino = rustfs_ns_lookup(ctx, cur, (const u8 *)s, len);
		if (!ino) {
			s64 r;

			if (!create)
				return 0;
			r = rustfs_ns_create(ctx, cur, (const u8 *)s, len, true);
			if (r < 0)
				return 0;
			rustfs_ns_set_mode(ctx, (u64)r, mode);
			ino = (u64)r;
		}
		cur = ino;
	}
	return cur;
}

static int rustfs_tar_split(const char *path, char *parent, size_t pcap,
			    const char **name, size_t *nlen)
{
	const char *slash = strrchr(path, '/');
	size_t plen;

	if (!slash) {
		parent[0] = 0;
		*name = path;
	} else {
		plen = slash - path;
		if (plen >= pcap)
			return -ENAMETOOLONG;
		memcpy(parent, path, plen);
		parent[plen] = 0;
		*name = slash + 1;
	}
	*nlen = strlen(*name);
	return *nlen ? 0 : -EINVAL;
}

static int rustfs_tar_file(u32 ctx, const char *path, u32 mode, u64 size,
			   struct file *f, loff_t *pos, u8 *buf, size_t bcap)
{
	char parent[512];
	const char *name;
	size_t nlen;
	u64 dir, ino, done = 0;
	s64 r;
	u32 h;

	r = rustfs_tar_split(path, parent, sizeof(parent), &name, &nlen);
	if (r)
		return r;
	dir = rustfs_tar_walk(ctx, parent, true, 0755);
	if (!dir)
		return -ENOENT;
	r = rustfs_ns_create(ctx, dir, (const u8 *)name, nlen, false);
	if (r < 0)
		return (int)r;
	ino = (u64)r;
	rustfs_ns_set_mode(ctx, ino, mode);
	h = rustfs_new_file(ctx);
	if (h == RUSTFS_NO_HANDLE)
		return -ENOMEM;
	r = rustfs_ns_set_aux(ctx, ino, (u64)h + 1);
	if (r)
		return (int)r;
	while (done < size) {
		size_t want = min_t(u64, size - done, bcap);
		ssize_t got = kernel_read(f, buf, want, pos);
		ssize_t w;

		if (got <= 0)
			return -EIO;
		w = rustfs_write(ctx, h, buf, got, done);
		if (w != got)
			return -EIO;
		done += got;
	}
	*pos += (loff_t)((512 - size % 512) % 512);
	rustfs_ns_set_size(ctx, ino, size);
	return 0;
}

static int rustfs_tar_symlink(u32 ctx, const char *path, u32 mode,
			      const char *target)
{
	char parent[512];
	const char *name;
	size_t nlen, tlen = strlen(target);
	u64 dir, ino;
	s64 r;
	u32 h;

	r = rustfs_tar_split(path, parent, sizeof(parent), &name, &nlen);
	if (r)
		return r;
	dir = rustfs_tar_walk(ctx, parent, true, 0755);
	if (!dir)
		return -ENOENT;
	r = rustfs_ns_symlink(ctx, dir, (const u8 *)name, nlen);
	if (r < 0)
		return (int)r;
	ino = (u64)r;
	rustfs_ns_set_mode(ctx, ino, mode ? mode : 0777);
	h = rustfs_new_file(ctx);
	if (h == RUSTFS_NO_HANDLE)
		return -ENOMEM;
	r = rustfs_ns_set_aux(ctx, ino, (u64)h + 1);
	if (r)
		return (int)r;
	if (rustfs_write(ctx, h, (const u8 *)target, tlen, 0) != (s64)tlen)
		return -EIO;
	rustfs_ns_set_size(ctx, ino, tlen);
	return 0;
}

static int rustfs_tar_hardlink(u32 ctx, const char *path, const char *target)
{
	char parent[512];
	const char *name;
	size_t nlen;
	u64 dir, ino;
	s64 r;

	r = rustfs_tar_split(path, parent, sizeof(parent), &name, &nlen);
	if (r)
		return r;
	dir = rustfs_tar_walk(ctx, parent, true, 0755);
	if (!dir)
		return -ENOENT;
	ino = rustfs_tar_walk(ctx, target, false, 0);
	if (!ino)
		return -ENOENT;
	return (int)rustfs_ns_link(ctx, dir, (const u8 *)name, nlen, ino);
}

static int rustfs_ingest_tar(u32 ctx, const char *tar_path)
{
	struct file *f;
	u8 *hdr = NULL, *buf = NULL;
	char *longname = NULL, *longlink = NULL;
	loff_t pos = 0;
	int err = 0;

	f = filp_open(tar_path, O_RDONLY, 0);
	if (IS_ERR(f))
		return PTR_ERR(f);
	hdr = kmalloc(512, GFP_KERNEL);
	buf = kmalloc(65536, GFP_KERNEL);
	if (!hdr || !buf) {
		err = -ENOMEM;
		goto out;
	}
	for (;;) {
		char path[512], link[512], *p;
		u64 size, mode, pad;
		char type;
		ssize_t n = kernel_read(f, hdr, 512, &pos);

		if (n != 512 || hdr[0] == 0)
			break;
		size = rustfs_tar_number(hdr + 124, 12);
		pad = (512 - size % 512) % 512;
		type = (char)hdr[156];
		if (type == 'L' || type == 'K') {
			char **slot = type == 'L' ? &longname : &longlink;

			kfree(*slot);
			*slot = NULL;
			if (size && size < 65536) {
				if (kernel_read(f, buf, size, &pos) != (ssize_t)size) {
					err = -EIO;
					break;
				}
				*slot = kstrndup((char *)buf, size, GFP_KERNEL);
			} else {
				pos += size;
			}
			pos += pad;
			continue;
		}
		if (type == 'x' || type == 'g' || type == 'X') {
			pos += size + pad;
			continue;
		}
		if (longname) {
			rustfs_tar_string(path, sizeof(path), (const u8 *)longname,
					  strlen(longname));
		} else if (hdr[345]) {
			scnprintf(path, sizeof(path), "%s/%s", hdr + 345, hdr);
		} else {
			rustfs_tar_string(path, sizeof(path), hdr, 100);
		}
		if (longlink)
			rustfs_tar_string(link, sizeof(link), (const u8 *)longlink,
					  strlen(longlink));
		else
			rustfs_tar_string(link, sizeof(link), hdr + 157, 100);
		kfree(longname);
		longname = NULL;
		kfree(longlink);
		longlink = NULL;

		p = path;
		while (p[0] == '.' && p[1] == '/')
			p += 2;
		while (p[0] == '/')
			p++;
		if (!p[0]) {
			pos += size + pad;
			continue;
		}
		mode = rustfs_tar_number(hdr + 100, 8) & 07777;
		if (type == '5' || (type == '0' && p[strlen(p) - 1] == '/')) {
			rustfs_tar_walk(ctx, p, true, mode);
			pos += size + pad;
		} else if (type == '0' || type == 0 || type == '7') {
			err = rustfs_tar_file(ctx, p, mode, size, f, &pos, buf, 65536);
			if (err)
				break;
		} else if (type == '2') {
			err = rustfs_tar_symlink(ctx, p, mode, link);
			if (err)
				break;
			pos += size + pad;
		} else if (type == '1') {
			err = rustfs_tar_hardlink(ctx, p, link);
			if (err)
				break;
			pos += size + pad;
		} else {
			pos += size + pad;
		}
	}
out:
	kfree(hdr);
	kfree(buf);
	kfree(longname);
	kfree(longlink);
	filp_close(f, NULL);
	return err;
}

/*
 * Direct directory ingest: walk an existing tree and feed each entry to the
 * same engine helpers as the tar path, with no intermediate tar stream.
 * Regular files and directories are supported; symlinks and hardlinks keep
 * their identity only through the tar path.
 */
struct rustfs_dir_iter {
	struct dir_context ctx;
	u32 fs_ctx;
	const char *full;
	const char *rel;
	u8 *buf;
	int err;
};

static int rustfs_dir_walk(u32 ctx, const char *full, const char *rel, u8 *buf);

static int rustfs_dir_file(u32 ctx, const char *rel, const char *full, u8 *buf)
{
	struct file *f;
	struct inode *inode;
	loff_t pos = 0;
	int err;

	f = filp_open(full, O_RDONLY, 0);
	if (IS_ERR(f))
		return PTR_ERR(f);
	inode = file_inode(f);
	err = rustfs_tar_file(ctx, rel, inode->i_mode & 07777,
			      i_size_read(inode), f, &pos, buf, 65536);
	filp_close(f, NULL);
	return err;
}

static bool rustfs_dir_actor(struct dir_context *dctx, const char *name,
			     int namlen, loff_t off, u64 ino, unsigned type)
{
	struct rustfs_dir_iter *it =
		container_of(dctx, struct rustfs_dir_iter, ctx);
	char full[1024], rel[1024];

	(void)off;
	(void)ino;
	if (namlen <= 0 || (namlen == 1 && name[0] == '.') ||
	    (namlen == 2 && name[0] == '.' && name[1] == '.'))
		return true;
	if (it->err)
		return false;
	scnprintf(full, sizeof(full), "%s/%.*s", it->full, namlen, name);
	if (it->rel[0])
		scnprintf(rel, sizeof(rel), "%s/%.*s", it->rel, namlen, name);
	else
		scnprintf(rel, sizeof(rel), "%.*s", namlen, name);
	switch (type) {
	case DT_DIR:
		it->err = rustfs_dir_walk(it->fs_ctx, full, rel, it->buf);
		break;
	case DT_REG:
		it->err = rustfs_dir_file(it->fs_ctx, rel, full, it->buf);
		break;
	default:
		it->err = -EOPNOTSUPP;
		break;
	}
	return it->err == 0;
}

static int rustfs_dir_walk(u32 ctx, const char *full, const char *rel, u8 *buf)
{
	struct rustfs_dir_iter it = {
		.fs_ctx = ctx,
		.full = full,
		.rel = rel,
		.buf = buf,
		.err = 0,
	};
	struct file *f;
	int err;

	it.ctx.actor = rustfs_dir_actor;
	f = filp_open(full, O_RDONLY | O_DIRECTORY, 0);
	if (IS_ERR(f))
		return PTR_ERR(f);
	err = iterate_dir(f, &it.ctx);
	filp_close(f, NULL);
	if (it.err)
		return it.err;
	return err < 0 ? err : 0;
}

static int rustfs_ingest_dir(u32 ctx, const char *path)
{
	u8 *buf;
	int err;

	buf = kmalloc(65536, GFP_KERNEL);
	if (!buf)
		return -ENOMEM;
	err = rustfs_dir_walk(ctx, path, "", buf);
	kfree(buf);
	return err;
}

/* ---------------- mount ---------------- */

static void rustfs_remove_private(struct rustfs_mount *m)
{
	struct rustfs_backend *be = m ? m->be : NULL;
	u32 i;

	if (!be)
		return;
	for (i = 0; i < be->npriv && i < RUSTFS_BACKEND_MAX; i++) {
		if (be->priv[i]) {
			filp_close(be->priv[i], NULL);
			be->priv[i] = NULL;
		}
	}
	be->npriv = 0;
	for (i = 0; i < RUSTFS_BACKEND_MAX; i++) {
		char *pp = be->priv_paths[i];
		struct path path;

		if (!pp)
			continue;
		if (!kern_path(pp, 0, &path)) {
			struct inode *dir = d_inode(path.dentry->d_parent);

			inode_lock_nested(dir, I_MUTEX_PARENT);
			if (d_really_is_positive(path.dentry))
				vfs_unlink(mnt_idmap(path.mnt), dir, path.dentry,
					   NULL);
			inode_unlock(dir);
			path_put(&path);
		}
		kfree(pp);
		be->priv_paths[i] = NULL;
	}
}

/*
 * Workspace lifecycle: Allocate/Restore/Clone are mounts; Clear is the
 * logical detach in put_super; Release is the physical teardown. With
 * rustfs_defer_release, Clear only moves the mount to a retired list (O(1))
 * and a kthread does the file-proportional or chunk-proportional work later.
 */
static LIST_HEAD(rustfs_retired);
static DEFINE_MUTEX(rustfs_retired_lock);
static DECLARE_WAIT_QUEUE_HEAD(rustfs_release_wait);
static struct task_struct *rustfs_release_task;

static unsigned int rustfs_defer_release;
module_param(rustfs_defer_release, uint, 0644);
MODULE_PARM_DESC(rustfs_defer_release, "defer physical workspace release");
static unsigned int rustfs_release_delay_ms;
module_param(rustfs_release_delay_ms, uint, 0644);
MODULE_PARM_DESC(rustfs_release_delay_ms, "delay before deferred release");
static unsigned long rustfs_release_pending;
module_param(rustfs_release_pending, ulong, 0444);
static unsigned long long rustfs_release_total_ns;
module_param(rustfs_release_total_ns, ullong, 0444);
static unsigned long long rustfs_release_last_ns;
module_param(rustfs_release_last_ns, ullong, 0444);
static unsigned long long rustfs_clear_total_ns;
module_param(rustfs_clear_total_ns, ullong, 0444);
static unsigned long long rustfs_clear_last_ns;
module_param(rustfs_clear_last_ns, ullong, 0444);

static int rustfs_live_ctx_get(char *buf, const struct kernel_param *kp)
{
	(void)kp;
	return scnprintf(buf, PAGE_SIZE, "%u\n", rustfs_ctx_live());
}

static const struct kernel_param_ops rustfs_live_ctx_ops = {
	.get = rustfs_live_ctx_get,
};

module_param_cb(rustfs_live_ctx, &rustfs_live_ctx_ops, NULL, 0444);
MODULE_PARM_DESC(rustfs_live_ctx, "live mount contexts in the fixed table");

static void rustfs_release_one(struct rustfs_mount *m)
{
	u64 t0 = ktime_get_ns();
	u64 dur;

	rustfs_ctx_destroy(m->ctx);
	rustfs_remove_private(m);
	rustfs_be_destroy(m);
	rustfs_detach_image(m->clone);
	mutex_lock(&rustfs_global_lock);
	rustfs_reserved[m->ctx] = false;
	mutex_unlock(&rustfs_global_lock);
	kfree(m);
	dur = ktime_get_ns() - t0;
	mutex_lock(&rustfs_retired_lock);
	WRITE_ONCE(rustfs_release_pending, rustfs_release_pending - 1);
	WRITE_ONCE(rustfs_release_last_ns, dur);
	WRITE_ONCE(rustfs_release_total_ns, rustfs_release_total_ns + dur);
	mutex_unlock(&rustfs_retired_lock);
}

static int rustfs_release_thread(void *unused)
{
	(void)unused;
	while (!kthread_should_stop()) {
		struct rustfs_mount *m;
		bool empty;

		wait_event(rustfs_release_wait,
			   kthread_should_stop() ||
				   !list_empty(&rustfs_retired));
		if (kthread_should_stop() && list_empty(&rustfs_retired))
			break;
		if (rustfs_release_delay_ms)
			msleep(rustfs_release_delay_ms);
		mutex_lock(&rustfs_retired_lock);
		empty = list_empty(&rustfs_retired);
		m = empty ? NULL : list_first_entry(&rustfs_retired,
						    struct rustfs_mount, node);
		if (m)
			list_del(&m->node);
		mutex_unlock(&rustfs_retired_lock);
		if (m)
			rustfs_release_one(m);
	}
	return 0;
}

static void rustfs_put_super(struct super_block *sb)
{
	struct rustfs_mount *m = sb->s_fs_info;
	u64 t0 = ktime_get_ns();

	if (!m)
		return;
	if (!m->clone)
		rustfs_save_checkpoint(m->ctx);
	if (rustfs_defer_release) {
		sb->s_fs_info = NULL;
		mutex_lock(&rustfs_global_lock);
		rustfs_mounts[m->ctx] = NULL;
		rustfs_reserved[m->ctx] = true;
		mutex_unlock(&rustfs_global_lock);
		mutex_lock(&rustfs_retired_lock);
		list_add_tail(&m->node, &rustfs_retired);
		WRITE_ONCE(rustfs_release_pending, rustfs_release_pending + 1);
		{
			u64 dur = ktime_get_ns() - t0;

			WRITE_ONCE(rustfs_clear_last_ns, dur);
			WRITE_ONCE(rustfs_clear_total_ns,
				   rustfs_clear_total_ns + dur);
			pr_info("rustfs: cleared ctx=%d in %llu ns (release deferred)\n",
				m->ctx, dur);
		}
		mutex_unlock(&rustfs_retired_lock);
		wake_up(&rustfs_release_wait);
		return;
	}
	rustfs_ctx_destroy(m->ctx);
	mutex_lock(&rustfs_global_lock);
	rustfs_mounts[m->ctx] = NULL;
	mutex_unlock(&rustfs_global_lock);
	rustfs_report_lock();
	rustfs_remove_private(m);
	rustfs_be_destroy(m);
	rustfs_detach_image(m->clone);
	sb->s_fs_info = NULL;
	kfree(m);
	{
		u64 dur = ktime_get_ns() - t0;

		mutex_lock(&rustfs_retired_lock);
		WRITE_ONCE(rustfs_clear_last_ns, dur);
		WRITE_ONCE(rustfs_clear_total_ns, rustfs_clear_total_ns + dur);
		mutex_unlock(&rustfs_retired_lock);
	}
}

static const struct super_operations rustfs_super_operations = {
	.statfs = simple_statfs,
	.evict_inode = rustfs_evict_inode,
	.put_super = rustfs_put_super,
};

static int rustfs_fill_super(struct super_block *sb, struct fs_context *fc)
{
	struct rustfs_fs_context *fctx = fc->fs_private;
	const char *build = fctx ? fctx->build_path : NULL;
	const char *build_dir = fctx ? fctx->build_dir : NULL;
	struct rustfs_mount *m;
	struct inode *inode;
	bool clone = false;
	int err, ctx = -1;

	if (!fc->source)
		return -EINVAL;
	/*
	 * A nodev superblock starts with s_blocksize_bits = 0, so
	 * i_blkbits (and thus st_blksize from generic_fillattr) would be 1.
	 * Callers that size their I/O by st_blksize then issue tiny reads.
	 */
	sb->s_blocksize = PAGE_SIZE;
	sb->s_blocksize_bits = PAGE_SHIFT;
	/*
	 * A nodev superblock otherwise gets noop_backing_dev_info, whose
	 * capabilities lack BDI_CAP_WRITEBACK. mapping_can_writeback() would
	 * then be false and the kernel would never call a_ops->writepages:
	 * dirty mmap pages would never reach the data path.
	 */
	/*
	 * The page-cache-only memory prototype uses ram_aops (noop_dirty_folio):
	 * it never accounts dirty pages to a bdi, so it must keep the default
	 * non-writeback nodev bdi like ramfs. Calling super_setup_bdi would make
	 * mapping_can_writeback() true and truncate would cancel dirty accounting
	 * against a NULL inode writeback pointer.
	 */
	if (!(fctx && fctx->mem_pagecache && fctx->backend &&
	      !strcmp(fctx->backend, "mem"))) {
		err = super_setup_bdi(sb);
		if (err)
			return err;
	}
	sb->s_op = &rustfs_super_operations;

	m = kzalloc(sizeof(*m), GFP_KERNEL);
	if (!m)
		return -ENOMEM;
	sb->s_fs_info = m;

	err = rustfs_attach_image(&clone);
	if (err)
		goto fail_mount;
	m->clone = clone;

	if (clone && rustfs_mem_blocks != 0) {
		pr_info("rustfs: clone mounts are direct-only\n");
		err = -EINVAL;
		goto fail_image;
	}
	if (clone && build) {
		pr_info("rustfs: build= needs a mount without a checkpoint\n");
		err = -EINVAL;
		goto fail_image;
	}
	if (clone && build_dir) {
		pr_info("rustfs: build_dir= needs a mount without a checkpoint\n");
		err = -EINVAL;
		goto fail_image;
	}

	err = rustfs_be_open(m, fc, fctx, clone);
	if (err) {
		pr_info("rustfs: backend open failed: %d\n", err);
		goto fail_image;
	}
	if (m->be && m->be->pagecache && (build || build_dir)) {
		pr_info("rustfs: mem pagecache storage does not support build ingest\n");
		err = -EINVAL;
		goto fail_backend;
	}

	mutex_lock(&rustfs_global_lock);
	for (ctx = 0; ctx < RUSTFS_MAX_CTX; ctx++)
		if (!rustfs_mounts[ctx] && !rustfs_reserved[ctx])
			break;
	if (ctx < RUSTFS_MAX_CTX) {
		m->ctx = ctx;
		WRITE_ONCE(rustfs_mounts[ctx], m);
	}
	mutex_unlock(&rustfs_global_lock);
	if (ctx >= RUSTFS_MAX_CTX) {
		pr_info("rustfs: context table full (%d)\n", RUSTFS_MAX_CTX);
		err = -ENOMEM;
		goto fail_backend;
	}

	if (!rustfs_ctx_create(m->ctx, (u64)rustfs_mem_blocks, clone)) {
		err = -ENOMEM;
		goto fail_ctx;
	}
	if (clone) {
		u32 code = rustfs_restore(m->ctx, rustfs_image, rustfs_image_len);

		if (code) {
			pr_info("rustfs: checkpoint restore failed: %u\n", code);
			err = -EINVAL;
			goto fail_created;
		}
	}
	if (build) {
		err = rustfs_ingest_tar(m->ctx, build);
		if (err) {
			pr_info("rustfs: tar ingest failed: %d\n", err);
			goto fail_created;
		}
	}
	if (build_dir) {
		err = rustfs_ingest_dir(m->ctx, build_dir);
		if (err) {
			pr_info("rustfs: dir ingest failed: %d\n", err);
			goto fail_created;
		}
	}

	inode = rustfs_iget(sb, rustfs_ns_root(m->ctx));
	if (IS_ERR(inode)) {
		err = PTR_ERR(inode);
		goto fail_created;
	}
	sb->s_root = d_make_root(inode);
	if (!sb->s_root) {
		err = -ENOMEM;
		goto fail_created;
	}
	pr_info("rustfs: mounted ctx=%d clone=%d image=%zu backend=%s shards=%u\n",
		m->ctx, clone, rustfs_image_len,
		rustfs_be_name(m->be->kind), m->be->shards);
	return 0;

fail_created:
	rustfs_ctx_destroy(m->ctx);
fail_ctx:
	mutex_lock(&rustfs_global_lock);
	rustfs_mounts[m->ctx] = NULL;
	mutex_unlock(&rustfs_global_lock);
fail_backend:
	rustfs_remove_private(m);
	rustfs_be_destroy(m);
fail_image:
	rustfs_detach_image(clone);
fail_mount:
	sb->s_fs_info = NULL;
	kfree(m);
	return err;
}

static int rustfs_get_tree(struct fs_context *fc)
{
	return get_tree_nodev(fc, rustfs_fill_super);
}

static int rustfs_parse_monolithic(struct fs_context *fc, void *data)
{
	struct rustfs_fs_context *fctx = fc->fs_private;
	char *opts, *p, *next, *eq;

	if (!data || !fctx)
		return 0;
	opts = kstrdup(data, GFP_KERNEL);
	if (!opts)
		return -ENOMEM;
	for (p = opts; p && *p; p = next) {
		next = strchr(p, ',');
		if (next)
			*next++ = 0;
		eq = strchr(p, '=');
		if (!eq)
			continue;
		*eq++ = 0;
		if (!strcmp(p, "build") || !strcmp(p, "build_tar")) {
			char *v = kstrdup(eq, GFP_KERNEL);

			if (!v) {
				kfree(opts);
				return -ENOMEM;
			}
			kfree(fctx->build_path);
			fctx->build_path = v;
		} else if (!strcmp(p, "build_dir")) {
			char *v = kstrdup(eq, GFP_KERNEL);

			if (!v) {
				kfree(opts);
				return -ENOMEM;
			}
			kfree(fctx->build_dir);
			fctx->build_dir = v;
		} else if (!strcmp(p, "priv_dir")) {
			char *v = kstrdup(eq, GFP_KERNEL);

			if (!v) {
				kfree(opts);
				return -ENOMEM;
			}
			kfree(fctx->priv_dir);
			fctx->priv_dir = v;
		} else if (!strcmp(p, "backend")) {
			char *v = kstrdup(eq, GFP_KERNEL);

			if (!v) {
				kfree(opts);
				return -ENOMEM;
			}
			kfree(fctx->backend);
			fctx->backend = v;
		} else if (!strcmp(p, "shards")) {
			int n = 0, r = kstrtoint(eq, 0, &n);

			if (r || n < 1 || n > RUSTFS_BACKEND_MAX) {
				kfree(opts);
				return -EINVAL;
			}
			fctx->shards = n;
		} else if (!strcmp(p, "mmap_direct")) {
			int n = 0, r = kstrtoint(eq, 0, &n);

			if (r || (n != 0 && n != 1)) {
				kfree(opts);
				return -EINVAL;
			}
			fctx->mmap_direct = n != 0;
		} else if (!strcmp(p, "mem_storage")) {
			if (!strcmp(eq, "pagecache"))
				fctx->mem_pagecache = true;
			else if (!strcmp(eq, "pages"))
				fctx->mem_pagecache = false;
			else {
				kfree(opts);
				return -EINVAL;
			}
		}
	}
	kfree(opts);
	return 0;
}

static void rustfs_free_fs_context(struct fs_context *fc)
{
	struct rustfs_fs_context *fctx = fc->fs_private;

	if (!fctx)
		return;
	kfree(fctx->build_path);
	kfree(fctx->build_dir);
	kfree(fctx->priv_dir);
	kfree(fctx->backend);
	kfree(fctx);
	fc->fs_private = NULL;
}

static const struct fs_context_operations rustfs_context_ops = {
	.parse_monolithic = rustfs_parse_monolithic,
	.get_tree = rustfs_get_tree,
	.free = rustfs_free_fs_context,
};

static int rustfs_init_fs_context(struct fs_context *fc)
{
	struct rustfs_fs_context *fctx = kzalloc(sizeof(*fctx), GFP_KERNEL);

	if (!fctx)
		return -ENOMEM;
	fc->fs_private = fctx;
	fc->ops = &rustfs_context_ops;
	return 0;
}

static struct file_system_type rustfs_fs_type = {
	.owner = THIS_MODULE,
	.name = "rustfs",
	.init_fs_context = rustfs_init_fs_context,
	.kill_sb = kill_anon_super,
};

static int __init rustfs_probe_init(void)
{
	int ret, i;
	u64 ctx_size = rustfs_ctx_size();
	u64 ctx_max = rustfs_ctx_max();

	for (i = 0; i < RUSTFS_MAX_CTX; i++)
		mutex_init(&rustfs_ctx_locks[i]);
	rustfs_release_task = kthread_run(rustfs_release_thread, NULL,
					  "rustfs-release");
	if (IS_ERR(rustfs_release_task)) {
		ret = PTR_ERR(rustfs_release_task);
		rustfs_release_task = NULL;
		return ret;
	}
	ret = register_filesystem(&rustfs_fs_type);
	if (ret)
		return ret;
	pr_info("rustfs: registered ctx_size=%llu max=%llu prealloc_bytes=%llu\n",
		ctx_size, ctx_max, ctx_size * ctx_max);
	return 0;
}

static void __exit rustfs_probe_exit(void)
{
	int i;

	unregister_filesystem(&rustfs_fs_type);
	if (rustfs_release_task) {
		kthread_stop(rustfs_release_task);
		rustfs_release_task = NULL;
	}
	rustfs_stats();
	rustfs_exit();
	rustfs_report_lock();
	mutex_lock(&rustfs_global_lock);
	if (rustfs_image) {
		vfree(rustfs_image);
		rustfs_image = NULL;
		rustfs_image_len = 0;
	}
	mutex_unlock(&rustfs_global_lock);
	mutex_lock(&rustfs_chunk_lock);
	for (i = 0; i < rustfs_nchunks; i++) {
		if (rustfs_chunks[i])
			kfree(rustfs_chunks[i]);
		rustfs_chunks[i] = NULL;
	}
	rustfs_nchunks = 0;
	rustfs_nreuse = 0;
	rustfs_live_chunks = 0;
	mutex_unlock(&rustfs_chunk_lock);
	pr_info("rustfs: unregistered\n");
}

module_init(rustfs_probe_init);
module_exit(rustfs_probe_exit);
MODULE_LICENSE("GPL");
MODULE_DESCRIPTION("minimal VFS shim over a freestanding Rust namespace and data path");
MODULE_INFO(rustfs_fs_rev, "1");
