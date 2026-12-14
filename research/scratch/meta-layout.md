# Cache-conscious metadata index layouts

Research note for the CI-OS namespace index. Written 2026-12-15.

**Labels.** `[P]` = proven in the cited source (or a direct restatement of a
standard result). `[A]` = my own derivation or estimate under the stated
assumptions, not measured and not from a source. There are no `[M]`
measurements in this note.

**Assumptions used for all numbers.** 64-byte cache line unless stated
(otherwise 128 B on some Apple cores). One cache miss per distinct line
touched, cold data cache, no prefetching, no TLB effect unless the section
says otherwise. Hash functions behave as uniform random functions ("uniform
hashing"). `α = n/T` is the load factor. An entry is `s` bytes and slots are
contiguous, so a line holds `b = ⌊64/s⌋` slots. These are modelling
assumptions, not properties of any particular CPU.

---

## 0. Summary

For the CI-OS namespace index (`(parent_id, name_hash) → 24–32 B entry`,
append-only log, workspace generations, high parallelism):

1. **Do not run a 24 B-entry table at α = 0.9 with linear probing.** My
   analysis gives 5.5 probes and 3.25 cache lines per successful lookup at
   α = 0.9, versus 1.58 lines at α = 0.7. At 24 B per entry, two entries share
   a line, so probe count translates almost directly into misses.
2. **SwissTable-style separated control bytes are the best filter.** The
   control array is only `1/(s+1)` of the table (4% for a 24 B slot). At
   1 M entries that is ~1 MB, which stays in L2/L3 while the 24 MB slot array
   does not. A hit costs one slot line; the control line is usually warm.
   F14's in-chunk tags are more local per chunk but the tag line competes with
   payload for cache.
3. **Keep α ≤ 0.7–0.8 for the mutable table**, and use group/SIMD probing or
   double hashing above that. Memory saved by going 0.7 → 0.9 is 22%, while
   expected lines per hit at 24 B/entry roughly double under linear probing.
4. **Use 2 MiB pages for the index once it exceeds the 4 KiB TLB reach**
   (~6 MiB for a 1536-entry L2 TLB). My model says a 24 MB index on 4 KiB pages
   can add up to ~3 page-walk misses per random lookup; on 2 MiB pages, ~0.
   Huge pages are not free (NUMA imbalance, fragmentation, I/O amplification),
   so use them for the hot anonymous index, not blindly for file-backed data.
5. **Pad shared counters and locks to the interference size** (64 B on x86,
   128 B on recent Apple cores). Per-shard allocators (Hoard / jemalloc /
   mimalloc style) remove both lock contention and false sharing, and
   per-workspace arenas make destroy/rollback a refcount drop.
6. **Snapshot-ability is the main architectural differentiator.** An
   in-place SwissTable/F14 is a poor snapshot primitive. Immutable runs,
   append-only segments and COW page tables are `O(1)` to snapshot. The
   design in `DESIGN.md` (log segments + checkpoint) is right; treat the hash
   as a rebuildable accelerator, not as the authority.
7. **Learned indexes do not help point lookup on hashed names.** A model
   cannot learn a random hash better than the hash itself. They are useful for
   sorted name runs (`readdir`, range scans), where the key distribution is
   learnable.
8. **Avoid `packed` for in-memory entries.** A 24 B entry at 8 B alignment
   crosses a line 25% of the time (1.25 lines/access); a 32 B aligned entry
   never crosses (1.0 line) at 33% more capacity. Packed 17 B entries cross
   just as often as 24 B ones and can produce misaligned pointers.

---

## 1. What the index has to do

From `DESIGN.md` §5:

- Namespace key `(parent_id, name_hash)`; entry 24–32 B:
  `hash(8) | name_off(4) | object_id(4) | type(1) | version(4) | flags(1) |
  inline_len(2)`.
- `readdir` is served by a per-directory append arena, not by the hash.
- Negative entries are stored; deletes are tombstones in the short term.
- All changes are append records; workspace = root ID + log segments;
  snapshot = segment boundary; clone = root reference copy.
- Read side is RCU/epoch + immutable records; write side is per-CPU logs and
  per-bucket spinlocks.

This matters for layout choice: the hash index is a **secondary, rebuildable
structure**. The authoritative data is the log and the per-directory arena.
A layout that is fast but hard to snapshot or reclaim is therefore a bad
trade: we can always rebuild the hash from the log, but we should not pay a
stop-the-world copy on every snapshot.

---

## 2. Layout families

### 2.1 SwissTable / Abseil `flat_hash_map`

**Design `[P]`.** Abseil's Swiss tables keep a dense array of 1-byte control
values next to the slot array. A 64-bit hash is split into `H1` (57 bits,
selects the starting group) and `H2` (7 bits, stored in the control byte).
Each control byte is either `empty`, `deleted`, or a 7-bit `H2` fingerprint.
A group is 16 slots wide on x86 (SSE2 `_mm_cmpeq_epi8` + `_mm_movemask_epi8`);
Go 1.24 uses 8-slot groups and a 64-bit control word. Probing is by groups,
with a triangular/quadratic sequence, so all 16 comparisons in a group happen
in one line. Max load factor is 7/8 = 87.5%; the table doubles when it is
exceeded. `flat_hash_map` stores `(K,V)` inline; `node_hash_map` stores
pointers for reference stability [S1][S2][S3][S4].

**Why it works.** The control array is a compact filter: 16 candidates are
reduced to the ones with matching `H2` before any key comparison. A 7-bit tag
has a 1/128 false-match rate, which is fine because the full key is checked
afterwards.

**Analysis `[A]`.** Two consequences matter for CI-OS:

- *The control array is small enough to stay cached.* For a slot of `s` bytes
  plus 1 control byte, control bytes are `1/(s+1)` of the table. With
  `s = 24` B, that is 4%: a 25 MB table has a 1 MB control array. On a CPU
  with 1–2 MB L2 per core and several MB of L3, the control array is
  effectively free after warm-up, while the slot array is not. A successful
  lookup then costs ~1 slot line, not 2.
- *Group probing decouples probes from lines.* At α = 0.875, uniform hashing
  predicts `(1/α)·ln(1/(1−α)) = 2.38` probes for a hit, but they are spread
  over `⌈2.38/16⌉ ≈ 1.1` groups. The slot access is the one unavoidable line.

The cost is the extra 1 byte/slot (5.9% at 16 B slots, 4% at 24 B), tombstone
bookkeeping, and the need to keep control bytes and slots consistent across
updates.

### 2.2 F14

**Design `[P]`.** F14 is a 14-way probing table using double hashing. A chunk
holds 14 slots; the 14 one-byte tags plus 2 metadata bytes form a 16-byte
SIMD vector at the start of the chunk. SSE2 on x86-64 / NEON on aarch64
compare all 14 tags at once. Maximum load is 12/14 ≈ 0.857. At that load the
measured expected probe length is 1.04 chunks for a hit and 1.275 for a miss
(P99 = 4). Overflow counters act as reference-counted tombstones, giving
early exit and automatic cleanup under steady insert/erase. Variants:
`F14Node` (pointer stability, one malloc per entry), `F14Value` (inline),
`F14Vector` (values in a contiguous array, 32-bit indices in the chunk), and
`F14Fast` (picks Value if `sizeof(pair) < 24`, else Vector) [S5][S6].

**Analysis `[A]`.** A chunk is `16 + 14·s` bytes. For `s = 16`, that is 240 B
= 3.75 lines; for `s = 8`, 128 B = 2 lines. The tag vector and the item are
therefore not always in the same line, contrary to a common simplification.
A hit typically touches the tag line plus one item line, so F14 is ~2 lines
too, but its lines are chunk-local (good for prefetch and for iteration). For
large payloads `F14Vector` is better: the main array is `16 + 14·4 = 72` B per
chunk, so the probe structure is tiny and the values array is dense; the price
is one extra indirection on a hit.

### 2.3 SIMD hash probing

**Design `[P]`.** Vectorized hashing comes in at least three shapes:
vectorized linear probing (VLP), vectorized fingerprinting (VFP, the
SwissTable/F14 family), and bucket-based comparison (BBC). A 2023 PVLDB study
implemented them on x86, ARM and Power with SSE/AVX2/AVX-512, NEON/SVE, and
VMX, across integer keys, string keys, large payloads and skewed
distributions. BBC outperformed scalar linear probing by more than 2×, and up
to ~6× for string keys; the paper cautions that ISA differences and
engineering overhead are real [S7].

**Analysis `[A]`.** The natural group width is the widest register: 16 B with
SSE2/NEON, 32 B with AVX2, 64 B with AVX-512. With 1 byte of control per slot,
a 64-slot group is exactly one cache line, which is the sweet spot: one line
per group probe, and a max load factor that can in principle approach 63/64.
In practice the empty-slot requirement and tombstone accumulation keep the
useful maximum lower. On aarch64, NEON has no `movemask`; implementations use
a different reduction (shift/mask or a multiply trick), which is why F14 and
Abseil have architecture-specific paths [S5][S1].

### 2.4 Probing policies: linear, Robin Hood, double hashing

**Proven probe counts `[P]`.** Under uniform hashing:

- Successful search: `(1/α)·ln(1/(1−α))`.
- Unsuccessful search: `1/(1−α)`.

For linear probing (Knuth, TAOCP vol. 3 §6.4):

- Successful search: `½(1 + 1/(1−α))`.
- Unsuccessful search: `½(1 + 1/(1−α)²)`.

These are restated in [S45] and in the cuckoo hashing report [S41]. At α = 0.5:
1.39 vs 1.50 probes; at α = 0.9: 2.56 vs 5.50 for hits, 10 vs 50.5 for misses.

**Robin Hood `[P]`.** Celis's insertion rule swaps an incoming key with an
older key when the older key is farther from home; it minimizes the variance
of probe lengths among linear-probing schemes that do not look ahead. In a
full table, variance is `Θ(m)` instead of `Θ(m^{3/2})` for first-come-first-
served. Successful search stays below ~2.6 probes even when nearly full;
unsuccessful search is `O(ln n)`. Deletion can be done by backward shift
[S37][S38]. The mean probe count is *not* improved: FCFS, LCFS and Robin Hood
share the same average cost, only the distribution changes [S38]. Later work
proves a `π²/3` variance bound and expected constant-time centred search
[S39].

**Analysis `[A]`.** Robin Hood is a tail-latency and predictability tool, not
a mean-cache-miss tool. For 24 B entries the mean lines touched is the same as
linear probing, so it does not rescue α = 0.9.

### 2.5 Hot/cold field splitting

**Design `[P]`.** Chilimbi, Davidson and Larus split a record into hot and
cold fields (`structure splitting`) and reorder fields by temporal affinity.
In five Java programs, splitting reduced cache miss rates by 10–27% and
improved performance 6–18% beyond earlier cache-conscious reorganisation;
field reordering in SQL Server 7.0 improved performance 2–3%
[S8][S9][S10].

**Analysis `[A]`.** For a namespace entry, the hot part is the tag/hash plus
the object ID (and maybe type); the cold part is `name_off`, `version`,
timestamps and inline data. The benefit is asymmetric:

- On a **miss**, the cold part is never touched: 1 line instead of 1.25.
- On a **hit**, the cold part is needed to answer (`stat`, `open`): 2 lines
  instead of 1.25.
- On **scan** (`readdir`, GC), streaming only hot fields is 3× less bandwidth
  for a 24 B entry.

So hot/cold splitting wins when misses dominate or when scans dominate, and
loses when hits dominate. The SwissTable control byte is an extreme version:
it is *filter-only* metadata (1 B), not a hot payload, so it never has to be
recombined on a hit.

### 2.6 AoS vs SoA vs AoSoA

**Proven/observed `[P]`.** SoA is better when a loop touches a subset of
fields or wants vectorization; AoS is better when an access touches all
fields or is irregular. The Algorithmica experiments show AoS fetching up to
16× fewer lines than SoA when all `D` fields of a record are used per access
[S12]. Intel's guide recommends AoS→SoA conversion to avoid gather/scatter and
enable vectorization [S13]. LLAMA provides AoS, SoA (single- or multi-blob)
and AoSoA, and reports that AoSoA is the practical compromise: vector-width
blocks keep locality while allowing coalesced access [S11]. Cabana/Kokkos
exposes AoSoA with a compile-time vector length [S14].

**Analysis `[A]`.** For a 24 B entry and a 64 B line:

- AoS: 2.67 entries/line; a hit reads 1.25 lines on average (25% cross).
- SoA (tag 1 B, key 8 B, value 15 B): a hit reads 3 lines (tag, key, value)
  unless key and value are co-located.
- AoSoA with 16-entry blocks and a leading tag array: 16 B of tags per block,
  so a scan costs 1 line per 64 entries; a hit costs tag line + one payload
  line = 2.

AoSoA is the best compromise for a directory arena that must support both
sequential `readdir` and random lookup. Pure SoA is best only if the hot subset
is truly all you need.

### 2.7 Packed structs and alignment

**Proven `[P]`.** The C ABI pads each member to its alignment and rounds the
struct size to a multiple of the maximum member alignment; the alignment of a
struct is at least the LCM of its members' alignments. `__attribute__((packed))`
sets member alignment to 1 byte (1 bit for bit-fields), so
`struct { char a; int c; char b; }` goes from 12 B to 6 B. Taking the address of
a misaligned member can produce an invalid pointer, and dereferencing it can
SIGSEGV on machines that do not allow unaligned pointers [S15][S16][S17].

**Analysis `[A]`.** On x86-64 unaligned scalar loads are allowed but a load
that crosses a cache line costs an extra line access; on aarch64 normal
unaligned loads are generally supported but atomics and some SIMD accesses
require alignment. The quantitative case for 24 B entries at 8 B alignment:
start offsets are `0,8,...,56 mod 64`; the entry crosses when
`offset + 24 > 64`, i.e. offsets 48 and 56, so 25% of accesses touch 2 lines,
for 1.25 lines on average. A 32 B entry aligned to 32 B never crosses (1.0
line), but uses 33% more memory. Average bytes fetched per random access:
`64 × 1.25 = 80 B` for the 24 B layout vs `64 × 1.0 = 64 B` for the 32 B
layout. If bandwidth/cache pressure dominates, 32 B aligned wins; if capacity
dominates, 24 B wins. Packing to 17 B saves 29% capacity versus 24 B but still
crosses 25% of the time (`(17−1)/64`) and creates unaligned fields: not worth
it for in-memory entries. Use packed structs for the on-disk record format,
not the in-memory index.

### 2.8 Succinct directory indexes

**Proven `[P]`.** Jacobson introduced rank/select on bit vectors and showed
that an n-node tree can be represented in `2n + o(n)` bits while supporting
navigation in constant time [S18]. SuRF's Fast Succinct Trie uses ~10 bits per
trie node, close to the information-theoretic minimum, and supports point and
range queries [S19]. FLOUDS encodes a whole file-system tree (file names,
types, parent/child relations) using succinct tree and string structures, and
was smaller than a `locate`-style database while storing more information
[S20]. Extendible hashing is the classic directory-of-buckets design: a
directory of `2^k` pointers to buckets, guaranteed at most two page faults per
lookup, growing and shrinking gracefully [S21]. Ext3/4's HTree is a
uniform-depth hash-keyed tree over 32-bit name hashes, with ordinary directory
blocks as leaves; it gave 50–100× improvements for directories with >10k files
[S22][S23]. XFS uses shortform (in-inode), block, leaf and node directory
shapes, with leaves holding sorted `(hash, address)` pairs [S24].

**Analysis `[A]`.** For a mutable hot index, succinct structures are the wrong
tool: rank/select updates are expensive and the whole point of succinctness is
that the structure is static. They are the right tool for checkpointed,
immutable runs and for the lower layer. A two-level scheme is natural:
immutable succinct run index + small mutable hash overlay (LSM-ish), with the
overlay merged into a new run at checkpoint. A minimal perfect hash plus
fingerprints and 32-bit values can get an exact-ish directory entry to
~5–10 B, versus 24–34 B for a conventional hash, but it must be rebuilt on
change.

### 2.9 TLB and page-size effects

**Proven/measured `[P]`.** Increasing page size reduces TLB misses but increases
working-set size and can increase I/O. Talluri, Hill and Khalidi measured a
32 KB page size reducing the TLB contribution to CPI by a factor of 8 versus
4 KB, at the cost of a 60% larger average working set; two page sizes recovered
most of the TLB benefit with only ~10% working-set increase [S27]. Ingens
frames huge-page management as trading contiguity against fragmentation
[S28]. A 2021 analysis shows huge pages can reduce TLB misses by up to four
orders of magnitude while increasing I/O cost by at least three orders
[S29]. For graph analytics, 4 KB pages gave 12.6–47.6% DTLB miss rates
(avg 26.3%), while huge pages gave 4–26.7% (avg 11.5%) [S30]. Large pages can
hurt on NUMA: Gaud et al. measured up to +109% but also −43% from THP [S31].

**Analysis `[A]`.** TLB reach = entries × page size. With a 1536-entry L2 TLB:

| Page size | Reach |
|---|---|
| 4 KiB | 6 MiB |
| 2 MiB | 3 GiB |
| 1 GiB | 1.5 TiB |

For a 24 MB index (1 M entries × 24 B), 4 KiB pages cover 6 MB: under uniform
random access, roughly `1 − 6/24 = 75%` of lookups miss the TLB. Each miss can
cost up to `h` page-table accesses (`h = 4` on 4-level x86-64, 5 with LA57),
minus page-walk-cache hits, so the model adds up to ~3 memory accesses per
lookup. On 2 MiB pages the index fits in ~12 pages and the TLB cost is ~0.
This is why the index arena should use 2 MiB pages (THP or hugetlbfs) once it
exceeds a few MB. Caveats: sequential access amortizes TLB misses; the TLB is
shared with everything else; and huge pages on NUMA or fragmented systems can
backfire [S31].

### 2.10 False sharing

**Proven `[P]`.** Coherence works at cache-line granularity. Two threads
writing different variables in one line cause the line to ping-pong
(MESI/MOESI invalidation), even though the variables are logically
independent. Drepper's measurements show a large penalty for sharing a line,
and his advice is to pad read-write variables used by different threads to a
full line, group variables used together, and separate read-only from
read-write data [S32]. The Linux kernel docs note that harmful false sharing
needs concurrent access plus at least one write, and give the
`refcount_t + char name[16]` example: a hot refcount invalidates the line that
readers need for the immutable name [S33].

**Analysis `[A]`.** In CI-OS the likely false-sharing sites are: adjacent
bucket spinlocks, per-CPU log heads and tail counters, allocator metadata
(per-shard free lists), and per-entry refcounts. Pad to 64 B on x86-64 and
128 B on recent Apple cores (the measured interference size there is 128 B).
Prefer per-CPU counters and deferred/RCU freeing over atomics on a shared
entry line. `alignas(std::hardware_destructive_interference_size)` is the
portable C++ spelling, but the value is a conservative compile-time constant,
so verify on the target.

### 2.11 Per-shard allocators

**Proven `[P]`.** Hoard combines a global heap with per-processor heaps and a
provably bounded transfer discipline: it avoids false sharing, bounds blowup
(it is within `O(log(M/m))` of an optimal uniprocessor allocator), and was up
to 60× faster than the Solaris allocator on 14 processors [S35]. jemalloc's
design targets scalable concurrent allocation for multi-threaded programs
[S34]. mimalloc shards free lists per 64 KiB page, keeps a thread-local list,
a local list and an atomic thread-free list per page, so remote frees are one
CAS and allocation stays page-local: 7% faster than tcmalloc and 14% faster
than jemalloc on Redis [S36].

**Analysis `[A]`.** For CI-OS, a two-level allocator fits the generation
model: one arena per workspace (ownership), with per-CPU free lists and
remote-free lists inside it (scalability). Snapshot/destroy becomes a
refcount drop; GC is per arena. A 64 KiB slab holds 2730 × 24 B entries; for a
directory with 100 entries, a whole slab is 96% waste unless slabs are
shared across directories. So use size classes + per-workspace pages, or
smaller 4–16 KiB runs for small directories. Pad arena headers and per-CPU
lists to the interference size.

### 2.12 Directory-local vs global indexing

**Design `[P]`.** Per-directory indexes: ext2/3/4 HTree (root block + hash
index + leaf dirent blocks) [S22][S23], XFS (shortform → block → leaf → node)
[S24]. Global indexes: the Linux dcache is a hash table keyed by
`(parent dentry, name)`, and the inode cache is keyed by `(superblock, ino)`;
pathname lookup consults the dcache first and only calls the filesystem on a
miss [S25][S26]. Extendible hashing is the on-disk analogue of a global
directory [S21].

**Analysis `[A]`.**

| Property | Directory-local | Global |
|---|---|---|
| Lookup lines | 2–3 (index + leaf) | 1 hash probe (+1 value) |
| Working set | one directory | all names |
| `readdir` | sequential by construction | scattered, needs side arena |
| Rename across dirs | 2 index updates | 1 update (key contains parent) |
| Locking | per directory | per bucket, more contention |
| Space for tiny dirs | per-dir header overhead | amortized |
| Snapshot | per-directory COW | whole-table versioning |

The DESIGN's key `(parent_id, name_hash)` is a hybrid: it is one global table,
but the key prefix gives directory locality if entries are clustered by
`parent_id` (e.g., hash only `name_hash` within a per-directory sub-table, or
mask the hash so the parent bits select an arena). The simplest good design is
per-directory arenas for entries + a global open-addressing index over
`(parent_id, name_hash)`: locality from the arena, one probe from the index.

### 2.13 Cuckoo filters

**Proven `[P]`.** A cuckoo filter stores `f`-bit fingerprints in two candidate
buckets per item; the alternate bucket is `i2 = i1 xor hash(fingerprint)`, so
items can be moved without knowing the key. It supports insertion and
deletion, uses two memory references per lookup, and at 95.5% load uses
`(log2(1/ε) + 3)/α` bits/item, or `(log2(1/ε) + 2)/α` with semi-sorting. The
false-positive rate is at most `2b(1−δ)/(2^f−1)`. It beats Bloom filters for
ε below ~3% [S40]. Cuckoo hashing itself gives worst-case constant lookup
with two memory accesses [S41].

**Analysis `[A]`.** For ε = 1%, `f ≈ 10` and the filter is ~1.7 B/entry; for
ε = 0.1%, ~2.1 B/entry. This is attractive as a front filter for negative
namespace lookups: 1.7 B/entry to reject ~99% of misses before touching the
24 B index. It is not a replacement for the index (it stores no inode). The
flat bucket array snapshots well, but insertion kicks mutate it in place.

### 2.14 Learned indexes

**Proven `[P]`.** Kraska et al. propose treating indexes as models: a B-tree
is a model mapping key → position, a hash index is a model mapping key →
position in an unsorted array, and a bitmap is a model for existence. They
build a recursive model index (RMI) and show gains over cache-optimized
B-trees [S42]. ALEX adds in-place updates via gapped arrays and beats the
original learned index by up to 2.2× with 15× smaller index, and B+trees by up
to 4.1× with up to 2000× smaller index [S43]. PGM-index gives provable
worst-case error bounds with piecewise linear models, is fully dynamic, and is
optimal for static predecessor/range queries [S44].

**Analysis `[A]`.** A learned index exploits a learnable CDF. For
`(parent_id, name_hash)` the hash is deliberately uniform and unpredictable;
any model that "learns" it is just re-learning the hash function, which is
already O(1) and smaller. The useful application is the sorted name run: if
`readdir` order or range queries need lexicographic order, a PGM over the
sorted names gives `O(log ε)` search with a few bytes per key. So: learned
index for the sorted/immutable side, SwissTable/F14 for the hash side.

---

## 3. Theory: density, probes, cache misses, space

### 3.1 Definitions

- `n` keys, universe size `u`, table slots `T`, `α = n/T`.
- Entry size `s` bytes, cache line `L`, `b = ⌊L/s⌋` entries/line.
- A *probe* is one slot inspected. A *cache miss* is one distinct line
  touched.
- `p_hit(α)`, `p_miss(α)`: expected probes for successful / unsuccessful
  search.

### 3.2 Proven results

**[P1] Space lower bound (counting).** Any exact dictionary storing `n` keys
from a universe of size `u` needs at least
`log2 C(u,n) ≈ n·log2(u/n) + n·log2 e` bits. This is the standard counting
argument behind Yao's model and FKS [S46][S47]. For `u = 2^64`, `n = 2^20`:
`(64 − 20 + 1.4427)·n = 45.44n` bits = 5.68 B/entry, before values.

**[P2] Approximate membership lower bound.** With false-positive rate ε and no
false negatives, at least `n·log2(1/ε)` bits are needed (Carter et al. 1978);
Bloom filters use `1.44×` that [S48].

**[P3] Implicit-model probe bound.** If the table stores only the `n` keys and
nothing else, membership needs `⌈lg(n+1)⌉` probes in the worst case for large
enough universes (Yao 1981) [S46].

**[P4] FKS upper bound.** With `O(n)` cells of `O(log u)` bits, membership is
possible in `O(1)` worst-case probes [S47]. So [P3] does not survive extra
space: there is no super-constant lower bound for adaptive dictionaries with
linear space. Non-adaptive schemes are different: a 2024 lower bound gives
`t = Ω(min{n·lg(u/n)/w, lg(u/n)/lg(sw/(n·lg(u/n)))})` [S50].

**[P5] Probe counts under uniform hashing.** `p_hit = (1/α)ln(1/(1−α))`,
`p_miss = 1/(1−α)` [S45][S41].

**[P6] Linear probing.** `p_hit = ½(1+1/(1−α))`,
`p_miss = ½(1+1/(1−α)²)` (Knuth) [S45].

**[P7] Robin Hood.** Same mean as linear probing; strictly lower variance;
`Θ(m)` vs `Θ(m^{3/2})` variance at full load [S37][S38].

### 3.3 Derived bounds (my analysis)

#### A. Compulsory-miss bound

In the cold-cache model, a successful lookup must read the line containing
the record that certifies the key's presence (key and value, or key and a
pointer that is itself read). Therefore:

