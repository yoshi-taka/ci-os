/*
 * bench_layout: compare metadata-index layouts for a filesystem namespace.
 *
 * Fixed working set: N keys, Q random successful lookups. Each variant stores
 * the same logical entry (64-bit hash, 32-bit value) with different layouts:
 *
 *   aos32      array of 32-byte entries, linear probing
 *   aos64      array of 64-byte entries (full inode-ish record), linear probing
 *   soa        separate hash[] and value[] arrays
 *   hotcold    16-byte hot array + 32-byte cold array (cold not touched)
 *   packed16   16-byte entries
 *   packed8     8-byte entries (32-bit fingerprint + value) -- floor
 *   swiss      control bytes + 8-byte hash + value, 16-way SIMD-style groups
 *   dirlocal   1024 directory-local shards of 2048 slots x 16-byte entries
 *
 * Build:  cc -O2 -o bench_layout bench_layout.c
 * Usage:  ./bench_layout <variant>
 * Output: one CSV line per variant.
 */
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define N (1u << 20)
#define CAP (1u << 21)
#define MASK (CAP - 1)
#define Q (1u << 22)
#define SHARDS 1024u
#define SH_SLOTS 2048u
#define SH_MASK (SH_SLOTS - 1)

static uint64_t keys[N];
static uint32_t qidx[Q];
static uint32_t g_misses;
static uint64_t rng_state = 88172645463325252ull;

static uint64_t xrand(void)
{
	rng_state ^= rng_state << 13;
	rng_state ^= rng_state >> 7;
	rng_state ^= rng_state << 17;
	return rng_state;
}

static inline uint64_t mix64(uint64_t x)
{
	x += 0x9e3779b97f4a7c15ull;
	x = (x ^ (x >> 30)) * 0xbf58476d1ce4e5b9ull;
	x = (x ^ (x >> 27)) * 0x94d049bb133111ebull;
	return x ^ (x >> 31);
}

static inline uint64_t hash_key(uint64_t k)
{
	uint64_t h = mix64(k);
	return h ? h : 1; /* 0 is the empty-slot sentinel */
}

static uint64_t now_ns(void)
{
	struct timespec ts;
	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (uint64_t)ts.tv_sec * 1000000000ull + (uint64_t)ts.tv_nsec;
}

static void report(const char *name, double bytes_per_entry, uint32_t sink,
		   uint64_t t0)
{
	uint64_t dt = now_ns() - t0;
	printf("%s,bytes_per_entry=%.1f,queries=%u,ns_per_lookup=%.2f,"
	       "checksum=%u\n",
	       name, bytes_per_entry, Q, (double)dt / (double)Q, sink);
}

/* ---------------- AoS 32B ---------------- */
struct e32 {
	uint64_t h;
	uint32_t v;
	uint32_t name;
	uint32_t ver;
	uint8_t type;
	uint8_t pad[3];
	uint32_t extra;
};

static void run_aos32(void)
{
	struct e32 *t = calloc(CAP, sizeof(*t));
	uint32_t i, q, sink = 0;
	uint64_t t0;

	for (i = 0; i < N; i++) {
		uint64_t h = hash_key(keys[i]);
		uint32_t j = (uint32_t)h & MASK;
		while (t[j].h)
			j = (j + 1) & MASK;
		t[j].h = h;
		t[j].v = i;
		t[j].name = i * 4;
		t[j].ver = i;
		t[j].type = 1;
	}
	t0 = now_ns();
	for (q = 0; q < Q; q++) {
		uint64_t h = hash_key(keys[qidx[q]]);
		uint32_t j = (uint32_t)h & MASK;
		while (t[j].h != h)
			j = (j + 1) & MASK;
		sink += t[j].v;
	}
	report("aos32", (double)sizeof(*t) * CAP / N, sink, t0);
	free(t);
}

