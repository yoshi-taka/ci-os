//! Kernel-side storage for `kfs-engine`: chunked, no global allocator.
//!
//! The kernel supplies raw chunks (kmalloc with `GFP_KERNEL_ACCOUNT`); this
//! crate lays typed storage over them. This is the only place in the engine
//! stack that needs `unsafe`, and its safety argument is stated at each
//! operation.
//!
//! A [`ChunkedVec`] keeps a small inline directory of chunks and, past it,
//! allocates index chunks from the same source. Capacity therefore grows
//! with use instead of being a large inline array: the value stays small
//! enough to construct on a kernel stack.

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

    /// A chunk used to index other chunks (holds `usize` entries). Sources
    /// that never grow past the inline directory may keep the default.
    fn index_chunk(&mut self) -> Option<NonNull<u8>> {
        self.chunk(CHUNK_BYTES)
    }

    /// Return a chunk obtained from `chunk`. Defaults to a no-op.
    fn free(&mut self, _ptr: NonNull<u8>, _bytes: usize) {}
}

/// Pointers per index chunk (thin `usize` entries).
const INDEX_SLOTS: usize = CHUNK_BYTES / core::mem::size_of::<usize>();

/// Dense, chunk-backed vector. Elements live in kernel chunks.
///
/// The first `INLINE` chunks are addressed directly; the next
/// `INDEX * INDEX_SLOTS` through index chunks. All the chunk-table memory is
/// obtained from `S` only when needed.
pub struct ChunkedVec<
    S: ChunkSource,
    T: 'static,
    const INLINE: usize,
    const INDEX: usize,