- ≥ 1 miss if tag, key and payload are in one line;
- ≥ 2 misses if the lookup must read two independent structures (metadata
  array and slot array, or key array and value array).

This is trivially true in Yao's cell-probe model with cache lines as cells,
but it is the only universal bound: with `t` probes, the number of distinct
lines can be anywhere from 1 to `t` depending on layout. The interesting
bounds are therefore conditional on layout.

#### B. Line-crossing bound

For an `s`-byte object (`s ≤ L`) placed at a uniformly random byte offset,
the expected number of lines touched is

```
E[lines] = 1 + (s−1)/L.
```

For 24 B entries at 8 B alignment the offsets are multiples of 8, and the
crossing probability is `⌊(s−1)/8⌋ / 8 = 2/8 = 25%`, so `E[lines] = 1.25`.
For 32 B entries aligned to 32 B, `E[lines] = 1`. This is the basis of the
packed-vs-aligned tradeoff in §2.7.

#### C. Probe-to-line relation

For a probe sequence of `p` slots:

- **Random probing:** treating each probe as an independent uniform slot,
  `E[lines] = b·(1 − (1 − 1/b)^p)` (with replacement; a slight
  overestimate of clustering for small `p`).
- **Linear probing:** probes are consecutive, so
  `E[lines] ≈ 1 + (p−1)/b`.

