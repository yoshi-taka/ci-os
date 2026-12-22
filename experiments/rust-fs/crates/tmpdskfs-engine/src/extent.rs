//! File-offset to data-offset extent map.
//!
//! Extents are kept sorted by file offset and never overlap. Every public
//! mutation is fallible in its allocation: resources are reserved before any
//! state changes, so an allocation failure leaves the map untouched.
//!
//! The storage is generic (`ExtentStore`): `Vec<Extent>` in userspace and a
//! kernel-provided chunked store in the module, with the same algorithm.
//! A store may need a context to reach its memory (the kernel store needs the
//! mount id for its per-mount extent arena); it is passed through every
//! operation instead of being kept in module-wide state.

use core::cmp::{self, Ordering};

use crate::Error;

/// One contiguous mapping: `len` bytes at file offset `foff` live at data
/// offset `doff`. `foff + len` and `doff + len` never overflow inside a map.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Extent {
    pub foff: u64,
    pub doff: u64,
    pub len: u64,
}

impl Extent {
    /// End of the file range. Only meaningful for extents held by a map.
    pub fn end(&self) -> u64 {
        self.foff + self.len
    }

    fn mergeable(&self, next: &Extent) -> bool {
        self.foff + self.len == next.foff && self.doff + self.len == next.doff
    }
}

/// Storage backing an `ExtentMap`. Implementations must behave like an
/// indexable sequence; `ExtentMap` only uses the operations below.
pub trait ExtentStore {
    /// Handle needed to reach the store's memory. `()` when the store owns it.
    type Ctx;

    fn len(&self) -> usize;
    fn get(&self, i: usize, ctx: &Self::Ctx) -> Option<Extent>;
    fn set(&mut self, i: usize, e: Extent, ctx: &Self::Ctx);
    fn try_reserve(&mut self, extra: usize, ctx: &Self::Ctx) -> Result<(), Error>;
    fn insert(&mut self, i: usize, e: Extent, ctx: &Self::Ctx);
    fn remove(&mut self, i: usize, ctx: &Self::Ctx);
    fn truncate(&mut self, n: usize, ctx: &Self::Ctx);

    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A piece of a requested file range: mapped data or a hole.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Segment {
    pub foff: u64,
    /// Data offset for a mapped segment, `None` for a hole.
    pub doff: Option<u64>,
    pub len: u64,
}

/// Extent map with fallible mutation.
pub struct ExtentMap<S: ExtentStore> {
    extents: S,
}

impl<S: ExtentStore> ExtentMap<S> {
    pub const fn from_store(extents: S) -> Self {
        Self { extents }
    }

    pub fn len(&self) -> usize {
        self.extents.len()
    }

    /// The backing store (for measurements and lifetime management).
    pub fn store(&self) -> &S {
        &self.extents
    }

    pub fn store_mut(&mut self) -> &mut S {
        &mut self.extents
    }

    pub fn is_empty(&self) -> bool {
        self.extents.is_empty()
    }

    /// Extents in file-offset order.
    pub fn extents_ctx<'a>(&'a self, ctx: &'a S::Ctx) -> Extents<'a, S> {
        Extents {
            map: self,
            ctx,
            idx: 0,
        }
    }

    /// Mapped data offset and remaining mapped length at `foff`, if any.
    pub fn lookup_ctx(&self, foff: u64, ctx: &S::Ctx) -> Option<(u64, u64)> {
        let i = self.upper_bound_ctx(|e| e.foff <= foff, ctx);
        if i == 0 {
            return None;
        }
        let e = self.extents.get(i - 1, ctx)?;
        if foff < e.end() {
            Some((e.doff + (foff - e.foff), e.end() - foff))
        } else {
            None
        }
    }

