// SPDX-License-Identifier: GPL-2.0
/*
 * kfs: a minimal disk-backed filesystem for CI-OS research.
 *
 * Concept
 * -------
 * The backing store is an ordinary file on an existing filesystem, passed as
 * the mount source:   mount -t kfs /var/tmp/store.kfs /mnt
 *
 * The store is an append-only log:
 *   [16-byte super header][record]*[data blocks interleaved]
 *
 * Every namespace or metadata mutation is a record; file data is appended and
 * referenced by (file offset, disk offset, length) extents.  On mount the log
 * is replayed into an in-memory index (hash table of nodes, per-directory
 * child lists, per-file extent lists).  There is no journal and no in-place
 * metadata update: the log *is* the metadata.
 *
 * Semantics are intentionally reduced for CI/agent workspaces:
 *   - no atime, no device nodes, nosuid
 *   - fsync flushes the backing file, otherwise writes are lazy
 *   - a torn tail record is ignored (the workspace is ephemeral)
 *
 * Limits of this first version (deliberately simple):
 *   - one global append lock (space reservation only)
 *   - directory lookup is a linear scan of the child list
 *   - no space reclamation until unmount
 *   - no xattr/ACL, no locks beyond VFS defaults
 */
#include <linux/atomic.h>
#include <linux/buffer_head.h>
#include <linux/cred.h>
#include <linux/dcache.h>
#include <linux/err.h>
#include <linux/fs.h>
#include <linux/fs_context.h>
#include <linux/hashtable.h>
#include <linux/init.h>
#include <linux/kernel.h>
#include <linux/ktime.h>
#include <linux/list.h>
#include <linux/magic.h>
#include <linux/mnt_idmapping.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/pagevec.h>
#include <linux/pagemap.h>
#include <linux/sched/mm.h>
#include <linux/slab.h>
#include <linux/statfs.h>
#include <linux/time.h>
#include <linux/uio.h>
#include <linux/version.h>
#include <linux/writeback.h>

#define KFS_NAME "kfs"
#define KFS_MAGIC 0x53464b43 /* "CKFS" */
#define KFS_VERSION 1
#define KFS_HASH_BITS 12
#define KFS_CHUNK (256 * 1024)
#define KFS_NAME_MAX 255
#define KFS_ALIGN 8

static int log_mode = 1; /* 0 direct, 1 buffered, 2 discard (ablation only) */
module_param(log_mode, int, 0444);
MODULE_PARM_DESC(log_mode, "0=direct, 1=buffered, 2=discard writes (ablation)");

static unsigned int buf_kb = 64;
module_param(buf_kb, uint, 0444);
MODULE_PARM_DESC(buf_kb, "bounded write buffer size in KiB (default 64, see BENCHMARKS 10.12)");

static bool no_meta_log;
module_param(no_meta_log, bool, 0444);
MODULE_PARM_DESC(no_meta_log, "ablation: skip metadata records (runtime correct, not remountable)");

static bool use_pagecache;
module_param(use_pagecache, bool, 0444);
MODULE_PARM_DESC(use_pagecache, "route buffered I/O through the kfs page cache (mmap-coherent)");

static bool read_pagecache;
module_param(read_pagecache, bool, 0444);
MODULE_PARM_DESC(read_pagecache, "route only read() through the kfs page cache");

static bool invalidate_truncate = true;
module_param(invalidate_truncate, bool, 0444);
MODULE_PARM_DESC(invalidate_truncate, "drop backing pages for truncated ranges");


/* ---------------- on-disk log ---------------- */

enum kfs_rec_type {
	KFS_REC_CREATE = 1,
	KFS_REC_MKDIR = 2,
	KFS_REC_UNLINK = 3,
	KFS_REC_RMDIR = 4,
	KFS_REC_RENAME = 5,
	KFS_REC_WRITE = 6,
	KFS_REC_TRUNCATE = 7,
	KFS_REC_SETATTR = 8,
	KFS_REC_LINK = 9,
};

struct kfs_disk_super {
	__le32 magic;
	__le32 version;
	__le64 root_ino;
};

struct kfs_rec {
	__le32 magic;
	__le16 type;
	__le16 name_len;
	__le64 ino;
	__le64 parent;
	__le64 foff;
	__le64 doff;
	__le64 len;
	__le32 mode;
	__le32 nlink;
	/* char name[] follows; RENAME: name '\0' newname */
} __packed;

#define KFS_REC_HDR (sizeof(struct kfs_rec))

/* ---------------- in-memory index ---------------- */

struct kfs_child {
	struct list_head list;
	u64 ino;
	char name[];
};

struct kfs_extent {
	struct list_head list;
	u64 foff;
	u64 doff;
	u64 len;
};

struct kfs_sb_info;

struct kfs_node {
	struct hlist_node hash;
	struct kfs_sb_info *sbi;
	u64 ino;
	umode_t mode;
	u64 size;
	u32 nlink;
	struct mutex lock;      /* protects children, extents, size, mode */
	struct list_head children;
	struct list_head extents;
};

struct kfs_sb_info {
	struct file *backing;
	struct mutex log_lock;  /* protects tail in direct mode */
	u64 tail;
	struct mutex wbuf_lock; /* protects the bounded write buffer */
	u8 *wbuf;
	size_t wbuf_cap;
	size_t wbuf_used;
	u64 wbuf_off;
	atomic64_t tail_atomic; /* mode 4: lock-free offset reservation */
	atomic64_t st_atomics;
	atomic64_t st_wait_ns;
	atomic64_t st_hold_ns;
	atomic64_t st_kw_calls;
	atomic64_t st_kw_ns;
	atomic64_t st_kw_bytes;
	atomic64_t st_flush_calls;
	atomic64_t st_flush_ns;
	atomic64_t next_ino;
	atomic64_t n_nodes;
	atomic64_t n_children;
	atomic64_t n_names;
	atomic64_t n_extents;
	/* create-scaling counters (monotonic for the mount's lifetime) */
	atomic64_t st_node_find;
	atomic64_t st_node_probe;
	atomic64_t st_child_find;
	atomic64_t st_child_scan;
	atomic64_t st_alloc_node;
	atomic64_t st_alloc_child;
	atomic64_t st_alloc_extent;
	DECLARE_HASHTABLE(nodes, KFS_HASH_BITS);
	spinlock_t nodes_lock;
};

static struct kfs_sb_info *KFS_SBI(struct super_block *sb)
{
	return sb->s_fs_info;
}

/* The single mounted instance, for on-demand counter snapshots. */
static struct kfs_sb_info *kfs_stats_sbi;

static void kfs_dump_ops(struct kfs_sb_info *sbi, const char *phase)
{
	pr_info("kfs: ops phase=%s node_find=%lld node_probe=%lld child_find=%lld child_scan=%lld alloc_node=%lld alloc_child=%lld alloc_extent=%lld kw_calls=%lld kw_bytes=%lld\n",
		phase,
		atomic64_read(&sbi->st_node_find),
		atomic64_read(&sbi->st_node_probe),
		atomic64_read(&sbi->st_child_find),
		atomic64_read(&sbi->st_child_scan),
		atomic64_read(&sbi->st_alloc_node),
		atomic64_read(&sbi->st_alloc_child),
		atomic64_read(&sbi->st_alloc_extent),
		atomic64_read(&sbi->st_kw_calls),
		atomic64_read(&sbi->st_kw_bytes));
}

static int kfs_stats_get(char *buf, const struct kernel_param *kp)
{
	(void)buf;
	(void)kp;
	if (kfs_stats_sbi)
		kfs_dump_ops(kfs_stats_sbi, "snapshot");
	return 0;
}

static const struct kernel_param_ops kfs_stats_ops = {
	.get = kfs_stats_get,
};

module_param_cb(stats_dump, &kfs_stats_ops, NULL, 0444);
MODULE_PARM_DESC(stats_dump, "read: log the current mount's scaling counters");

static struct kfs_node *kfs_node_find(struct kfs_sb_info *sbi, u64 ino)
{
	struct kfs_node *n;
	unsigned long flags;

	spin_lock_irqsave(&sbi->nodes_lock, flags);
	atomic64_inc(&sbi->st_node_find);
	hlist_for_each_entry(n, &sbi->nodes[hash_min(ino, HASH_BITS(sbi->nodes))],
			     hash) {
		atomic64_inc(&sbi->st_node_probe);
		if (n->ino == ino) {
			spin_unlock_irqrestore(&sbi->nodes_lock, flags);
			return n;
		}
	}
	spin_unlock_irqrestore(&sbi->nodes_lock, flags);
	return NULL;
}

