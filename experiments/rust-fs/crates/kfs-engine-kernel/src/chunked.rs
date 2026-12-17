//! Kernel-side storage for `kfs-engine`: chunked, no global allocator.
//!
//! The kernel supplies raw chunks (kmalloc with `GFP_KERNEL_ACCOUNT`); this
//! crate lays typed storage over them. This is the only place in the engine
//! stack that needs `unsafe`, and its safety argument is stated at each
//! operation.

use core::mem::MaybeUninit;
use core::ptr::NonNull;

use crate::extent::{Extent, ExtentStore};
use crate::Error;

/// Bytes requested per chunk. Larger chunks mean fewer calls into the kernel.
pub const CHUNK_BYTES: usize = 4096;

/// Kernel memory source. Each chunk must be valid for writes up to `bytes`,
/// aligned for any type up to 16 bytes, and returned exactly once.
pub trait ChunkSource {
    fn chunk(&mut self, bytes: usize) -> Option<NonNull<u8>>;

    /// Return a chunk obtained from `chunk`. Defaults to a no-op.
    fn free(&mut self, _ptr: NonNull<u8>, _bytes: usize) {}
}

/// Dense, chunk-backed vector. Elements live in kernel chunks; the chunk
/// table is the only fixed-capacity part.
pub struct ChunkedVec<S: ChunkSource, T: 'static, const MAX_CHUNKS: usize> {
    chunks: [Option<&'static mut [MaybeUninit<T>]>; MAX_CHUNKS],
    n_chunks: usize,
    slots: usize,
    len: usize,
    src: S,
}

