//! Kernel-side storage for `kfs-engine`: chunked, no global allocator.
//!
//! The kernel supplies raw chunks (kmalloc with `GFP_KERNEL_ACCOUNT`); this
//! crate turns them into `ExtentStore` storage. This is the only place in the
//! engine stack that needs `unsafe`, and its safety argument is stated at
//! each operation.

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

/// `ExtentStore` backed by kernel chunks.
pub struct ChunkedExtents<S: ChunkSource, const MAX_CHUNKS: usize> {
    chunks: [Option<&'static mut [MaybeUninit<Extent>]>; MAX_CHUNKS],
    n_chunks: usize,
    slots: usize,
    len: usize,
    src: S,
}

impl<S: ChunkSource, const MAX_CHUNKS: usize> ChunkedExtents<S, MAX_CHUNKS> {
    pub const fn new(src: S) -> Self {
        Self {
            chunks: [const { None }; MAX_CHUNKS],
            n_chunks: 0,
            slots: 0,
            len: 0,
            src,
        }
    }

    pub fn chunks(&self) -> usize {
        self.n_chunks
    }

    pub fn capacity(&self) -> usize {
        self.n_chunks * self.slots
    }

    /// Borrow slot `i`. Only meaningful for `i < len` when reading.
    fn slot(&self, i: usize) -> Option<&MaybeUninit<Extent>> {
        if self.slots == 0 {
            return None;
        }
        self.chunks
            .get(i / self.slots)?
            .as_ref()?
            .get(i % self.slots)
    }

    fn slot_mut(&mut self, i: usize) -> Option<&mut MaybeUninit<Extent>> {
        if self.slots == 0 {
            return None;
        }
        self.chunks
            .get_mut(i / self.slots)?
            .as_mut()?
            .get_mut(i % self.slots)
    }

    fn grow(&mut self) -> Result<(), Error> {
        if self.n_chunks >= MAX_CHUNKS || self.n_chunks >= u16::MAX as usize {
            return Err(Error::NoMem);
        }
        let raw = self.src.chunk(CHUNK_BYTES).ok_or(Error::NoMem)?;
        if raw.as_ptr() as usize % core::mem::align_of::<Extent>() != 0 {
            return Err(Error::Invalid);
        }
        let n = CHUNK_BYTES / core::mem::size_of::<Extent>();
        if n == 0 {
            return Err(Error::NoMem);
        }
        if self.slots == 0 {
            self.slots = n;
        } else if self.slots != n {
            return Err(Error::Invalid);
        }
        // Safety: the source guarantees a unique, writable, aligned region of
        // CHUNK_BYTES; MaybeUninit<Extent> accepts uninitialized contents.
        let slice = unsafe { core::slice::from_raw_parts_mut(raw.as_ptr().cast(), n) };
        self.chunks[self.n_chunks] = Some(slice);
        self.n_chunks += 1;
        Ok(())
    }
}

impl<S: ChunkSource, const MAX_CHUNKS: usize> ExtentStore for ChunkedExtents<S, MAX_CHUNKS> {    fn len(&self) -> usize {
        self.len
    }

    fn get(&self, i: usize) -> Option<Extent> {
        if i >= self.len {
            return None;
        }
        // Safety: every slot below len was written by `set`/`insert`.
        Some(unsafe { self.slot(i)?.assume_init() })
    }

    fn set(&mut self, i: usize, e: Extent) {
        if i < self.len {
            if let Some(s) = self.slot_mut(i) {
                s.write(e);
            }
        }
    }

    fn try_reserve(&mut self, extra: usize) -> Result<(), Error> {
        let need = self.len.checked_add(extra).ok_or(Error::Overflow)?;
        while self.capacity() < need {
            self.grow()?;
        }
        Ok(())
    }

    fn insert(&mut self, i: usize, e: Extent) {
        if i > self.len || self.len == self.capacity() {
            return;
        }
        let mut j = self.len;
        while j > i {
            let prev = self.slot(j - 1).copied();
            if let (Some(dst), Some(v)) = (self.slot_mut(j), prev) {
                *dst = v;
            }
            j -= 1;
        }
        if let Some(s) = self.slot_mut(i) {
            s.write(e);
        }
        self.len += 1;
    }

    fn remove(&mut self, i: usize) {
        if i >= self.len {
            return;
        }
        let mut j = i;
        while j + 1 < self.len {
            let next = self.slot(j + 1).copied();
            if let (Some(dst), Some(v)) = (self.slot_mut(j), next) {
                *dst = v;
            }
            j += 1;
        }
        self.len -= 1;
    }

    fn truncate(&mut self, n: usize) {
        self.len = n.min(self.len);
    }
}

impl<S: ChunkSource, const MAX_CHUNKS: usize> Drop for ChunkedExtents<S, MAX_CHUNKS> {
    fn drop(&mut self) {
        for c in self.chunks.iter_mut() {
            if let Some(chunk) = c.take() {
                let bytes = chunk.len() * core::mem::size_of::<Extent>();
                if let Some(p) = NonNull::new(chunk.as_mut_ptr().cast()) {
                    self.src.free(p, bytes);
                }
            }
        }
    }
}
