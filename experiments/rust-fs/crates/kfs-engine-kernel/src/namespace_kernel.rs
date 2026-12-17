//! Namespace storage for the kernel: typed pools and chunked hash tables.
//!
//! The namespace semantics live in `kfs-engine`; this module only supplies
//! storage:
//! - nodes in a [`Pool`] of fixed-size slots (one chunk source per type),
//! - names in a [`NameArena`] over [`ChunkedVec<u8>`],
//! - directory tables in one [`ChunkedVec<Child>`] carved by a buddy
//!   allocator, so tables grow by doubling and freed tables are reused.
//!
//! No global allocator is involved and every growth is fallible.

use core::ops::{Deref, DerefMut};

use kfs_engine::name_arena::NameArena;
use kfs_engine::namespace::{Child, NamespaceOver, Node, NodeStore, TableStore};
use kfs_engine::pool::{ChunkSource as PoolSource, Pool};
use kfs_engine::{Error, Result};

use crate::chunked::{ChunkSource, ChunkedVec};

/// Free buddy block headers encode their order: `name_len` is
/// `FREE_BASE | order`, distinct from empty (0), tombstone (`u16::MAX`) and
/// any live name length (<= 255). Storing the order is what makes a merge
/// check exact: a header from a larger free block at the buddy offset must
/// not be mistaken for an order-matching buddy. Free-list links are
/// `offset + 1` in `name_off` (previous) and `ino` (next); 0 ends a list.
const FREE_BASE: u16 = 0xf000;

fn free_tag(order: u8) -> u16 {
    FREE_BASE | order as u16
}

const MIN_ORDER: u8 = 3; // 8 slots
/// Largest table is 2^31 slots; offsets are u32.
const MAX_ORDER: u8 = 31;

fn pack(order: u8, off: usize) -> u64 {
    ((order as u64) << 32) | off as u64
}

fn order_of(t: u64) -> u8 {
    (t >> 32) as u8
}

fn off_of(t: u64) -> usize {
    (t & 0xffff_ffff) as usize
}

/// Buddy allocator over slots of one [`ChunkedVec`]. Free lists are
/// doubly linked through the free blocks themselves, so split, merge and
/// removal are O(1).
struct Buddy {
    /// Head offset + 1 per order (0 = empty).
    free: [u64; MAX_ORDER as usize + 1],
    /// Slots ensured so far; always a multiple of 2^MIN_ORDER.
    total: usize,
}

impl Buddy {
    const fn new() -> Self {
        Self {
            free: [0; MAX_ORDER as usize + 1],
            total: 0,
        }
    }

    fn alloc<S: ChunkSource, const M: usize>(
        &mut self,
        mem: &mut ChunkedVec<S, Child, M>,
        order: u8,
    ) -> Result<u64> {
        if order < MIN_ORDER || order > MAX_ORDER {
            return Err(Error::NoMem);
        }
        for o in order..=MAX_ORDER {
            if self.free.get(o as usize).copied().unwrap_or(0) != 0 {
                let off = (self.free.get(o as usize).copied().unwrap_or(0) - 1) as usize;
                let next = mem.get(off).map(|c| c.ino).unwrap_or(0);
                self.unlink(mem, o, off, next);
                let cur = off;
                let mut co = o;
                while co > order {
                    co -= 1;
                    let buddy = cur + (1usize << co);
                    self.push(mem, co, buddy)?;
                }
                self.clear(mem, cur, order);
                return Ok(pack(order, cur));
            }
        }
        // No free block: grow the arena. The new region must contain one
        // aligned block of the requested order, so make room up to the next
        // aligned boundary plus one block (not merely `total + need`).
        let need = 1usize << order;
        let aligned = self.total.div_ceil(need) * need;
        let new_total = core::cmp::max(self.total.saturating_mul(2), aligned + need);
        if new_total > (1usize << 31) {
            return Err(Error::NoMem);
        }
        while mem.len() < new_total {
            mem.push(Child::EMPTY)?;
        }
        let mut off = self.total;
        let mut size = new_total - self.total;
        while size > 0 {
            let by_size = usize::BITS - 1 - size.leading_zeros();
            let by_align = if off == 0 {
                by_size
            } else {
                off.trailing_zeros()
            };
            let o = core::cmp::min(by_size, by_align) as u8;
            self.push(mem, o, off)?;
            off += 1usize << o;
            size -= 1usize << o;
        }
        self.total = new_total;
        // The requested order now exists (possibly after splitting).
        for o in order..=MAX_ORDER {
            if self.free.get(o as usize).copied().unwrap_or(0) != 0 {
                return self.alloc(mem, order);
            }
        }
        Err(Error::NoMem)
    }

