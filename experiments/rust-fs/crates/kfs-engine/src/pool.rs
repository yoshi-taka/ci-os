//! Typed slab pool: the kernel supplies whole chunks, Rust manages slots.
//!
//! This is not a general allocator: one pool per element type, fixed element
//! size, no size classes and no arbitrary alignment. Handles are `u32`
//! indices (16 bits chunk, 16 bits slot) so the engine never chases pointers.

use core::ptr::NonNull;

use crate::{Error, Result};

/// End of the intrusive free list.
pub const NIL: u32 = u32::MAX;

pub enum Slot<T> {
    Free { next: u32 },
    Used(T),
}

/// Source of whole chunks of slots. The kernel shim implements this over
/// `kmalloc(GFP_KERNEL_ACCOUNT)`; tests implement it over leaked memory.
pub trait ChunkSource<T> {
    fn chunk(&mut self) -> Option<&'static mut [Slot<T>]>;

    /// Return a chunk obtained from `chunk`. Defaults to a no-op.
    fn free(&mut self, _ptr: NonNull<u8>, _bytes: usize) {}
}

pub struct Pool<T: 'static, const MAX_CHUNKS: usize> {
    chunks: [Option<&'static mut [Slot<T>]>; MAX_CHUNKS],
    n_chunks: usize,
    free_head: u32,
    used: usize,
}

impl<T: 'static, const MAX_CHUNKS: usize> Pool<T, MAX_CHUNKS> {
    pub const fn new() -> Self {
        Self {
            chunks: [const { None }; MAX_CHUNKS],
            n_chunks: 0,
            free_head: NIL,
            used: 0,
        }
    }

    pub fn used(&self) -> usize {
        self.used
    }

    pub fn chunks(&self) -> usize {
        self.n_chunks
    }

    pub fn slots_per_chunk(&self) -> usize {
        self.chunks
            .iter()
            .flatten()
            .next()
            .map(|c| c.len())
            .unwrap_or(0)
    }

    /// Return all chunks to the source and reset the pool.
    pub fn release<S: ChunkSource<T>>(&mut self, src: &mut S) {
        for c in self.chunks.iter_mut() {
            if let Some(chunk) = c.take() {
                let bytes = chunk.len() * core::mem::size_of::<Slot<T>>();
                if let Some(p) = NonNull::new(chunk.as_mut_ptr().cast()) {
                    src.free(p, bytes);
                }
            }
        }
        self.n_chunks = 0;
        self.free_head = NIL;
        self.used = 0;
    }

    /// Allocate one slot. On `Err` the pool is unchanged.
    pub fn try_alloc<S: ChunkSource<T>>(&mut self, value: T, src: &mut S) -> Result<u32> {
        if self.free_head == NIL {
            self.grow(src)?;
        }
        let h = self.free_head;
        let next = match self.slot(h) {
            Some(Slot::Free { next }) => *next,
            _ => return Err(Error::Invalid),
        };
        match self.slot_mut(h) {
            Some(s) => *s = Slot::Used(value),
            None => return Err(Error::Invalid),
        }
        self.free_head = next;
        self.used += 1;
        Ok(h)
    }

    pub fn get(&self, h: u32) -> Option<&T> {
        match self.slot(h)? {
            Slot::Used(v) => Some(v),
            Slot::Free { .. } => None,
        }
    }

    pub fn get_mut(&mut self, h: u32) -> Option<&mut T> {
        match self.slot_mut(h)? {
            Slot::Used(v) => Some(v),
            Slot::Free { .. } => None,
        }
    }

    pub fn free(&mut self, h: u32) -> Option<T> {
        if !matches!(self.slot(h), Some(Slot::Used(_))) {
            return None;
        }
        let next = self.free_head;
        let old = self.slot_mut(h)?.replace_free(next)?;
        self.free_head = h;
        self.used -= 1;
        Some(old)
    }

    fn grow<S: ChunkSource<T>>(&mut self, src: &mut S) -> Result<()> {
        if self.n_chunks >= MAX_CHUNKS || self.n_chunks >= 0xffff {
            return Err(Error::NoMem);
        }
        let chunk = src.chunk().ok_or(Error::NoMem)?;
        let n = chunk.len();
        if n == 0 || n > u16::MAX as usize {
            return Err(Error::NoMem);
        }
        let c = self.n_chunks as u32;
        let mut next = self.free_head;
        for i in (0..n).rev() {
            if let Some(s) = chunk.get_mut(i) {
                *s = Slot::Free { next };
            }
            next = (c << 16) | i as u32;
        }
        self.free_head = next;
        match self.chunks.get_mut(self.n_chunks) {
            Some(slot) => {
                *slot = Some(chunk);
                self.n_chunks += 1;
                Ok(())
            }
            None => Err(Error::NoMem),
        }
    }

    fn slot(&self, h: u32) -> Option<&Slot<T>> {
        let c = (h >> 16) as usize;
        let i = (h & 0xffff) as usize;
        self.chunks.get(c)?.as_ref()?.get(i)
    }

    fn slot_mut(&mut self, h: u32) -> Option<&mut Slot<T>> {
        let c = (h >> 16) as usize;
        let i = (h & 0xffff) as usize;
        self.chunks.get_mut(c)?.as_mut()?.get_mut(i)
    }
}

impl<T: 'static, const MAX_CHUNKS: usize> Default for Pool<T, MAX_CHUNKS> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Slot<T> {
    /// Replace a used slot with a free one and return the old value.
    fn replace_free(&mut self, next: u32) -> Option<T> {
        match core::mem::replace(self, Slot::Free { next }) {
            Slot::Used(v) => Some(v),
            Slot::Free { .. } => None,
        }
    }
}