impl<S: ChunkSource, T: 'static, const MAX_CHUNKS: usize> ChunkedVec<S, T, MAX_CHUNKS> {
    pub const fn new(src: S) -> Self {
        Self {
            chunks: [const { None }; MAX_CHUNKS],
            n_chunks: 0,
            slots: 0,
            len: 0,
            src,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn chunks(&self) -> usize {
        self.n_chunks
    }

    pub fn capacity(&self) -> usize {
        self.n_chunks * self.slots
    }

    pub fn get(&self, i: usize) -> Option<&T> {
        if i >= self.len {
            return None;
        }
        // Safety: every slot below len was initialized by `push`/`insert_at`.
        Some(unsafe { self.slot(i)?.assume_init_ref() })
    }

    pub fn get_mut(&mut self, i: usize) -> Option<&mut T> {
        if i >= self.len {
            return None;
        }
        // Safety: as above.
        Some(unsafe { self.slot_mut(i)?.assume_init_mut() })
    }

    pub fn push(&mut self, value: T) -> Result<(), Error> {
        self.try_reserve(1)?;
        match self.slot_mut(self.len) {
            Some(s) => {
                s.write(value);
                self.len += 1;
                Ok(())
            }
            None => Err(Error::NoMem),
        }
    }

    pub fn try_reserve(&mut self, extra: usize) -> Result<(), Error> {
        let need = self.len.checked_add(extra).ok_or(Error::Overflow)?;
        while self.capacity() < need {
            self.grow()?;
        }
        Ok(())
    }

    /// Insert at `i` (requires `i <= len` and spare capacity).
    pub fn insert_at(&mut self, i: usize, value: T) {
        if i > self.len || self.len == self.capacity() || self.slots == 0 {
            return;
        }
        let slots = self.slots;
        let mut j = self.len;
        while j > i {
            let (sci, ssi) = ((j - 1) / slots, (j - 1) % slots);
            let (dci, dsi) = (j / slots, j % slots);

            if sci == dci {
                let Some(chunk) = self.chunks.get_mut(dci).and_then(|c| c.as_mut()) else {
                    return;
                };
                let base = chunk.as_mut_ptr();
                // Safety: both slots are inside this chunk.
                unsafe { base.add(dsi).write(base.add(ssi).read()) };
            } else {
                // Safety: sci != dci, so the two chunk references are disjoint.
                let base = self.chunks.as_mut_ptr();
                unsafe {
                    let Some(dst) = (*base.add(dci)).as_mut() else {
                        return;
                    };
                    let Some(src) = (*base.add(sci)).as_mut() else {
                        return;
                    };
                    dst.as_mut_ptr()
                        .add(dsi)
                        .write(src.as_mut_ptr().add(ssi).read())
                };
            }
            j -= 1;
        }
        let Some(chunk) = self.chunks.get_mut(i / slots).and_then(|c| c.as_mut()) else {
            return;
        };
        // Safety: slot i is inside the chunk.
        unsafe {
            chunk
                .as_mut_ptr()
                .add(i % slots)
                .write(MaybeUninit::new(value))
        };
        self.len += 1;
    }

    /// Remove at `i`, shifting later elements left.
    pub fn remove_at(&mut self, i: usize) -> Option<T> {
        if i >= self.len || self.slots == 0 {
            return None;
        }
        let slots = self.slots;
        let out = {
            let chunk = self.chunks.get_mut(i / slots)?.as_mut()?;
            // Safety: slot i is initialized.
            unsafe { chunk.as_mut_ptr().add(i % slots).read().assume_init() }
        };
        let mut j = i;
        while j + 1 < self.len {
            let (sci, ssi) = ((j + 1) / slots, (j + 1) % slots);
            let (dci, dsi) = (j / slots, j % slots);

            if sci == dci {
                let chunk = self.chunks.get_mut(dci)?.as_mut()?;
                let base = chunk.as_mut_ptr();
                // Safety: both slots are inside this chunk.
                unsafe { base.add(dsi).write(base.add(ssi).read()) };
            } else {
                // Safety: dci != sci, so the two chunk references are disjoint.
                let base = self.chunks.as_mut_ptr();
                unsafe {
                    let dst = (*base.add(dci)).as_mut()?;
                    let src = (*base.add(sci)).as_mut()?;
                    dst.as_mut_ptr()
                        .add(dsi)
                        .write(src.as_mut_ptr().add(ssi).read())
                };
            }
            j += 1;
        }
        self.len -= 1;
        Some(out)
    }

    pub fn truncate(&mut self, n: usize) {
        self.len = n.min(self.len);
    }

    fn slot(&self, i: usize) -> Option<&MaybeUninit<T>> {
        if self.slots == 0 {
            return None;
        }
        self.chunks
            .get(i / self.slots)?
            .as_ref()?
            .get(i % self.slots)
    }

    fn slot_mut(&mut self, i: usize) -> Option<&mut MaybeUninit<T>> {
        if self.slots == 0 {
            return None;
        }
        self.chunks
            .get_mut(i / self.slots)?
            .as_mut()?
            .get_mut(i % self.slots)
    }

    /// Whole chunk `c` as raw slots.
    pub fn chunk(&self, c: usize) -> Option<&[MaybeUninit<T>]> {
        match self.chunks.get(c)? {
            Some(s) => Some(s),
            None => None,
        }
    }

    /// Whole chunk `c` as raw slots.
    pub fn chunk_mut(&mut self, c: usize) -> Option<&mut [MaybeUninit<T>]> {
        match self.chunks.get_mut(c)? {
            Some(s) => Some(&mut s[..]),
            None => None,
        }
    }

    /// Grow by one chunk from the source.
    pub fn grow(&mut self) -> Result<(), Error> {
        if self.n_chunks >= MAX_CHUNKS || self.n_chunks >= u16::MAX as usize {
            return Err(Error::NoMem);
        }
        let raw = self.src.chunk(CHUNK_BYTES).ok_or(Error::NoMem)?;
        if !(raw.as_ptr() as usize).is_multiple_of(core::mem::align_of::<T>()) {
            return Err(Error::Invalid);
        }
        let n = CHUNK_BYTES / core::mem::size_of::<T>();
        if n == 0 {
            return Err(Error::NoMem);
        }
        if self.slots == 0 {
            self.slots = n;
        } else if self.slots != n {
            return Err(Error::Invalid);
        }
        // Safety: the source guarantees a unique, writable, aligned region of
        // CHUNK_BYTES; MaybeUninit<T> accepts uninitialized contents.
        let slice = unsafe { core::slice::from_raw_parts_mut(raw.as_ptr().cast(), n) };
        match self.chunks.get_mut(self.n_chunks) {
            Some(slot) => {
                *slot = Some(slice);
                self.n_chunks += 1;
                Ok(())
            }
            None => Err(Error::NoMem),
        }
    }
}

impl<S: ChunkSource, const MAX_CHUNKS: usize> ExtentStore for ChunkedVec<S, Extent, MAX_CHUNKS> {
    fn len(&self) -> usize {
        ChunkedVec::len(self)
    }

    fn get(&self, i: usize) -> Option<Extent> {
        ChunkedVec::get(self, i).copied()
    }

    fn set(&mut self, i: usize, e: Extent) {
        if let Some(s) = ChunkedVec::get_mut(self, i) {
            *s = e;
        }
    }

    fn try_reserve(&mut self, extra: usize) -> Result<(), Error> {
        ChunkedVec::try_reserve(self, extra)
    }

    fn insert(&mut self, i: usize, e: Extent) {
        self.insert_at(i, e);
    }

    fn remove(&mut self, i: usize) {
        self.remove_at(i);
    }

    fn truncate(&mut self, n: usize) {
        ChunkedVec::truncate(self, n);
    }
}

/// Convenience alias used by the VFS data path.
pub type ChunkedExtents<S, const MAX_CHUNKS: usize> = ChunkedVec<S, Extent, MAX_CHUNKS>;

impl<S: ChunkSource, T: 'static, const MAX_CHUNKS: usize> Drop for ChunkedVec<S, T, MAX_CHUNKS> {
    fn drop(&mut self) {
        for c in self.chunks.iter_mut() {
            if let Some(chunk) = c.take() {
                let bytes = chunk.len() * core::mem::size_of::<T>();
                if let Some(p) = NonNull::new(chunk.as_mut_ptr().cast()) {
                    self.src.free(p, bytes);
                }
            }
        }
    }
}

