// SPDX-License-Identifier: GPL-2.0
// Minimal C connection layer: module registration and VFS trampolines only.
// All logic lives in rust_probe.rs, a no_std Rust object with no dependency
// on Rust for Linux.
#include <linux/fs.h>
#include <linux/init.h>
#include <linux/kernel.h>
#include <linux/miscdevice.h>
#include <linux/module.h>
#include <linux/types.h>
#include <linux/uaccess.h>

extern u32 rust_probe(u32 x);
extern bool rust_checked_div(u32 a, u32 b, u32 *out);
extern bool rust_try_push(u8 byte);
extern size_t rust_try_len(void);
extern ssize_t rust_read(u8 *buf, size_t n, s64 *pos);

static ssize_t probe_read(struct file *f, char __user *ubuf, size_t n,
			  loff_t *pos)
{
	u8 kbuf[64];
	ssize_t r = rust_read(kbuf, min_t(size_t, n, sizeof(kbuf)), pos);

	if (r <= 0)
		return r;
	if (copy_to_user(ubuf, kbuf, r))
		return -EFAULT;
	return r;
}

static const struct file_operations probe_fops = {
	.owner = THIS_MODULE,
	.read = probe_read,
};

static struct miscdevice probe_dev = {
	.minor = MISC_DYNAMIC_MINOR,
	.name = "rust_freestanding",
	.fops = &probe_fops,
	.mode = 0444,
};

static int __init probe_init(void)
{
	u32 v = rust_probe(41);
	u32 q = 0;
	bool ok = rust_checked_div(6, 3, &q);
	int err;

	if (v != 124 || !ok || q != 2) {
		pr_err("rust_freestanding: rust logic mismatch v=%u ok=%d q=%u\n",
		       v, ok, q);
		return -EINVAL;
	}
	while (rust_try_push('x'))
		;
	if (rust_try_len() != 64) {
		pr_err("rust_freestanding: fallible pool len=%zu\n",
		       rust_try_len());
		return -EINVAL;
	}
	err = misc_register(&probe_dev);
	if (err)
		return err;
	pr_info("rust_freestanding: loaded v=%u q=%u pool=%zu\n", v, q,
		rust_try_len());
	return 0;
}

static void __exit probe_exit(void)
{
	misc_deregister(&probe_dev);
	pr_info("rust_freestanding: unloaded\n");
}

module_init(probe_init);
module_exit(probe_exit);
MODULE_LICENSE("GPL");
MODULE_DESCRIPTION("freestanding no_std Rust kernel module probe");