Both are approximations that ignore boundary/alignment effects. Table 2
evaluates them.

#### D. TLB amplification

Let `W` be the index working set in bytes, `C = entries × page size` the TLB
reach, and `h` the page-table depth. Under uniform random access, the
probability that an access misses the TLB is `max(0, 1 − C/W)`, so the extra
cache misses per lookup are at most `h·max(0, 1 − C/W)`. This is a crude model
(ignores page-walk caches, sequential locality, and TLB sharing), but it
captures the scaling that matters: at 24 MB with 4 KiB pages, `1 − 6/24 =
0.75`, and `h = 4` gives 3; with 2 MiB pages it gives 0.

#### E. Memory per entry

With `T = n/α` slots of `s` bytes, `M/n = s/α` bytes per entry. Adding a
control byte or tag `t`: `(s+t)/α`. Chaining with an 8 B bucket pointer and
node size `v`: `8/α + v`. A directory of `2^k` 8 B pointers over `n/α·B`
entries per bucket: `8/(α·B)` per entry plus the bucket payload.

#### F. Information-theoretic target for the CI-OS entry

For a 64-bit name hash mapped exactly to a 32-bit object ID, the counting
bound [P1] gives

```
bits/entry ≥ 64 − log2 n + 1.4427 + 32.
```