> {
    inline: [Option<&'static mut [MaybeUninit<T>]>; INLINE],
    index: [Option<&'static mut [usize]>; INDEX],
    n_chunks: usize,
    slots: usize,
    len: usize,
    src: S,
}

impl<S: ChunkSource, T: 'static, const INLINE: usize, const INDEX: usize>
    ChunkedVec<S, T, INLINE, INDEX>
{
    pub const fn new(src: S) -> Self {
        Self {
            inline: [const { None }; INLINE],
            index: [const { None }; INDEX],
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

    /// Total chunks this value can address with its inline and index space.
    pub const fn chunk_limit() -> usize {
        INLINE + INDEX * INDEX_SLOTS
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
                let Some(base) = self.data_mut(dci).map(|c| c.as_mut_ptr()) else {
                    return;
                };
                // Safety: both slots are inside this chunk.
                unsafe { base.add(dsi).write(base.add(ssi).read()) };
            } else {
                let Some(dst) = self.data_mut(dci).map(|c| c.as_mut_ptr()) else {
                    return;
                };
                let Some(src) = self.data_mut(sci).map(|c| c.as_mut_ptr()) else {
                    return;
                };
                // Safety: sci != dci, so the two chunks are disjoint.
                unsafe { dst.add(dsi).write(src.add(ssi).read()) };
            }
            j -= 1;
        }
        let Some(chunk) = self.data_mut(i / slots) else {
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
        let out = {
            let chunk = self.data_mut(i / self.slots)?;
            // Safety: slot i is initialized.
            unsafe { chunk.as_mut_ptr().add(i % self.slots).read().assume_init() }
        };
        let slots = self.slots;
        let mut j = i;
        while j + 1 < self.len {
            let (sci, ssi) = ((j + 1) / slots, (j + 1) % slots);
            let (dci, dsi) = (j / slots, j % slots);

            if sci == dci {
                let base = self.data_mut(dci)?.as_mut_ptr();
                // Safety: both slots are inside this chunk.
                unsafe { base.add(dsi).write(base.add(ssi).read()) };
            } else {
                let dst = self.data_mut(dci)?.as_mut_ptr();
                let src = self.data_mut(sci)?.as_mut_ptr();
                // Safety: dci != sci, so the two chunks are disjoint.
                unsafe { dst.add(dsi).write(src.add(ssi).read()) };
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
        self.data(i / self.slots)?.get(i % self.slots)
    }

    fn slot_mut(&mut self, i: usize) -> Option<&mut MaybeUninit<T>> {
        let slots = self.slots;
        if slots == 0 {
            return None;
        }
        self.data_mut(i / slots)?.get_mut(i % slots)
    }

    /// Whole chunk `c` as raw slots.
    pub fn chunk(&self, c: usize) -> Option<&[MaybeUninit<T>]> {
        self.data(c)
    }

    /// Whole chunk `c` as raw slots.
    pub fn chunk_mut(&mut self, c: usize) -> Option<&mut [MaybeUninit<T>]> {
        self.data_mut(c)
    }

    /// Grow by one chunk from the source.
    pub fn grow(&mut self) -> Result<(), Error> {
        if self.n_chunks >= Self::chunk_limit() {
            return Err(Error::NoMem);
        }
        let c = self.n_chunks;
        self.ensure_index(c)?;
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
        self.store(c, slice)?;
        self.n_chunks += 1;
        Ok(())
    }

    /// Make sure the index chunk covering data chunk `c` exists.
    fn ensure_index(&mut self, c: usize) -> Result<(), Error> {
        if c < INLINE || INDEX == 0 {
            return Ok(());
        }
        let node = (c - INLINE) / INDEX_SLOTS;
        let Some(entry) = self.index.get(node) else {
            return Err(Error::NoMem);
        };
        if entry.is_some() {
            return Ok(());
        }
        let raw = self.src.index_chunk().ok_or(Error::NoMem)?;
        if !(raw.as_ptr() as usize).is_multiple_of(core::mem::align_of::<usize>()) {
            return Err(Error::Invalid);
        }
        // Safety: a unique, writable, aligned kernel chunk interpreted as
        // index entries; entries are written before they are read.
        let slice = unsafe {
            core::slice::from_raw_parts_mut(raw.as_ptr().cast::<usize>(), INDEX_SLOTS)
        };
        for e in slice.iter_mut() {
            *e = 0;
        }
        if let Some(slot) = self.index.get_mut(node) {
            *slot = Some(slice);
        }
        Ok(())
    }

    fn store(&mut self, c: usize, chunk: &'static mut [MaybeUninit<T>]) -> Result<(), Error> {
        if c < INLINE {
            if let Some(s) = self.inline.get_mut(c) {
                *s = Some(chunk);
                return Ok(());
            }
            return Err(Error::NoMem);
        }
        let j = c - INLINE;
        let node = j / INDEX_SLOTS;
        let slot = j % INDEX_SLOTS;
        let Some(idx) = self.index.get_mut(node).and_then(|e| e.as_mut()) else {
            return Err(Error::NoMem);
        };
        if let Some(e) = idx.get_mut(slot) {
            *e = chunk.as_mut_ptr() as usize;
            Ok(())
        } else {
            Err(Error::NoMem)
        }
    }

    /// Chunk `c` as a raw slice.
    fn data(&self, c: usize) -> Option<&[MaybeUninit<T>]> {
        if c < INLINE {
            return self.inline.get(c)?.as_deref();
        }
        let j = c - INLINE;
        let node = j / INDEX_SLOTS;
        let slot = j % INDEX_SLOTS;
        let p = *self.index.get(node)?.as_ref()?.get(slot)? as *const MaybeUninit<T>;
        if p.is_null() {
            return None;
        }
        // Safety: the stored pointer came from a unique chunk of `slots`
        // elements held for 'static, and index/slot address it exactly once.
        Some(unsafe { core::slice::from_raw_parts(p, self.slots) })
    }

    fn data_mut(&mut self, c: usize) -> Option<&mut [MaybeUninit<T>]> {
        if c < INLINE {
            return self.inline.get_mut(c)?.as_deref_mut();
        }
        let j = c - INLINE;
        let node = j / INDEX_SLOTS;
        let slot = j % INDEX_SLOTS;
        let p = *self.index.get(node)?.as_ref()?.get(slot)? as *mut MaybeUninit<T>;
        if p.is_null() {
            return None;
        }
        // Safety: as above, with unique access from `&mut self`.
        Some(unsafe { core::slice::from_raw_parts_mut(p, self.slots) })
    }
}

impl<S: ChunkSource, const INLINE: usize, const INDEX: usize> ExtentStore
    for ChunkedVec<S, Extent, INLINE, INDEX>
{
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
pub type ChunkedExtents<S, const INLINE: usize, const INDEX: usize> =
    ChunkedVec<S, Extent, INLINE, INDEX>;

impl<S: ChunkSource, T: 'static, const INLINE: usize, const INDEX: usize> Drop
    for ChunkedVec<S, T, INLINE, INDEX>
{
    fn drop(&mut self) {
        for c in 0..self.n_chunks {
            let Some(chunk) = self.data(c) else {
                continue;
            };
            let bytes = chunk.len() * core::mem::size_of::<T>();
            let p = chunk.as_ptr() as *mut T;
            if let Some(p) = NonNull::new(p.cast()) {
                self.src.free(p, bytes);
            }
        }
        for e in self.index.iter_mut() {
            if let Some(chunk) = e.take() {
                if let Some(p) = NonNull::new(chunk.as_mut_ptr().cast()) {
                    self.src.free(p, CHUNK_BYTES);
                }
            }
        }
    }
}

impl<S: ChunkSource, const INLINE: usize, const INDEX: usize>
    kfs_engine::name_arena::ByteStorage for ChunkedVec<S, u8, INLINE, INDEX>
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

impl<S: ChunkSource, const INLINE: usize, const INDEX: usize> crate::block::MemBlocks
    for ChunkedVec<S, u8, INLINE, INDEX>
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