    fn free<S: ChunkSource, const M: usize>(
        &mut self,
        mem: &mut ChunkedVec<S, Child, M>,
        order: u8,
        off: usize,
    ) -> Result<()> {
        if order < MIN_ORDER || order > MAX_ORDER || off >= self.total {
            return Err(Error::Invalid);
        }
        let mut o = order;
        let mut a = off;
        loop {
            if o >= MAX_ORDER {
                return self.push(mem, o, a);
            }
            let buddy = a ^ (1usize << o);
            let is_free = buddy < self.total
                && mem
                    .get(buddy)
                    .is_some_and(|c| c.name_len == free_tag(o));
            if !is_free {
                return self.push(mem, o, a);
            }
            let next = mem.get(buddy).map(|c| c.ino).unwrap_or(0);
            self.unlink(mem, o, buddy, next);
            a = core::cmp::min(a, buddy);
            o += 1;
        }
    }

    fn push<S: ChunkSource, const M: usize>(
        &mut self,
        mem: &mut ChunkedVec<S, Child, M>,
        order: u8,
        off: usize,
    ) -> Result<()> {
        debug_assert_eq!(off & ((1usize << order) - 1), 0, "aligned buddy");
        let head = self.free.get(order as usize).copied().unwrap_or(0);
        if let Some(s) = mem.get_mut(off) {
            *s = Child {
                name_off: 0,
                name_len: free_tag(order),
                ino: head as u32,
            };
        } else {
            return Err(Error::Invalid);
        }
        if head != 0 {
            if let Some(h) = mem.get_mut((head - 1) as usize) {
                h.name_off = off as u32 + 1;
            }
        }
        if let Some(h) = self.free.get_mut(order as usize) {
            *h = off as u64 + 1;
        }
        Ok(())
    }

    /// Remove a block from its free list. `next` uses the `offset + 1`
    /// encoding (0 = end), as stored in the block header.
    fn unlink<S: ChunkSource, const M: usize>(
        &mut self,
        mem: &mut ChunkedVec<S, Child, M>,
        order: u8,
        off: usize,
        next: u32,
    ) {
        let prev = mem.get(off).map(|c| c.name_off).unwrap_or(0);
        if prev == 0 {
            if let Some(h) = self.free.get_mut(order as usize) {
                *h = next as u64;
            }
        } else if let Some(p) = mem.get_mut(prev as usize - 1) {
            p.ino = next;
        }
        if next != 0 {
            if let Some(n) = mem.get_mut(next as usize - 1) {
                n.name_off = prev;
            }
        }
    }

    fn clear<S: ChunkSource, const M: usize>(
        &mut self,
        mem: &mut ChunkedVec<S, Child, M>,
        off: usize,
        order: u8,
    ) {
        for i in 0..(1usize << order) {
            if let Some(s) = mem.get_mut(off + i) {
                *s = Child::EMPTY;
            }
        }
    }
}

/// Node slots from a [`Pool`], one chunk source per node type.
pub struct PoolNodes<S: PoolSource<Node>, const MAX_CHUNKS: usize> {
    pool: Pool<Node, MAX_CHUNKS>,
    src: S,
}

impl<S: PoolSource<Node>, const MAX_CHUNKS: usize> PoolNodes<S, MAX_CHUNKS> {
    pub const fn new(src: S) -> Self {
        Self {
            pool: Pool::new(),
            src,
        }
    }