At `n = 2^20`: 77.4 bits = 9.7 B. At `n = 2^30`: 67.4 bits = 8.4 B. The
current 24 B entry is 2.5× the bound at 1 M entries; at α = 0.7 the table is
34.3 B/entry, 3.5×. This does not mean 9.7 B is achievable with fast updates:
it is a static counting bound, and FKS-style schemes that approach it are
not update-friendly. It does show that there is real headroom in a
checkpointed succinct form.

#### G. Snapshot cost

A snapshot of a mutable index of `M` bytes is `Ω(1)` metadata plus either:

- `O(M)` copy (stop-the-world or background),
- `O(dirty pages)` COW (page-granularity),
- `O(1)` if the structure is immutable and shared by reference,
- `O(1)` plus replay if the index is derived from a log prefix.

The DESIGN's "snapshot = segment boundary" is the last case. That is the cheapest
possible, and it argues for keeping the hash index rebuildable rather than
authoritative.

### 3.4 Tables

#### Table 1. Memory per entry, `s/α` bytes `[A]`

| slot `s` | α=0.50 | α=0.60 | α=0.70 | α=0.80 | α=0.90 |
|---:|---:|---:|---:|---:|---:|
| 8 B (tag + 4 B id) | 16.0 | 13.3 | 11.4 | 10.0 | 8.9 |
| 16 B (key + value) | 32.0 | 26.7 | 22.9 | 20.0 | 17.8 |
| 17 B (16 B + tag) | 34.0 | 28.3 | 24.3 | 21.3 | 18.9 |
| 24 B (CI-OS entry) | 48.0 | 40.0 | 34.3 | 30.0 | 26.7 |
| 32 B (padded entry) | 64.0 | 53.3 | 45.7 | 40.0 | 35.6 |
| 40 B (24 B + 16 B inline) | 80.0 | 66.7 | 57.1 | 50.0 | 44.4 |