static struct kfs_node *kfs_node_create(struct kfs_sb_info *sbi, u64 ino,
					umode_t mode)
{
	struct kfs_node *n = kzalloc(sizeof(*n), GFP_KERNEL);
	unsigned long flags;

	if (!n)
		return NULL;
	atomic64_inc(&sbi->st_alloc_node);
	n->ino = ino;
	n->sbi = sbi;
	n->mode = mode;
	n->nlink = S_ISDIR(mode) ? 2 : 1;
	mutex_init(&n->lock);
	INIT_LIST_HEAD(&n->children);
	INIT_LIST_HEAD(&n->extents);

	spin_lock_irqsave(&sbi->nodes_lock, flags);
	hash_add(sbi->nodes, &n->hash, ino);
	spin_unlock_irqrestore(&sbi->nodes_lock, flags);

	if (ino >= atomic64_read(&sbi->next_ino))
		atomic64_set(&sbi->next_ino, ino + 1);
	atomic64_inc(&sbi->n_nodes);
	return n;
}

/* caller holds n->lock */
static struct kfs_child *kfs_child_find(struct kfs_node *n, const char *name,
					size_t len){
	struct kfs_child *c;

	atomic64_inc(&n->sbi->st_child_find);
	list_for_each_entry(c, &n->children, list) {
		atomic64_inc(&n->sbi->st_child_scan);
		if (strlen(c->name) == len && !memcmp(c->name, name, len))
			return c;
	}
	return NULL;
}

/* caller holds n->lock */
static int kfs_child_add(struct kfs_node *n, const char *name, size_t len,
			 u64 ino)
{
	struct kfs_child *c = kmalloc(sizeof(*c) + len + 1, GFP_KERNEL);

	if (!c)
		return -ENOMEM;
	atomic64_inc(&n->sbi->st_alloc_child);
	memcpy(c->name, name, len);
	c->name[len] = 0;
	c->ino = ino;
	list_add_tail(&c->list, &n->children);
	atomic64_inc(&n->sbi->n_children);
	atomic64_add(len, &n->sbi->n_names);
	return 0;
}

/* caller holds n->lock */
static int kfs_child_del(struct kfs_node *n, const char *name, size_t len,
			 u64 *ino_out)
{
	struct kfs_child *c = kfs_child_find(n, name, len);

	if (!c)
		return -ENOENT;
	if (ino_out)
		*ino_out = c->ino;
	atomic64_dec(&n->sbi->n_children);
	atomic64_sub(strlen(c->name), &n->sbi->n_names);
	list_del(&c->list);
	kfree(c);
	return 0;
}

/* caller holds n->lock; extents kept sorted by file offset */
static void kfs_extent_link(struct kfs_node *n, struct kfs_extent *e)
{
	struct kfs_extent *pos;

	atomic64_inc(&n->sbi->n_extents);
	list_for_each_entry(pos, &n->extents, list) {
		if (pos->foff > e->foff) {
			list_add_tail(&e->list, &pos->list);
			return;
		}
	}
	list_add_tail(&e->list, &n->extents);
}

/* caller holds n->lock */
static void kfs_extent_truncate(struct kfs_node *n, u64 size)
{
	struct kfs_extent *e, *tmp;

	list_for_each_entry_safe(e, tmp, &n->extents, list) {
		if (e->foff >= size) {
			if (invalidate_truncate && e->len)
				invalidate_mapping_pages(
					n->sbi->backing->f_mapping,
					e->doff >> PAGE_SHIFT,
					(e->doff + e->len - 1) >> PAGE_SHIFT);
			list_del(&e->list);
			atomic64_dec(&n->sbi->n_extents);
			kfree(e);
		} else if (e->foff + e->len > size) {
			u64 newlen = size - e->foff;

			if (invalidate_truncate && e->len > newlen)
				invalidate_mapping_pages(
					n->sbi->backing->f_mapping,
					(e->doff + newlen) >> PAGE_SHIFT,
					(e->doff + e->len - 1) >> PAGE_SHIFT);
			e->len = newlen;
		}
	}
}

/*
 * Install a new extent, trimming or splitting any older extent that overlaps
 * it. Extents are copy-on-write versions, so the newest mapping must win.
 * All allocations happen before any list mutation: on -ENOMEM the extent list
 * is left untouched. Caller holds n->lock.
 */
static int kfs_extent_replace(struct kfs_node *n, u64 foff, u64 doff, u64 len)
{
	struct kfs_extent *e, *tmp, *right = NULL, *new;
	u64 end = foff + len;
	bool split = false;

	list_for_each_entry(e, &n->extents, list) {
		u64 eend = e->foff + e->len;

		if (eend <= foff || e->foff >= end)
			continue;
		if (e->foff < foff && eend > end) {
			split = true;
			break;
		}
	}
	new = kmalloc(sizeof(*new), GFP_KERNEL);
	if (!new)
		return -ENOMEM;
	atomic64_inc(&n->sbi->st_alloc_extent);
	if (split) {
		right = kmalloc(sizeof(*right), GFP_NOFS);
		if (!right) {
			kfree(new);
			return -ENOMEM;
		}
		atomic64_inc(&n->sbi->st_alloc_extent);
	}

	list_for_each_entry_safe(e, tmp, &n->extents, list) {
		u64 eend = e->foff + e->len;

		if (eend <= foff || e->foff >= end)
			continue;
		if (e->foff < foff && eend > end) {
			right->foff = end;
			right->doff = e->doff + (end - e->foff);
			right->len = eend - end;
			list_add(&right->list, &e->list);
			atomic64_inc(&n->sbi->n_extents);
			right = NULL;
			e->len = foff - e->foff;
		} else if (e->foff < foff) {
			e->len = foff - e->foff;
		} else if (eend > end) {
			e->doff += end - e->foff;
			e->foff = end;
			e->len = eend - end;
		} else {
			list_del(&e->list);
			atomic64_dec(&n->sbi->n_extents);
			kfree(e);
		}
	}
	new->foff = foff;
	new->doff = doff;
	new->len = len;
	kfs_extent_link(n, new);
	return 0;
}

/* ---------------- log writer ---------------- */

/*
 * Reserve `len` bytes (8-byte aligned) at the tail and return the offset.
 * The caller performs the actual write outside the lock.
 */
/*
 * Reserve `len` aligned bytes at the tail and return the offset.
 * Kept for direct-mode experiments; the buffered path uses kfs_emit().
 */

static int kfs_write_at(struct kfs_sb_info *sbi, u64 off, const void *buf,
			size_t len)
{
	loff_t pos = off;
	ssize_t ret;
	unsigned int nofs;

	nofs = memalloc_nofs_save();
	ret = kernel_write(sbi->backing, buf, len, &pos);
	memalloc_nofs_restore(nofs);
	if (ret < 0)
		return ret;
	return ret == (ssize_t)len ? 0 : -EIO;
}

/* Write the buffered prefix out with one kernel_write. Caller holds wbuf_lock. */
static int kfs_flush_locked(struct kfs_sb_info *sbi)
{
	loff_t pos;
	ssize_t r;
	u64 t0, dt;
	unsigned int nofs;

	if (!sbi->wbuf_used)
		return 0;
	pos = sbi->wbuf_off;
	t0 = ktime_get_ns();
	nofs = memalloc_nofs_save();
	r = kernel_write(sbi->backing, sbi->wbuf, sbi->wbuf_used, &pos);
	memalloc_nofs_restore(nofs);
	dt = ktime_get_ns() - t0;
	atomic64_inc(&sbi->st_kw_calls);
	atomic64_add(dt, &sbi->st_kw_ns);
	if (r < 0)
		return (int)r;
	if ((size_t)r != sbi->wbuf_used)
		return -EIO;
	atomic64_add(r, &sbi->st_kw_bytes);
	atomic64_inc(&sbi->st_flush_calls);
	atomic64_add(dt, &sbi->st_flush_ns);
	sbi->wbuf_off += sbi->wbuf_used;
	sbi->wbuf_used = 0;
	return 0;
}

/*
 * Append one unit (a then b, zero-padded to 8 bytes) and return its offset.
 * Buffered mode keeps at most wbuf_cap bytes pending; a full buffer is
 * flushed synchronously (backpressure), never grown.
 */