    pub fn chunks(&self) -> usize {
        self.pool.chunks()
    }
}

impl<S: PoolSource<Node>, const MAX_CHUNKS: usize> NodeStore for PoolNodes<S, MAX_CHUNKS> {
    fn alloc(&mut self, node: Node) -> Result<u32> {
        let h = self.pool.try_alloc(node, &mut self.src)?;
        if h == u32::MAX {
            self.pool.free(h);
            return Err(Error::NoMem);
        }
        Ok(h)
    }

    fn get(&self, h: u32) -> Option<&Node> {
        self.pool.get(h)
    }

    fn get_mut(&mut self, h: u32) -> Option<&mut Node> {
        self.pool.get_mut(h)
    }

    fn free(&mut self, h: u32) {
        self.pool.free(h);
    }
}

impl<S: PoolSource<Node>, const MAX_CHUNKS: usize> Drop for PoolNodes<S, MAX_CHUNKS> {
    fn drop(&mut self) {
        self.pool.release(&mut self.src);
    }
}

/// Directory tables carved out of one chunked child array.
pub struct ChunkedTables<S: ChunkSource, const MAX_CHUNKS: usize> {
    mem: ChunkedVec<S, Child, MAX_CHUNKS>,
    buddy: Buddy,
}

impl<S: ChunkSource, const MAX_CHUNKS: usize> ChunkedTables<S, MAX_CHUNKS> {
    pub const fn new(src: S) -> Self {
        Self {
            mem: ChunkedVec::new(src),
            buddy: Buddy::new(),
        }
    }

    pub fn chunks(&self) -> usize {
        self.mem.chunks()
    }
}

impl<S: ChunkSource, const MAX_CHUNKS: usize> TableStore for ChunkedTables<S, MAX_CHUNKS> {
    fn alloc(&mut self, min: usize) -> Result<u64> {
        let need = min.max(1 << MIN_ORDER).next_power_of_two();
        let order = need.trailing_zeros() as u8;
        self.buddy.alloc(&mut self.mem, order)
    }

    fn cap(&self, t: u64) -> usize {
        if t == 0 {
            0
        } else {
            1usize << order_of(t)
        }
    }

    fn get(&self, t: u64, i: usize) -> Option<Child> {
        if t == 0 || i >= self.cap(t) {
            return None;
        }
        self.mem.get(off_of(t) + i).copied()
    }

    fn set(&mut self, t: u64, i: usize, c: Child) {
        if t == 0 || i >= self.cap(t) {
            return;
        }
        if let Some(s) = self.mem.get_mut(off_of(t) + i) {
            *s = c;
        }
    }

    fn free(&mut self, t: u64) {
        if t == 0 {
            return;
        }
        let _ = self.buddy.free(&mut self.mem, order_of(t), off_of(t));
    }
}

/// The three kernel stores together, kept as one movable value.
pub struct KernelNamespace<
    S: ChunkSource + PoolSource<Node> + Clone,
    const NODE_CHUNKS: usize,
    const TABLE_CHUNKS: usize,
    const NAME_CHUNKS: usize,
> {
    ns: NamespaceOver<
        PoolNodes<S, NODE_CHUNKS>,
        ChunkedTables<S, TABLE_CHUNKS>,
        ChunkedVec<S, u8, NAME_CHUNKS>,
    >,
}

impl<
        S: ChunkSource + PoolSource<Node> + Clone,
        const NODE_CHUNKS: usize,
        const TABLE_CHUNKS: usize,
        const NAME_CHUNKS: usize,
    > KernelNamespace<S, NODE_CHUNKS, TABLE_CHUNKS, NAME_CHUNKS>
{
    /// `src` must be a handle to shared chunk storage: clones allocate from
    /// the same pool (the C shim in the kernel is such a handle).
    pub fn new(src: S) -> Result<Self> {
        let nodes = PoolNodes::new(src.clone());
        let tables = ChunkedTables::new(src.clone());
        let names = NameArena::new(ChunkedVec::new(src));
        Ok(Self {
            ns: NamespaceOver::with_stores(nodes, tables, names)?,
        })
    }
}