    /// Cover `[foff, foff + len)` exactly with mapped segments and holes.
    pub fn segments_ctx<'a>(
        &'a self,
        foff: u64,
        len: u64,
        ctx: &'a S::Ctx,
    ) -> Segments<'a, S> {
        let end = foff.saturating_add(len);
        // Start at the first extent whose end is past foff. `next()` used to
        // walk from index 0 on every call, so an append/read on a file with
        // many non-contiguous extents rescanned all earlier extents. Extents
        // are sorted by foff with increasing positive ends, so upper_bound
        // finds the start in O(log n) without changing iterator semantics.
        let idx = self.upper_bound_ctx(|e| e.end() <= foff, ctx);
        Segments {
            map: self,
            ctx,
            idx,
            pos: foff,
            end,
        }
    }

    /// Install a mapping, newest wins: older extents overlapping the range are
    /// trimmed, split or removed. On `Err` the map is unchanged.
    pub fn insert_ctx(
        &mut self,
        foff: u64,
        doff: u64,
        len: u64,
        ctx: &S::Ctx,
    ) -> Result<(), Error> {
        if len == 0 {
            return Ok(());
        }
        let end = foff.checked_add(len).ok_or(Error::Overflow)?;
        doff.checked_add(len).ok_or(Error::Overflow)?;

        let n = self.extents.len();
        if n > 0 {
            if let Some(last) = self.extents.get(n - 1, ctx) {
                if foff >= last.end() {
                    // Append/contiguous extension fast path: no scan across
                    // existing extents and no split search.
                    self.extents.try_reserve(1, ctx)?;
                    if foff == last.end() && doff == last.doff + last.len {
                        self.extents.set(
                            n - 1,
                            Extent {
                                len: last.len + len,
                                ..last
                            },
                            ctx,
                        );
                    } else {
                        self.extents.insert(n, Extent { foff, doff, len }, ctx);
                    }
                    return Ok(());
                }
            }
        }

        // Only extents in [start, stop) can overlap [foff, end): ends and
        // starts are both monotone because extents never overlap. Limit the
        // split check and trimming loop to that window instead of scanning
        // every earlier extent on each overwrite/relink write.
        let start = self.upper_bound_ctx(|e| e.end() <= foff, ctx);
        let stop = self.upper_bound_ctx(|e| e.foff < end, ctx);
        let split = start < stop
            && self
                .extents
                .get(start, ctx)
                .is_some_and(|e| e.foff < foff && e.end() > end);
        self.extents
            .try_reserve(1 + usize::from(split), ctx)
            .map_err(|_| Error::NoMem)?;

        let mut i = start;
        while i < self.extents.len() {
            let e = match self.extents.get(i, ctx) {
                Some(e) => e,
                None => break,
            };
            if e.foff >= end {
                break;
            }
            let eend = e.end();
            match (e.foff.cmp(&foff), eend.cmp(&end)) {
                (Ordering::Less, Ordering::Greater) => {
                    self.extents.set(
                        i,
                        Extent {
                            len: foff - e.foff,
                            ..e
                        },
                        ctx,
                    );
                    self.extents.insert(
                        i + 1,
                        Extent {
                            foff: end,
                            doff: e.doff + (end - e.foff),
                            len: eend - end,
                        },
                        ctx,
                    );
                    i += 2;
                }
                (Ordering::Less, _) => {
                    self.extents.set(
                        i,
                        Extent {
                            len: foff - e.foff,
                            ..e
                        },
                        ctx,
                    );
                    i += 1;
                }
                (_, Ordering::Greater) => {
                    self.extents.set(
                        i,
                        Extent {
                            foff: end,
                            doff: e.doff + (end - e.foff),
                            len: eend - end,
                        },
                        ctx,
                    );
                    i += 1;
                }
                _ => {
                    self.extents.remove(i, ctx);
                }
            }
        }

        let at = self.upper_bound_ctx(|e| e.foff < foff, ctx);
        self.extents.insert(at, Extent { foff, doff, len }, ctx);
        self.merge_neighbors_ctx(at, ctx);
        debug_assert!(self.invariants_hold_ctx(ctx));
        Ok(())
    }

    /// Drop everything at or past `size`, trimming the extent that straddles
    /// it. Does not allocate.
    pub fn truncate_ctx(&mut self, size: u64, ctx: &S::Ctx) {
        let keep = self.upper_bound_ctx(|e| e.foff < size, ctx);
        self.extents.truncate(keep, ctx);
        if keep > 0 {
            if let Some(e) = self.extents.get(keep - 1, ctx) {
                if e.end() > size {
                    let nlen = size - e.foff;
                    if nlen == 0 {
                        self.extents.truncate(keep - 1, ctx);
                    } else {
                        self.extents.set(keep - 1, Extent { len: nlen, ..e }, ctx);
                    }
                }
            }
        }
        debug_assert!(self.invariants_hold_ctx(ctx));
    }

    /// Remove `[start, end)` from the map. Extents that straddle a boundary
    /// are split; data outside the range keeps its file and backing offsets.
    /// Reserves the one slot a split can need before mutating, so an
    /// allocation failure leaves the map unchanged.
    pub fn punch_ctx(&mut self, start: u64, end: u64, ctx: &S::Ctx) -> Result<(), Error> {
        if start >= end {
            return Ok(());
        }
        self.extents.try_reserve(1, ctx)?;
        let mut i = self.upper_bound_ctx(|e| e.end() <= start, ctx);
        while i < self.extents.len() {
            let Some(e) = self.extents.get(i, ctx) else {
                break;
            };
            if e.foff >= end {
                break;
            }
            let eend = e.end();
            if e.foff < start {
                // Keep the head, then handle any tail in the same extent.
                self.extents
                    .set(i, Extent { len: start - e.foff, ..e }, ctx);
                if eend > end {
                    self.extents.insert(
                        i + 1,
                        Extent {
                            foff: end,
                            doff: e.doff + (end - e.foff),
                            len: eend - end,
                        },
                        ctx,
                    );
                    break;
                }
                i += 1;
            } else if eend > end {
                self.extents.set(
                    i,
                    Extent {
                        foff: end,
                        doff: e.doff + (end - e.foff),
                        len: eend - end,
                    },
                    ctx,
                );
                break;
            } else {
                self.extents.remove(i, ctx);
            }
        }
        debug_assert!(self.invariants_hold_ctx(ctx));
        Ok(())
    }

    /// First index where `pred` is false, assuming a monotone predicate.
    fn upper_bound_ctx(&self, mut pred: impl FnMut(Extent) -> bool, ctx: &S::Ctx) -> usize {
        let mut lo = 0;
        let mut hi = self.extents.len();

        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.extents.get(mid, ctx) {
                Some(e) if pred(e) => lo = mid + 1,
                _ => hi = mid,
            }
        }
        lo
    }

    fn merge_neighbors_ctx(&mut self, mut i: usize, ctx: &S::Ctx) {
        let prev = i.checked_sub(1).and_then(|p| {
            let a = self.extents.get(p, ctx)?;
            let b = self.extents.get(i, ctx)?;
            a.mergeable(&b).then_some(p)
        });
        if let Some(p) = prev {
            let a = match self.extents.get(p, ctx) {
                Some(a) => a,
                None => return,
            };
            let b = match self.extents.get(i, ctx) {
                Some(b) => b,
                None => return,
            };
            self.extents.set(
                p,
                Extent {
                    len: a.len + b.len,
                    ..a
                },
                ctx,
            );
            self.extents.remove(i, ctx);
            i = p;
        }
        let next = {
            let a = match self.extents.get(i, ctx) {
                Some(a) => a,
                None => return,
            };
            self.extents
                .get(i + 1, ctx)
                .and_then(|b| a.mergeable(&b).then_some(i + 1))
        };
        if let Some(q) = next {
            let a = match self.extents.get(i, ctx) {
                Some(a) => a,
                None => return,
            };
            let b = match self.extents.get(q, ctx) {
                Some(b) => b,
                None => return,
            };
            self.extents.set(
                i,
                Extent {
                    len: a.len + b.len,
                    ..a
                },
                ctx,
            );
            self.extents.remove(q, ctx);
        }
    }

    fn invariants_hold_ctx(&self, ctx: &S::Ctx) -> bool {
        let mut prev_end = 0;
        for i in 0..self.extents.len() {
            let e = match self.extents.get(i, ctx) {
                Some(e) => e,
                None => return false,
            };
            if e.len == 0
                || e.foff.checked_add(e.len).is_none()
                || e.doff.checked_add(e.len).is_none()
            {
                return false;
            }
            if i > 0 && e.foff < prev_end {
                return false;
            }
            prev_end = e.end();
        }
        true
    }
}