For 1 M files: 24 B at α = 0.7 is 34.3 MB; 32 B is 45.7 MB; an 8 B hot array
is 11.4 MB. (DESIGN.md's "32 B × 1 M = 32 MB, 45 MB at 0.7" matches the 32 B
row.)

#### Table 2. Expected probes `[P]` and cache lines `[A]`

| α | uniform hit | uniform miss | linear hit | linear miss |
|---:|---:|---:|---:|---:|
| 0.50 | 1.386 | 2.000 | 1.500 | 2.500 |
| 0.70 | 1.719 | 3.333 | 2.167 | 8.500 |
| 0.90 | 2.558 | 10.000 | 5.500 | 50.500 |

Expected lines for a hit, by entries per line `b`:

| α | rand b=2 | rand b=4 | rand b=8 | lin b=2 | lin b=4 | lin b=8 |
|---:|---:|---:|---:|---:|---:|---:|
| 0.50 | 1.236 | 1.317 | 1.351 | 1.250 | 1.125 | 1.063 |
| 0.70 | 1.392 | 1.560 | 1.640 | 1.583 | 1.292 | 1.146 |
| 0.90 | 1.660 | 2.084 | 2.315 | 3.250 | 2.125 | 1.563 |

**Reading.** At `b = 2` (24–32 B entries), random/double hashing beats linear probing at high load (1.66 vs 3.25 lines at α = 0.9). At `b = 8` (8 B entries), linear probing wins (1.56 vs 2.32), because 5.5 sequential probes span fewer lines than 2.6 random ones. Group probing (SwissTable/F14) gets the best of both: few groups, each one line. This is the strongest quantitative argument in this note for using group probing when the entry slot is large.