static int kfs_emit(struct kfs_sb_info *sbi, const void *a, size_t alen,
		    const void *b, size_t blen, u64 *off_out)
{
	size_t total = ALIGN(alen + blen, KFS_ALIGN);
	u64 t0 = ktime_get_ns();
	int err = 0;

	if (log_mode == 4) {
		u64 off = (u64)atomic64_fetch_add((s64)total, &sbi->tail_atomic);

		atomic64_inc(&sbi->st_atomics);
		*off_out = off;
		err = kfs_write_at(sbi, off, a, alen);
		if (!err && b && blen)
			err = kfs_write_at(sbi, off + alen, b, blen);
		return err;
	}

	if (log_mode == 1) {
		u64 h0;

		mutex_lock(&sbi->wbuf_lock);
		atomic64_add(ktime_get_ns() - t0, &sbi->st_wait_ns);
		h0 = ktime_get_ns();
		if (sbi->wbuf_used + total > sbi->wbuf_cap)
			err = kfs_flush_locked(sbi);
		if (!err && total > sbi->wbuf_cap) {
			/* unit larger than the buffer: direct write after flush */
			u64 off = sbi->wbuf_off;

			err = kfs_write_at(sbi, off, a, alen);
			if (!err && b && blen)
				err = kfs_write_at(sbi, off + alen, b, blen);
			if (!err) {
				sbi->wbuf_off += total;
				sbi->tail = sbi->wbuf_off;
				*off_out = off;
			}
		} else if (!err) {
			u64 off = sbi->wbuf_off + sbi->wbuf_used;

			memcpy(sbi->wbuf + sbi->wbuf_used, a, alen);
			if (b && blen)
				memcpy(sbi->wbuf + sbi->wbuf_used + alen, b, blen);
			if (total > alen + blen)
				memset(sbi->wbuf + sbi->wbuf_used + alen + blen, 0,
				       total - alen - blen);
			sbi->wbuf_used += total;
			sbi->tail = sbi->wbuf_off + sbi->wbuf_used;
			*off_out = off;
		}
		atomic64_add(ktime_get_ns() - h0, &sbi->st_hold_ns);
		mutex_unlock(&sbi->wbuf_lock);
		return err;
	}

	mutex_lock(&sbi->log_lock);
	{
		u64 off = ALIGN(sbi->tail, KFS_ALIGN);

		sbi->tail = off + total;
		*off_out = off;
	}
	mutex_unlock(&sbi->log_lock);
	if (log_mode == 2)
		return 0;
	err = kfs_write_at(sbi, *off_out, a, alen);
	if (!err && b && blen)
		err = kfs_write_at(sbi, *off_out + alen, b, blen);
	return err;
}

/*
 * Read from the backing store, serving ranges still sitting in the write
 * buffer. Keeps read-after-write coherent without flushing on every read.
 */
static ssize_t kfs_read_backing(struct kfs_sb_info *sbi, void *dst, size_t len,
				loff_t pos)
{
	size_t done = 0;

	while (done < len) {
		size_t n = 0;
		size_t want;
		loff_t p;
		ssize_t r;

		if (log_mode == 1) {
			u64 bs, be;

			mutex_lock(&sbi->wbuf_lock);
			bs = sbi->wbuf_off;
			be = sbi->wbuf_off + sbi->wbuf_used;
			if ((u64)pos >= bs && (u64)pos < be) {
				n = min_t(size_t, len - done, be - (u64)pos);
				memcpy((char *)dst + done,
				       sbi->wbuf + ((u64)pos - bs), n);
			}
			mutex_unlock(&sbi->wbuf_lock);
			if (n) {
				done += n;
				pos += n;
				continue;
			}
		}
		want = len - done;
		p = pos;
		r = kernel_read(sbi->backing, (char *)dst + done, want, &p);
		if (r <= 0)
			break;
		done += r;
		pos += r;
		if ((size_t)r < want)
			break;
	}
	return done;
}

static int kfs_log(struct kfs_sb_info *sbi, u16 type, u64 ino, u64 parent,
		   u64 foff, u64 doff, u64 len, u32 mode, const char *name,
		   size_t nlen, const char *name2, size_t n2len)
{
	struct kfs_rec *r;
	char stack[512];
	size_t total = nlen + (name2 ? 1 + n2len : 0);
	size_t rlen = ALIGN(KFS_REC_HDR + total, KFS_ALIGN);
	u64 off;
	int ret;

	if (no_meta_log)
		return 0;
	if (rlen <= sizeof(stack)) {
		r = (struct kfs_rec *)stack;
		memset(r, 0, rlen);
	} else {
		r = kzalloc(rlen, GFP_KERNEL);
		if (!r)
			return -ENOMEM;
	}
	r->magic = cpu_to_le32(KFS_MAGIC);
	r->type = cpu_to_le16(type);
	r->name_len = cpu_to_le16((u16)total);
	r->ino = cpu_to_le64(ino);
	r->parent = cpu_to_le64(parent);
	r->foff = cpu_to_le64(foff);
	r->doff = cpu_to_le64(doff);
	r->len = cpu_to_le64(len);
	r->mode = cpu_to_le32(mode);
	if (name && nlen)
		memcpy((char *)r + KFS_REC_HDR, name, nlen);
	if (name2) {
		((char *)r + KFS_REC_HDR)[nlen] = 0;
		memcpy((char *)r + KFS_REC_HDR + nlen + 1, name2, n2len);
	}

	off = 0;
	ret = kfs_emit(sbi, r, rlen, NULL, 0, &off);
	if ((void *)r != (void *)stack)
		kfree(r);
	return ret;
}

/*
 * Append one self-describing write unit: [record header][data].
 * The unit is emitted atomically, so replay can skip the data by length.
 * The data offset is implied by the record position (header size), which
 * keeps the record independent of the buffer's current offset.
 */
static int kfs_append_write(struct kfs_sb_info *sbi, u64 ino, u64 foff,
			    const void *data, size_t len, u64 *doff)
{
	struct kfs_rec rec;
	u64 off = 0;
	int err;

	memset(&rec, 0, sizeof(rec));
	rec.magic = cpu_to_le32(KFS_MAGIC);
	rec.type = cpu_to_le16(KFS_REC_WRITE);
	rec.ino = cpu_to_le64(ino);
	rec.foff = cpu_to_le64(foff);
	rec.len = cpu_to_le64(len);
	err = kfs_emit(sbi, &rec, KFS_REC_HDR, data, len, &off);
	if (!err)
		*doff = off + KFS_REC_HDR;
	return err;
}

/* ---------------- replay ---------------- */

struct kfs_reader {
	struct file *f;
	loff_t pos;
	u8 *buf;
	size_t cap;
	size_t len;
	size_t off;
};

static int kfs_rd_fill(struct kfs_reader *r)
{
	ssize_t n;

	if (r->off > 0) {
		memmove(r->buf, r->buf + r->off, r->len - r->off);
		r->len -= r->off;
		r->off = 0;
	}
	n = kernel_read(r->f, r->buf + r->len, r->cap - r->len, &r->pos);
	if (n <= 0)
		return n < 0 ? (int)n : 0;
	r->len += n;
	return n;
}

/* returns bytes read (may be short at EOF) */
static size_t kfs_rd_read(struct kfs_reader *r, void *dst, size_t n)
{
	size_t done = 0;

	while (done < n) {
		size_t take;
		if (r->off == r->len) {
			if (!kfs_rd_fill(r))
				break;
		}
		take = min(n - done, r->len - r->off);
		memcpy((char *)dst + done, r->buf + r->off, take);
		r->off += take;
		done += take;
	}
	return done;
}

/* skip n bytes of payload */
static int kfs_rd_skip(struct kfs_reader *r, u64 n)
{
	while (n) {
		size_t take;
		if (r->off == r->len) {
			if (!kfs_rd_fill(r))
				return -EIO;
		}
		take = (size_t)min_t(u64, n, r->len - r->off);
		r->off += take;
		n -= take;
	}
	return 0;
}

