//! Fallible byte arena for names, with intrusive size-class free lists.
//!
//! Free ranges store their own header, so the arena needs no side table and
//! works over any byte storage (`Vec<u8>` in userspace, `ChunkedVec` in the
//! kernel). Allocation and free are O(1): a range goes on the list for its
//! power-of-two class, and an allocation splits a larger block if needed.
//! Coalescing is deliberately absent: scanning one global free list was
//! quadratic once many small holes existed (1M unlinks, measured).

use core::cmp::Ordering;

use crate::{Error, Result};

pub const NIL: u32 = u32::MAX;
const HDR: u32 = 8;
/// Size classes: 8, 16, 32, ... 256 bytes (names are at most 255).
const NCLASS: usize = 6;

fn class_for(len: u32) -> usize {
    let mut c = 0;
    while (HDR << c) < len.max(HDR) {
        c += 1;
    }
    c.min(NCLASS - 1)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NameRange {
    pub off: u32,
    pub len: u32,
}

/// Byte-addressed storage used by the arena.
pub trait ByteStorage {
    fn len(&self) -> usize;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn try_reserve(&mut self, extra: usize) -> Result<()>;
    fn resize(&mut self, new_len: usize, value: u8);
    fn get(&self, off: usize) -> Option<u8>;
    fn set(&mut self, off: usize, value: u8);

    /// Bulk byte access; defaults preserve the per-byte behavior.
    fn read_bytes(&self, off: usize, dst: &mut [u8]) -> bool {
        for (i, slot) in dst.iter_mut().enumerate() {
            match self.get(off + i) {
                Some(b) => *slot = b,
                None => return false,
            }
        }
        true
    }

    fn write_bytes(&mut self, off: usize, src: &[u8]) -> bool {
        for (i, b) in src.iter().enumerate() {
            if self.get(off + i).is_none() {
                return false;
            }
            self.set(off + i, *b);
        }
        true
    }

    fn append_bytes(&mut self, src: &[u8]) -> bool {
        if self.try_reserve(src.len()).is_err() {
            return false;
        }
        let off = self.len();
        self.resize(off + src.len(), 0);
        self.write_bytes(off, src)
    }

    fn slice_bytes(&self, _off: usize, _len: usize) -> Option<&[u8]> {
        None
    }

    /// Checkpoint image support. Stores that cannot be imaged keep the
    /// defaults and the arena reports `Invalid`.
    fn image_len(&self) -> usize {
        0
    }
    fn image_write(&self, _dst: &mut [u8]) -> usize {
        0
    }
    fn image_read(&mut self, _base: *mut u8, _span: usize, _off: usize) -> Result<usize> {
        Err(Error::Invalid)
    }

    /// Little-endian u32 inside the image; 0 when the storage cannot read it.
    fn image_u32(&self, _base: *mut u8, _off: usize) -> u32 {
        0
    }
}

#[cfg(not(kernel_build))]
impl ByteStorage for alloc::vec::Vec<u8> {
    fn len(&self) -> usize {
        <[u8]>::len(self)
    }

    fn try_reserve(&mut self, extra: usize) -> Result<()> {
        alloc::vec::Vec::try_reserve(self, extra).map_err(|_| Error::NoMem)
    }

    fn resize(&mut self, new_len: usize, value: u8) {
        alloc::vec::Vec::resize(self, new_len, value);
    }

    fn get(&self, off: usize) -> Option<u8> {
        <[u8]>::get(self, off).copied()
    }

    fn set(&mut self, off: usize, value: u8) {
        if let Some(s) = <[u8]>::get_mut(self, off) {
            *s = value;
        }
    }

    fn read_bytes(&self, off: usize, dst: &mut [u8]) -> bool {
        let Some(src) = <[u8]>::get(self, off..off.saturating_add(dst.len())) else {
            return false;
        };
        dst.copy_from_slice(src);
        true
    }

    fn write_bytes(&mut self, off: usize, src: &[u8]) -> bool {
        let Some(dst) = <[u8]>::get_mut(self, off..off.saturating_add(src.len())) else {
            return false;
        };
        dst.copy_from_slice(src);
        true
    }

    fn append_bytes(&mut self, src: &[u8]) -> bool {
        alloc::vec::Vec::extend_from_slice(self, src);
        true
    }

    fn slice_bytes(&self, off: usize, len: usize) -> Option<&[u8]> {
        <[u8]>::get(self, off..off.checked_add(len)?)
    }
}

pub struct NameArena<S: ByteStorage> {
    store: S,
    free_head: [u32; NCLASS],
}

impl<S: ByteStorage> NameArena<S> {
    pub const fn new(store: S) -> Self {
        Self {
            store,
            free_head: [NIL; NCLASS],
        }
    }

    pub fn storage(&self) -> &S {
        &self.store
    }

    pub fn storage_mut(&mut self) -> &mut S {
        &mut self.store
    }

    /// Image: byte store followed by the per-class free-list heads.
    pub fn image_len(&self) -> usize {
        self.store.image_len() + NCLASS * 4
    }

    pub fn image_write(&self, dst: &mut [u8]) -> usize {
        let n = self.store.image_write(dst);

        if n == 0 || dst.len() < n + NCLASS * 4 {
            return 0;
        }
        for (i, h) in self.free_head.iter().enumerate() {
            if let Some(slot) = dst.get_mut(n + i * 4..n + i * 4 + 4) {
                for (j, byte) in h.to_le_bytes().iter().enumerate() {
                    if let Some(s) = slot.get_mut(j) {
                        *s = *byte;
                    }
                }
            }
        }
        n + NCLASS * 4
    }

    pub fn image_read(
        &mut self,
        base: *mut u8,
        span: usize,
        off: usize,
    ) -> Result<usize> {
        let used = self.store.image_read(base, span, off)?;
        let tail = NCLASS * 4;

        if base.is_null() || span < off + used + tail {
            return Err(Error::Invalid);
        }
        for (i, h) in self.free_head.iter_mut().enumerate() {
            *h = self.store.image_u32(base, off + used + i * 4);
        }
        Ok(used + NCLASS * 4)
    }

    /// Copy `name` into the arena, reusing a free range when possible.
    pub fn alloc(&mut self, name: &[u8]) -> Result<NameRange> {
        let need = u32::try_from(name.len()).map_err(|_| Error::Invalid)?;
        if need == 0 {
            return Err(Error::Invalid);
        }
        let mut cls = class_for(need);
        while cls < NCLASS {
            // A class covers a range of lengths, so a block may still be too
            // small: walk the list and unlink the first fit.
            let mut prev = NIL;
            let mut cur = self.free_head[cls];
            while cur != NIL {
                let (next, len) = self.header(cur);
                if len >= need {
                    if prev == NIL {
                        self.free_head[cls] = next;
                    } else {
                        self.set_next(prev, next);
                    }
                    let rest = len - need;
                    if rest >= HDR {
                        let roff = cur + need;
                        let rc = class_for(rest);
                        let rhead = self.free_head[rc];
                        self.write_header(roff, rhead, rest);
                        self.free_head[rc] = roff;
                    }
                    if !self.write(cur as usize, name) {
                        return Err(Error::NoMem);
                    }
                    return Ok(NameRange {
                        off: cur,
                        len: need,
                    });
                }
                prev = cur;
                cur = next;
            }
            cls += 1;
        }
        let off = u32::try_from(self.store.len()).map_err(|_| Error::NoMem)?;
        let end = usize::try_from(off.checked_add(need).ok_or(Error::NoMem)?)
            .map_err(|_| Error::NoMem)?;
        self.store.try_reserve(need as usize)?;
        if !self.store.append_bytes(name) || self.store.len() != end {
            return Err(Error::NoMem);
        }
        Ok(NameRange { off, len: need })
    }

    /// Return a range; ranges shorter than a header are dropped.
    pub fn free(&mut self, r: NameRange) {
        if r.len < HDR {
            return;
        }
        let c = class_for(r.len);
        let head = self.free_head[c];
        self.write_header(r.off, head, r.len);
        self.free_head[c] = r.off;
    }

    /// Compare a stored name with `name` (binary-search friendly).
    pub fn cmp(&self, r: NameRange, name: &[u8]) -> Ordering {
        if let Some(s) = self.slice_ref(r) {
            return s.cmp(name);
        }
        let n = r.len as usize;
        let m = core::cmp::min(n, name.len());
        for i in 0..m {
            let (Some(a), Some(&b)) = (self.store.get(r.off as usize + i), name.get(i)) else {
                break;
            };
            match a.cmp(&b) {
                Ordering::Equal => {}
                o => return o,
            }
        }
        n.cmp(&name.len())
    }

    /// Compare two stored names.
    pub fn cmp_range(&self, a: NameRange, b: NameRange) -> Ordering {
        if let (Some(sa), Some(sb)) = (self.slice_ref(a), self.slice_ref(b)) {
            return sa.cmp(sb);
        }
        let an = a.len as usize;
        let bn = b.len as usize;
        let n = core::cmp::min(an, bn);
        for i in 0..n {
            let (Some(x), Some(y)) = (
                self.store.get(a.off as usize + i),
                self.store.get(b.off as usize + i),
            ) else {
                break;
            };
            match x.cmp(&y) {
                Ordering::Equal => {}
                o => return o,
            }
        }
        an.cmp(&bn)
    }

    /// Copy a stored name into `out`.
    pub fn get(&self, r: NameRange, out: &mut [u8]) -> bool {
        if out.len() < r.len as usize {
            return false;
        }
        if let Some(s) = self.slice_ref(r) {
            out[..s.len()].copy_from_slice(s);
            return true;
        }
        self.store
            .read_bytes(r.off as usize, &mut out[..r.len as usize])
    }

    /// Zero-copy view into a stored name when it lies in one chunk.
    pub fn slice_ref(&self, r: NameRange) -> Option<&[u8]> {
        self.store.slice_bytes(r.off as usize, r.len as usize)
    }

    /// FNV-1a hash of a stored name without per-byte storage dispatch.
    pub fn hash(&self, r: NameRange) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        if let Some(s) = self.slice_ref(r) {
            for &b in s {
                h ^= b as u64;
                h = h.wrapping_mul(0x100_0000_01b3);
            }
            return h;
        }
        let n = r.len as usize;
        for i in 0..n {
            if let Some(b) = self.store.get(r.off as usize + i) {
                h ^= b as u64;
                h = h.wrapping_mul(0x100_0000_01b3);
            }
        }
        h
    }

    fn header(&self, off: u32) -> (u32, u32) {
        let mut raw = [0u8; 8];
        let ok = self.store.read_bytes(off as usize, &mut raw);
        if !ok {
            return (0, 0);
        }
        let next = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
        let len = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
        (next, len)
    }

    fn set_next(&mut self, off: u32, next: u32) {
        if !self
            .store
            .write_bytes(off as usize, &next.to_le_bytes())
        {
            self.store.set(off as usize, next as u8);
        }
    }

    fn write_header(&mut self, off: u32, next: u32, len: u32) {
        let mut raw = [0u8; 8];
        raw[..4].copy_from_slice(&next.to_le_bytes());
        raw[4..].copy_from_slice(&len.to_le_bytes());
        let _ = self.store.write_bytes(off as usize, &raw);
    }

    fn write(&mut self, off: usize, data: &[u8]) -> bool {
        self.store.write_bytes(off, data)
    }

    /// Free-list occupancy: (blocks, bytes) currently reusable in the arena.
    /// Walk-only (no hot-path cost); stops on a corrupt/cyclic list.
    pub fn free_stats(&self) -> (usize, usize) {
        let mut blocks = 0usize;
        let mut bytes = 0usize;
        let limit = self.store.len() / HDR as usize + 1;
        for cls in 0..NCLASS {
            let mut cur = self.free_head[cls];
            let mut guard = 0usize;
            while cur != NIL && guard < limit {
                let (next, len) = self.header(cur);
                if len < HDR {
                    break;
                }
                blocks += 1;
                bytes += len as usize;
                cur = next;
                guard += 1;
            }
        }
        (blocks, bytes)
    }
}

impl<S: ByteStorage + AsRef<[u8]>> NameArena<S> {
    /// Zero-copy view of a stored name, when the storage exposes its bytes.
    pub fn slice(&self, r: NameRange) -> Option<&[u8]> {
        let end = (r.off as usize).checked_add(r.len as usize)?;
        self.store.as_ref().get(r.off as usize..end)
    }
}
