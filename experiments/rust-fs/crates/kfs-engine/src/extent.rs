//! File-offset to data-offset extent map.
//!
//! Extents are kept sorted by file offset and never overlap. Every public
//! mutation is fallible in its allocation: resources are reserved before any
//! state changes, so an allocation failure leaves the map untouched.
//!
//! The storage is generic (`ExtentStore`): `Vec<Extent>` in userspace and a
//! kernel-provided chunked store in the module, with the same algorithm.

use alloc::vec::Vec;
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
    fn len(&self) -> usize;
    fn get(&self, i: usize) -> Option<Extent>;
    fn set(&mut self, i: usize, e: Extent);
    fn try_reserve(&mut self, extra: usize) -> Result<(), Error>;
    fn insert(&mut self, i: usize, e: Extent);
    fn remove(&mut self, i: usize);
    fn truncate(&mut self, n: usize);

    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl ExtentStore for Vec<Extent> {
    fn len(&self) -> usize {
        <[Extent]>::len(self)
    }

    fn get(&self, i: usize) -> Option<Extent> {
        <[Extent]>::get(self, i).copied()
    }

    fn set(&mut self, i: usize, e: Extent) {
        if let Some(s) = <[Extent]>::get_mut(self, i) {
            *s = e;
        }
    }

    fn try_reserve(&mut self, extra: usize) -> Result<(), Error> {
        Vec::try_reserve(self, extra).map_err(|_| Error::NoMem)
    }

    fn insert(&mut self, i: usize, e: Extent) {
        if i <= <[Extent]>::len(self) {
            Vec::insert(self, i, e);
        }
    }

    fn remove(&mut self, i: usize) {
        if i < <[Extent]>::len(self) {
            Vec::remove(self, i);
        }
    }

    fn truncate(&mut self, n: usize) {
        Vec::truncate(self, n);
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
pub struct ExtentMap<S: ExtentStore = Vec<Extent>> {
    extents: S,
}

impl ExtentMap<Vec<Extent>> {
    pub const fn new() -> Self {
        Self {
            extents: Vec::new(),
        }
    }
}

impl<S: ExtentStore> ExtentMap<S> {
    pub fn from_store(extents: S) -> Self {
        Self { extents }
    }

    pub fn len(&self) -> usize {
        self.extents.len()
    }

    pub fn is_empty(&self) -> bool {
        self.extents.is_empty()
    }

    /// Extents in file-offset order.
    pub fn extents(&self) -> Extents<'_, S> {
        Extents { map: self, idx: 0 }
    }

    /// Mapped data offset and remaining mapped length at `foff`, if any.
    pub fn lookup(&self, foff: u64) -> Option<(u64, u64)> {
        let i = self.upper_bound(|e| e.foff <= foff);
        if i == 0 {
            return None;
        }
        let e = self.extents.get(i - 1)?;
        if foff < e.end() {
            Some((e.doff + (foff - e.foff), e.end() - foff))
        } else {
            None
        }
    }

    /// Cover `[foff, foff + len)` exactly with mapped segments and holes.
    pub fn segments(&self, foff: u64, len: u64) -> Segments<'_, S> {
        let end = foff.saturating_add(len);
        Segments {
            map: self,
            idx: 0,
            pos: foff,
            end,
        }
    }

    /// Install a mapping, newest wins: older extents overlapping the range are
    /// trimmed, split or removed. On `Err` the map is unchanged.
    pub fn insert(&mut self, foff: u64, doff: u64, len: u64) -> Result<(), Error> {
        if len == 0 {
            return Ok(());
        }
        let end = foff.checked_add(len).ok_or(Error::Overflow)?;
        doff.checked_add(len).ok_or(Error::Overflow)?;

        // At most one new extent plus at most one split of an extent that
        // strictly contains the range. Reserve both before mutating.
        let split = (0..self.extents.len())
            .filter_map(|i| self.extents.get(i))
            .any(|e| e.foff < foff && e.end() > end);
        self.extents
            .try_reserve(1 + usize::from(split))
            .map_err(|_| Error::NoMem)?;

        let mut i = 0;
        while i < self.extents.len() {
            let e = match self.extents.get(i) {
                Some(e) => e,
                None => break,
            };
            let eend = e.end();
            match (e.foff.cmp(&foff), eend.cmp(&end)) {
                _ if eend <= foff || e.foff >= end => i += 1,
                (Ordering::Less, Ordering::Greater) => {
                    self.extents.set(
                        i,
                        Extent {
                            len: foff - e.foff,
                            ..e
                        },
                    );
                    self.extents.insert(
                        i + 1,
                        Extent {
                            foff: end,
                            doff: e.doff + (end - e.foff),
                            len: eend - end,
                        },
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
                    );
                    i += 1;
                }
                _ => {
                    self.extents.remove(i);
                }
            }
        }

        let at = self.upper_bound(|e| e.foff < foff);
        self.extents.insert(at, Extent { foff, doff, len });
        self.merge_neighbors(at);
        debug_assert!(self.invariants_hold());
        Ok(())
    }

    /// Drop everything at or past `size`, trimming the extent that straddles
    /// it. Does not allocate.
    pub fn truncate(&mut self, size: u64) {
        let mut keep = 0;
        while keep < self.extents.len() {
            match self.extents.get(keep) {
                Some(e) if e.foff < size => keep += 1,
                _ => break,
            }
        }
        self.extents.truncate(keep);
        if keep > 0 {
            if let Some(e) = self.extents.get(keep - 1) {
                if e.end() > size {
                    let nlen = size - e.foff;
                    if nlen == 0 {
                        self.extents.truncate(keep - 1);
                    } else {
                        self.extents.set(keep - 1, Extent { len: nlen, ..e });
                    }
                }
            }
        }
        debug_assert!(self.invariants_hold());
    }

    /// First index where `pred` is false, assuming a monotone predicate.
    fn upper_bound(&self, mut pred: impl FnMut(Extent) -> bool) -> usize {
        let mut lo = 0;
        let mut hi = self.extents.len();

        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.extents.get(mid) {
                Some(e) if pred(e) => lo = mid + 1,
                _ => hi = mid,
            }
        }
        lo
    }

    fn merge_neighbors(&mut self, mut i: usize) {
        let prev = i.checked_sub(1).and_then(|p| {
            let a = self.extents.get(p)?;
            let b = self.extents.get(i)?;
            a.mergeable(&b).then_some(p)
        });
        if let Some(p) = prev {
            let a = match self.extents.get(p) {
                Some(a) => a,
                None => return,
            };
            let b = match self.extents.get(i) {
                Some(b) => b,
                None => return,
            };
            self.extents.set(
                p,
                Extent {
                    len: a.len + b.len,
                    ..a
                },
            );
            self.extents.remove(i);
            i = p;
        }
        let next = {
            let a = match self.extents.get(i) {
                Some(a) => a,
                None => return,
            };
            self.extents
                .get(i + 1)
                .and_then(|b| a.mergeable(&b).then_some(i + 1))
        };
        if let Some(q) = next {
            let a = match self.extents.get(i) {
                Some(a) => a,
                None => return,
            };
            let b = match self.extents.get(q) {
                Some(b) => b,
                None => return,
            };
            self.extents.set(
                i,
                Extent {
                    len: a.len + b.len,
                    ..a
                },
            );
            self.extents.remove(q);
        }
    }

    fn invariants_hold(&self) -> bool {
        let mut prev_end = 0;
        for i in 0..self.extents.len() {
            let e = match self.extents.get(i) {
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
    idx: usize,
}

impl<S: ExtentStore> Iterator for Extents<'_, S> {
    type Item = Extent;

    fn next(&mut self) -> Option<Extent> {
        let e = self.map.extents.get(self.idx)?;
        self.idx += 1;
        Some(e)
    }
}

/// Iterator over the exact cover of a file range.
pub struct Segments<'a, S: ExtentStore> {
    map: &'a ExtentMap<S>,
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
            .get(self.idx)
            .is_some_and(|e| e.end() <= self.pos)
        {
            self.idx += 1;
        }
        let (doff, next) = match self.map.extents.get(self.idx) {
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