#### Table 3. The 24 B CI-OS entry `[A]`

| α | B/entry | linear probes | linear lines (b=2) | random probes | random lines (b=2) |
|---:|---:|---:|---:|---:|---:|
| 0.50 | 48.0 | 1.50 | 1.25 | 1.386 | 1.24 |
| 0.60 | 40.0 | 1.75 | 1.38 | 1.527 | 1.30 |
| 0.70 | 34.3 | 2.17 | 1.58 | 1.719 | 1.39 |
| 0.80 | 30.0 | 3.00 | 2.00 | 2.012 | 1.50 |
| 0.90 | 26.7 | 5.50 | 3.25 | 2.558 | 1.66 |

Add TLB misses from §3.3D on top: up to ~3 at 24 MB with 4 KiB pages, ~0
with 2 MiB pages.

#### Table 4. Lower bounds vs the CI-OS design `[P]` bounds, `[A]` comparison

| Quantity | Bound | Value at 1 M entries | CI-OS today |
|---|---|---:|---:|
| Exact dictionary bits | ≥ 64 − log2 n + 1.44 + 32 `[P1]` | 9.7 B/entry | 24 B slot (2.5×) |
| 24 B table, α=0.7 vs 0.9 | `s/α` `[A]` | 34.3 vs 26.7 B/entry (22% less memory) | 1.58 vs 3.25 lines, linear probing (2.1× more misses) |
| Membership at ε=1% | ≥ 6.64 bits `[P2]` | 0.83 B/entry | cuckoo 1.7 B |
| Probes, linear space | `O(1)` achievable `[P4]` | — | 1–3 |

---

## 4. Layout comparison

All values are for a 16 B key+value payload unless stated, 64 B line, cold
cache, successful lookup. "Misses" excludes TLB. `[A]` for all derived
numbers; `[P]` for probe counts from the sources.

| Layout | B/entry @ α=0.5 / 0.7 / 0.9 | Expected misses per hit | Update cost | Snapshot-ability |
|---|---|---|---|---|
| Separate chaining (40 B node incl. 16 B header, 8 B bucket ptr) | 56.0 / 51.4 / 48.9 | 1.25–1.45 (bucket + α/2 nodes) | O(1) insert/delete; malloc/free per op; no tombstones | **D** pointer graph + allocator state |
| Linear probing, 16 B | 32.0 / 22.9 / 17.8 | 1.13 / 1.29 / 2.13 | O(1) amortized; tombstone or backward shift; rehash O(n) | **B** flat array |
| Robin Hood, 17 B | 34.0 / 24.3 / 18.9 | same mean as linear; much better tail | insert may displace; backward-shift delete | **B** flat array |
| SwissTable, 17 B | 34.0 / 24.3 / 18.9 (max 19.4 @ .875) | 2.0 cold; ~1.1 if ctrl cached | fast insert/erase; tombstones; rehash at 7/8 | **B−** two arrays must stay consistent |
| F14Value, 17.1 B | 34.3 / 24.5 / 19.0 (max 20.0 @ .857) | ~1.5–2.0 (tag line + item line) | fast; overflow counters; rehash | **B−** chunk metadata + slots |
| F14Vector, 21 B | 26.0 / 23.1 / 21.6 | ~2.0 (chunk + values) | fast; values move; index indirection | **C+** two structures, value order |
| Hot/cold SoA (tag 1 B + key 8 B + value 8 B) | 34.0 / 24.3 / 18.9 | 3.0 hit; 1.0 miss | 3 writes; torn consistency unless logged | **C** multi-array atomicity |
| AoSoA, 16-entry blocks (tag + payload) | 34.0 / 24.3 / 18.9 | 2.0 | block-local; rebuild block | **B+** if blocks immutable |
| Packed 24 B CI-OS entry (8 B aligned) | 48.0 / 34.3 / 26.7 | linear 1.25 / 1.58 / 3.25; random 1.24 / 1.39 / 1.66 | one write; unaligned risk if packed | **B** flat array |
| Extendible hashing (4 KiB buckets, 8 B dir ptr, B≈170) | ~23 at α=.7 | 2.0 (directory + bucket) | O(B) split; directory double | **B+** COW directory + buckets |

Specialized structures (not exact key→value dictionaries):

| Structure | B/entry | Misses per query | Update | Snapshot |
|---|---|---|---|---|
| Succinct static (MPHF + tag + 32-bit value) | ~5–10 | 2–3 | rebuild O(n) | **A+** immutable |
| Cuckoo filter (ε=1%) | 1.7 | 2 buckets | insert kicks; delete O(1) | **B** flat, in-place kicks |
| Learned index PGM (ε=64) + sorted array | ~17 (16 B payload + ~0.25–1 B model) | 2–3 (model, window, value) | delta insert; merge/rebuild | **A−** immutable model + delta |
| Bloom filter (ε=1%) | 1.2 | 1 (k bits, k lines worst) | insert only | **A** immutable bitset |

**Snapshot legend.** **A/A+**: immutable or append-only; O(1) share by
reference. **B/B+**: flat memory; snapshot by memcpy or COW pages, O(size) or
O(dirty). **C**: multiple structures or pointer invariants; needs a barrier or
a custom walk. **D**: allocator-embedded graph; hardest.

---

## 5. Discussion for CI-OS

### 5.1 Recommended shape

```
namespace = per-directory append arena   (authoritative names + readdir)
          + global SwissTable overlay    (mutable, (parent_id,name_hash) -> entry)
          + immutable checkpointed runs  (sorted/succinct, rebuilt from log)
```

- The arena gives sequential `readdir`, cheap snapshot (append-only), and
  directory-local allocation.
- The SwissTable overlay gives 1–2 line lookups; keep α ≤ 0.75 and use
  group probing (or double hashing if the entry stays 24 B).
- Checkpoint the overlay into immutable runs; on rollback, drop the overlay
  and replay from the checkpoint. The hash is never part of the snapshot.

### 5.2 Entry layout

For a 24 B entry, one concrete field order that avoids padding:

```c
struct ns_entry {          // 24 B, align 8
    uint64_t hash;         // tag + key hash
    uint32_t name_off;     // into directory arena
    uint32_t object_id;
    uint32_t version;
    uint16_t inline_len;
    uint8_t  type;
    uint8_t  flags;
};
static_assert(sizeof(struct ns_entry) == 24, "no padding");
static_assert(offsetof(struct ns_entry, version) == 16, "layout");
```