/* ---------------- AoS 64B ---------------- */
struct e64 {
	struct e32 a;
	uint64_t size;
	uint64_t mtime;
	uint64_t ctime;
	uint64_t btime;
};

static void run_aos64(void)
{
	struct e64 *t = calloc(CAP, sizeof(*t));
	uint32_t i, q, sink = 0;
	uint64_t t0;

	for (i = 0; i < N; i++) {
		uint64_t h = hash_key(keys[i]);
		uint32_t j = (uint32_t)h & MASK;
		while (t[j].a.h)
			j = (j + 1) & MASK;
		t[j].a.h = h;
		t[j].a.v = i;
		t[j].size = i * 16;
		t[j].mtime = i;
	}
	t0 = now_ns();
	for (q = 0; q < Q; q++) {
		uint64_t h = hash_key(keys[qidx[q]]);
		uint32_t j = (uint32_t)h & MASK;
		while (t[j].a.h != h)
			j = (j + 1) & MASK;
		sink += t[j].a.v;
	}
	report("aos64", (double)sizeof(*t) * CAP / N, sink, t0);
	free(t);
}

/* ---------------- SoA ---------------- */
static void run_soa(void)
{
	uint64_t *hs = calloc(CAP, sizeof(*hs));
	uint32_t *vs = calloc(CAP, sizeof(*vs));
	uint32_t i, q, sink = 0;
	uint64_t t0;

	for (i = 0; i < N; i++) {
		uint64_t h = hash_key(keys[i]);
		uint32_t j = (uint32_t)h & MASK;
		while (hs[j])
			j = (j + 1) & MASK;
		hs[j] = h;
		vs[j] = i;
	}
	t0 = now_ns();
	for (q = 0; q < Q; q++) {
		uint64_t h = hash_key(keys[qidx[q]]);
		uint32_t j = (uint32_t)h & MASK;
		while (hs[j] != h)
			j = (j + 1) & MASK;
		sink += vs[j];
	}
	report("soa", (double)(CAP * (sizeof(*hs) + sizeof(*vs))) / N, sink, t0);
	free(hs);
	free(vs);
}

/* ---------------- hot/cold ---------------- */
struct hot16 {
	uint64_t h;
	uint32_t v;
	uint8_t type;
	uint8_t pad[3];
};

struct cold32 {
	uint32_t name;
	uint32_t ver;
	uint64_t size;
	uint64_t mtime;
	uint64_t extra;
};

static void run_hotcold(void)
{
	struct hot16 *hot = calloc(CAP, sizeof(*hot));
	struct cold32 *cold = calloc(CAP, sizeof(*cold));
	uint32_t i, q, sink = 0;
	uint64_t t0;

	for (i = 0; i < N; i++) {
		uint64_t h = hash_key(keys[i]);
		uint32_t j = (uint32_t)h & MASK;
		while (hot[j].h)
			j = (j + 1) & MASK;
		hot[j].h = h;
		hot[j].v = i;
		cold[j].name = i;
		cold[j].size = i * 8;
	}
	t0 = now_ns();
	for (q = 0; q < Q; q++) {
		uint64_t h = hash_key(keys[qidx[q]]);
		uint32_t j = (uint32_t)h & MASK;
		while (hot[j].h != h)
			j = (j + 1) & MASK;
		sink += hot[j].v;
	}
	report("hotcold", (double)sizeof(*hot) * CAP / N, sink, t0);
	free(hot);
	free(cold);
}

/* ---------------- packed 16B ---------------- */
static void run_packed16(void)
{
	struct hot16 *t = calloc(CAP, sizeof(*t));
	uint32_t i, q, sink = 0;
	uint64_t t0;

	for (i = 0; i < N; i++) {
		uint64_t h = hash_key(keys[i]);
		uint32_t j = (uint32_t)h & MASK;
		while (t[j].h)
			j = (j + 1) & MASK;
		t[j].h = h;
		t[j].v = i;
	}
	t0 = now_ns();
	for (q = 0; q < Q; q++) {
		uint64_t h = hash_key(keys[qidx[q]]);
		uint32_t j = (uint32_t)h & MASK;
		while (t[j].h != h)
			j = (j + 1) & MASK;
		sink += t[j].v;
	}
	report("packed16", (double)sizeof(*t) * CAP / N, sink, t0);
	free(t);
}

