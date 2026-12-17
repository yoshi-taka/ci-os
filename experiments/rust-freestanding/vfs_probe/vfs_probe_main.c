// SPDX-License-Identifier: GPL-2.0
// Minimal VFS shim for the freestanding Rust data path.
//
// C owns the VFS objects (superblock, inode, dentry, file operations) and the
// kernel memory registry; Rust owns file data extents and blocks. Kernel
// memory is charged to the job's memory cgroup (GFP_KERNEL_ACCOUNT).
#include <linux/fs.h>
#include <linux/fs_context.h>
#include <linux/init.h>
#include <linux/kernel.h>
#include <linux/module.h>
#include <linux/pagemap.h>
#include <linux/slab.h>
#include <linux/statfs.h>
#include <linux/types.h>
#include <linux/uaccess.h>
#include <linux/uio.h>

extern bool rustfs_init(u64 mem_blocks);
extern void rustfs_exit(void);
extern void rustfs_stats(void);
extern u32 rustfs_new_file(void);
extern void rustfs_drop_file(u32 h);
extern ssize_t rustfs_read(u32 h, u8 *buf, size_t n, u64 pos);
extern ssize_t rustfs_write(u32 h, const u8 *buf, size_t n, u64 pos);

#define RUSTFS_NO_HANDLE ((u32)~0U)
#define RUSTFS_CHUNKS_MAX 4096

static const struct inode_operations rustfs_dir_inode_operations;
static const struct inode_operations rustfs_file_inode_operations;
static const struct file_operations rustfs_file_operations;
extern const struct file_operations simple_dir_operations;
static const struct super_operations rustfs_super_operations;

void *kfs_chunk_alloc(size_t bytes);
void kfs_chunk_free(void *p, size_t bytes);
u64 kfs_backing_len(void);
ssize_t kfs_backing_write(u64 off, const void *buf, size_t len);
ssize_t kfs_backing_read(u64 off, void *buf, size_t len);
void kfs_report(u64 reloads, u64 evictions, u64 writeback, u64 written, u64 read);

static struct file *rustfs_backing;

static int rustfs_mem_blocks = 64;
module_param(rustfs_mem_blocks, int, 0444);
MODULE_PARM_DESC(rustfs_mem_blocks, "resident data blocks in memory");

u64 kfs_backing_len(void)
{
	return rustfs_backing ? (u64)i_size_read(file_inode(rustfs_backing)) : 0;
}

ssize_t kfs_backing_write(u64 off, const void *buf, size_t len)
{
	loff_t pos = off;

	if (!rustfs_backing)
		return -EIO;
	return kernel_write(rustfs_backing, buf, len, &pos);
}

ssize_t kfs_backing_read(u64 off, void *buf, size_t len)
{
	loff_t pos = off;

	if (!rustfs_backing)
		return -EIO;
	return kernel_read(rustfs_backing, buf, len, &pos);
}

void kfs_report(u64 reloads, u64 evictions, u64 writeback, u64 written, u64 read)
{
	pr_info("rustfs: cache reloads=%llu evictions=%llu writeback=%llu written=%llu read=%llu\n",
		reloads, evictions, writeback, written, read);
}

static void *rustfs_chunks[RUSTFS_CHUNKS_MAX];
static int rustfs_nchunks;

void *kfs_chunk_alloc(size_t bytes)
{
	void *p = kmalloc(bytes, GFP_KERNEL_ACCOUNT);

	if (!p)
		return NULL;
	if (WARN_ON_ONCE(rustfs_nchunks >= RUSTFS_CHUNKS_MAX)) {
		kfree(p);
		return NULL;
	}
	rustfs_chunks[rustfs_nchunks++] = p;
	return p;
}

void kfs_chunk_free(void *p, size_t bytes)
{
	int i;

	(void)bytes;
	for (i = 0; i < rustfs_nchunks; i++) {
		if (rustfs_chunks[i] == p) {
			rustfs_chunks[i] = rustfs_chunks[--rustfs_nchunks];
			kfree(p);
			return;
		}
	}
	WARN_ON_ONCE(1);
}

static u32 inode_handle(const struct inode *inode)
{
	return (u32)(unsigned long)inode->i_private;
}

/* ---------------- file data path ---------------- */