If inline data is needed, use a separate cold array or an extent, not a
variable-length tail in the hot entry: a variable tail destroys the fixed
stride that makes `b` predictable.

### 5.3 Concurrency

- Per-CPU logs + per-bucket spinlocks: pad each lock to 64/128 B. A lock array
  with 4 B locks packs 16 locks per line and will false-share under parallel
  `create`.
- Refcounts on shared entries: prefer per-CPU or deferred (RCU) reclaim over
  a single atomic refcount in the hot line.
- Per-workspace arenas with per-CPU free lists: destroy/rollback is a
  refcount drop; remote frees go to a page-local thread-free list
  (mimalloc-style), not a global lock.

### 5.4 Snapshot and rollback

The snapshot primitive should be `O(1)`:

1. `snapshot = { log_segment_id, checkpoint_id, root_ref }`.
2. In-memory overlay entries carry a `version` (already in the 24 B entry), so
   a rollback is "ignore entries with version > snapshot version" until GC.
3. Or drop the overlay entirely and replay the log tail; the checkpoint is an
   immutable run.

The in-place hash layouts (SwissTable, F14, Robin Hood) are all **B/C** on
snapshot: fine if you quiesce and copy, bad if you want a per-operation
snapshot. Do not put the snapshot burden on them.

### 5.5 What not to do

- Do not use `packed` for the in-memory entry.
- Do not use pure SoA for the hot path if every hit needs key and value: 3
  lines per hit.
- Do not use a learned index for the hash lookup.
- Do not use 4 KiB pages for a >6 MB index without measuring TLB misses.
- Do not run 24 B entries at α = 0.9 with linear probing.

### 5.6 Open questions / what to measure next

1. Actual cache-miss and TLB-miss counts for 24 B vs 32 B entries at α =
   0.5/0.7/0.9 on the runner (PMU is available on arm64; x64 is partial).
2. SwissTable vs F14 vs Robin Hood on the CI metadata microbenchmark
   (`create`/`lookup`/`rename`/`unlink`), with 1–10 M entries.
3. Huge-page effect: 4 KiB vs THP vs hugetlbfs for a 24 MB index.
4. Per-workspace arena vs global allocator: fragmentation, remote free rate,
   destroy latency.
5. Negative-lookup fraction: if it is high, a 1.7 B/entry cuckoo filter in
   front of the index may pay for itself.

---

## 6. Sources

Primary sources, with URLs. Numbers in square brackets in the text refer to
these IDs.

- **S1** Abseil, *Swiss Tables Design Notes*.
  https://abseil.io/about/design/swisstables
- **S2** Abseil, *Swiss Tables and `absl::Hash`* (2018).
  https://abseil.io/blog/20180927-swisstables
- **S3** M. Kulukundis, *Designing a Fast, Efficient, Cache-friendly Hash
  Table, Step by Step*, CppCon 2017.
  https://www.youtube.com/watch?v=ncHmEUmJZf4
- **S4** M. Pratt, *Faster Go maps with Swiss Tables*, The Go Blog, 2025.
  https://go.dev/blog/swisstable
- **S5** Meta/Folly, *F14.md* (design document).
  https://github.com/meta/folly/blob/main/folly/container/F14.md
- **S6** Meta Engineering, *Open-sourcing F14 for memory-efficient hash
  tables* (2019).
  https://engineering.fb.com/2019/04/25/developer-tools/f14/
- **S7** S. Bothe et al., *Analyzing Vectorized Hash Tables across CPU
  Architectures*, PVLDB 16(11), 2023.
  https://www.vldb.org/pvldb/vol16/p2755-bother.pdf
- **S8** T. M. Chilimbi, B. Davidson, J. R. Larus, *Cache-conscious structure
  definition*, PLDI 1999.
  https://dl.acm.org/doi/10.1145/301631.301635
- **S9** T. M. Chilimbi, M. D. Hill, J. R. Larus, *Cache-conscious structure
  layout*, PLDI 1999.
  https://dl.acm.org/doi/10.1145/301618.301633
- **S10** T. M. Chilimbi et al., *Making Pointer-Based Data Structures Cache
  Conscious*, IEEE Computer, 2000.
  https://ftp.cs.wisc.edu/wwt/computer00_conscious_original.pdf
- **S11** T. Gruber et al., *LLAMA: The low-level abstraction for memory
  access*, Software: Practice and Experience, 2023.
  https://onlinelibrary.wiley.com/doi/abs/10.1002/spe.3077
- **S12** Algorithmica, *AoS and SoA*.
  https://en.algorithmica.org/hpc/cpu-cache/aos-soa/
- **S13** Intel, *Memory Layout Transformations* (2019).
  https://www.intel.com/content/www/us/en/developer/articles/technical/memory-layout-transformations.html
- **S14** Kokkos/Cabana documentation, *Array of Structures and Structure of
  Arrays with Cabana*.
  https://kokkos.org/kokkos-core-wiki/usecases/SoA-and-AoSoA-with-Cabana.html
- **S15** GNU C Language Manual, *Packed Structures*.
  https://www.gnu.org/software/c-intro-and-ref/manual/html_node/Packed-Structures.html
- **S16** GCC Manual, *Common Type Attributes* (`packed`, `aligned`).
  https://gcc.gnu.org/onlinedocs/gcc/Common-Type-Attributes.html
- **S17** GCC Manual, *Structure-Layout Pragmas*.
  https://gcc.gnu.org/onlinedocs/gcc/Structure-Layout-Pragmas.html
- **S18** G. Jacobson, *Space-efficient static trees and graphs*, FOCS 1989.
  https://doi.org/10.1109/SFCS.1989.63533
- **S19** H. Zhang et al., *Succinct Range Filters*, ACM TODS 45(2), 2020.
  https://dl.acm.org/doi/10.1145/3375660
- **S20** D. Peters, J. Fischer, F. Thiel, J.-P. Seifert, *FLOUDS: A Succinct
  File System Structure*, 2018.
  https://annals-csis.org/Volume_12/drp/pdf/535.pdf
- **S21** R. Fagin, J. Nievergelt, N. Pippenger, H. R. Strong, *Extendible
  hashing—a fast access method for dynamic files*, ACM TODS 4(3), 1979.
  https://dl.acm.org/doi/10.1145/320083.320092
- **S22** D. Phillips, *A Directory Index for Ext2*, Linux Showcase 2001.
  https://www.usenix.org/conference/als-01/directory-index-ext2