static int kfs_apply_record(struct kfs_sb_info *sbi, struct kfs_rec *rec,
			    const char *name)
{
	u64 ino = le64_to_cpu(rec->ino);
	u64 parent = le64_to_cpu(rec->parent);
	u64 foff = le64_to_cpu(rec->foff);
	u64 doff = le64_to_cpu(rec->doff);
	u64 len = le64_to_cpu(rec->len);
	u32 mode = le32_to_cpu(rec->mode);
	u16 nlen = le16_to_cpu(rec->name_len);
	struct kfs_node *p, *n;
	int err = 0;

	switch (le16_to_cpu(rec->type)) {
	case KFS_REC_CREATE:
	case KFS_REC_MKDIR:
		n = kfs_node_find(sbi, ino);
		if (!n)
			n = kfs_node_create(sbi, ino, mode);
		if (!n)
			return -ENOMEM;
		if (parent == 0)
			break;
		p = kfs_node_find(sbi, parent);
		if (!p)
			return -EIO;
		mutex_lock(&p->lock);
		if (!kfs_child_find(p, name, nlen)) {
			err = kfs_child_add(p, name, nlen, ino);
			if (S_ISDIR(mode))
				p->nlink++;
		}
		mutex_unlock(&p->lock);
		break;
	case KFS_REC_UNLINK:
	case KFS_REC_RMDIR:
		p = kfs_node_find(sbi, parent);
		if (!p)
			return -EIO;
		mutex_lock(&p->lock);
		err = kfs_child_del(p, name, nlen, &ino);
		if (!err) {
			n = kfs_node_find(sbi, ino);
			if (n && n->nlink)
				n->nlink--;
			if (S_ISDIR(mode) && p->nlink > 1)
				p->nlink--;
		}
		mutex_unlock(&p->lock);
		break;
	case KFS_REC_RENAME: {
		const char *sep = memchr(name, 0, nlen);
		size_t oldlen = sep ? (size_t)(sep - name) : nlen;
		const char *newname = sep ? sep + 1 : name + nlen;
		size_t newlen = nlen - oldlen - (sep ? 1 : 0);
		struct kfs_node *np;
		u64 moved = 0;
		p = kfs_node_find(sbi, parent);
		np = kfs_node_find(sbi, foff);
		if (!p || !np)
			return -EIO;
		mutex_lock(&p->lock);
		err = kfs_child_del(p, name, oldlen, &moved);
		mutex_unlock(&p->lock);
		if (err)
			break;
		mutex_lock(&np->lock);
		/* rename-over-target: the target entry is replaced */
		kfs_child_del(np, newname, newlen, NULL);
		kfs_child_add(np, newname, newlen, moved);
		mutex_unlock(&np->lock);
		break;
	}
	case KFS_REC_WRITE:
		n = kfs_node_find(sbi, ino);
		if (!n)
			return -EIO;
		mutex_lock(&n->lock);
		err = kfs_extent_replace(n, foff, doff, len);
		if (!err && foff + len > n->size)
			n->size = foff + len;
		mutex_unlock(&n->lock);
		if (err)
			return err;
		break;
	case KFS_REC_TRUNCATE:
		n = kfs_node_find(sbi, ino);
		if (!n)
			return -EIO;
		mutex_lock(&n->lock);
		n->size = len;
		kfs_extent_truncate(n, len);
		mutex_unlock(&n->lock);
		break;
	case KFS_REC_SETATTR:
		n = kfs_node_find(sbi, ino);
		if (!n)
			return -EIO;
		mutex_lock(&n->lock);
		n->mode = (n->mode & S_IFMT) | (mode & ~S_IFMT);
		mutex_unlock(&n->lock);
		break;
	case KFS_REC_LINK:
		p = kfs_node_find(sbi, parent);
		n = kfs_node_find(sbi, ino);
		if (!p || !n)
			return -EIO;
		mutex_lock(&p->lock);
		err = kfs_child_add(p, name, nlen, ino);
		mutex_unlock(&p->lock);
		if (!err)
			n->nlink++;
		break;
	default:
		return -EINVAL;
	}
	return err;
}

static int kfs_replay(struct kfs_sb_info *sbi, u64 start, u64 end,
		      u64 *valid_end)
{
	struct kfs_reader r;
	struct kfs_rec rec;
	int err = 0;

	*valid_end = start;
	r.f = sbi->backing;
	r.pos = start;
	r.cap = 64 * 1024;
	r.len = 0;
	r.off = 0;
	r.buf = kmalloc(r.cap, GFP_KERNEL);
	if (!r.buf)
		return -ENOMEM;

	while (r.pos < end) {
		char name[2 * (KFS_NAME_MAX + 1)];
		u16 nlen;
		u64 rec_end;
		u64 rec_start;
		size_t got;

		rec_start = (u64)r.pos - (u64)(r.len - r.off);
		got = kfs_rd_read(&r, &rec, KFS_REC_HDR);
		if (got != KFS_REC_HDR)
			break; /* torn tail */
		if (le32_to_cpu(rec.magic) != KFS_MAGIC)
			break;
		nlen = le16_to_cpu(rec.name_len);
		if (nlen >= sizeof(name))
			break;
		if (kfs_rd_read(&r, name, nlen) != nlen)
			break;
		name[nlen] = 0;
		rec_end = ALIGN(KFS_REC_HDR + nlen, KFS_ALIGN);
		/* skip padding */
		if (rec_end > KFS_REC_HDR + nlen) {
			char pad[KFS_ALIGN];
			if (kfs_rd_read(&r, pad, rec_end - KFS_REC_HDR - nlen) !=
			    rec_end - KFS_REC_HDR - nlen)
				break;
		}
		/* write units carry their data inline; skip it before applying */
		if (le16_to_cpu(rec.type) == KFS_REC_WRITE) {
			u64 payload =
				ALIGN(KFS_REC_HDR + le64_to_cpu(rec.len),
				      KFS_ALIGN) - KFS_REC_HDR;
			if (kfs_rd_skip(&r, payload))
				break;
			/* data starts right after the header */
			rec.doff = cpu_to_le64(rec_start + KFS_REC_HDR);
		}
		err = kfs_apply_record(sbi, &rec, name);
		if (err)
			break;
		/* logical end of the last fully valid record */
		*valid_end = r.pos - (u64)(r.len - r.off);
	}
	kfree(r.buf);
	return err;
}

/* ---------------- inode construction ---------------- */

static const struct inode_operations kfs_dir_inode_operations;
static const struct inode_operations kfs_file_inode_operations;
static const struct inode_operations kfs_symlink_inode_operations;
static const struct file_operations kfs_dir_operations;
static const struct file_operations kfs_file_operations;
static const struct file_operations kfs_file_operations_pc;
static const struct address_space_operations kfs_aops;

static struct inode *kfs_iget(struct super_block *sb, u64 ino)
{
	struct kfs_sb_info *sbi = KFS_SBI(sb);
	struct kfs_node *n;
	struct inode *inode = iget_locked(sb, ino);

	if (!inode)
		return ERR_PTR(-ENOMEM);
	if (!(inode_state_read_once(inode) & I_NEW))
		return inode;

	n = kfs_node_find(sbi, ino);
	if (!n) {
		iget_failed(inode);
		return ERR_PTR(-EIO);
	}
	inode->i_private = n;
	inode->i_mode = n->mode;
	set_nlink(inode, n->nlink);
	i_size_write(inode, n->size);
	inode->i_blocks = (n->size + 511) >> 9;
	simple_inode_init_ts(inode);
	inode->i_uid = current_fsuid();
	inode->i_gid = current_fsgid();

	if (S_ISDIR(n->mode)) {
		inode->i_op = &kfs_dir_inode_operations;
		inode->i_fop = &kfs_dir_operations;
	} else if (S_ISLNK(n->mode)) {
		inode->i_op = &kfs_symlink_inode_operations;
	} else {
		inode->i_op = &kfs_file_inode_operations;
		inode->i_fop = use_pagecache ? &kfs_file_operations_pc
					     : &kfs_file_operations;
		inode->i_mapping->a_ops = &kfs_aops;
	}
	unlock_new_inode(inode);
	return inode;
}

static struct inode *kfs_new_inode(struct inode *dir, umode_t mode, u64 ino)
{
	struct kfs_sb_info *sbi = KFS_SBI(dir->i_sb);
	struct inode *inode;

	if (!kfs_node_create(sbi, ino, mode))
		return ERR_PTR(-ENOMEM);
	inode = kfs_iget(dir->i_sb, ino);
	if (IS_ERR(inode))
		return inode;
	inode->i_mode = mode;
	return inode;
}

/* ---------------- directory operations ---------------- */

static unsigned char kfs_dtype(struct kfs_sb_info *sbi, u64 ino)
{
	struct kfs_node *n = kfs_node_find(sbi, ino);
	return n ? (unsigned char)((n->mode >> 12) & 15) : DT_UNKNOWN;
}

static struct dentry *kfs_lookup(struct inode *dir, struct dentry *dentry,
				unsigned int flags)
{
	struct kfs_node *p = dir->i_private;
	struct kfs_child *c;
	struct inode *inode = NULL;
	const char *name = dentry->d_name.name;
	size_t len = dentry->d_name.len;
	u64 ino = 0;

	if (len > KFS_NAME_MAX)
		return ERR_PTR(-ENAMETOOLONG);

	mutex_lock(&p->lock);
	c = kfs_child_find(p, name, len);
	if (c)
		ino = c->ino;
	mutex_unlock(&p->lock);

	if (ino)
		inode = kfs_iget(dir->i_sb, ino);

	if (IS_ERR(inode))
		return ERR_CAST(inode);
	return d_splice_alias(inode, dentry);
}

static int kfs_mknod_common(struct inode *dir, struct dentry *dentry,
			    umode_t mode)
{
	struct kfs_sb_info *sbi = KFS_SBI(dir->i_sb);
	struct kfs_node *p = dir->i_private;
	const char *name = dentry->d_name.name;
	size_t len = dentry->d_name.len;
	u64 ino = (u64)atomic64_inc_return(&sbi->next_ino);
	struct inode *inode;
	int err;

	inode = kfs_new_inode(dir, mode, ino);
	if (IS_ERR(inode))
		return PTR_ERR(inode);

	mutex_lock(&p->lock);
	if (kfs_child_find(p, name, len)) {
		mutex_unlock(&p->lock);
		iput(inode);
		return -EEXIST;
	}
	err = kfs_child_add(p, name, len, ino);
	if (!err && S_ISDIR(mode))
		p->nlink++;
	mutex_unlock(&p->lock);
	if (err) {
		iput(inode);
		return err;
	}

	err = kfs_log(sbi, S_ISDIR(mode) ? KFS_REC_MKDIR : KFS_REC_CREATE, ino,
		      dir->i_ino, 0, 0, 0, mode, name, len, NULL, 0);
	if (err) {
		mutex_lock(&p->lock);
		kfs_child_del(p, name, len, NULL);
		mutex_unlock(&p->lock);
		iput(inode);
		return err;
	}

	d_instantiate(dentry, inode);
	if (S_ISDIR(mode))
		inc_nlink(dir);
	return 0;
}

