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

/// Reborrow a subrange of a leaked image as `'static`.
///
/// # Safety
/// `off + len` must be in bounds of the image at `base` and the result must
/// not overlap another live reference into it.
pub unsafe fn image_part(base: *mut u8, off: usize, len: usize) -> &'static mut [u8] {
    core::slice::from_raw_parts_mut(base.add(off), len)
}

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
    /// Raw chunk pointers (0 = absent). Raw on purpose: clones share image
    /// chunks, so storing &mut here would alias across namespaces and is UB
    /// under stacked borrows. References are made per access.
    inline: [usize; INLINE],
    index: [Option<&'static mut [usize]>; INDEX],
    n_chunks: usize,
    slots: usize,
    len: usize,
    /// Virtual range of a shared image this store points into (0 = none).
    /// Chunks inside it are copy-on-write.
    image_base: usize,
    image_len: usize,
    src: S,
    marker: core::marker::PhantomData<T>,
}

impl<S: ChunkSource, T: 'static, const INLINE: usize, const INDEX: usize>
    ChunkedVec<S, T, INLINE, INDEX>
{
    pub const fn new(src: S) -> Self {
        Self {
            inline: [0; INLINE],
            index: [const { None }; INDEX],
            n_chunks: 0,
            slots: 0,
            len: 0,
            image_base: 0,
            image_len: 0,
            src,
            marker: core::marker::PhantomData,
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
        self.n_chunks * (CHUNK_BYTES / core::mem::size_of::<T>())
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

    #[inline]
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
    /// Divide without a panic path: callers have already excluded slots == 0,
    /// and the kernel build has no core panic handlers to link against.
    #[inline]
    fn split(i: usize, slots: usize) -> (usize, usize) {
        (
            i.checked_div(slots).unwrap_or(0),
            i.checked_rem(slots).unwrap_or(0),
        )
    }

    pub fn insert_at(&mut self, i: usize, value: T) {
        let slots = CHUNK_BYTES / core::mem::size_of::<T>();
        if i > self.len || self.len == self.capacity() || slots == 0 {
            return;
        }
        let len = self.len;
        // Move [i, len) to [i + 1, len + 1) one chunk at a time from high
        // to low. A per-element loop in Rust visited every slot of every
        // later chunk (quadratic for out-of-order sparse writes); ptr::copy
        // moves each chunk's contiguous run in bulk and keeps the same
        // sorted-array layout and fallible capacity contract.
        let first_dst = core::cmp::min((i + 1) / slots, len / slots);
        let mut c = len / slots;
        loop {
            let chunk_start = c * slots;
            let lo = core::cmp::max(chunk_start, i + 1);
            let hi = core::cmp::min(chunk_start + slots, len + 1);
            if lo < hi {
                let Some(cur_slice) = self.data_mut(c) else {
                    return;
                };
                let cur = cur_slice.as_mut_ptr().cast::<T>();
                if lo == chunk_start {
                    // Destination slot 0 receives the previous chunk's last
                    // element; the rest of this chunk shifts right by one.
                    let prev_last = if c > 0 {
                        let Some(prev) = self.data(c - 1) else {
                            return;
                        };
                        // Safety: global index lo - 1 is in [i, len).
                        Some(unsafe { prev.as_ptr().cast::<T>().add(slots - 1).read() })
                    } else {
                        None
                    };
                    let cnt = hi - lo - 1;
                    if cnt > 0 {
                        // Safety: slots [0, cnt) are initialized and
                        // destination [1, cnt + 1) stays in this chunk.
                        unsafe { core::ptr::copy(cur, cur.add(1), cnt) };
                    }
                    if let Some(v) = prev_last {
                        // Safety: slot 0 is inside this chunk and now free
                        // for the carried element.
                        unsafe { cur.write(v) };
                    }
                } else {
                    let cnt = hi - lo;
                    let src_off = lo - 1 - chunk_start;
                    let dst_off = lo - chunk_start;
                    // Safety: source [src_off, src_off + cnt) is initialized
                    // and destination [dst_off, dst_off + cnt) stays in
                    // this chunk; ptr::copy handles overlap.
                    unsafe {
                        core::ptr::copy(cur.add(src_off), cur.add(dst_off), cnt)
                    };
                }
            }
            if c == first_dst {
                break;
            }
            c -= 1;
        }
        let (ci, si) = Self::split(i, slots);
        let Some(chunk) = self.data_mut(ci) else {
            return;
        };
        // Safety: slot i is inside the chunk.
        unsafe { chunk.as_mut_ptr().cast::<T>().add(si).write(value) };
        self.len = len + 1;
    }

    /// Remove at `i`, shifting later elements left.
    pub fn remove_at(&mut self, i: usize) -> Option<T> {
        let slots = CHUNK_BYTES / core::mem::size_of::<T>();
        if i >= self.len || slots == 0 {
            return None;
        }
        let out = {
            let (ci, si) = Self::split(i, slots);
            let chunk = self.data_mut(ci)?;
            // Safety: slot i is initialized.
            unsafe { chunk.as_mut_ptr().add(si).read().assume_init() }
        };
        // Move [i + 1, len) to [i, len - 1) one chunk at a time from low to
        // high. Moving each chunk's run with ptr::copy avoids visiting every
        // later element (and re-resolving its chunk) for each removal.
        let last = self.len - 1;
        if i < last {
            let first_src = i / slots;
            let last_src = last / slots;
            let mut c = first_src;
            loop {
                let chunk_start = c * slots;
                let lo = core::cmp::max(chunk_start, i);
                let hi = core::cmp::min(chunk_start + slots, last);
                if lo < hi {
                    let Some(cur_slice) = self.data_mut(c) else {
                        return None;
                    };
                    let cur = cur_slice.as_mut_ptr().cast::<T>();
                    if hi == chunk_start + slots {
                        // Last destination slot takes the next chunk's first
                        // element; the rest of this chunk shifts left by one.
                        let next_first = if c < last_src {
                            let Some(next) = self.data(c + 1) else {
                                return None;
                            };
                            // Safety: global index chunk_start + slots is in
                            // [i + 1, len).
                            Some(unsafe { next.as_ptr().cast::<T>().read() })
                        } else {
                            None
                        };
                        let cnt = hi - lo - 1;
                        if cnt > 0 {
                            let src_off = lo + 1 - chunk_start;
                            let dst_off = lo - chunk_start;
                            // Safety: source [src_off, src_off + cnt) is
                            // initialized and destination starts one slot
                            // earlier; ptr::copy handles overlap.
                            unsafe {
                                core::ptr::copy(cur.add(src_off), cur.add(dst_off), cnt)
                            };
                        }
                        if let Some(v) = next_first {
                            // Safety: the last slot is inside this chunk.
                            unsafe { cur.add(slots - 1).write(v) };
                        }
                    } else {
                        let cnt = hi - lo;
                        let src_off = lo + 1 - chunk_start;
                        let dst_off = lo - chunk_start;
                        // Safety: source [src_off, src_off + cnt) is
                        // initialized and destination stays within the chunk
                        // shifted one slot earlier; ptr::copy handles overlap.
                        unsafe {
                            core::ptr::copy(cur.add(src_off), cur.add(dst_off), cnt)
                        };
                    }
                }
                if c == last_src {
                    break;
                }
                c += 1;
            }
        }
        self.len -= 1;
        Some(out)
    }

    pub fn truncate(&mut self, n: usize) {
        self.len = n.min(self.len);
    }

    #[inline]
    fn slot(&self, i: usize) -> Option<&MaybeUninit<T>> {
        let slots = CHUNK_BYTES / core::mem::size_of::<T>();
        self.data(i / slots)?.get(i % slots)
    }

    #[inline]
    fn slot_mut(&mut self, i: usize) -> Option<&mut MaybeUninit<T>> {
        let slots = CHUNK_BYTES / core::mem::size_of::<T>();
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

    // ---------------- byte-range helpers (u8 storage) ----------------

    #[inline]
    pub fn read_bytes(&self, off: usize, dst: &mut [u8]) -> bool {
        let end = match off.checked_add(dst.len()) {
            Some(e) => e,
            None => return false,
        };
        if end > self.len {
            return false;
        }
        let slots = CHUNK_BYTES / core::mem::size_of::<T>();
        if slots == 0 {
            return false;
        }
        let mut done = 0usize;
        while done < dst.len() {
            let pos = off + done;
            let c = pos / slots;
            let co = pos % slots;
            let take = core::cmp::min(slots - co, dst.len() - done);
            let Some(chunk) = self.chunk(c) else { return false };
            // Safety: the range is inside `len`; every byte up to len was
            // initialized by push/resize/append (u8 has no invalid patterns).
            unsafe {
                let base = chunk.as_ptr() as *const u8;
                core::ptr::copy_nonoverlapping(base.add(co), dst.as_mut_ptr().add(done), take);
            }
            done += take;
        }
        true
    }

    #[inline]
    pub fn write_bytes(&mut self, off: usize, src: &[u8]) -> bool {
        let end = match off.checked_add(src.len()) {
            Some(e) => e,
            None => return false,
        };
        if end > self.len {
            return false;
        }
        let slots = CHUNK_BYTES / core::mem::size_of::<T>();
        if slots == 0 {
            return false;
        }
        let mut done = 0usize;
        while done < src.len() {
            let pos = off + done;
            let c = pos / slots;
            let co = pos % slots;
            let take = core::cmp::min(slots - co, src.len() - done);
            let Some(chunk) = self.chunk_mut(c) else { return false };
            // Safety: the range is inside the initialized logical length and
            // each destination chunk is private (`chunk_mut` unshares).
            unsafe {
                let base = chunk.as_mut_ptr() as *mut u8;
                core::ptr::copy_nonoverlapping(src.as_ptr().add(done), base.add(co), take);
            }
            done += take;
        }
        true
    }

    pub fn append_bytes(&mut self, src: &[u8]) -> bool {
        if self.try_reserve(src.len()).is_err() {
            return false;
        }
        let slots = CHUNK_BYTES / core::mem::size_of::<T>();
        if slots == 0 {
            return false;
        }
        let start = self.len;
        let mut done = 0usize;
        while done < src.len() {
            let pos = start + done;
            let c = pos / slots;
            let co = pos % slots;
            let take = core::cmp::min(slots - co, src.len() - done);
            let Some(chunk) = self.chunk_mut(c) else { return false };
            // Safety: byte is written at a newly reserved offset; u8 has no
            // invalid bit patterns and the chunk is private.
            unsafe {
                let base = chunk.as_mut_ptr() as *mut u8;
                core::ptr::copy_nonoverlapping(src.as_ptr().add(done), base.add(co), take);
            }
            done += take;
        }
        self.len = start + src.len();
        true
    }

    #[inline]
    pub fn slice_bytes(&self, off: usize, len: usize) -> Option<&[u8]> {
        let end = off.checked_add(len)?;
        if end > self.len {
            return None;
        }
        if len == 0 {
            return Some(&[]);
        }
        let slots = CHUNK_BYTES / core::mem::size_of::<T>();
        if slots == 0 {
            return None;
        }
        let c = off / slots;
        let co = off % slots;
        if co + len > slots {
            return None;
        }
        let chunk = self.chunk(c)?;
        // Safety: range is within logical length; u8 bytes are initialized.
        Some(unsafe {
            let base = chunk.as_ptr() as *const u8;
            core::slice::from_raw_parts(base.add(co), len)
        })
    }

    // ---------------- checkpoint images ----------------

    /// Metadata to rebuild this store from an image: (chunks, slots, len).
    /// Pointers, index chunks and source state are not part of it.
    pub fn image_meta(&self) -> (usize, usize, usize) {
        (self.n_chunks, self.slots, self.len)
    }

    /// Element bytes in one full chunk.
    pub fn chunk_data_bytes(&self) -> usize {
        self.slots * core::mem::size_of::<T>()
    }

    /// Copy every chunk's initialized slots into `dst`, in chunk order,
    /// zero-filling the uninitialized tail. Returns bytes written, or 0 if
    /// `dst` is too small.
    pub fn export_chunks(&self, dst: &mut [u8]) -> usize {
        let elem = core::mem::size_of::<T>();
        let per = self.chunk_data_bytes();
        let total = self.n_chunks * per;

        if per == 0 || dst.len() < total {
            return 0;
        }
        for c in 0..self.n_chunks {
            let Some(chunk) = self.data(c) else {
                return 0;
            };
            let live = self.len.saturating_sub(c * self.slots).min(self.slots);
            // Safety: live slots are initialized; the tail is written as
            // zeros instead of being read.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    chunk.as_ptr() as *const u8,
                    dst.as_mut_ptr().add(c * per),
                    live * elem,
                );
                core::ptr::write_bytes(
                    dst.as_mut_ptr().add(c * per + live * elem),
                    0,
                    (self.slots - live) * elem,
                );
            }
        }
        total
    }

    /// Rebuild a store whose chunks point directly into `image` instead of
    /// copied memory. `image` must be page aligned, outlive the store and
    /// hold `n_chunks * CHUNK_BYTES` bytes. Chunks become private on the
    /// first mutation (copy-on-write).
    pub fn import_image(
        src: S,
        image: &'static mut [u8],
        n_chunks: usize,
        slots: usize,
        len: usize,
    ) -> Result<Self, Error> {
        let elem = core::mem::size_of::<T>();
        let per = slots.checked_mul(elem).ok_or(Error::Overflow)?;

        if n_chunks == 0 {
            if slots != 0 || len != 0 {
                return Err(Error::Invalid);
            }
            return Ok(Self::new(src));
        }
        if per == 0 || per > CHUNK_BYTES {
            return Err(Error::Invalid);
        }
        if slots != CHUNK_BYTES / elem
            || n_chunks > Self::chunk_limit()
            || len > n_chunks * slots
        {
            return Err(Error::Invalid);
        }
        if image.len() < n_chunks * per
            || !(image.as_mut_ptr() as usize).is_multiple_of(core::mem::align_of::<T>())
        {
            return Err(Error::Invalid);
        }
        let base = image.as_ptr() as usize;
        let span = image.len();
        let mut v = Self::new(src);

        v.slots = slots;
        v.len = len;
        v.image_base = base;
        v.image_len = span;
        for c in 0..n_chunks {
            v.ensure_index(c)?;
            // Safety: the image is unique for this store and outlives it;
            // chunk c is CHUNK_BYTES, aligned, and addressed once.
            let chunk = unsafe {
                let p = (base as *mut u8).add(c * per) as *mut MaybeUninit<T>;
                core::slice::from_raw_parts_mut(p, slots)
            };
            v.store(c, chunk)?;
            v.n_chunks += 1;
        }
        Ok(v)
    }

    /// Clone of the chunk source (sources are small handles).
    pub fn source(&self) -> S
    where
        S: Clone,
    {
        self.src.clone()
    }

    /// Bytes of a self-describing store image: 3 u64 of metadata plus chunks.
    pub fn image_len(&self) -> usize {
        24 + self.n_chunks * self.chunk_data_bytes()
    }

    /// Write metadata and chunk data; returns bytes written or 0.
    pub fn image_write(&self, dst: &mut [u8]) -> usize {
        if dst.len() < self.image_len() {
            return 0;
        }
        for (i, v) in [self.n_chunks, self.slots, self.len].iter().enumerate() {
            debug_assert!(i * 8 + 8 <= dst.len());
            // Safety: checked above; a raw store keeps the panic symbols out
            // of the kernel build.
            unsafe {
                core::ptr::write_unaligned(
                    dst.as_mut_ptr().add(i * 8) as *mut u64,
                    (*v as u64).to_le(),
                )
            };
        }
        let rest = match dst.get_mut(24..) {
            Some(r) => r,
            None => return 0,
        };
        let n = self.export_chunks(rest);
        if self.n_chunks != 0 && n == 0 {
            return 0;
        }
        24 + n
    }

    /// Image length from a 24-byte metadata header (the data need not be
    /// present yet).
    pub fn image_span_meta(raw: &[u8]) -> Result<usize, Error> {
        fn word(raw: &[u8], i: usize) -> u64 {
            let mut b = [0u8; 8];
            let mut j = 0;
            while j < 8 {
                b[j] = match raw.get(i * 8 + j) {
                    Some(v) => *v,
                    None => return 0,
                };
                j += 1;
            }
            u64::from_le_bytes(b)
        }
        if raw.len() < 24 {
            return Err(Error::Invalid);
        }
        let n = usize::try_from(word(raw, 0)).map_err(|_| Error::Overflow)?;
        let slots = usize::try_from(word(raw, 1)).map_err(|_| Error::Overflow)?;
        let per = slots
            .checked_mul(core::mem::size_of::<T>())
            .ok_or(Error::Overflow)?;
        let bytes = n.checked_mul(per).ok_or(Error::Overflow)?;
        Ok(24 + bytes)
    }

    /// Length of the image written by [`image_write`], validated against
    /// `raw`.
    pub fn image_span(raw: &[u8]) -> Result<usize, Error> {
        let span = Self::image_span_meta(raw)?;
        if raw.len() < span {
            return Err(Error::Invalid);
        }
        Ok(span)
    }

    /// Restore from an image written by [`image_write`], starting at `off`.
    /// Chunks point into `raw` and are copy-on-write afterwards. Returns the
    /// bytes consumed.
    pub fn image_read(
        &mut self,
        base: *mut u8,
        span: usize,
        off: usize,
    ) -> Result<usize, Error>
    where
        S: Clone,
    {
        fn word(raw: &[u8], i: usize) -> u64 {
            let mut b = [0u8; 8];
            let mut j = 0;
            while j < 8 {
                b[j] = match raw.get(i * 8 + j) {
                    Some(v) => *v,
                    None => return 0,
                };
                j += 1;
            }
            u64::from_le_bytes(b)
        }
        if base.is_null() || span < off + 24 {
            return Err(Error::Invalid);
        }
        // Safety: the caller owns [base, base + span); this shared view is
        // the metadata only and is disjoint from the data slice below.
        let head = unsafe { core::slice::from_raw_parts(base.add(off), 24) };
        let n = usize::try_from(word(head, 0)).map_err(|_| Error::Overflow)?;
        let slots = usize::try_from(word(head, 1)).map_err(|_| Error::Overflow)?;
        let len = usize::try_from(word(head, 2)).map_err(|_| Error::Overflow)?;
        let per = slots
            .checked_mul(core::mem::size_of::<T>())
            .ok_or(Error::Overflow)?;
        let bytes = n.checked_mul(per).ok_or(Error::Overflow)?;
        if span < off + 24 + bytes {
            return Err(Error::Invalid);
        }
        let src = self.source();
        // Safety: the data range is inside the image, aligned (the caller
        // places sections at aligned offsets), and disjoint from every other
        // store's range.
        let data = unsafe { core::slice::from_raw_parts_mut(base.add(off + 24), bytes) };
        let new = Self::import_image(src, data, n, slots, len)?;
        *self = new;
        Ok(24 + bytes)
    }

    /// Whether `p` points into the shared image.
    fn shared(&self, p: usize) -> bool {
        self.image_len != 0 && p >= self.image_base && p < self.image_base + self.image_len
    }

    /// Make chunk `c` private if it is shared. Returns false if a copy is
    /// needed but no chunk is available.
    fn unshare(&mut self, c: usize) -> bool {
        let Some(chunk) = self.data(c) else {
            return false;
        };
        let src = chunk.as_ptr();

        if !self.shared(src as usize) {
            return true;
        }
        let Some(raw) = self.src.chunk(CHUNK_BYTES) else {
            return false;
        };
        let dst = raw.as_ptr() as *mut MaybeUninit<T>;

        // Safety: src and dst are full aligned chunks of `slots` elements
        // in disjoint storage; dst comes uniquely from the source.
        unsafe {
            let slots = CHUNK_BYTES / core::mem::size_of::<T>();
            core::ptr::copy_nonoverlapping(src, dst, slots);
            let slice = core::slice::from_raw_parts_mut(dst, slots);

            if self.store(c, slice).is_err() {
                self.src.free(raw, CHUNK_BYTES);
                return false;
            }
        }
        true
    }

    /// Grow by one chunk from the source.
    pub fn grow(&mut self) -> Result<(), Error> {
        if self.n_chunks >= Self::chunk_limit() {
            return Err(Error::NoMem);
        }
        let c = self.n_chunks;
        self.ensure_index(c)?;
        let raw = self.src.chunk(CHUNK_BYTES).ok_or(Error::NoMem)?;
        // Zero once: struct padding then stays initialized, so raw image
        // copies never read uninitialized bytes.
        unsafe { core::ptr::write_bytes(raw.as_ptr(), 0, CHUNK_BYTES) };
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
                *s = chunk.as_mut_ptr() as usize;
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
    #[inline]
    fn data(&self, c: usize) -> Option<&[MaybeUninit<T>]> {
        let slots = CHUNK_BYTES / core::mem::size_of::<T>();
        if c < INLINE {
            let p = *self.inline.get(c)?;
            if p == 0 {
                return None;
            }
            // Safety: the pointer is a unique chunk of slots elements that
            // lives as long as the store; a shared view is valid here.
            return Some(unsafe {
                core::slice::from_raw_parts(p as *const MaybeUninit<T>, slots)
            });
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
        Some(unsafe { core::slice::from_raw_parts(p, slots) })
    }

    #[inline]
    fn data_mut(&mut self, c: usize) -> Option<&mut [MaybeUninit<T>]> {
        let slots = CHUNK_BYTES / core::mem::size_of::<T>();
        if !self.unshare(c) {
            return None;
        }
        if c < INLINE {
            let p = *self.inline.get(c)?;
            if p == 0 {
                return None;
            }
            // Safety: unshare() made this chunk private and &mut self gives
            // unique access for the returned borrow.
            return Some(unsafe {
                core::slice::from_raw_parts_mut(p as *mut MaybeUninit<T>, slots)
            });
        }
        let j = c - INLINE;
        let node = j / INDEX_SLOTS;
        let slot = j % INDEX_SLOTS;
        let p = *self.index.get(node)?.as_ref()?.get(slot)? as *mut MaybeUninit<T>;
        if p.is_null() {
            return None;
        }
        // Safety: as above, with unique access from `&mut self`.
        Some(unsafe { core::slice::from_raw_parts_mut(p, slots) })
    }
}

impl<S: ChunkSource, const INLINE: usize, const INDEX: usize> ExtentStore
    for ChunkedVec<S, Extent, INLINE, INDEX>
{
    type Ctx = ();

    fn len(&self) -> usize {
        ChunkedVec::len(self)
    }

    fn get(&self, i: usize, _ctx: &()) -> Option<Extent> {
        ChunkedVec::get(self, i).copied()
    }

    fn set(&mut self, i: usize, e: Extent, _ctx: &()) {
        if let Some(s) = ChunkedVec::get_mut(self, i) {
            *s = e;
        }
    }

    fn try_reserve(&mut self, extra: usize, _ctx: &()) -> Result<(), Error> {
        ChunkedVec::try_reserve(self, extra)
    }

    fn insert(&mut self, i: usize, e: Extent, _ctx: &()) {
        self.insert_at(i, e);
    }

    fn remove(&mut self, i: usize, _ctx: &()) {
        self.remove_at(i);
    }

    fn truncate(&mut self, n: usize, _ctx: &()) {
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
            if self.shared(chunk.as_ptr() as usize) {
                continue; // owned by the image, not by this store
            }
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

impl<S: ChunkSource + Clone, const INLINE: usize, const INDEX: usize>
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

    #[inline]
    fn get(&self, off: usize) -> Option<u8> {
        ChunkedVec::get(self, off).copied()
    }

    fn set(&mut self, off: usize, value: u8) {
        if let Some(s) = ChunkedVec::get_mut(self, off) {
            *s = value;
        }
    }

    #[inline]
    fn read_bytes(&self, off: usize, dst: &mut [u8]) -> bool {
        ChunkedVec::read_bytes(self, off, dst)
    }

    fn write_bytes(&mut self, off: usize, src: &[u8]) -> bool {
        ChunkedVec::write_bytes(self, off, src)
    }

    fn append_bytes(&mut self, src: &[u8]) -> bool {
        ChunkedVec::append_bytes(self, src)
    }

    #[inline]
    fn slice_bytes(&self, off: usize, len: usize) -> Option<&[u8]> {
        ChunkedVec::slice_bytes(self, off, len)
    }

    fn image_len(&self) -> usize {
        ChunkedVec::image_len(self)
    }

    fn image_write(&self, dst: &mut [u8]) -> usize {
        ChunkedVec::image_write(self, dst)
    }

    fn image_read(&mut self, base: *mut u8, span: usize, off: usize) -> Result<usize, Error> {
        ChunkedVec::image_read(self, base, span, off)
    }

    fn image_u32(&self, base: *mut u8, off: usize) -> u32 {
        if base.is_null() {
            return 0;
        }
        // Safety: the caller checked the range against the image span.
        u32::from_le(unsafe { core::ptr::read_unaligned(base.add(off) as *const u32) })
    }
}

#[cfg(not(kernel_build))]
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
