// SPDX-License-Identifier: GPL-2.0
// Same-conditions extent benchmark: C reference vs freestanding Rust.
// The algorithm mirrors ExtentMap (sorted non-overlapping array, split/trim
// on replace, merge of contiguous neighbours) with a fixed capacity so no
// allocation is involved. Timing is ktime; L2 misses are not available here.
#include <linux/init.h>
#include <linux/kernel.h>
#include <linux/ktime.h>
#include <linux/module.h>
#include <linux/slab.h>
#include <linux/string.h>
#include <linux/types.h>

#define CAP 4096
#define OP_N 20000
#define SPAN (1U << 20)

struct cext {
	u64 foff, doff, len;
};

struct cmap {
	struct cext v[CAP];
	size_t len;
	u64 errors;
};

static struct cmap cm;

struct bench_op {
	u32 kind;
	u64 foff, doff, len;
};

extern u64 rust_bench(const struct bench_op *ops, size_t n, u64 mask);

static int bench_mask = 15;
module_param(bench_mask, int, 0444);
MODULE_PARM_DESC(bench_mask, "Rust phase mask: 1 insert, 2 truncate, 4 lookup, 8 hash");

static void c_shift_right(struct cmap *m, size_t from, size_t to, size_t count)
{
	size_t i = count;

	while (i > 0) {
		volatile struct cext *d = &m->v[to + i - 1];
		const volatile struct cext *s = &m->v[from + i - 1];

		i--;
		*d = *s;
	}
}

static void c_shift_left(struct cmap *m, size_t from, size_t to, size_t count)
{
	size_t i;

	for (i = 0; i < count; i++) {
		volatile struct cext *d = &m->v[to + i];
		const volatile struct cext *s = &m->v[from + i];

		*d = *s;
	}
}

static void c_reset(struct cmap *m)
{
	m->len = 0;
	m->errors = 0;
}

static int c_insert(struct cmap *m, u64 foff, u64 doff, u64 len)
{
	u64 end = foff + len;
	bool split = false;
	size_t i;

	if (!len)
		return 0;
	for (i = 0; i < m->len; i++) {
		if (m->v[i].foff < foff && m->v[i].foff + m->v[i].len > end) {
			split = true;
			break;
		}
	}
	if (m->len + 1 + split > CAP)
		return -ENOMEM;

	i = 0;
	while (i < m->len) {
		struct cext e = m->v[i];
		u64 eend = e.foff + e.len;

		if (eend <= foff || e.foff >= end) {
			i++;
		} else if (e.foff < foff && eend > end) {
			m->v[i].len = foff - e.foff;
			c_shift_right(m, i + 1, i + 2, m->len - i - 1);
			m->v[i + 1] = (struct cext){ end,
				e.doff + (end - e.foff), eend - end };
			m->len++;
			i += 2;
		} else if (e.foff < foff) {
			m->v[i].len = foff - e.foff;
			i++;
		} else if (eend > end) {
			m->v[i] = (struct cext){ end, e.doff + (end - e.foff),
				eend - end };
			i++;
		} else {
			c_shift_left(m, i + 1, i, m->len - i - 1);
			m->len--;
		}
	}

	{
		size_t at = 0;

		while (at < m->len && m->v[at].foff < foff)
			at++;
		c_shift_right(m, at, at + 1, m->len - at);
		m->v[at] = (struct cext){ foff, doff, len };
		m->len++;
		if (at > 0 &&
		    m->v[at - 1].foff + m->v[at - 1].len == m->v[at].foff &&
		    m->v[at - 1].doff + m->v[at - 1].len == m->v[at].doff) {
			m->v[at - 1].len += m->v[at].len;
			c_shift_left(m, at + 1, at, m->len - at - 1);
			m->len--;
			at--;
		}
		if (at + 1 < m->len &&
		    m->v[at].foff + m->v[at].len == m->v[at + 1].foff &&
		    m->v[at].doff + m->v[at].len == m->v[at + 1].doff) {
			m->v[at].len += m->v[at + 1].len;
			c_shift_left(m, at + 2, at + 1, m->len - at - 2);
			m->len--;
		}
	}
	return 0;
}

static void c_truncate(struct cmap *m, u64 size)
{
	size_t keep = 0;

	while (keep < m->len && m->v[keep].foff < size)
		keep++;
	m->len = keep;
	if (m->len) {
		struct cext *e = &m->v[m->len - 1];

		if (e->foff + e->len > size) {
			e->len = size - e->foff;
			if (!e->len)
				m->len--;
		}
	}
}