static int kfs_create(struct mnt_idmap *idmap, struct inode *dir,
		      struct dentry *dentry, umode_t mode, bool excl)
{
	return kfs_mknod_common(dir, dentry, mode | S_IFREG);
}

static struct dentry *kfs_mkdir(struct mnt_idmap *idmap, struct inode *dir,
			       struct dentry *dentry, umode_t mode)
{
	return ERR_PTR(kfs_mknod_common(dir, dentry, mode | S_IFDIR));
}

static int kfs_unlink(struct inode *dir, struct dentry *dentry)
{
	struct kfs_sb_info *sbi = KFS_SBI(dir->i_sb);
	struct kfs_node *p = dir->i_private;
	struct kfs_node *n = d_inode(dentry)->i_private;
	const char *name = dentry->d_name.name;
	size_t len = dentry->d_name.len;
	int err;

	mutex_lock(&p->lock);
	err = kfs_child_del(p, name, len, NULL);
	mutex_unlock(&p->lock);
	if (err)
		return err;

	mutex_lock(&n->lock);
	if (n->nlink)
		n->nlink--;
	mutex_unlock(&n->lock);

	kfs_log(sbi, KFS_REC_UNLINK, n->ino, dir->i_ino, 0, 0, 0, 0, name,
		len, NULL, 0);
	__simple_unlink(dir, dentry);
	return 0;
}

static int kfs_rmdir(struct inode *dir, struct dentry *dentry)
{
	struct kfs_sb_info *sbi = KFS_SBI(dir->i_sb);
	struct kfs_node *p = dir->i_private;
	struct kfs_node *n = d_inode(dentry)->i_private;
	const char *name = dentry->d_name.name;
	size_t len = dentry->d_name.len;
	int err;

	mutex_lock(&n->lock);
	if (!list_empty(&n->children)) {
		mutex_unlock(&n->lock);
		return -ENOTEMPTY;
	}
	mutex_unlock(&n->lock);

	mutex_lock(&p->lock);
	err = kfs_child_del(p, name, len, NULL);
	if (!err && p->nlink > 1)
		p->nlink--;
	mutex_unlock(&p->lock);
	if (err)
		return err;

	kfs_log(sbi, KFS_REC_RMDIR, n->ino, dir->i_ino, 0, 0, 0, S_IFDIR,
		name, len, NULL, 0);
	__simple_rmdir(dir, dentry);
	return 0;
}

static int kfs_rename(struct mnt_idmap *idmap, struct inode *old_dir,
		      struct dentry *old_dentry, struct inode *new_dir,
		      struct dentry *new_dentry, unsigned int flags)
{
	struct kfs_sb_info *sbi = KFS_SBI(old_dir->i_sb);
	struct kfs_node *op = old_dir->i_private;
	struct kfs_node *np = new_dir->i_private;
	struct kfs_node *moved = d_inode(old_dentry)->i_private;
	struct kfs_node *target = d_inode(new_dentry) ? d_inode(new_dentry)->i_private : NULL;
	const char *oname = old_dentry->d_name.name;
	size_t olen = old_dentry->d_name.len;
	const char *nname = new_dentry->d_name.name;
	size_t nlen = new_dentry->d_name.len;
	bool moved_is_dir = S_ISDIR(moved->mode);
	bool target_is_dir = target && S_ISDIR(target->mode);
	int err = 0;

	if (flags & ~(unsigned int)RENAME_NOREPLACE)
		return -EINVAL;
	if (!simple_empty(new_dentry))
		return -ENOTEMPTY;
	if (target) {
		if (flags & RENAME_NOREPLACE)
			return -EEXIST;
		if (target_is_dir) {
			mutex_lock(&target->lock);
			if (!list_empty(&target->children)) {
				mutex_unlock(&target->lock);
				return -ENOTEMPTY;
			}
			mutex_unlock(&target->lock);
		}
	}

	if (op->ino < np->ino) {
		mutex_lock(&op->lock);
		mutex_lock(&np->lock);
	} else if (op->ino > np->ino) {
		mutex_lock(&np->lock);
		mutex_lock(&op->lock);
	} else {
		mutex_lock(&op->lock);
	}

	err = kfs_child_del(op, oname, olen, NULL);
	if (!err) {
		if (target)
			kfs_child_del(np, nname, nlen, NULL);
		err = kfs_child_add(np, nname, nlen, moved->ino);
	}
	if (!err) {
		if (moved_is_dir) {
			if (op->nlink > 1)
				op->nlink--;
			if (!target_is_dir)
				np->nlink++;
		}
	}

	if (op->ino == np->ino)
		mutex_unlock(&op->lock);
	else if (op->ino < np->ino) {
		mutex_unlock(&np->lock);
		mutex_unlock(&op->lock);
	} else {
		mutex_unlock(&op->lock);
		mutex_unlock(&np->lock);
	}
	if (err)
		return err;

	kfs_log(sbi, KFS_REC_RENAME, moved->ino, old_dir->i_ino, new_dir->i_ino,
		0, 0, 0, oname, olen, nname, nlen);
	/* mirror simple_rename()'s link bookkeeping, without dentry ops */
	(void)idmap;
	if (target) {
		struct inode *ti = d_inode(new_dentry);
		drop_nlink(ti);
		if (moved_is_dir) {
			drop_nlink(ti);
			drop_nlink(old_dir);
		}
	} else if (moved_is_dir) {
		drop_nlink(old_dir);
		inc_nlink(new_dir);
	}
	simple_rename_timestamp(old_dir, old_dentry, new_dir, new_dentry);
	return 0;
}

static int kfs_setattr(struct mnt_idmap *idmap, struct dentry *dentry,
		       struct iattr *attr){
	struct inode *inode = d_inode(dentry);
	struct kfs_node *n = inode->i_private;
	struct kfs_sb_info *sbi = KFS_SBI(inode->i_sb);

	if (attr->ia_valid & ATTR_SIZE) {
		mutex_lock(&n->lock);
		n->size = attr->ia_size;
		i_size_write(inode, n->size);
		kfs_extent_truncate(n, n->size);
		mutex_unlock(&n->lock);
		/*
		 * Always drop kfs's own page cache: stale pages past i_size
		 * are a correctness bug, independent of backing cache policy.
		 */
		truncate_inode_pages_range(inode->i_mapping, attr->ia_size, -1);
		kfs_log(sbi, KFS_REC_TRUNCATE, n->ino, 0, 0, 0, n->size, 0, NULL,
			0, NULL, 0);
	}
	if (attr->ia_valid & ATTR_MODE) {
		mutex_lock(&n->lock);
		n->mode = (n->mode & S_IFMT) | (attr->ia_mode & ~S_IFMT);
		inode->i_mode = n->mode;
		mutex_unlock(&n->lock);
		kfs_log(sbi, KFS_REC_SETATTR, n->ino, 0, 0, 0, 0, n->mode, NULL, 0,
			NULL, 0);
	}
	if (attr->ia_valid & ATTR_UID)
		inode->i_uid = attr->ia_uid;
	if (attr->ia_valid & ATTR_GID)
		inode->i_gid = attr->ia_gid;
	inode_set_mtime_to_ts(inode, inode_set_ctime_current(inode));
	return 0;
}

static int kfs_link(struct dentry *old_dentry, struct inode *dir,
		    struct dentry *dentry)
{
	struct inode *inode = d_inode(old_dentry);
	struct kfs_node *n = inode->i_private;
	struct kfs_node *p = dir->i_private;
	const char *name = dentry->d_name.name;
	size_t len = dentry->d_name.len;
	int err;

	mutex_lock(&p->lock);
	if (kfs_child_find(p, name, len)) {
		mutex_unlock(&p->lock);
		return -EEXIST;
	}
	err = kfs_child_add(p, name, len, n->ino);
	mutex_unlock(&p->lock);
	if (err)
		return err;
	inc_nlink(inode);
	mutex_lock(&n->lock);
	n->nlink++;
	mutex_unlock(&n->lock);
	kfs_log(KFS_SBI(inode->i_sb), KFS_REC_LINK, n->ino, dir->i_ino, 0, 0, 0,
		inode->i_mode, name, len, NULL, 0);
	ihold(inode);
	d_instantiate(dentry, inode);
	return 0;
}

