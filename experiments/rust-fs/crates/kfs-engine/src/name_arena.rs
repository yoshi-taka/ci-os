//! Fallible byte arena for names, with an intrusive free list.
//!
//! Free ranges store their own header, so the arena needs no side table and
//! works over any byte storage (`Vec<u8>` in userspace, `ChunkedVec` in the
//! kernel). Allocation is first fit; adjacent free ranges are coalesced.

use core::cmp::Ordering;

use crate::{Error, Result};

pub const NIL: u32 = u32::MAX;
const HDR: u32 = 8;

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
}

pub struct NameArena<S: ByteStorage> {
    store: S,
    free_head: u32,
}

impl<S: ByteStorage> NameArena<S> {
    pub const fn new(store: S) -> Self {
        Self {
            store,
            free_head: NIL,
        }
    }

    pub fn storage(&self) -> &S {
        &self.store
    }

    pub fn storage_mut(&mut self) -> &mut S {
        &mut self.store
    }

    /// Copy `name` into the arena, reusing a free range when possible.
    pub fn alloc(&mut self, name: &[u8]) -> Result<NameRange> {
        let need = u32::try_from(name.len()).map_err(|_| Error::Invalid)?;
        if need == 0 {
            return Err(Error::Invalid);
        }
        let mut prev = NIL;
        let mut cur = self.free_head;
        while cur != NIL {
            let (next, len) = self.header(cur);

            if len >= need {
                if prev == NIL {
                    self.free_head = next;
                } else {
                    self.set_next(prev, next);
                }
                let rest = len - need;
                if rest >= HDR {
                    let roff = cur + need;
                    self.write_header(roff, next, rest);
                    if prev == NIL {
                        self.free_head = roff;
                    } else {
                        self.set_next(prev, roff);
                    }
                }
                self.write(cur as usize, name)?;
                return Ok(NameRange {
                    off: cur,
                    len: need,
                });
            }
            prev = cur;
            cur = next;
        }
        let off = u32::try_from(self.store.len()).map_err(|_| Error::NoMem)?;
        let end = usize::try_from(off.checked_add(need).ok_or(Error::NoMem)?)
            .map_err(|_| Error::NoMem)?;
        self.store.try_reserve(need as usize)?;
        self.store.resize(end, 0);
        self.write(off as usize, name)?;
        Ok(NameRange { off, len: need })
    }

    /// Return a range; ranges shorter than a header are dropped.
    pub fn free(&mut self, r: NameRange) {
        if r.len < HDR {
            return;
        }
        let mut merged = r;
        let mut prev = NIL;
        let mut cur = self.free_head;
        while cur != NIL {
            let (next, len) = self.header(cur);

            if cur + len == merged.off {
                self.unlink(prev, next);
                merged = NameRange {
                    off: cur,
                    len: len + merged.len,
                };
            } else if merged.off + merged.len == cur {
                self.unlink(prev, next);
                merged = NameRange {
                    off: merged.off,
                    len: merged.len + len,
                };
            } else {
                prev = cur;
            }
            cur = next;
        }
        self.write_header(merged.off, self.free_head, merged.len);
        self.free_head = merged.off;
    }

    /// Compare a stored name with `name` (binary-search friendly).
    pub fn cmp(&self, r: NameRange, name: &[u8]) -> Ordering {
        let n = core::cmp::min(r.len as usize, name.len());
        for i in 0..n {
            let (Some(a), Some(&b)) = (self.store.get(r.off as usize + i), name.get(i)) else {
                break;
            };
            match a.cmp(&b) {
                Ordering::Equal => {}
                o => return o,
            }
        }
        (r.len as usize).cmp(&name.len())
    }

    /// Compare two stored names.
    pub fn cmp_range(&self, a: NameRange, b: NameRange) -> Ordering {
        let n = core::cmp::min(a.len, b.len);
        for i in 0..n as usize {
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
        a.len.cmp(&b.len)
    }

    /// Copy a stored name into `out`.
    pub fn get(&self, r: NameRange, out: &mut [u8]) -> bool {
        if out.len() < r.len as usize {
            return false;
        }
        for (i, slot) in out.iter_mut().enumerate().take(r.len as usize) {
            match self.store.get(r.off as usize + i) {
                Some(b) => *slot = b,
                None => return false,
            }
        }
        true
    }

    fn header(&self, off: u32) -> (u32, u32) {
        let mut next = [0u8; 4];
        let mut len = [0u8; 4];
        for i in 0..4 {
            next[i] = self.store.get(off as usize + i).unwrap_or(0);
            len[i] = self.store.get(off as usize + 4 + i).unwrap_or(0);
        }
        (u32::from_le_bytes(next), u32::from_le_bytes(len))
    }

    fn write_header(&mut self, off: u32, next: u32, len: u32) {
        for (i, b) in next.to_le_bytes().iter().enumerate() {
            self.store.set(off as usize + i, *b);
        }
        for (i, b) in len.to_le_bytes().iter().enumerate() {
            self.store.set(off as usize + 4 + i, *b);
        }
    }

    fn set_next(&mut self, off: u32, next: u32) {
        for (i, b) in next.to_le_bytes().iter().enumerate() {
            self.store.set(off as usize + i, *b);
        }
    }

    fn unlink(&mut self, prev: u32, next: u32) {
        if prev == NIL {
            self.free_head = next;
        } else {
            self.set_next(prev, next);
        }
    }

    fn write(&mut self, off: usize, data: &[u8]) -> Result<()> {
        for (i, b) in data.iter().enumerate() {
            self.store.set(off + i, *b);
        }
        Ok(())
    }
}

impl<S: ByteStorage + AsRef<[u8]>> NameArena<S> {
    /// Zero-copy view of a stored name, when the storage exposes its bytes.
    pub fn slice(&self, r: NameRange) -> Option<&[u8]> {
        let end = (r.off as usize).checked_add(r.len as usize)?;
        self.store.as_ref().get(r.off as usize..end)
    }
}