impl<
        S: ChunkSource + PoolSource<Node> + Clone,
        const NODE_CHUNKS: usize,
        const TABLE_CHUNKS: usize,
        const NAME_CHUNKS: usize,
    > Deref for KernelNamespace<S, NODE_CHUNKS, TABLE_CHUNKS, NAME_CHUNKS>
{
    type Target = NamespaceOver<
        PoolNodes<S, NODE_CHUNKS>,
        ChunkedTables<S, TABLE_CHUNKS>,
        ChunkedVec<S, u8, NAME_CHUNKS>,
    >;

    fn deref(&self) -> &Self::Target {
        &self.ns
    }
}

impl<
        S: ChunkSource + PoolSource<Node> + Clone,
        const NODE_CHUNKS: usize,
        const TABLE_CHUNKS: usize,
        const NAME_CHUNKS: usize,
    > DerefMut for KernelNamespace<S, NODE_CHUNKS, TABLE_CHUNKS, NAME_CHUNKS>
{
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.ns
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::boxed::Box;
    use std::vec::Vec;

    /// Leaked 4 KiB chunks; the arena lives for the test process.
    struct LeakSource {
        keep: Vec<&'static mut [u64]>,
    }

    impl ChunkSource for LeakSource {
        fn chunk(&mut self, bytes: usize) -> Option<core::ptr::NonNull<u8>> {
            assert_eq!(bytes, crate::chunked::CHUNK_BYTES);
            let b: &'static mut [u64] = Box::leak(Box::new([0u64; 512]));
            let p = core::ptr::NonNull::new(b.as_mut_ptr().cast())?;
            self.keep.push(b);
            Some(p)
        }
    }

    fn overlaps(a: (u8, usize), b: (u8, usize)) -> bool {
        let (a0, a1) = (a.1, a.1 + (1usize << a.0));
        let (b0, b1) = (b.1, b.1 + (1usize << b.0));
        a0 < b1 && b0 < a1
    }

    #[test]
    fn buddy_blocks_never_overlap_across_split_merge_and_reuse() {
        let mut mem =
            ChunkedVec::<LeakSource, Child, 64>::new(LeakSource { keep: Vec::new() });
        let mut b = Buddy::new();
        let mut live: Vec<(u8, usize)> = Vec::new();
        let mut tokens: Vec<u64> = Vec::new();

        for &o in &[3u8, 3, 4, 3, 5, 4, 3, 3, 6, 3, 4, 7, 3, 3] {
            let t = b.alloc(&mut mem, o).unwrap();
            let blk = (order_of(t), off_of(t));
            assert_eq!(blk.0, o);
            assert!(!live.iter().any(|&l| overlaps(l, blk)), "alloc overlap");
            live.push(blk);
            tokens.push(t);
        }

        // Free a scattered third, then reallocate: freed space is reused
        // without ever overlapping a live block.
        for (i, t) in tokens.iter().enumerate() {
            if i % 3 == 0 {
                let blk = (order_of(*t), off_of(*t));
                b.free(&mut mem, blk.0, blk.1).unwrap();
                let at = live.iter().position(|&l| l == blk).unwrap();
                live.swap_remove(at);
            }
        }
        for &o in &[3u8, 4, 3, 5, 6, 3, 3] {
            let t = b.alloc(&mut mem, o).unwrap();
            let blk = (order_of(t), off_of(t));
            assert_eq!(blk.0, o);
            assert!(!live.iter().any(|&l| overlaps(l, blk)), "reuse overlap");
            live.push(blk);
        }
    }
}

#[cfg(test)]
mod buddy_stress {
    use super::*;
    use std::boxed::Box;
    use std::vec::Vec;

    struct LeakSource;