static int kfs_symlink(struct mnt_idmap *idmap, struct inode *dir,
		       struct dentry *dentry, const char *target)
{
	struct kfs_sb_info *sbi = KFS_SBI(dir->i_sb);
	struct kfs_node *p = dir->i_private;
	const char *name = dentry->d_name.name;
	size_t len = dentry->d_name.len;
	size_t tlen = strlen(target);
	u64 ino = (u64)atomic64_inc_return(&sbi->next_ino);
	struct inode *inode;
	struct kfs_node *n;
	u64 doff;
	int err;

	inode = kfs_new_inode(dir, S_IFLNK | 0777, ino);
	if (IS_ERR(inode))
		return PTR_ERR(inode);
	mutex_lock(&p->lock);
	if (kfs_child_find(p, name, len)) {
		mutex_unlock(&p->lock);
		iput(inode);
		return -EEXIST;
	}
	err = kfs_child_add(p, name, len, ino);
	mutex_unlock(&p->lock);
	if (err) {
		iput(inode);
		return err;
	}

	kfs_log(sbi, KFS_REC_CREATE, ino, dir->i_ino, 0, 0, 0, S_IFLNK | 0777,
		name, len, NULL, 0);
	err = kfs_append_write(sbi, ino, 0, target, tlen, &doff);
	if (err) {
		iput(inode);
		return err;
	}
	n = inode->i_private;
	mutex_lock(&n->lock);
	err = kfs_extent_replace(n, 0, doff, tlen);
	if (!err)
		n->size = tlen;
	mutex_unlock(&n->lock);
	if (err) {
		iput(inode);
		return err;
	}
	i_size_write(inode, tlen);
	d_instantiate(dentry, inode);
	return 0;
}

/* ---------------- file data path ---------------- */

static int kfs_fsync(struct file *file, loff_t start, loff_t end, int datasync)
{
	/*
	 * Ephemeral-first: fsync pushes pending records into the backing
	 * filesystem's page cache but does not force a physical disk flush.
	 * The buffer is flushed so errors are reported and a later remount
	 * sees a complete log. A durability profile would add
	 * vfs_fsync(sbi->backing, 0).
	 */
	struct kfs_sb_info *sbi = KFS_SBI(file_inode(file)->i_sb);
	int err = 0;

	(void)start;
	(void)end;
	(void)datasync;
	if (log_mode == 1) {
		mutex_lock(&sbi->wbuf_lock);
		err = kfs_flush_locked(sbi);
		mutex_unlock(&sbi->wbuf_lock);
	}
	return err;
}

/* ---------------- page cache and mmap ---------------- */

static int kfs_read_folio(struct file *file, struct folio *folio)
{
	struct inode *inode = folio->mapping->host;
	struct kfs_node *n = inode->i_private;
	struct kfs_sb_info *sbi = KFS_SBI(inode->i_sb);
	loff_t pos = folio_pos(folio);
	size_t len = folio_size(folio);
	size_t left;
	void *kaddr = kmap_local_folio(folio, 0);
	char *dst = kaddr;
	int err = 0;

	(void)file;
	memset(dst, 0, len);
	mutex_lock(&n->lock);
	if ((u64)pos < n->size) {
		left = min_t(u64, len, n->size - (u64)pos);
		while (left) {
			struct kfs_extent *e = NULL, *it;
			size_t chunk;

			list_for_each_entry(it, &n->extents, list) {
				if ((u64)pos >= it->foff &&
				    (u64)pos < it->foff + it->len) {
					e = it;
					break;
				}
			}
			if (e) {
				u64 within = (u64)pos - e->foff;
				loff_t dpos = e->doff + within;
				ssize_t r;

				chunk = min_t(u64, left, e->len - within);
				r = kfs_read_backing(sbi, dst, chunk, dpos);
				if (r <= 0) {
					err = -EIO;
					break;
				}
				dst += r;
				pos += r;
				left -= r;
				if ((size_t)r < chunk) {
					err = -EIO;
					break;
				}
			} else {
				u64 next = n->size;

				list_for_each_entry(it, &n->extents, list) {
					if (it->foff > (u64)pos && it->foff < next)
						next = it->foff;
				}
				chunk = min_t(u64, left, next - (u64)pos);
				dst += chunk;
				pos += chunk;
				left -= chunk;
			}
		}
	}
	mutex_unlock(&n->lock);
	kunmap_local(kaddr);
	if (!err)
		folio_mark_uptodate(folio);
	folio_unlock(folio);
	return err;
}

static int kfs_write_begin(const struct kiocb *iocb, struct address_space *mapping,
			   loff_t pos, unsigned len, struct folio **foliop,
			   void **fsdata)
{
	struct folio *folio;

	(void)iocb;
	folio = __filemap_get_folio(mapping, pos >> PAGE_SHIFT, FGP_WRITEBEGIN,
				   mapping_gfp_mask(mapping));
	if (IS_ERR(folio))
		return PTR_ERR(folio);
	/* zero a new folio so partial writes cannot expose stale bytes */
	if (!folio_test_uptodate(folio))
		folio_zero_range(folio, 0, folio_size(folio));
	*foliop = folio;
	*fsdata = NULL;
	return 0;
}

static int kfs_write_end(const struct kiocb *iocb, struct address_space *mapping,
			 loff_t pos, unsigned len, unsigned copied,
			 struct folio *folio, void *fsdata)
{
	/* the cached folio is authoritative; writeback is asynchronous */
	folio_mark_uptodate(folio);
	return generic_write_end(iocb, mapping, pos, len, copied, folio, fsdata);
}

static int kfs_write_folio(struct kfs_node *n, struct kfs_sb_info *sbi,
			   struct folio *folio)
{
	struct inode *inode = folio->mapping->host;
	loff_t pos = folio_pos(folio);
	loff_t isize = i_size_read(inode);
	size_t len = folio_size(folio);
	void *kaddr;
	u64 doff;
	int err;

	if (pos >= isize)
		return 0;
	if ((u64)len > (u64)(isize - pos))
		len = isize - pos;
	kaddr = kmap_local_folio(folio, 0);
	mutex_lock(&n->lock);
	err = kfs_append_write(sbi, n->ino, pos, kaddr, len, &doff);
	if (!err) {
		err = kfs_extent_replace(n, pos, doff, len);
		if (!err && (u64)pos + len > n->size)
			n->size = pos + len;
	}
	mutex_unlock(&n->lock);
	kunmap_local(kaddr);
	return err;
}

static int kfs_writepages(struct address_space *mapping,
			  struct writeback_control *wbc)
{
	struct inode *inode = mapping->host;
	struct kfs_node *n = inode->i_private;
	struct kfs_sb_info *sbi = KFS_SBI(inode->i_sb);
	struct folio_batch fbatch;
	pgoff_t index = 0;
	pgoff_t end = (pgoff_t)-1;
	int err = 0;
	unsigned i;

	if (wbc->range_cyclic) {
		index = mapping->writeback_index;
	} else if (wbc->range_end) {
		index = wbc->range_start >> PAGE_SHIFT;
		end = wbc->range_end >> PAGE_SHIFT;
	}
	folio_batch_init(&fbatch);
	while (filemap_get_folios_tag(mapping, &index, end, PAGECACHE_TAG_DIRTY,
				      &fbatch)) {
		for (i = 0; i < folio_batch_count(&fbatch); i++) {
			struct folio *folio = fbatch.folios[i];

			if (wbc->nr_to_write <= 0)
				goto out;
			folio_lock(folio);
			if (!folio_test_dirty(folio)) {
				folio_unlock(folio);
				continue;
			}
			folio_clear_dirty_for_io(folio);
			folio_start_writeback(folio);
			err = kfs_write_folio(n, sbi, folio);
			folio_end_writeback(folio);
			folio_unlock(folio);
			wbc->nr_to_write--;
			if (err)
				goto out;
		}
		folio_batch_release(&fbatch);
		cond_resched();
	}
out:
	folio_batch_release(&fbatch);
	if (wbc->range_cyclic)
		mapping->writeback_index = index;
	return err;
}

static const struct address_space_operations kfs_aops = {
	.read_folio = kfs_read_folio,
	.write_begin = kfs_write_begin,
	.write_end = kfs_write_end,
	.writepages = kfs_writepages,
	.dirty_folio = filemap_dirty_folio,
};

/* Read [0, len) of a node into dst; holes are zero-filled. */
static int kfs_read_all(struct kfs_node *n, struct kfs_sb_info *sbi, char *dst,
			size_t len)
{
	size_t left = len;
	u64 pos = 0;

	mutex_lock(&n->lock);
	memset(dst, 0, len);
	while (left) {
		struct kfs_extent *e = NULL, *it;
		size_t chunk;

		list_for_each_entry(it, &n->extents, list) {
			if (pos >= it->foff && pos < it->foff + it->len) {
				e = it;
				break;
			}
		}
		if (e) {
			u64 within = pos - e->foff;
			loff_t dpos = e->doff + within;
			ssize_t r;

			chunk = min_t(u64, left, e->len - within);
			r = kfs_read_backing(sbi, dst, chunk, dpos);
			if (r <= 0) {
				mutex_unlock(&n->lock);
				return -EIO;
			}
			dst += r;
			pos += r;
			left -= r;
			if ((size_t)r < chunk) {
				mutex_unlock(&n->lock);
				return -EIO;
			}
		} else {
			u64 next = n->size;

			list_for_each_entry(it, &n->extents, list) {
				if (it->foff > pos && it->foff < next)
					next = it->foff;
			}
			chunk = min_t(u64, left, next - pos);
			dst += chunk;
			pos += chunk;
			left -= chunk;
		}
	}
	mutex_unlock(&n->lock);
	return 0;
}

