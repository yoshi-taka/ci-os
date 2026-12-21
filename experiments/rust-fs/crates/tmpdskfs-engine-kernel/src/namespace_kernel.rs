//! Namespace storage for the kernel: chunked slabs and hash tables.
//!
//! The namespace semantics live in `tmpdskfs-engine`; this module only supplies
//! storage:
//! - nodes in a [`ChunkedVec<Node>`] with a reuse free list,
//! - names in a [`NameArena`] over [`ChunkedVec<u8>`],
//! - directory tables in one [`ChunkedVec<Child>`] carved by a buddy
//!   allocator, so tables grow by doubling and freed tables are reused.
//!
//! Each [`ChunkedVec`] keeps only a small inline directory; further index
//! chunks come from the kernel on demand. No global allocator is involved
//! and every growth is fallible.

use core::ops::{Deref, DerefMut};

use tmpdskfs_engine::name_arena::NameArena;
use tmpdskfs_engine::namespace::{
    Child, NamespaceOver, Node, NodeStore, SlotStore, TableStore,
};
use tmpdskfs_engine::{Error, Result};

use crate::chunked::{ChunkSource, ChunkedVec};

fn get_u64(raw: &[u8], off: usize) -> u64 {
    debug_assert!(off + 8 <= raw.len());
    // Safety: callers bound the source; the kernel build has no panic
    // handlers, so this is a raw load rather than a checked slice.
    u64::from_le(unsafe { core::ptr::read_unaligned(raw.as_ptr().add(off) as *const u64) })
}