static ssize_t rustfs_read_iter(struct kiocb *iocb, struct iov_iter *to)
{
	struct inode *inode = file_inode(iocb->ki_filp);
	u8 kbuf[512];
	ssize_t done = 0;
	size_t left = iov_iter_count(to);
	loff_t pos = iocb->ki_pos;
	loff_t size = i_size_read(inode);

	if (pos < 0 || pos >= size)
		return 0;
	if (left > (size_t)(size - pos))
		left = size - pos;
	while (left) {
		size_t chunk = min_t(size_t, left, sizeof(kbuf));
		ssize_t n = rustfs_read(inode_handle(inode), kbuf, chunk,
				       (u64)pos);
		size_t copied;

		if (n <= 0)
			break;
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

static ssize_t rustfs_write_iter(struct kiocb *iocb, struct iov_iter *from)
{
	struct inode *inode = file_inode(iocb->ki_filp);
	u8 kbuf[512];
	ssize_t ret = generic_write_checks(iocb, from);
	loff_t pos = iocb->ki_pos;
	ssize_t done = 0;
	size_t left;

	if (ret <= 0)
		return ret;
	left = iov_iter_count(from);
	while (left) {
		size_t chunk = min_t(size_t, left, sizeof(kbuf));
		size_t got = copy_from_iter(kbuf, chunk, from);
		ssize_t n;

		if (!got)
			break;
		n = rustfs_write(inode_handle(inode), kbuf, got, (u64)pos);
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
	if (pos > i_size_read(inode))
		i_size_write(inode, pos);
	iocb->ki_pos = pos;
	return done ? done : ret;
}

static const struct file_operations rustfs_file_operations = {
	.read_iter = rustfs_read_iter,
	.write_iter = rustfs_write_iter,
	.llseek = generic_file_llseek,
};

/* ---------------- directory ---------------- */

static int rustfs_create(struct mnt_idmap *idmap, struct inode *dir,
			 struct dentry *dentry, umode_t mode, bool excl)
{
	struct inode *inode = new_inode(dir->i_sb);
	u32 h;

	if (!inode)
		return -ENOMEM;
	h = rustfs_new_file();
	if (h == RUSTFS_NO_HANDLE) {
		iput(inode);
		return -ENOMEM;
	}
	inode->i_private = (void *)(unsigned long)h;
	inode->i_mode = mode;
	inode->i_op = &rustfs_file_inode_operations;
	inode->i_fop = &rustfs_file_operations;
	d_make_persistent(dentry, inode);
	return 0;
}

static struct dentry *rustfs_mkdir(struct mnt_idmap *idmap, struct inode *dir,
				  struct dentry *dentry, umode_t mode)
{
	struct inode *inode = new_inode(dir->i_sb);

	if (!inode)
		return ERR_PTR(-ENOMEM);
	inode->i_mode = S_IFDIR | mode;
	inode->i_op = &rustfs_dir_inode_operations;
	inode->i_fop = &simple_dir_operations;
	set_nlink(inode, 2);
	inc_nlink(dir);
	d_make_persistent(dentry, inode);
	return NULL;
}

static int rustfs_unlink(struct inode *dir, struct dentry *dentry)
{
	struct inode *inode = d_inode(dentry);

	if (inode) {
		rustfs_drop_file(inode_handle(inode));
		inode->i_private = NULL;
	}
	simple_unlink(dir, dentry);
	return 0;
}

static int rustfs_rmdir(struct inode *dir, struct dentry *dentry)
{
	return simple_rmdir(dir, dentry);
}

static struct dentry *rustfs_lookup(struct inode *dir, struct dentry *dentry,
				   unsigned int flags)
{
	if (dentry->d_name.len > 255)
		return ERR_PTR(-ENAMETOOLONG);
	return d_splice_alias(NULL, dentry);
}

static const struct inode_operations rustfs_dir_inode_operations = {
	.lookup = rustfs_lookup,
	.create = rustfs_create,
	.mkdir = rustfs_mkdir,
	.unlink = rustfs_unlink,
	.rmdir = rustfs_rmdir,
	.setattr = simple_setattr,
};

static const struct inode_operations rustfs_file_inode_operations = {
	.setattr = simple_setattr,
};

/* ---------------- mount ---------------- */

static void rustfs_put_super(struct super_block *sb)
{
	if (rustfs_backing) {
		filp_close(rustfs_backing, NULL);
		rustfs_backing = NULL;
	}
}

static const struct super_operations rustfs_super_operations = {
	.statfs = simple_statfs,
	.put_super = rustfs_put_super,
};

static int rustfs_fill_super(struct super_block *sb, struct fs_context *fc)
{
	struct inode *inode;
	int err;

	if (!fc->source)
		return -EINVAL;
	rustfs_backing = filp_open(fc->source, O_RDWR | O_CREAT | O_LARGEFILE, 0600);
	if (IS_ERR(rustfs_backing)) {
		err = PTR_ERR(rustfs_backing);
		rustfs_backing = NULL;
		return err;
	}
	inode = new_inode(sb);
	if (!inode) {
		rustfs_put_super(sb);
		return -ENOMEM;
	}
	inode->i_mode = S_IFDIR | 0755;
	inode->i_op = &rustfs_dir_inode_operations;
	inode->i_fop = &simple_dir_operations;
	set_nlink(inode, 2);
	sb->s_op = &rustfs_super_operations;
	sb->s_root = d_make_root(inode);
	if (!sb->s_root)
		return -ENOMEM;
	return 0;
}

static int rustfs_get_tree(struct fs_context *fc)
{
	return get_tree_nodev(fc, rustfs_fill_super);
}

static const struct fs_context_operations rustfs_context_ops = {
	.get_tree = rustfs_get_tree,
};

static int rustfs_init_fs_context(struct fs_context *fc)
{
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
	int ret;

	if (!rustfs_init((u64)rustfs_mem_blocks))
		return -ENOMEM;
	ret = register_filesystem(&rustfs_fs_type);
	if (ret) {
		rustfs_exit();
		return ret;
	}
	pr_info("rustfs: registered\n");
	return 0;
}

static void __exit rustfs_probe_exit(void)
{
	int i;

	unregister_filesystem(&rustfs_fs_type);
	rustfs_stats();
	rustfs_exit();
	for (i = 0; i < rustfs_nchunks; i++)
		kfree(rustfs_chunks[i]);
	rustfs_nchunks = 0;
	pr_info("rustfs: unregistered\n");
}

module_init(rustfs_probe_init);
module_exit(rustfs_probe_exit);
MODULE_LICENSE("GPL");
MODULE_DESCRIPTION("minimal VFS shim over a freestanding Rust data path");