static void kfs_free_link(void *p)
{
	kfree(p);
}

static const char *kfs_get_link(struct dentry *dentry, struct inode *inode,
			       struct delayed_call *done)
{
	struct kfs_node *n = inode->i_private;
	struct kfs_sb_info *sbi = KFS_SBI(inode->i_sb);
	char *buf;
	int err;

	(void)dentry;
	if (!n->size)
		return NULL;
	buf = kmalloc(n->size + 1, GFP_KERNEL);
	if (!buf)
		return ERR_PTR(-ENOMEM);
	err = kfs_read_all(n, sbi, buf, n->size);
	if (err) {
		kfree(buf);
		return ERR_PTR(err);
	}
	buf[n->size] = 0;
	set_delayed_call(done, kfs_free_link, buf);
	return buf;
}

static ssize_t kfs_read_iter(struct kiocb *iocb, struct iov_iter *to)
{
	struct inode *inode = file_inode(iocb->ki_filp);
	struct kfs_node *n = inode->i_private;
	struct kfs_sb_info *sbi = KFS_SBI(inode->i_sb);
	loff_t pos = iocb->ki_pos;
	size_t left = iov_iter_count(to);
	ssize_t done = 0;
	size_t bufsz;
	u8 *buf;

	if (!left)
		return 0;
	bufsz = min_t(size_t, left, KFS_CHUNK);
	buf = kmalloc(bufsz, GFP_KERNEL);
	if (!buf)
		return -ENOMEM;

	mutex_lock(&n->lock);
	if (pos < 0 || (u64)pos >= n->size)
		goto out;
	if ((u64)left > n->size - (u64)pos)
		left = n->size - (u64)pos;

	while (left) {
		struct kfs_extent *e = NULL, *it;
		size_t chunk, copied;
		loff_t dpos;
		ssize_t r;

		list_for_each_entry(it, &n->extents, list) {
			if ((u64)pos >= it->foff && (u64)pos < it->foff + it->len) {
				e = it;
				break;
			}
		}
		if (e) {
			u64 within = (u64)pos - e->foff;
			chunk = min_t(size_t, left, KFS_CHUNK);
			chunk = min_t(u64, chunk, e->len - within);
			dpos = e->doff + within;
			r = kfs_read_backing(sbi, buf, chunk, dpos);
			if (r <= 0) {
				pr_err("kfs: read failed ino=%llu pos=%lld doff=%lld len=%zu ret=%zd\n",
				       n->ino, (long long)pos, (long long)dpos,
				       chunk, r);
				break;
			}
			copied = copy_to_iter(buf, r, to);
			done += copied;
			pos += copied;
			left -= copied;
			if (copied < (size_t)r)
				break;
		} else {
			u64 next = n->size;
			list_for_each_entry(it, &n->extents, list) {
				if (it->foff > (u64)pos && it->foff < next)
					next = it->foff;
			}
			chunk = min_t(u64, left, next - (u64)pos);
			copied = iov_iter_zero(chunk, to);
			done += copied;
			pos += copied;
			left -= copied;
			if (copied < chunk)
				break;
		}
	}
out:
	mutex_unlock(&n->lock);
	kfree(buf);
	if (done) {
		iocb->ki_pos += done;
		return done;
	}
	if (pos >= 0 && (u64)pos >= n->size)
		return 0;
	pr_err("kfs: short read ino=%llu pos=%lld size=%llu done=%zd left=%zu iter=%zu\n",
	       n->ino, (long long)pos, (unsigned long long)n->size, done, left,
	       iov_iter_count(to));
	return -EIO;
}

static ssize_t kfs_write_iter(struct kiocb *iocb, struct iov_iter *from)
{
	struct inode *inode = file_inode(iocb->ki_filp);
	struct kfs_node *n = inode->i_private;
	struct kfs_sb_info *sbi = KFS_SBI(inode->i_sb);
	ssize_t ret = generic_write_checks(iocb, from);
	loff_t pos = iocb->ki_pos;
	loff_t start = pos;
	size_t left;
	ssize_t done = 0;
	size_t bufsz;
	u8 *buf;
	int err = 0;

	if (ret <= 0)
		return ret;
	left = iov_iter_count(from);
	if (!left)
		return 0;
	bufsz = min_t(size_t, left, KFS_CHUNK);
	buf = kmalloc(bufsz, GFP_KERNEL);
	if (!buf)
		return -ENOMEM;

	mutex_lock(&n->lock);
	while (left) {
		size_t chunk = min_t(size_t, left, KFS_CHUNK);
		size_t got = copy_from_iter(buf, chunk, from);
		u64 doff;

		if (!got)
			break;
		err = kfs_append_write(sbi, n->ino, (u64)pos, buf, got, &doff);
		if (err)
			break;
		err = kfs_extent_replace(n, (u64)pos, doff, got);
		if (err)
			break;
		if ((u64)pos + got > n->size)
			n->size = (u64)pos + got;
		pos += got;
		done += got;
		left -= got;
	}
	if ((u64)pos > n->size)
		n->size = (u64)pos;
	i_size_write(inode, n->size);
	mutex_unlock(&n->lock);
	kfree(buf);
	if (read_pagecache && pos > start)
		invalidate_mapping_pages(inode->i_mapping, start >> PAGE_SHIFT,
					 (pos - 1) >> PAGE_SHIFT);

	if (done) {
		iocb->ki_pos += done;
		return done;
	}
	return err ? err : -EIO;
}

/* ---------------- directory iteration ---------------- */

static int kfs_dir_iterate(struct file *file, struct dir_context *ctx)
{
	struct inode *inode = file_inode(file);
	struct kfs_node *n = inode->i_private;
	struct kfs_sb_info *sbi = KFS_SBI(inode->i_sb);
	struct kfs_child *c;
	loff_t i = 2;

	if (!dir_emit_dots(file, ctx))
		return 0;
	mutex_lock(&n->lock);
	list_for_each_entry(c, &n->children, list) {
		if (i >= ctx->pos) {
			if (!dir_emit(ctx, c->name, strlen(c->name), c->ino,
				      kfs_dtype(sbi, c->ino)))
				break;
			ctx->pos = i + 1;
		}
		i++;
	}
	mutex_unlock(&n->lock);
	return 0;
}

static const struct inode_operations kfs_dir_inode_operations = {
	.lookup = kfs_lookup,
	.create = kfs_create,
	.mkdir = kfs_mkdir,
	.unlink = kfs_unlink,
	.rmdir = kfs_rmdir,
	.rename = kfs_rename,
	.setattr = kfs_setattr,
	.link = kfs_link,
	.symlink = kfs_symlink,
};

static const struct inode_operations kfs_file_inode_operations = {
	.setattr = kfs_setattr,
};

static const struct inode_operations kfs_symlink_inode_operations = {
	.get_link = kfs_get_link,
};

static const struct file_operations kfs_file_operations = {
	.read_iter = kfs_read_iter,
	.write_iter = kfs_write_iter,
	.llseek = generic_file_llseek,
	.fsync = kfs_fsync,
	.mmap = generic_file_mmap,
};

/* Same FS, but buffered I/O goes through the page cache (mmap-coherent). */
static const struct file_operations kfs_file_operations_pc = {
	.read_iter = generic_file_read_iter,
	.write_iter = generic_file_write_iter,
	.llseek = generic_file_llseek,
	.fsync = kfs_fsync,
	.mmap = generic_file_mmap,
};

/* Cached reads, custom writes. The write path invalidates written folios. */
static const struct file_operations kfs_file_operations_rc = {
	.read_iter = generic_file_read_iter,
	.write_iter = kfs_write_iter,
	.llseek = generic_file_llseek,
	.fsync = kfs_fsync,
	.mmap = generic_file_mmap,
};

static const struct file_operations kfs_dir_operations = {
	.iterate_shared = kfs_dir_iterate,
	.llseek = generic_file_llseek,
};

/* ---------------- mount and superblock ---------------- */