impl<S: ChunkSource, const MAX_CHUNKS: usize> kfs_engine::name_arena::ByteStorage
    for ChunkedVec<S, u8, MAX_CHUNKS>
{
    fn len(&self) -> usize {
        ChunkedVec::len(self)
    }

    fn try_reserve(&mut self, extra: usize) -> Result<(), Error> {
        ChunkedVec::try_reserve(self, extra)
    }

    fn resize(&mut self, new_len: usize, value: u8) {
        if new_len < self.len() {
            self.truncate(new_len);
            return;
        }
        while self.len() < new_len {
            if self.push(value).is_err() {
                return;
            }
        }
    }

    fn get(&self, off: usize) -> Option<u8> {
        ChunkedVec::get(self, off).copied()
    }

    fn set(&mut self, off: usize, value: u8) {
        if let Some(s) = ChunkedVec::get_mut(self, off) {
            *s = value;
        }
    }
}

impl<S: ChunkSource, const MAX_CHUNKS: usize> crate::block::MemBlocks
    for ChunkedVec<S, u8, MAX_CHUNKS>
{
    fn slots(&self) -> usize {
        debug_assert_eq!(CHUNK_BYTES, crate::block::SLOT);
        self.chunks()
    }

    fn try_reserve(&mut self, extra: usize) -> Result<(), Error> {
        let need = self.slots().checked_add(extra).ok_or(Error::Overflow)?;
        while self.slots() < need {
            self.grow()?;
        }
        Ok(())
    }

    fn push_zeroed(&mut self) -> Result<usize, Error> {
        self.grow()?;
        let c = self.chunks() - 1;
        match self.chunk_mut(c) {
            Some(chunk) => {
                for slot in chunk {
                    slot.write(0);
                }
                Ok(c)
            }
            None => Err(Error::NoMem),
        }
    }

    fn get(&self, i: usize) -> Option<&[u8]> {
        let chunk = self.chunk(i)?;
        // Safety: every byte of a pushed chunk was initialized to zero; u8
        // has no invalid bit patterns.
        Some(unsafe { &*(chunk as *const [MaybeUninit<u8>] as *const [u8]) })
    }

    fn get_mut(&mut self, i: usize) -> Option<&mut [u8]> {
        let chunk = self.chunk_mut(i)?;
        // Safety: as above.
        Some(unsafe { &mut *(chunk as *mut [MaybeUninit<u8>] as *mut [u8]) })
    }
}