fn put_u64(dst: &mut [u8], off: usize, v: u64) {
    debug_assert!(off + 8 <= dst.len());
    // Safety: see get_u64.
    unsafe { core::ptr::write_unaligned(dst.as_mut_ptr().add(off) as *mut u64, v.to_le()) }
}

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

    fn alloc<S: ChunkSource, const I: usize, const X: usize>(
        &mut self,
        mem: &mut ChunkedVec<S, Child, I, X>,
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

    fn free<S: ChunkSource, const I: usize, const X: usize>(
        &mut self,
        mem: &mut ChunkedVec<S, Child, I, X>,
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
                    .is_some_and(|c| c.meta == free_tag(o));
            if !is_free {
                return self.push(mem, o, a);
            }
            let next = mem.get(buddy).map(|c| c.ino).unwrap_or(0);
            self.unlink(mem, o, buddy, next);
            a = core::cmp::min(a, buddy);
            o += 1;
        }
    }

    fn total(&self) -> usize {
        self.total
    }

    /// Slots currently on the free lists (walked only for measurements).
    fn free_slots<S: ChunkSource, const I: usize, const X: usize>(
        &self,
        mem: &ChunkedVec<S, Child, I, X>,
    ) -> usize {
        let mut sum = 0;
        for o in MIN_ORDER..=MAX_ORDER {
            let mut cur = self.free.get(o as usize).copied().unwrap_or(0);
            let mut guard = 0;
            while cur != 0 && guard <= self.total {
                sum += 1usize << o;
                cur = mem.get((cur - 1) as usize).map(|c| c.ino as u64).unwrap_or(0);
                guard += 1;
            }
        }
        sum
    }

    fn push<S: ChunkSource, const I: usize, const X: usize>(
        &mut self,
        mem: &mut ChunkedVec<S, Child, I, X>,
        order: u8,
        off: usize,
    ) -> Result<()> {
        debug_assert_eq!(off & ((1usize << order) - 1), 0, "aligned buddy");
        let head = self.free.get(order as usize).copied().unwrap_or(0);
        if let Some(s) = mem.get_mut(off) {
            *s = Child::free_header(free_tag(order), head as u32, 0);
        } else {
            return Err(Error::Invalid);
        }
        if head != 0 {
            if let Some(h) = mem.get_mut((head - 1) as usize) {
                h.set_free_prev(off as u32 + 1);
            }
        }
        if let Some(h) = self.free.get_mut(order as usize) {
            *h = off as u64 + 1;
        }
        Ok(())
    }

    /// Remove a block from its free list. `next` uses the `offset + 1`
    /// encoding (0 = end), as stored in the block header.
    fn unlink<S: ChunkSource, const I: usize, const X: usize>(
        &mut self,
        mem: &mut ChunkedVec<S, Child, I, X>,
        order: u8,
        off: usize,
        next: u32,
    ) {
        let prev = mem.get(off).map(|c| c.free_prev()).unwrap_or(0);
        if prev == 0 {
            if let Some(h) = self.free.get_mut(order as usize) {
                *h = next as u64;
            }
        } else if let Some(p) = mem.get_mut(prev as usize - 1) {
            p.ino = next;
        }
        if next != 0 {
            if let Some(n) = mem.get_mut(next as usize - 1) {
                n.set_free_prev(prev);
            }
        }
    }

    fn clear<S: ChunkSource, const I: usize, const X: usize>(
        &mut self,
        mem: &mut ChunkedVec<S, Child, I, X>,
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

/// Node slots from a chunked slab, with a LIFO reuse free list.
///
/// Handles are dense slab indices, so inode numbers are dense too; a freed
/// handle is only reusable after `free`, and the namespace treats a slot
/// with `nlink == 0 && opens == 0` as dead.
pub struct ChunkedNodes<S: ChunkSource, const INLINE: usize, const INDEX: usize> {
    nodes: ChunkedVec<S, Node, INLINE, INDEX>,
    free: ChunkedVec<S, u32, 4, 8>,
    /// Reuse freed handles (default) or hand out fresh ones forever.
    /// Reuse bounds memory under churn; monotonic numbering avoids ever
    /// repeating an ino, at the cost of memory proportional to creates.
    reuse: bool,
}

impl<S: ChunkSource + Clone, const INLINE: usize, const INDEX: usize>
    ChunkedNodes<S, INLINE, INDEX>
{
    pub fn new(src: S) -> Self {
        Self {
            nodes: ChunkedVec::new(src.clone()),
            free: ChunkedVec::new(src),
            reuse: true,
        }
    }

    pub fn set_reuse(&mut self, on: bool) {
        self.reuse = on;
    }

    pub fn chunks(&self) -> usize {
        self.nodes.chunks()
    }

    /// Image: reuse flag, node store, free-list store.
    pub fn image_len(&self) -> usize {
        8 + self.nodes.image_len() + self.free.image_len()
    }

    pub fn image_write(&self, dst: &mut [u8]) -> usize {
        if dst.len() < self.image_len() {
            return 0;
        }
        put_u64(dst, 0, self.reuse as u64);
        let a = self.nodes.image_write(&mut dst[8..]);
        let b = self.free.image_write(&mut dst[8 + a..]);
        if a == 0 || b == 0 {
            return 0;
        }
        8 + a + b
    }

    pub fn image_read(
        &mut self,
        base: *mut u8,
        span: usize,
        off: usize,
    ) -> Result<usize> {
        if base.is_null() || span < off + 8 {
            return Err(Error::Invalid);
        }
        // Safety: the caller owns [base, base + span); these views are
        // metadata only and disjoint from the data chunk ranges.
        let reuse = get_u64(unsafe { core::slice::from_raw_parts(base.add(off), 8) }, 0) != 0;
        let head = unsafe { core::slice::from_raw_parts(base.add(off + 8), 24) };
        let nspan = ChunkedVec::<S, Node, INLINE, INDEX>::image_span_meta(head)?;
        self.nodes.image_read(base, span, off + 8)?;
        let used = self.free.image_read(base, span, off + 8 + nspan)?;
        self.reuse = reuse;
        Ok(8 + nspan + used)
    }
}

impl<S: ChunkSource + Clone, const INLINE: usize, const INDEX: usize> NodeStore
    for ChunkedNodes<S, INLINE, INDEX>
{
    fn alloc(&mut self, node: Node) -> Result<u32> {
        let h = match if self.reuse { self.free.len() } else { 0 } {
            0 => {
                let h = self.nodes.len();
                self.nodes.push(node)?;
                h
            }
            n => {
                let h = self.free.remove_at(n - 1).ok_or(Error::NoMem)? as usize;
                match self.nodes.get_mut(h) {
                    Some(slot) => *slot = node,
                    None => return Err(Error::Invalid),
                }
                h
            }
        };
        u32::try_from(h).map_err(|_| Error::NoMem)
    }

    fn get(&self, h: u32) -> Option<&Node> {
        self.nodes.get(h as usize)
    }

    fn get_mut(&mut self, h: u32) -> Option<&mut Node> {
        self.nodes.get_mut(h as usize)
    }

    fn free(&mut self, h: u32) {
        if !self.reuse {
            return;
        }
        // Best effort: a failed push leaks the slot, never the data.
        let _ = self.free.push(h);
    }

    fn image_len(&self) -> usize {
        ChunkedNodes::image_len(self)
    }

    fn image_write(&self, dst: &mut [u8]) -> usize {
        ChunkedNodes::image_write(self, dst)
    }

    fn image_read(
        &mut self,
        base: *mut u8,
        span: usize,
        off: usize,
    ) -> Result<usize> {
        ChunkedNodes::image_read(self, base, span, off)
    }
}

/// Directory tables carved out of one chunked child array.
pub struct ChunkedTables<S: ChunkSource, const INLINE: usize, const INDEX: usize> {
    mem: ChunkedVec<S, Child, INLINE, INDEX>,
    buddy: Buddy,
}

impl<S: ChunkSource + Clone, const INLINE: usize, const INDEX: usize>
    ChunkedTables<S, INLINE, INDEX>
{
    pub const fn new(src: S) -> Self {
        Self {
            mem: ChunkedVec::new(src),
            buddy: Buddy::new(),
        }
    }

    pub fn chunks(&self) -> usize {
        self.mem.chunks()
    }

    /// `(arena slots, free slots)`: amplification is `arena / live slots`.
    pub fn arena(&self) -> (usize, usize) {
        (self.buddy.total(), self.buddy.free_slots(&self.mem))
    }

    /// Image: table slots, buddy total and per-order free heads. Free-block
    /// chains live inside the slots, so no extra table is needed.
    pub fn image_len(&self) -> usize {
        self.mem.image_len() + 8 * (1 + MAX_ORDER as usize + 1)
    }

    pub fn image_write(&self, dst: &mut [u8]) -> usize {
        if dst.len() < self.image_len() {
            return 0;
        }
        let n = self.mem.image_write(dst);
        if n == 0 {
            return 0;
        }
        put_u64(dst, n, self.buddy.total as u64);
        for (o, v) in self.buddy.free.iter().enumerate() {
            put_u64(dst, n + 8 * (o + 1), *v);
        }
        self.image_len()
    }

    pub fn image_read(
        &mut self,
        base: *mut u8,
        span: usize,
        off: usize,
    ) -> Result<usize> {
        if base.is_null() || span < off + 24 {
            return Err(Error::Invalid);
        }
        // Safety: metadata views only; see ChunkedNodes::image_read.
        let head = unsafe { core::slice::from_raw_parts(base.add(off), 24) };
        let mspan = ChunkedVec::<S, Child, INLINE, INDEX>::image_span_meta(head)?;
        let tail = 8 * (1 + MAX_ORDER as usize + 1);
        if span < off + mspan + tail {
            return Err(Error::Invalid);
        }
        self.mem.image_read(base, span, off)?;
        let scal = unsafe { core::slice::from_raw_parts(base.add(off + mspan), tail) };
        let total = usize::try_from(get_u64(scal, 0)).map_err(|_| Error::Overflow)?;
        if total % (1 << MIN_ORDER) != 0 {
            return Err(Error::Invalid);
        }
        let mut free = [0u64; MAX_ORDER as usize + 1];
        for (o, v) in free.iter_mut().enumerate() {
            *v = get_u64(scal, 8 * (o + 1));
            if *v > total as u64 {
                return Err(Error::Invalid);
            }
        }
        self.buddy.total = total;
        self.buddy.free = free;
        Ok(mspan + tail)
    }
}

impl<S: ChunkSource + Clone, const INLINE: usize, const INDEX: usize> TableStore
    for ChunkedTables<S, INLINE, INDEX>
{
    fn alloc(&mut self, min: usize) -> Result<u64> {
        let need = min.max(1 << MIN_ORDER).next_power_of_two();
        let order = need.trailing_zeros() as u8;
        self.buddy.alloc(&mut self.mem, order)
    }

    #[inline]
    fn cap(&self, t: u64) -> usize {
        if t == 0 {
            0
        } else {
            1usize << order_of(t)
        }
    }

    #[inline]
    fn get(&self, t: u64, i: usize) -> Option<Child> {
        if t == 0 {
            return None;
        }
        let order = order_of(t);
        if i >= (1usize << order) {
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

    fn image_len(&self) -> usize {
        ChunkedTables::image_len(self)
    }

    fn image_write(&self, dst: &mut [u8]) -> usize {
        ChunkedTables::image_write(self, dst)
    }

    fn image_read(
        &mut self,
        base: *mut u8,
        span: usize,
        off: usize,
    ) -> Result<usize> {
        ChunkedTables::image_read(self, base, span, off)
    }
}

/// 4-byte hash-slot tables from a chunked slab, carved by a buddy
/// allocator. Free blocks carry their order tag and doubly linked list in
/// the first three slots (the minimum block is 8 slots / 32 bytes).
pub struct ChunkedSlots<S: ChunkSource, const INLINE: usize, const INDEX: usize> {
    mem: ChunkedVec<S, u32, INLINE, INDEX>,
    free: [u64; MAX_ORDER as usize + 1],
    total: usize,
}

const SLOT_FREE_BASE: u32 = 0xffff_0000;

fn slot_free_tag(order: u8) -> u32 {
    SLOT_FREE_BASE | order as u32
}

impl<S: ChunkSource + Clone, const INLINE: usize, const INDEX: usize>
    ChunkedSlots<S, INLINE, INDEX>
{
    pub const fn new(src: S) -> Self {
        Self {
            mem: ChunkedVec::new(src),
            free: [0; MAX_ORDER as usize + 1],
            total: 0,
        }
    }

    pub fn chunks(&self) -> usize {
        self.mem.chunks()
    }

    /// Logical slots reserved in the chunked table arena.
    pub fn slots(&self) -> usize {
        self.mem.len()
    }

    fn push(&mut self, order: u8, off: usize) -> Result<()> {
        let head = self.free.get(order as usize).copied().unwrap_or(0);
        let tag = slot_free_tag(order);
        let Some(a) = self.mem.get_mut(off) else {
            return Err(Error::Invalid);
        };
        *a = if head > u32::MAX as u64 { 0 } else { head as u32 };
        if let Some(b) = self.mem.get_mut(off + 1) {
            *b = 0;
        } else {
            return Err(Error::Invalid);
        }
        if let Some(c) = self.mem.get_mut(off + 2) {
            *c = tag;
        } else {
            return Err(Error::Invalid);
        }
        if head != 0 {
            let h = head as usize - 1;
            if let Some(p) = self.mem.get_mut(h + 1) {
                *p = off as u32 + 1;
            } else {
                return Err(Error::Invalid);
            }
        }
        if let Some(f) = self.free.get_mut(order as usize) {
            *f = off as u64 + 1;
        }
        Ok(())
    }

    fn unlink(&mut self, order: u8, off: usize) {
        let next = self.mem.get(off).copied().unwrap_or(0);
        let prev = self.mem.get(off + 1).copied().unwrap_or(0);
        if prev == 0 {
            if let Some(f) = self.free.get_mut(order as usize) {
                *f = next as u64;
            }
        } else if let Some(p) = self.mem.get_mut(prev as usize - 1) {
            *p = next;
        }
        if next != 0 {
            if let Some(n) = self.mem.get_mut(next as usize - 1 + 1) {
                *n = prev;
            }
        }
    }

    fn clear(&mut self, off: usize, order: u8) {
        let n = 1usize << order;
        for i in 0..n {
            if let Some(s) = self.mem.get_mut(off + i) {
                *s = 0;
            }
        }
    }

    fn alloc_order(&mut self, order: u8) -> Result<u64> {
        if order < MIN_ORDER || order > MAX_ORDER {
            return Err(Error::NoMem);
        }
        for o in order..=MAX_ORDER {
            if self.free.get(o as usize).copied().unwrap_or(0) != 0 {
                let off = (self.free[o as usize] - 1) as usize;
                self.unlink(o, off);
                let cur = off;
                let mut co = o;
                while co > order {
                    co -= 1;
                    let buddy = cur + (1usize << co);
                    self.push(co, buddy)?;
                }
                self.clear(cur, order);
                return Ok(pack(order, cur));
            }
        }
        let need = 1usize << order;
        let aligned = self.total.div_ceil(need) * need;
        let new_total = core::cmp::max(self.total.saturating_mul(2), aligned + need);
        if new_total > (1usize << 31) {
            return Err(Error::NoMem);
        }
        while self.mem.len() < new_total {
            self.mem.push(0)?;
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
            self.push(o, off)?;
            off += 1usize << o;
            size -= 1usize << o;
        }
        self.total = new_total;
        for o in order..=MAX_ORDER {
            if self.free.get(o as usize).copied().unwrap_or(0) != 0 {
                return self.alloc_order(order);
            }
        }
        Err(Error::NoMem)
    }

    fn free_order(&mut self, order: u8, off: usize) -> Result<()> {
        if order < MIN_ORDER || order > MAX_ORDER || off >= self.total {
            return Err(Error::Invalid);
        }
        let mut o = order;
        let mut a = off;
        loop {
            if o >= MAX_ORDER {
                return self.push(o, a);
            }
            let buddy = a ^ (1usize << o);
            let is_free = buddy < self.total
                && self
                    .mem
                    .get(buddy + 2)
                    .is_some_and(|c| *c == slot_free_tag(o));
            if !is_free {
                return self.push(o, a);
            }
            self.unlink(o, buddy);
            a = core::cmp::min(a, buddy);
            o += 1;
        }
    }
}

impl<S: ChunkSource + Clone, const INLINE: usize, const INDEX: usize> SlotStore
    for ChunkedSlots<S, INLINE, INDEX>
{
    fn alloc(&mut self, min: usize) -> Result<u64> {
        let need = min.max(1 << MIN_ORDER).next_power_of_two();
        let order = need.trailing_zeros() as u8;
        self.alloc_order(order)
    }

    fn cap(&self, t: u64) -> usize {
        if t == 0 {
            0
        } else {
            1usize << order_of(t)
        }
    }

    fn get(&self, t: u64, i: usize) -> u32 {
        if t == 0 || i >= self.cap(t) {
            return 0;
        }
        self.mem.get(off_of(t) + i).copied().unwrap_or(0)
    }

    fn set(&mut self, t: u64, i: usize, v: u32) {
        if t == 0 || i >= self.cap(t) {
            return;
        }
        if let Some(s) = self.mem.get_mut(off_of(t) + i) {
            *s = v;
        }
    }

    fn free(&mut self, t: u64) {
        if t == 0 {
            return;
        }
        let _ = self.free_order(order_of(t), off_of(t));
    }
}

/// The three kernel stores together, kept as one movable value.
///
/// Each const pair is `(inline chunks, index chunks)` for one store; see
/// [`ChunkedVec::chunk_limit`]. The value stays small because the chunk
/// directories are inline only up to these counts.
pub struct KernelNamespace<
    S: ChunkSource + Clone,
    const NODE_INLINE: usize,
    const NODE_INDEX: usize,
    const TABLE_INLINE: usize,
    const TABLE_INDEX: usize,
    const NAME_INLINE: usize,
    const NAME_INDEX: usize,
> {
    ns: NamespaceOver<
        ChunkedNodes<S, NODE_INLINE, NODE_INDEX>,
        ChunkedTables<S, TABLE_INLINE, TABLE_INDEX>,
        ChunkedVec<S, u8, NAME_INLINE, NAME_INDEX>,
    >,
}

impl<
        S: ChunkSource + Clone,
        const NODE_INLINE: usize,
        const NODE_INDEX: usize,
        const TABLE_INLINE: usize,
        const TABLE_INDEX: usize,
        const NAME_INLINE: usize,
        const NAME_INDEX: usize,
    > KernelNamespace<
        S,
        NODE_INLINE,
        NODE_INDEX,
        TABLE_INLINE,
        TABLE_INDEX,
        NAME_INLINE,
        NAME_INDEX,
    >
{
    /// `src` must be a handle to shared chunk storage: clones allocate from
    /// the same pool (the C shim in the kernel is such a handle).
    pub fn new(src: S) -> Result<Self> {
        let nodes = ChunkedNodes::new(src.clone());
        let tables = ChunkedTables::new(src.clone());
        let names = NameArena::new(ChunkedVec::new(src));
        Ok(Self {
            ns: NamespaceOver::with_stores(nodes, tables, names)?,
        })
    }
}

impl<
        S: ChunkSource + Clone,
        const NODE_INLINE: usize,
        const NODE_INDEX: usize,
        const TABLE_INLINE: usize,
        const TABLE_INDEX: usize,
        const NAME_INLINE: usize,
        const NAME_INDEX: usize,
    > Deref
    for KernelNamespace<
        S,
        NODE_INLINE,
        NODE_INDEX,
        TABLE_INLINE,
        TABLE_INDEX,
        NAME_INLINE,
        NAME_INDEX,
    >
{
    type Target = NamespaceOver<
        ChunkedNodes<S, NODE_INLINE, NODE_INDEX>,
        ChunkedTables<S, TABLE_INLINE, TABLE_INDEX>,
        ChunkedVec<S, u8, NAME_INLINE, NAME_INDEX>,
    >;

    fn deref(&self) -> &Self::Target {
        &self.ns
    }
}

impl<
        S: ChunkSource + Clone,
        const NODE_INLINE: usize,
        const NODE_INDEX: usize,
        const TABLE_INLINE: usize,
        const TABLE_INDEX: usize,
        const NAME_INLINE: usize,
        const NAME_INDEX: usize,
    > DerefMut
    for KernelNamespace<
        S,
        NODE_INLINE,
        NODE_INDEX,
        TABLE_INLINE,
        TABLE_INDEX,
        NAME_INLINE,
        NAME_INDEX,
    >
{
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.ns
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::vec::Vec;

    /// One isolated bump arena per test: sharing one counter makes tests
    /// order-dependent (and cargo may run them serially).
    macro_rules! arena_src {
        ($name:ident, $chunks:expr) => {
            mod $name {
                use super::*;

                const CHUNKS: usize = $chunks;
                static USED: AtomicUsize = AtomicUsize::new(0);
                static mut ARENA: [core::mem::MaybeUninit<u64>; $chunks * 512] =
                    [const { core::mem::MaybeUninit::uninit() }; $chunks * 512];

                #[derive(Clone)]
                pub struct Src;

                impl ChunkSource for Src {
                    fn chunk(&mut self, bytes: usize) -> Option<core::ptr::NonNull<u8>> {
                        assert_eq!(bytes, crate::chunked::CHUNK_BYTES);
                        let i = USED.fetch_add(1, Ordering::Relaxed);
                        if i >= CHUNKS {
                            return None;
                        }
                        let base = unsafe { core::ptr::addr_of_mut!(ARENA[0]) } as *mut u8;
                        // Safety: each index is handed out once, single-threaded.
                        core::ptr::NonNull::new(unsafe {
                            base.add(i * crate::chunked::CHUNK_BYTES)
                        })
                    }
                }
            }
        };
    }

    arena_src!(buddy_fixed, 64);
    arena_src!(buddy_random, 1024);
    arena_src!(churn, 128);

    fn overlaps(a: (u8, usize), b: (u8, usize)) -> bool {
        let (a0, a1) = (a.1, a.1 + (1usize << a.0));
        let (b0, b1) = (b.1, b.1 + (1usize << b.0));
        a0 < b1 && b0 < a1
    }

    #[test]
    fn buddy_blocks_never_overlap_across_split_merge_and_reuse() {
        let mut mem = ChunkedVec::<buddy_fixed::Src, Child, 64, 0>::new(buddy_fixed::Src);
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
    fn reuse_bounds_memory_under_churn_where_monotonic_grows() {
        fn churn(reuse: bool) -> usize {
            let mut nodes = ChunkedNodes::<churn::Src, 8, 32>::new(churn::Src);
            nodes.set_reuse(reuse);
            for _ in 0..2000 {
                let h = nodes.alloc(Node::new(1, tmpdskfs_engine::namespace::Kind::File)).unwrap();
                nodes.free(h);
            }
            nodes.chunks()
        }
        let reused = churn(true);
        let monotonic = churn(false);
        assert!(
            monotonic > reused * 4,
            "monotonic {monotonic} vs reused {reused} chunks"
        );
    }

    #[test]
    fn random_alloc_free_never_overlaps() {
        let mut mem = ChunkedVec::<buddy_random::Src, Child, 4096, 0>::new(buddy_random::Src);
        let mut b = Buddy::new();
        let mut owner = vec![false; 1 << 21];
        let mut live: Vec<u64> = Vec::new();
        let mut rng = 0x2545_f491_4f6c_dd1du64;
        let steps = if cfg!(miri) { 200 } else { 50_000 };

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
