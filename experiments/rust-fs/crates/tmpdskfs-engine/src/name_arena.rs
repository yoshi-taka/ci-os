//! Fallible byte arena for names, with fixed 8-byte size-class free lists.
//!
//! Every allocation occupies a fixed class block of 8, 16, ..., 256 bytes
//! (32 classes for names up to 255 B). There are no block headers, no
//! splitting and no coalescing: the first four bytes of a free block store
//! the next free-list link. Allocation and free are O(1) with no free-list
//! scan, and fragmentation is bounded to at most 7 bytes per live name.
//! This works over any byte storage (`Vec<u8>` in userspace, `ChunkedVec`
//! in the kernel).

use core::cmp::Ordering;

use crate::{Error, Result};

pub const NIL: u32 = u32::MAX;

/// Shared word-at-a-time hash for names. Processing 8-byte chunks cuts
/// instructions and serial-multiply dependency versus byte-at-a-time FNV.
/// The final avalanche mixes high bits into the low bits used for table
/// indexing; without it short names sharing their first bytes (e.g.
/// `d00000`..`d03124`) all map to the same bucket and linear probing turns
/// directory inserts quadratic.
#[inline]
pub fn hash_bytes(name: &[u8]) -> u64 {
    const K: u64 = 0x517c_c1b7_2722_0a95;
    let mut h = 0xcbf2_9ce4_8422_2325u64
        ^ (name.len() as u64).wrapping_mul(K);
    let mut chunks = name.chunks_exact(8);
    for c in &mut chunks {
        let mut b = [0u8; 8];
        b.copy_from_slice(c);
        h = (h ^ u64::from_le_bytes(b)).wrapping_mul(K);
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut b = [0u8; 8];
        b[..rem.len()].copy_from_slice(rem);
        h = (h ^ u64::from_le_bytes(b)).wrapping_mul(K);
    }
    // MurmurHash3 fmix64 finalizer (two multiplies, short dependency chain).
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^ (h >> 33)
}
/// Size classes: 8, 16, 24, ..., 256 bytes (32 classes for names <= 255 B).
const NCLASS: usize = 32;

#[inline]
fn class_for(len: u32) -> usize {
    let c = len.saturating_sub(1) / 8;
    if c as usize >= NCLASS {
        NCLASS - 1
    } else {
        c as usize
    }
}

#[inline]
fn block_bytes(cls: usize) -> usize {
    (cls + 1) * 8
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

    /// Copy `name` into the arena, reusing a block of its exact size class.
    #[inline]
    pub fn alloc(&mut self, name: &[u8]) -> Result<NameRange> {
        let need = name.len();
        let need_u32 = u32::try_from(need).map_err(|_| Error::Invalid)?;
        if need == 0 || need > 255 {
            return Err(Error::Invalid);
        }
        let cls = class_for(need_u32);
        let block = block_bytes(cls);
        let head = self.free_head[cls];
        if head != NIL {
            let mut raw = [0u8; 4];
            if !self.store.read_bytes(head as usize, &mut raw) {
                return Err(Error::Invalid);
            }
            let next = u32::from_le_bytes(raw);
            self.free_head[cls] = next;
            if !self.store.write_bytes(head as usize, name) {
                return Err(Error::NoMem);
            }
            return Ok(NameRange {
                off: head,
                len: need_u32,
            });
        }
        let off = u32::try_from(self.store.len()).map_err(|_| Error::NoMem)?;
        let end = usize::try_from(off.checked_add(block as u32).ok_or(Error::NoMem)?)
            .map_err(|_| Error::NoMem)?;
        self.store.try_reserve(block)?;
        let zeros = [0u8; 256];
        if !self.store.append_bytes(&zeros[..block]) || self.store.len() != end {
            return Err(Error::NoMem);
        }
        if !self.store.write_bytes(off as usize, name) {
            return Err(Error::NoMem);
        }
        Ok(NameRange {
            off,
            len: need_u32,
        })
    }

    /// Return a range to its size class free list.
    pub fn free(&mut self, r: NameRange) {
        if r.len == 0 {
            return;
        }
        let cls = class_for(r.len);
        let head = self.free_head[cls];
        if self.store.write_bytes(r.off as usize, &head.to_le_bytes()) {
            self.free_head[cls] = r.off;
        }
    }

    /// Equality fast path for lookup: compares bytes without an Ordering
    /// result or length-tail branch when the stored name is contiguous.
    #[inline]
    pub fn eq(&self, r: NameRange, name: &[u8]) -> bool {
        if r.len as usize != name.len() {
            return false;
        }
        if let Some(s) = self.slice_ref(r) {
            return s == name;
        }
        let n = r.len as usize;
        if n > 255 {
            return false;
        }
        let mut buf = [0u8; 255];
        self.store.read_bytes(r.off as usize, &mut buf[..n]) && &buf[..n] == name
    }

    /// Compare a stored name with `name` (binary-search friendly).
    #[inline]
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
    #[inline]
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
    #[inline]
    pub fn slice_ref(&self, r: NameRange) -> Option<&[u8]> {
        self.store.slice_bytes(r.off as usize, r.len as usize)
    }

    /// Hash a stored name through the shared word-at-a-time function.
    pub fn hash(&self, r: NameRange) -> u64 {
        if let Some(s) = self.slice_ref(r) {
            return hash_bytes(s);
        }
        let n = r.len as usize;
        if n == 0 || n > 255 {
            return hash_bytes(&[]);
        }
        let mut buf = [0u8; 255];
        if !self.store.read_bytes(r.off as usize, &mut buf[..n]) {
            return hash_bytes(&[]);
        }
        hash_bytes(&buf[..n])
    }

    /// Free-list occupancy: (blocks, bytes) currently reusable in the arena.
    /// Walk-only (no hot-path cost); stops on a corrupt/cyclic list.
    pub fn free_stats(&self) -> (usize, usize) {
        let mut blocks = 0usize;
        let mut bytes = 0usize;
        let limit = self.store.len() / 8 + 1;
        for cls in 0..NCLASS {
            let mut cur = self.free_head[cls];
            let mut guard = 0usize;
            while cur != NIL && guard < limit {
                let mut raw = [0u8; 4];
                if !self.store.read_bytes(cur as usize, &mut raw) {
                    break;
                }
                blocks += 1;
                bytes += block_bytes(cls);
                cur = u32::from_le_bytes(raw);
                guard += 1;
            }
        }
        (blocks, bytes)
    }

    /// Number of size-class free heads serialized after the byte store.
    pub const fn image_tail_bytes() -> usize {
        NCLASS * 4
    }
}

impl<S: ByteStorage + AsRef<[u8]>> NameArena<S> {
    /// Zero-copy view of a stored name, when the storage exposes its bytes.
    pub fn slice(&self, r: NameRange) -> Option<&[u8]> {
        let end = (r.off as usize).checked_add(r.len as usize)?;
        self.store.as_ref().get(r.off as usize..end)
    }
}