/// Stores that own their memory use `()` as the context; keep the original
/// call shape for them (userspace tests, the Vec-backed engine).
impl<S: ExtentStore<Ctx = ()>> ExtentMap<S> {
    pub fn extents(&self) -> Extents<'_, S> {
        self.extents_ctx(&())
    }

    pub fn lookup(&self, foff: u64) -> Option<(u64, u64)> {
        self.lookup_ctx(foff, &())
    }

    pub fn segments(&self, foff: u64, len: u64) -> Segments<'_, S> {
        self.segments_ctx(foff, len, &())
    }

    pub fn insert(&mut self, foff: u64, doff: u64, len: u64) -> Result<(), Error> {
        self.insert_ctx(foff, doff, len, &())
    }

    pub fn truncate(&mut self, size: u64) {
        self.truncate_ctx(size, &())
    }

    pub fn punch(&mut self, start: u64, end: u64) -> Result<(), Error> {
        self.punch_ctx(start, end, &())
    }
}

impl<S: ExtentStore + Default> Default for ExtentMap<S> {
    fn default() -> Self {
        Self {
            extents: S::default(),
        }
    }
}

/// Iterator over a map's extents.
pub struct Extents<'a, S: ExtentStore> {
    map: &'a ExtentMap<S>,
    ctx: &'a S::Ctx,
    idx: usize,
}

impl<S: ExtentStore> Iterator for Extents<'_, S> {
    type Item = Extent;

    fn next(&mut self) -> Option<Extent> {
        let e = self.map.extents.get(self.idx, self.ctx)?;
        self.idx += 1;
        Some(e)
    }
}

/// Iterator over the exact cover of a file range.
pub struct Segments<'a, S: ExtentStore> {
    map: &'a ExtentMap<S>,
    ctx: &'a S::Ctx,
    idx: usize,
    pos: u64,
    end: u64,
}