    impl ChunkSource for LeakSource {
        fn chunk(&mut self, bytes: usize) -> Option<core::ptr::NonNull<u8>> {
            assert_eq!(bytes, crate::chunked::CHUNK_BYTES);
            let b: &'static mut [u64] = Box::leak(Box::new([0u64; 512]));
            core::ptr::NonNull::new(b.as_mut_ptr().cast())
        }
    }

    fn overlaps(a: (u8, usize), b: (u8, usize)) -> bool {
        let (a0, a1) = (a.1, a.1 + (1usize << a.0));
        let (b0, b1) = (b.1, b.1 + (1usize << b.0));
        a0 < b1 && b0 < a1
    }

    #[test]
    fn buddy_blocks_never_overlap_across_split_merge_and_reuse() {
        let mut mem =
            ChunkedVec::<LeakSource, Child, 64>::new(LeakSource);
        let mut b = Buddy::new();
        let mut live: Vec<(u8, usize)> = Vec::new();
        let mut tokens: Vec<u64> = Vec::new();

        for &o in &[3u8, 3, 4, 3, 5, 4, 3, 3, 6, 3, 4, 7, 3, 3] {
            let t = b.alloc(&mut mem, o).unwrap();
            let blk = (order_of(t), off_of(t));
            assert_eq!(blk.0, o);
            assert!(!live.iter().any(|&l| overlaps(l, blk)), "alloc overlap");
            live.push(blk);
            tokens.push(t);
        }

        // Free a scattered third, then reallocate: freed space is reused
        // without ever overlapping a live block.
        for (i, t) in tokens.iter().enumerate() {
            if i % 3 == 0 {
                let blk = (order_of(*t), off_of(*t));
                b.free(&mut mem, blk.0, blk.1).unwrap();
                let at = live.iter().position(|&l| l == blk).unwrap();
                live.swap_remove(at);
            }
        }
        for &o in &[3u8, 4, 3, 5, 6, 3, 3] {
            let t = b.alloc(&mut mem, o).unwrap();
            let blk = (order_of(t), off_of(t));
            assert_eq!(blk.0, o);
            assert!(!live.iter().any(|&l| overlaps(l, blk)), "reuse overlap");
            live.push(blk);
        }
    }

    #[test]
    fn random_alloc_free_never_overlaps() {
        let mut mem = ChunkedVec::<LeakSource, Child, 4096>::new(LeakSource);
        let mut b = Buddy::new();
        let mut owner = vec![false; 1 << 21];
        let mut live: Vec<u64> = Vec::new();
        let mut rng = 0x2545_f491_4f6c_dd1du64;

        let steps = if cfg!(miri) { 2_000 } else { 200_000 };
        for step in 0..steps {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            let free = !live.is_empty() && rng % 3 == 0;
            if free {
                let k = (rng as usize >> 8) % live.len();
                let t = live.swap_remove(k);
                let (o, off) = (order_of(t), off_of(t));
                for i in 0..(1usize << o) {
                    assert!(owner[off + i], "double free at step {step}");
                    owner[off + i] = false;
                }
                b.free(&mut mem, o, off).unwrap();
            } else {
                let o = 3 + (rng as u8 >> 3) % 10;
                let t = match b.alloc(&mut mem, o) {
                    Ok(t) => t,
                    // The arena is finite: exhaustion is an expected error,
                    // and alloc must leave it usable.
                    Err(e) => {
                        assert_eq!(e, Error::NoMem);
                        let t = live.pop().unwrap();
                        let (fo, foff) = (order_of(t), off_of(t));
                        for i in 0..(1usize << fo) {
                            owner[foff + i] = false;
                        }
                        b.free(&mut mem, fo, foff).unwrap();
                        let t = b.alloc(&mut mem, 3).unwrap();
                        assert_eq!(order_of(t), 3);
                        break;
                    }
                };
                let (oo, off) = (order_of(t), off_of(t));
                assert_eq!(oo, o);
                for i in 0..(1usize << o) {
                    assert!(!owner[off + i], "overlap at step {step} order {o} off {off}");
                    owner[off + i] = true;
                }
                live.push(t);
            }
        }
    }
}