/* ---------------- packed 8B (floor) ---------------- */
struct e8 {
	uint32_t fp;
	uint32_t v;
};

static void run_packed8(void)
{
	struct e8 *t = calloc(CAP, sizeof(*t));
	uint32_t i, q, sink = 0;
	uint64_t t0;

	for (i = 0; i < N; i++) {
		uint64_t h = hash_key(keys[i]);
		uint32_t j = (uint32_t)h & MASK;
		while (t[j].fp)
			j = (j + 1) & MASK;
		t[j].fp = (uint32_t)(h >> 32) | 1;
		t[j].v = i;
	}
	t0 = now_ns();
	for (q = 0; q < Q; q++) {
		uint64_t h = hash_key(keys[qidx[q]]);
		uint32_t fp = (uint32_t)(h >> 32) | 1;
		uint32_t j = (uint32_t)h & MASK;
		while (t[j].fp != fp)
			j = (j + 1) & MASK;
		sink += t[j].v;
	}
	report("packed8", (double)sizeof(*t) * CAP / N, sink, t0);
	free(t);
}

/* ---------------- SwissTable-style ---------------- */
static inline uint64_t match_byte(uint64_t w, uint8_t b)
{
	uint64_t x = w ^ (0x0101010101010101ull * b);
	return (x - 0x0101010101010101ull) & ~x & 0x8080808080808080ull;
}

static void run_swiss(void)
{
	uint8_t *ctrl = calloc(CAP, 1);
	uint64_t *hs = calloc(CAP, sizeof(*hs));
	uint32_t *vs = calloc(CAP, sizeof(*vs));
	uint32_t i, q, sink = 0;
	uint64_t t0;

	memset(ctrl, 0x80, CAP);
	for (i = 0; i < N; i++) {
		uint64_t h = hash_key(keys[i]);
		uint8_t h2 = (uint8_t)(h >> 57);
		uint32_t j = ((uint32_t)h & MASK) & ~15u;
		uint32_t slot = 0;
		for (;;) {
			uint64_t w0, w1, e;
			memcpy(&w0, ctrl + j, 8);
			memcpy(&w1, ctrl + j + 8, 8);
			e = match_byte(w0, 0x80);
			if (e) {
				slot = j + ((uint32_t)__builtin_ctzll(e) >> 3);
				break;
			}
			e = match_byte(w1, 0x80);
			if (e) {
				slot = j + 8 + ((uint32_t)__builtin_ctzll(e) >> 3);
				break;
			}
			j = (j + 16) & MASK;
		}
		ctrl[slot] = h2;
		hs[slot] = h;
		vs[slot] = i;
	}
	t0 = now_ns();
	for (q = 0; q < Q; q++) {
		uint64_t h = hash_key(keys[qidx[q]]);
		uint8_t h2 = (uint8_t)(h >> 57);
		uint32_t j = ((uint32_t)h & MASK) & ~15u;
		for (;;) {
			uint64_t w0, w1, m;
			memcpy(&w0, ctrl + j, 8);
			memcpy(&w1, ctrl + j + 8, 8);
			m = match_byte(w0, h2);
			while (m) {
				int k = __builtin_ctzll(m) >> 3;
				if (hs[j + (uint32_t)k] == h) {
					sink += vs[j + (uint32_t)k];
					goto next;
				}
				m &= m - 1;
			}
			m = match_byte(w1, h2);
			while (m) {
				int k = __builtin_ctzll(m) >> 3;
				if (hs[j + 8 + (uint32_t)k] == h) {
					sink += vs[j + 8 + (uint32_t)k];
					goto next;
				}
				m &= m - 1;
			}
			if (match_byte(w0, 0x80) || match_byte(w1, 0x80))
				break;
			j = (j + 16) & MASK;
		}
next:;
	}
	report("swiss", (double)(CAP * (1 + sizeof(*hs) + sizeof(*vs))) / N, sink,
	       t0);
	free(ctrl);
	free(hs);
	free(vs);
}