impl<S: ExtentStore> Iterator for Segments<'_, S> {
    type Item = Segment;

    fn next(&mut self) -> Option<Segment> {
        if self.pos >= self.end {
            return None;
        }
        while self
            .map
            .extents
            .get(self.idx, self.ctx)
            .is_some_and(|e| e.end() <= self.pos)
        {
            self.idx += 1;
        }
        let (doff, next) = match self.map.extents.get(self.idx, self.ctx) {
            Some(e) if e.foff <= self.pos => (Some(e.doff + (self.pos - e.foff)), e.end()),
            Some(e) => (None, e.foff),
            None => (None, self.end),
        };
        let len = cmp::min(next - self.pos, self.end - self.pos);
        let seg = Segment {
            foff: self.pos,
            doff,
            len,
        };
        self.pos += len;
        Some(seg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;
    use core::cell::Cell;

    #[derive(Default)]
    struct VecStore {
        extents: Vec<Extent>,
        gets: Cell<usize>,
    }

    impl ExtentStore for VecStore {
        type Ctx = ();

        fn len(&self) -> usize {
            self.extents.len()
        }

        fn get(&self, i: usize, _ctx: &()) -> Option<Extent> {
            self.gets.set(self.gets.get() + 1);
            self.extents.as_slice().get(i).copied()
        }

        fn set(&mut self, i: usize, e: Extent, _ctx: &()) {
            self.extents[i] = e;
        }

        fn try_reserve(&mut self, extra: usize, _ctx: &()) -> Result<(), Error> {
            self.extents.try_reserve(extra).map_err(|_| Error::NoMem)
        }

        fn insert(&mut self, i: usize, e: Extent, _ctx: &()) {
            self.extents.insert(i, e);
        }

        fn remove(&mut self, i: usize, _ctx: &()) {
            self.extents.remove(i);
        }

        fn truncate(&mut self, n: usize, _ctx: &()) {
            self.extents.truncate(n);
        }
    }

    #[test]
    fn segments_start_at_first_extent_past_foff() {
        let mut map = ExtentMap::from_store(VecStore::default());
        for i in 0..100u64 {
            map.insert(i * 4096, 1_000_000 + i * 8192, 4096).unwrap();
        }
        let segs = map.segments_ctx(50 * 4096, 10 * 4096, &());
        assert_eq!(segs.idx, 50);
        let first = map
            .segments_ctx(50 * 4096, 10 * 4096, &())
            .next()
            .unwrap();
        assert_eq!(first.foff, 50 * 4096);
        assert_eq!(first.doff, Some(1_000_000 + 50 * 8192));
        assert_eq!(first.len, 4096);
        let all = map.segments_ctx(0, 100 * 4096, &());
        assert_eq!(all.idx, 0);
    }

    #[test]
    fn overwrite_touches_only_overlapping_extents() {
        let mut map = ExtentMap::from_store(VecStore::default());
        for i in 0..1000u64 {
            map.insert(i * 4096, 1_000_000 + i * 8192, 4096).unwrap();
        }
        map.extents.gets.set(0);
        let off = 500 * 4096 + 100;
        map.insert(off, 9_000_000, 8192).unwrap();
        // Debug builds' internal invariant check adds one full pass (1000
        // gets); old code additionally scanned every extent twice.
        assert!(
            map.extents.gets.get() < 1300,
            "unexpected extent scan: {}",
            map.extents.gets.get()
        );
        assert!(map.invariants_hold_ctx(&()));
    }

    #[test]
    fn punch_splits_removes_and_keeps_offsets() {
        let mut map = ExtentMap::from_store(VecStore::default());
        map.insert(0, 1000, 4096).unwrap();
        map.insert(8192, 5000, 8192).unwrap();
        map.insert(16384, 9000, 16384).unwrap();

        // Split the first extent: head and tail keep their mapping.
        map.punch(1024, 2048).unwrap();
        assert_eq!(map.lookup(0), Some((1000, 1024)));
        assert_eq!(map.lookup(1024), None);
        assert_eq!(map.lookup(2048), Some((1000 + 2048, 4096 - 2048)));
        assert!(map.invariants_hold_ctx(&()));

        // Remove a whole extent plus the head of the next one.
        map.punch(8192, 20000).unwrap();
        assert_eq!(map.lookup(8192), None);
        assert_eq!(
            map.lookup(20000),
            Some((9000 + (20000 - 16384), 16384 - (20000 - 16384)))
        );
        assert_eq!(map.lookup(0), Some((1000, 1024)));
        assert!(map.invariants_hold_ctx(&()));

        // Punching past the end is a no-op.
        map.punch(1 << 40, 1 << 41).unwrap();
        assert_eq!(map.lookup(0), Some((1000, 1024)));
        assert!(map.invariants_hold_ctx(&()));
    }
}
