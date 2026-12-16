//! File-offset to data-offset extent map.
//!
//! Extents are kept sorted by file offset and never overlap. Every public
//! mutation is fallible in its allocation: resources are reserved before any
//! state changes, so an allocation failure leaves the map untouched.

use alloc::vec::Vec;
use core::cmp::{self, Ordering};

/// Engine-level error, mapped to an errno by the kernel shim.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// An allocation needed for the operation failed.
    NoMem,
    /// A file or data range overflowed `u64`.
    Overflow,
}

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

/// A piece of a requested file range: mapped data or a hole.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Segment {
    pub foff: u64,
    /// Data offset for a mapped segment, `None` for a hole.
    pub doff: Option<u64>,
    pub len: u64,
}

/// Extent map with fallible mutation.
#[derive(Default)]
pub struct ExtentMap {
    extents: Vec<Extent>,
}

impl ExtentMap {
    pub const fn new() -> Self {
        Self {
            extents: Vec::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.extents.len()
    }

    pub fn is_empty(&self) -> bool {
        self.extents.is_empty()
    }

    /// Extents in file-offset order.
    pub fn extents(&self) -> impl Iterator<Item = Extent> + '_ {
        self.extents.iter().copied()
    }

    /// Mapped data offset and remaining mapped length at `foff`, if any.
    pub fn lookup(&self, foff: u64) -> Option<(u64, u64)> {
        let i = self.extents.partition_point(|e| e.foff <= foff);
        if i == 0 {
            return None;
        }
        let e = self.extents[i - 1];
        if foff < e.end() {
            Some((e.doff + (foff - e.foff), e.end() - foff))
        } else {
            None
        }
    }

    /// Cover `[foff, foff + len)` exactly with mapped segments and holes.
    pub fn segments(&self, foff: u64, len: u64) -> Segments<'_> {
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
        let split = self.extents.iter().any(|e| e.foff < foff && e.end() > end);
        self.extents
            .try_reserve(1 + usize::from(split))
            .map_err(|_| Error::NoMem)?;

        let mut i = 0;
        while i < self.extents.len() {
            let e = self.extents[i];
            let eend = e.end();
            match (e.foff.cmp(&foff), eend.cmp(&end)) {
                _ if eend <= foff || e.foff >= end => i += 1,
                (Ordering::Less, Ordering::Greater) => {
                    self.extents[i].len = foff - e.foff;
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
                    self.extents[i].len = foff - e.foff;
                    i += 1;
                }
                (_, Ordering::Greater) => {
                    self.extents[i] = Extent {
                        foff: end,
                        doff: e.doff + (end - e.foff),
                        len: eend - end,
                    };
                    i += 1;
                }
                _ => {
                    self.extents.remove(i);
                }
            }
        }

        let at = self.extents.partition_point(|e| e.foff < foff);
        self.extents.insert(at, Extent { foff, doff, len });
        self.merge_neighbors(at);
        debug_assert!(self.invariants_hold());
        Ok(())
    }

    /// Drop everything at or past `size`, trimming the extent that straddles
    /// it. Does not allocate.
    pub fn truncate(&mut self, size: u64) {
        let keep = self.extents.partition_point(|e| e.foff < size);
        self.extents.truncate(keep);
        if let Some(e) = self.extents.last_mut() {
            if e.end() > size {
                e.len = size - e.foff;
                if e.len == 0 {
                    self.extents.pop();
                }
            }
        }
        debug_assert!(self.invariants_hold());
    }

    fn merge_neighbors(&mut self, mut i: usize) {
        if i > 0 && self.extents[i - 1].mergeable(&self.extents[i]) {
            let e = self.extents.remove(i);
            self.extents[i - 1].len += e.len;
            i -= 1;
        }
        if i + 1 < self.extents.len() && self.extents[i].mergeable(&self.extents[i + 1]) {
            let e = self.extents.remove(i + 1);
            self.extents[i].len += e.len;
        }
    }

    fn invariants_hold(&self) -> bool {
        let mut prev_end = 0;
        for (i, e) in self.extents.iter().enumerate() {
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

/// Iterator over the exact cover of a file range.
pub struct Segments<'a> {
    map: &'a ExtentMap,
    idx: usize,
    pos: u64,
    end: u64,
}

impl Iterator for Segments<'_> {
    type Item = Segment;

    fn next(&mut self) -> Option<Segment> {
        if self.pos >= self.end {
            return None;
        }
        let extents = &self.map.extents;
        while self.idx < extents.len() && extents[self.idx].end() <= self.pos {
            self.idx += 1;
        }
        let (doff, next) = match extents.get(self.idx) {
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