/* ---------------- directory-local shards ---------------- */
static void run_dirlocal(void)
{
	struct hot16 *t = calloc((size_t)SHARDS * SH_SLOTS, sizeof(*t));
	uint32_t i, q, sink = 0;
	uint64_t t0;

	for (i = 0; i < N; i++) {
		uint64_t h = hash_key(keys[i]);
		uint32_t shard = (uint32_t)h & (SHARDS - 1);
		uint32_t j = (uint32_t)(h >> 10) & SH_MASK;
		struct hot16 *b = t + (size_t)shard * SH_SLOTS;
		uint32_t p = 0;
		while (b[j].h && p++ < SH_SLOTS)
			j = (j + 1) & SH_MASK;
		if (p >= SH_SLOTS) {
			g_misses++;
			continue;
		}
		b[j].h = h;
		b[j].v = i;
	}
	t0 = now_ns();
	for (q = 0; q < Q; q++) {
		uint64_t h = hash_key(keys[qidx[q]]);
		uint32_t shard = (uint32_t)h & (SHARDS - 1);
		uint32_t j = (uint32_t)(h >> 10) & SH_MASK;
		struct hot16 *b = t + (size_t)shard * SH_SLOTS;
		uint32_t p = 0;
		while (b[j].h != h && p++ < SH_SLOTS)
			j = (j + 1) & SH_MASK;
		if (p >= SH_SLOTS) {
			g_misses++;
			continue;
		}
		sink += b[j].v;
	}
	fprintf(stderr, "dirlocal misses=%u\n", g_misses);
	{
		uint32_t s, k, maxocc = 0, filled = 0;
		for (s = 0; s < SHARDS; s++) {
			uint32_t c = 0;
			for (k = 0; k < SH_SLOTS; k++)
				if (t[(size_t)s * SH_SLOTS + k].h)
					c++;
			if (c > maxocc)
				maxocc = c;
			filled += c;
		}
		fprintf(stderr, "dirlocal filled=%u maxocc=%u\n", filled, maxocc);
	}
	report("dirlocal", (double)((size_t)SHARDS * SH_SLOTS * sizeof(*t)) / N,
	       sink, t0);
	free(t);
}

int main(int argc, char **argv)
{
	uint32_t i;
	const char *v;

	if (argc != 2) {
		fprintf(stderr,
			"usage: %s <aos32|aos64|soa|hotcold|packed16|packed8|swiss|dirlocal>\n",
			argv[0]);
		return 2;
	}
	for (i = 0; i < N; i++)
		keys[i] = mix64((uint64_t)i + 0x123456789abcdefull);
	for (i = 0; i < Q; i++)
		qidx[i] = (uint32_t)(xrand() % N);

	v = argv[1];
	if (!strcmp(v, "aos32"))
		run_aos32();
	else if (!strcmp(v, "aos64"))
		run_aos64();
	else if (!strcmp(v, "soa"))
		run_soa();
	else if (!strcmp(v, "hotcold"))
		run_hotcold();
	else if (!strcmp(v, "packed16"))
		run_packed16();
	else if (!strcmp(v, "packed8"))
		run_packed8();
	else if (!strcmp(v, "swiss"))
		run_swiss();
	else if (!strcmp(v, "dirlocal"))
		run_dirlocal();
	else {
		fprintf(stderr, "unknown variant: %s\n", v);
		return 2;
	}
	return 0;
}