- **S23** A. Mathur, M. Cao, S. Bhattacharya, A. Dilger, A. Tomas, L. Vivier,
  *The new ext4 filesystem: current status and future plans*, Linux
  Symposium 2007.
  https://www.kernel.org/doc/mirror/ols2007v2.pdf
- **S24** XFS documentation, *Directories*.
  https://xfs.org/docs/xfsdocs-xml-dev/XFS_Filesystem_Structure/tmp/en-US/html/Directories.html
- **S25** Linux kernel documentation, *Overview of the Linux Virtual File
  System* (dcache, inode cache).
  https://www.kernel.org/doc/html/latest/filesystems/vfs.html
- **S26** Linux kernel documentation, *Pathname lookup*.
  https://docs.kernel.org/filesystems/path-lookup.html
- **S27** M. Talluri, M. D. Hill, Y. A. Khalidi, *A Top-Level View of
  Two-Page-Size Memory Management*, ISCA 1992.
  https://pages.cs.wisc.edu/~markhill/papers/isca92_twopages.pdf
- **S28** Y. Kwon et al., *Coordinated and Efficient Huge Page Management
  with Ingens*, OSDI 2016.
  https://www.usenix.org/system/files/conference/osdi16/osdi16-kwon.pdf
- **S29** *Paging and the Address-Translation Problem*, 2021.
  https://jvorob.github.io/papers/2021_paging_and_the_address_translation_problem.pdf
- **S30** J. Manocha et al., *The Implications of Page Size Management on
  Graph Analytics*, IISWC 2022.
  https://webs.um.es/jlaragon/papers/manocha_IISWC22.pdf
- **S31** F. Gaud et al., *Large Pages May Be Harmful on NUMA Systems*,
  USENIX ATC 2014.
  https://www.usenix.org/system/files/conference/atc14/atc14-paper-gaud.pdf
- **S32** U. Drepper, *What Every Programmer Should Know About Memory*,
  Red Hat, 2007.
  https://people.freebsd.org/~lstewart/articles/cpumemory.pdf
- **S33** Linux kernel documentation, *False Sharing*.
  https://docs.kernel.org/kernel-hacking/false-sharing.html
- **S34** J. Evans, *A Scalable Concurrent malloc(3) Implementation for
  FreeBSD*, BSDCan 2006.
  https://people.freebsd.org/~jasone/jemalloc/bsdcan2006/jemalloc.pdf
- **S35** E. D. Berger, K. S. McKinley, R. D. Blumofe, P. R. Wilson,
  *Hoard: A Scalable Memory Allocator for Multithreaded Applications*,
  ASPLOS 2000.
  https://dl.acm.org/doi/10.1145/378995.379232
- **S36** D. Leijen, B. Zorn, L. de Moura, *Mimalloc: Free List Sharding in
  Action*, MSR-TR-2019-18 / APLAS 2019.
  https://www.microsoft.com/en-us/research/publication/mimalloc-free-list-sharding-in-action/
- **S37** P. Celis, *Robin Hood Hashing*, PhD thesis, University of Waterloo,
  1986, TR CS-86-14.
  https://cs.uwaterloo.ca/research/tr/1986/CS-86-14.pdf
- **S38** A. Viola, *Distributional analysis of Robin Hood linear probing
  hashing with buckets*, DMTCS 2005.
  https://dmtcs.episciences.org/en/articles/3386/download
- **S39** P. Poblete, A. Viola, et al., *Analysis of Robin Hood and other
  hashing algorithms under the random probing model, with and without
  deletions*, Combinatorics, Probability and Computing, 2019.
  https://www.cambridge.org/core/journals/combinatorics-probability-and-computing/article/abs/analysis-of-robin-hood-and-other-hashing-algorithms-under-the-random-probing-model-with-and-without-deletions/933D4F203E3C70EF15053287412242E0
- **S40** B. Fan, D. G. Andersen, M. Kaminsky, M. Mitzenmacher, *Cuckoo
  Filter: Practically Better Than Bloom*, CoNEXT 2014.
  https://dl.acm.org/doi/10.1145/2674005.2674994
  (PDF: https://www.cs.cmu.edu/~binfan/papers/conext14_cuckoofilter.pdf)
- **S41** R. Pagh, F. F. Rodler, *Cuckoo Hashing*, BRICS RS-01-32, 2001.
  https://www.brics.dk/RS/01/32/BRICS-RS-01-32.pdf
- **S42** T. Kraska, A. Beutel, E. H. Chi, J. Dean, N. Polyzotis, *The Case
  for Learned Index Structures*, SIGMOD 2018.
  https://arxiv.org/abs/1712.01208
- **S43** J. Ding et al., *ALEX: An Updatable Adaptive Learned Index*,
  SIGMOD 2020.
  https://dl.acm.org/doi/10.1145/3318464.3389711
- **S44** P. Ferragina, G. Vinciguerra, *The PGM-index: a fully-dynamic
  compressed learned index with provable worst-case bounds*, PVLDB 13(8),
  2020.
  http://www.vldb.org/pvldb/vol13/p1162-ferragina.pdf
- **S45** D. E. Knuth, *The Art of Computer Programming, Vol. 3: Sorting and
  Searching*, §6.4 (hashing).
  https://www-cs-faculty.stanford.edu/~knuth/taocp.html
- **S46** A. C.-C. Yao, *Should Tables Be Sorted?*, JACM 28(3), 1981.
  https://dl.acm.org/doi/10.1145/322261.322274
- **S47** M. L. Fredman, J. Komlós, E. Szemerédi, *Storing a Sparse Table with
  O(1) Worst Case Access Time*, JACM 31(3), 1984.
  https://dl.acm.org/doi/10.1145/828.1884
- **S48** L. Carter, R. Floyd, J. Gill, G. Markowsky, M. Wegman, *Exact and
  approximate membership in little space*, STOC 1978.
  https://dl.acm.org/doi/10.1145/800133.804332
- **S49** M. Dietzfelbinger, R. Pagh, *Succinct data structures for retrieval
  and membership*, 2008.
  https://arxiv.org/abs/0803.3693
- **S50** *Optimal Non-Adaptive Cell Probe Dictionaries and Hashing*,
  ICALP 2024.
  https://drops.dagstuhl.de/entities/document/10.4230/LIPIcs.ICALP.2024.104
- **S51** *Cell probe complexity – a survey*.
  http://www.cs.umd.edu/~gasarch/BLOGPAPERS/cellprobesurvey.pdf