static void kfs_put_super(struct super_block *sb)
{
	struct kfs_sb_info *sbi = KFS_SBI(sb);
	struct kfs_node *n;
	struct hlist_node *tmp;
	struct kfs_child *c, *ct;
	struct kfs_extent *e, *et;
	unsigned long flags;
	int b;

	if (log_mode == 1 && sbi->wbuf) {
		mutex_lock(&sbi->wbuf_lock);
		kfs_flush_locked(sbi);
		mutex_unlock(&sbi->wbuf_lock);
	}
	pr_info("kfs: stats mode=%d buf_kb=%u atomics=%lld wait_ns=%lld hold_ns=%lld kw_calls=%lld kw_ns=%lld kw_bytes=%lld flush_calls=%lld flush_ns=%lld\n",
		log_mode, buf_kb, atomic64_read(&sbi->st_atomics),
		atomic64_read(&sbi->st_wait_ns),
		atomic64_read(&sbi->st_hold_ns), atomic64_read(&sbi->st_kw_calls),
		atomic64_read(&sbi->st_kw_ns), atomic64_read(&sbi->st_kw_bytes),
		atomic64_read(&sbi->st_flush_calls),
		atomic64_read(&sbi->st_flush_ns));
	kvfree(sbi->wbuf);

	kfs_dump_ops(sbi, "umount");
	pr_info("kfs: index nodes=%lld node_bytes=%lld children=%lld child_bytes=%lld name_bytes=%lld extents=%lld extent_bytes=%lld approx_bytes=%lld\n",
		atomic64_read(&sbi->n_nodes),
		atomic64_read(&sbi->n_nodes) * (long long)sizeof(struct kfs_node),
		atomic64_read(&sbi->n_children),
		atomic64_read(&sbi->n_children) * (long long)sizeof(struct kfs_child),
		atomic64_read(&sbi->n_names),
		atomic64_read(&sbi->n_extents),
		atomic64_read(&sbi->n_extents) * (long long)sizeof(struct kfs_extent),
		atomic64_read(&sbi->n_nodes) * (long long)sizeof(struct kfs_node) +
		atomic64_read(&sbi->n_children) * (long long)sizeof(struct kfs_child) +
		atomic64_read(&sbi->n_names) +
		atomic64_read(&sbi->n_extents) * (long long)sizeof(struct kfs_extent));

	if (sbi->backing)
		filp_close(sbi->backing, NULL);
	spin_lock_irqsave(&sbi->nodes_lock, flags);
	hash_for_each_safe(sbi->nodes, b, tmp, n, hash) {
		hash_del(&n->hash);
		list_for_each_entry_safe(c, ct, &n->children, list) {
			list_del(&c->list);
			kfree(c);
		}
		list_for_each_entry_safe(e, et, &n->extents, list) {
			list_del(&e->list);
			kfree(e);
		}
		mutex_destroy(&n->lock);
		kfree(n);
	}
	spin_unlock_irqrestore(&sbi->nodes_lock, flags);
	kfs_stats_sbi = NULL;
	kfree(sbi);
	sb->s_fs_info = NULL;
}

static const struct super_operations kfs_super_operations = {
	.statfs = simple_statfs,
	.put_super = kfs_put_super,
};

static int kfs_fill_super(struct super_block *sb, struct fs_context *fc)
{
	struct kfs_sb_info *sbi;
	struct kfs_disk_super ds;
	struct inode *root;
	u64 size;
	loff_t pos = 0;
	bool fresh = false;
	int err;

	sbi = kzalloc(sizeof(*sbi), GFP_KERNEL);
	if (!sbi)
		return -ENOMEM;
	mutex_init(&sbi->log_lock);
	mutex_init(&sbi->wbuf_lock);
	spin_lock_init(&sbi->nodes_lock);
	hash_init(sbi->nodes);
	atomic64_set(&sbi->next_ino, 1);
	sb->s_fs_info = sbi;
	kfs_stats_sbi = sbi;

	pr_info("kfs: mount source=%s\n", fc->source ? fc->source : "(null)");
	if (!fc->source) {
		err = -EINVAL;
		goto err_sbi;
	}
	sbi->backing = filp_open(fc->source, O_RDWR | O_CREAT | O_LARGEFILE, 0600);
	if (IS_ERR(sbi->backing)) {
		err = PTR_ERR(sbi->backing);
		sbi->backing = NULL;
		pr_err("kfs: cannot open backing file: %d\n", err);
		goto err_sbi;
	}

	size = i_size_read(file_inode(sbi->backing));
	if (size >= sizeof(ds)) {
		pos = 0;
		if (kernel_read(sbi->backing, &ds, sizeof(ds), &pos) !=
		    sizeof(ds)) {
			err = -EIO;
			goto err_file;
		}
	} else {
		memset(&ds, 0, sizeof(ds));
	}

	if (le32_to_cpu(ds.magic) != KFS_MAGIC ||
	    le32_to_cpu(ds.version) != KFS_VERSION) {
		/* A fresh store may be a preallocated (sparse) image whose
		 * header is all zeroes. Anything else is a corrupt store. */
		bool zero = true;
		const u8 *b = (const u8 *)&ds;
		int i;

		for (i = 0; i < (int)sizeof(ds); i++) {
			if (b[i]) {
				zero = false;
				break;
			}
		}
		if (!zero) {
			err = -EINVAL;
			goto err_file;
		}
		ds.magic = cpu_to_le32(KFS_MAGIC);
		ds.version = cpu_to_le32(KFS_VERSION);
		ds.root_ino = cpu_to_le64(1);
		err = kfs_write_at(sbi, 0, &ds, sizeof(ds));
		if (err)
			goto err_file;
		sbi->tail = sizeof(ds);
		kfs_node_create(sbi, 1, S_IFDIR | 0755);
		fresh = true;
	} else {
		u64 valid = sizeof(ds);

		err = kfs_replay(sbi, sizeof(ds), size, &valid);
		if (err)
			goto err_file;
		sbi->tail = ALIGN(valid, KFS_ALIGN);
		if (!kfs_node_find(sbi, le64_to_cpu(ds.root_ino))) {
			err = -EIO;
			goto err_file;
		}
	}

	sb->s_maxbytes = MAX_LFS_FILESIZE;
	sb->s_blocksize = PAGE_SIZE;
	sb->s_blocksize_bits = PAGE_SHIFT;
	sb->s_magic = KFS_MAGIC;
	sb->s_op = &kfs_super_operations;
	sb->s_time_gran = 1;
	sb->s_flags |= SB_NOATIME | SB_NOSUID | SB_NODEV;

	if (log_mode == 1) {
		sbi->wbuf_cap = (size_t)buf_kb * 1024;
		if (sbi->wbuf_cap < 4096)
			sbi->wbuf_cap = 4096;
		sbi->wbuf = kvmalloc(sbi->wbuf_cap, GFP_KERNEL);
		if (!sbi->wbuf) {
			err = -ENOMEM;
			goto err_file;
		}
		sbi->wbuf_off = sbi->tail;
	}
	atomic64_set(&sbi->tail_atomic, sbi->tail);
	/*
	 * Log the root only after the write buffer exists and wbuf_off points
	 * at the real tail. Logging it earlier wrote the root record at
	 * offset 0 on a fresh store and clobbered the superblock header.
	 */
	if (fresh) {
		err = kfs_log(sbi, KFS_REC_MKDIR, 1, 0, 0, 0, 0,
			      S_IFDIR | 0755, "", 0, NULL, 0);
		if (err)
			goto err_file;
	}

	root = kfs_iget(sb, 1);
	if (IS_ERR(root)) {
		err = PTR_ERR(root);
		goto err_file;
	}
	sb->s_root = d_make_root(root);
	if (!sb->s_root) {
		err = -ENOMEM;
		goto err_file;
	}
	pr_info("kfs: mounted, tail=%llu\n", sbi->tail);
	return 0;

err_file:
	pr_err("kfs: mount failed: %d\n", err);
	filp_close(sbi->backing, NULL);
	sbi->backing = NULL;
err_sbi:
	kfs_stats_sbi = NULL;
	kfree(sbi);
	sb->s_fs_info = NULL;
	return err;
}

static int kfs_get_tree(struct fs_context *fc)
{
	return get_tree_nodev(fc, kfs_fill_super);
}

static const struct fs_context_operations kfs_context_ops = {
	.get_tree = kfs_get_tree,
};

static int kfs_init_fs_context(struct fs_context *fc)
{
	fc->ops = &kfs_context_ops;
	return 0;
}

static struct file_system_type kfs_fs_type = {
	.owner = THIS_MODULE,
	.name = KFS_NAME,
	.init_fs_context = kfs_init_fs_context,
	.kill_sb = kill_anon_super,
};

static int __init kfs_init(void)
{
	int ret = register_filesystem(&kfs_fs_type);

	pr_info("kfs: register_filesystem=%d\n", ret);
	return ret;
}

static void __exit kfs_exit(void)
{
	unregister_filesystem(&kfs_fs_type);
}

module_init(kfs_init);
module_exit(kfs_exit);

MODULE_LICENSE("GPL");
MODULE_DESCRIPTION("Minimal disk-backed filesystem for CI-OS research");
MODULE_AUTHOR("ci-os research");