static bool c_lookup(const struct cmap *m, u64 off, u64 *d, u64 *avail)
{
	size_t lo = 0, hi = m->len;
	const struct cext *e;

	while (lo < hi) {
		size_t mid = (lo + hi) / 2;

		if (m->v[mid].foff <= off)
			lo = mid + 1;
		else
			hi = mid;
	}
	if (!lo)
		return false;
	e = &m->v[lo - 1];
	if (off < e->foff + e->len) {
		*d = e->doff + (off - e->foff);
		*avail = e->foff + e->len - off;
		return true;
	}
	return false;
}

static u64 c_hash(const struct cmap *m, u64 h)
{
	size_t i;

	h = h * 31 + m->len;
	for (i = 0; i < m->len; i++) {
		h = h * 31 + m->v[i].foff;
		h = h * 31 + m->v[i].doff;
		h = h * 31 + m->v[i].len;
	}
	return h;
}

static u64 c_run(const struct bench_op *ops, size_t n)
{
	u64 h = 0;
	size_t i;

	c_reset(&cm);
	for (i = 0; i < n; i++) {
		switch (ops[i].kind & 3) {
		case 0:
			if (c_insert(&cm, ops[i].foff, ops[i].doff, ops[i].len))
				cm.errors++;
			break;
		case 1:
			c_truncate(&cm, ops[i].foff);
			break;
		case 2: {
			u64 d = 0, a = 0;

			h = h * 31;
			h += c_lookup(&cm, ops[i].foff, &d, &a) ?
				(d * 3 ^ a) : 0xdead;
			break;
		}
		default:
			break;
		}
	}
	h = h * 31 + cm.errors;
	return c_hash(&cm, h);
}

static u64 next_seed(u64 *s)
{
	*s = *s * 6364136223846793005ULL + 1442695040888963407ULL;
	return *s >> 33;
}

static int __init eb_init(void)
{
	struct bench_op *ops;
	u64 seed = 0x123456789abcdefULL;
	u64 c_ns[2], r_ns[2], hc[2], hr[2];
	int i, round;

	ops = kmalloc_array(OP_N, sizeof(*ops), GFP_KERNEL);
	if (!ops)
		return -ENOMEM;
	for (i = 0; i < OP_N; i++) {
		ops[i].kind = (u32)(next_seed(&seed) & 3);
		ops[i].foff = next_seed(&seed) % SPAN;
		ops[i].doff = next_seed(&seed) % (1U << 20);
		ops[i].len = 1 + next_seed(&seed) % 4096;
	}

	if (bench_mask != 15) {
		u64 t0, t1, hr;

		pr_info("kfs_ext_bench: masked rust mask=%d\n", bench_mask);
		t0 = ktime_get_ns();
		hr = rust_bench(ops, OP_N, (u64)bench_mask);
		t1 = ktime_get_ns();
		pr_info("kfs_ext_bench: masked rust_ns=%llu hash=%llx\n",
			t1 - t0, hr);
		kfree(ops);
		return 0;
	}

	for (round = 0; round < 2; round++) {
		u64 t0, t1;

		pr_info("kfs_ext_bench: round %d c\n", round);
		t0 = ktime_get_ns();
		hc[round] = c_run(ops, OP_N);
		t1 = ktime_get_ns();
		c_ns[round] = t1 - t0;

		pr_info("kfs_ext_bench: round %d rust\n", round);
		t0 = ktime_get_ns();
		hr[round] = rust_bench(ops, OP_N, 15);
		t1 = ktime_get_ns();
		r_ns[round] = t1 - t0;
	}

	pr_info("kfs_ext_bench: c_ns=%llu,%llu rust_ns=%llu,%llu\n",
		c_ns[0], c_ns[1], r_ns[0], r_ns[1]);
	pr_info("kfs_ext_bench: c_hash=%llx,%llx rust_hash=%llx,%llx\n",
		hc[0], hc[1], hr[0], hr[1]);
	pr_info("kfs_ext_bench: extents=%zu errors=%llu\n", cm.len, cm.errors);
	kfree(ops);

	if (hc[0] != hr[0] || hc[1] != hr[1]) {
		pr_err("kfs_ext_bench: MISMATCH\n");
		return -EINVAL;
	}
	pr_info("kfs_ext_bench: MATCH\n");
	return 0;
}

static void __exit eb_exit(void)
{
}

module_init(eb_init);
module_exit(eb_exit);
MODULE_LICENSE("GPL");
MODULE_DESCRIPTION("extent benchmark: C vs freestanding Rust");
