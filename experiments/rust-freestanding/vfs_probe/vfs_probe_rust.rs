//! Minimal VFS filesystem data path in freestanding no_std Rust.
//!
//! There is one data path: dense extents in the backing file, with the
//! backing file's page cache (or mapped backing pages) serving reads and
//! writes. There is no Rust-side block cache or LRU layer.
//!
//! The namespace (names, inodes, directory entries) is the pool-backed
//! engine from `kfs-engine`; C only bridges VFS objects to it.
//!
//! Every mount owns one `Ctx` (namespace, file table, extent arena, data
//! path). A checkpoint image is shared read-only by all clone mounts; each
//! store copies a chunk on its first change. File data is split by offset:
//! base data lives below `BASE_LIMIT` in the shared backing, clone writes go
//! above it in the mount's private backing.
//!
//! No `alloc` crate and no dependency on Rust for Linux.

#![no_std]

extern crate self as kfs_engine;

#[path = "../../rust-fs/crates/kfs-engine/src/extent.rs"]
pub mod extent;
#[path = "../../rust-fs/crates/kfs-engine-kernel/src/chunked.rs"]
pub mod chunked;
#[path = "../../rust-fs/crates/kfs-engine/src/name_arena.rs"]
pub mod name_arena;
#[path = "../../rust-fs/crates/kfs-engine/src/namespace.rs"]
pub mod namespace;
#[path = "../../rust-fs/crates/kfs-engine-kernel/src/namespace_kernel.rs"]
pub mod namespace_kernel;

// `extern crate self as kfs_engine` lets the shared engine sources keep
// their `kfs_engine::...` paths in this single-crate build.

use core::mem::MaybeUninit;
use core::panic::PanicInfo;
use core::ptr::NonNull;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    NoMem,
    Overflow,
    Invalid,
    NotFound,
    Exists,
    NotDir,
    IsDir,
    NotEmpty,
}

pub type Result<T> = core::result::Result<T, Error>;

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::asm!("ud2", options(noreturn));
    }
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("brk #0x1234", options(noreturn));
    }
    #[allow(unreachable_code)]
    loop {
        core::hint::spin_loop();
    }
}

extern "C" {
    fn kfs_chunk_alloc(bytes: usize) -> *mut u8;
    fn kfs_chunk_free(ptr: *mut u8, bytes: usize);
    fn kfs_lock(ctx: u32);
    fn kfs_unlock(ctx: u32);
    fn kfs_stat_extent();
}

const CHUNK: usize = 4096;
const PAGE_SIZE: usize = 4096;

// Data offsets below BASE_LIMIT are base-image data (read-only for a clone);
// clone allocations start at BASE_LIMIT and live in the private backing.
// Keep in sync with the doff split described in research/instant-states.md §7.
const BASE_LIMIT: u64 = 1 << 40;

// Mount contexts are a fixed array; exceeding it is an explicit mount error.
const MAX_CTX: usize = 64;

// One inline extent keeps FileData at 40 B/file; a second extent (or a
// rewrite split) spills to a 4-slot range in the shared extent arena. Most
// files have <= 1 extent, so this saves 24 B/file versus two inline slots.
const INLINE_EXTENTS: usize = 1;
const EXTENT_INLINE: usize = 8;
const EXTENT_INDEX: usize = 64;
const MAX_EXTENT_ORDER: u8 = 20;
const FILES_INLINE: usize = 8;
// 64 index chunks address ~1.8M file handles at 72 B each, so the probe
// covers the 1M-file measurements. The inline directory is 1 KiB; Ctx is
// still a few KiB and is built in place, never as one stack temporary.
const FILES_INDEX: usize = 64;

#[derive(Clone, Copy)]
struct KernelSource;

impl chunked::ChunkSource for KernelSource {
    fn chunk(&mut self, bytes: usize) -> Option<NonNull<u8>> {
        let p = unsafe { kfs_chunk_alloc(bytes) };
        NonNull::new(p)
    }

    fn index_chunk(&mut self) -> Option<NonNull<u8>> {
        let p = unsafe { kfs_chunk_alloc(CHUNK) };
        NonNull::new(p)
    }

    fn free(&mut self, ptr: NonNull<u8>, bytes: usize) {
        unsafe { kfs_chunk_free(ptr.as_ptr(), bytes) }
    }
}

type ExtentVec = chunked::ChunkedVec<KernelSource, extent::Extent, EXTENT_INLINE, EXTENT_INDEX>;

/// Power-of-two range allocator over one shared extent array. Freed ranges
/// are reused exactly by size class; the bump pointer only advances when a
/// class is empty.
struct SharedExtents {
    mem: ExtentVec,
    /// Head offset + 1 per order (0 = empty); the next link lives in `foff`.
    free: [u32; MAX_EXTENT_ORDER as usize + 1],
    bump: usize,
    live: usize,
}

impl SharedExtents {
    fn new(src: KernelSource) -> Self {
        Self {
            mem: chunked::ChunkedVec::new(src),
            free: [0; MAX_EXTENT_ORDER as usize + 1],
            bump: 0,
            live: 0,
        }
    }

    fn alloc(&mut self, order: u8) -> Result<u32> {
        if order as usize >= self.free.len() {
            return Err(Error::NoMem);
        }
        let head = self.free[order as usize];
        if head != 0 {
            let off = head - 1;
            let next = self.mem.get(off as usize).map(|e| e.foff as u32).unwrap_or(0);
            self.free[order as usize] = next;
            self.live += 1 << order;
            return Ok(off);
        }
        let need = 1usize << order;
        let off = self.bump;
        let end = off.checked_add(need).ok_or(Error::Overflow)?;
        while self.mem.len() < end {
            self.mem.push(extent::Extent {
                foff: 0,
                doff: 0,
                len: 0,
            })?;
        }
        self.bump = end;
        self.live += need;
        Ok(off as u32)
    }

    fn free(&mut self, order: u8, off: u32) {
        if order as usize >= self.free.len() || self.live < 1 << order {
            return;
        }
        let head = self.free[order as usize];
        if let Some(s) = self.mem.get_mut(off as usize) {
            s.foff = head as u64;
        }
        self.free[order as usize] = off + 1;
        self.live -= 1 << order;
    }

    fn get(&self, i: u32) -> Option<extent::Extent> {
        self.mem.get(i as usize).copied()
    }

    fn set(&mut self, i: u32, e: extent::Extent) {
        if let Some(s) = self.mem.get_mut(i as usize) {
            *s = e;
        }
    }

    /// Move `count` extents at `start` one slot right. Caller reserves spare
    /// capacity. Bulk chunk copies replace per-element shifts: random writes
    /// insert into a long sorted extent array, so element-by-element loops
    /// made each write quadratic and dominated cargo sys time on arm64.
    fn shift_right(&mut self, start: usize, count: usize) {
        if count == 0 {
            return;
        }
        let slots = chunked::CHUNK_BYTES / core::mem::size_of::<extent::Extent>();
        let end = start + count;
        let first = (start + 1) / slots;
        let mut c = end / slots;
        loop {
            let cs = c * slots;
            let lo = core::cmp::max(cs, start + 1);
            let hi = core::cmp::min(cs + slots, end + 1);
            if lo < hi {
                let carry = if lo == cs {
                    if c > 0 {
                        self.get((cs - 1) as u32)
                    } else {
                        None
                    }
                } else {
                    None
                };
                let Some(chunk) = self.mem.chunk_mut(c) else {
                    return;
                };
                let ptr = chunk.as_mut_ptr().cast::<extent::Extent>();
                if lo == cs {
                    let n = hi - lo - 1;
                    if n > 0 {
                        // Safety: both ranges are inside this chunk and
                        // overlap; ptr::copy shifts them safely.
                        unsafe { core::ptr::copy(ptr, ptr.add(1), n) };
                    }
                    if let Some(e) = carry {
                        // Safety: slot 0 is inside this chunk.
                        unsafe { ptr.write(e) };
                    }
                } else {
                    let n = hi - lo;
                    let src = lo - 1 - cs;
                    let dst = lo - cs;
                    // Safety: source and destination stay inside this chunk.
                    unsafe { core::ptr::copy(ptr.add(src), ptr.add(dst), n) };
                }
            }
            if c == first {
                break;
            }
            c -= 1;
        }
    }

    /// Move `count` extents after `dst` one slot left into `dst`.
    fn shift_left(&mut self, dst: usize, count: usize) {
        if count == 0 {
            return;
        }
        let slots = chunked::CHUNK_BYTES / core::mem::size_of::<extent::Extent>();
        let end = dst + count;
        let first = dst / slots;
        let last = (end - 1) / slots;
        let mut c = first;
        loop {
            let cs = c * slots;
            let lo = core::cmp::max(cs, dst);
            let hi = core::cmp::min(cs + slots, end);
            if lo < hi {
                let boundary = hi == cs + slots;
                let carry = if boundary { self.get(hi as u32) } else { None };
                let Some(chunk) = self.mem.chunk_mut(c) else {
                    return;
                };
                let ptr = chunk.as_mut_ptr().cast::<extent::Extent>();
                if boundary {
                    let n = hi - lo - 1;
                    if n > 0 {
                        let src = lo + 1 - cs;
                        let dst = lo - cs;
                        // Safety: both ranges stay inside this chunk and
                        // overlap; ptr::copy shifts them safely.
                        unsafe { core::ptr::copy(ptr.add(src), ptr.add(dst), n) };
                    }
                    if let Some(e) = carry {
                        // Safety: the last slot is inside this chunk.
                        unsafe { ptr.add(slots - 1).write(e) };
                    }
                } else {
                    let n = hi - lo;
                    let src = lo + 1 - cs;
                    let dst = lo - cs;
                    // Safety: source and destination stay inside this chunk.
                    unsafe { core::ptr::copy(ptr.add(src), ptr.add(dst), n) };
                }
            }
            if c == last {
                break;
            }
            c += 1;
        }
    }
}

/// Per-file extent storage: inline array first, shared arena range after.
struct FileExtents {
    len: u32,
    off: u32,
    /// 0 = inline; otherwise the arena range capacity (a power of two).
    cap: u32,
    inline: [extent::Extent; INLINE_EXTENTS],
}

impl FileExtents {
    const fn new() -> Self {
        Self {
            len: 0,
            off: 0,
            cap: 0,
            inline: [extent::Extent {
                foff: 0,
                doff: 0,
                len: 0,
            }; INLINE_EXTENTS],
        }
    }

    fn capacity(&self) -> usize {
        if self.cap == 0 {
            INLINE_EXTENTS
        } else {
            self.cap as usize
        }
    }

    fn get_in(&self, a: Option<&SharedExtents>, i: usize) -> Option<extent::Extent> {
        if self.cap == 0 {
            self.inline.get(i).copied()
        } else {
            a?.get(self.off + i as u32)
        }
    }

    fn set_in(&mut self, a: Option<&mut SharedExtents>, i: usize, e: extent::Extent) {
        if self.cap == 0 {
            if let Some(s) = self.inline.get_mut(i) {
                *s = e;
            }
        } else if let Some(a) = a {
            a.set(self.off + i as u32, e);
        }
    }

    /// Return a spilled range to the arena of `ctx`.
    fn release(&mut self, ctx: u32) {
        if self.cap != 0 {
            if let Some(a) = arena_of(ctx) {
                a.free(self.cap.trailing_zeros() as u8, self.off);
            }
        }
        self.len = 0;
        self.off = 0;
        self.cap = 0;
    }
}

impl extent::ExtentStore for FileExtents {
    type Ctx = u32;

    fn len(&self) -> usize {
        self.len as usize
    }

    fn get(&self, i: usize, ctx: &u32) -> Option<extent::Extent> {
        if i >= self.len as usize {
            return None;
        }
        self.get_in(arena_ref_of(*ctx), i)
    }

    fn set(&mut self, i: usize, e: extent::Extent, ctx: &u32) {
        if i < self.len as usize {
            self.set_in(arena_of(*ctx), i, e);
        }
    }

    fn try_reserve(&mut self, extra: usize, ctx: &u32) -> Result<()> {
        let need = self.len as usize + extra;
        if need <= self.capacity() {
            return Ok(());
        }
        let ncap = need.next_power_of_two().max(4);
        let order = ncap.trailing_zeros() as u8;
        let Some(a) = arena_of(*ctx) else {
            return Err(Error::NoMem);
        };
        let noff = a.alloc(order)?;
        for i in 0..self.len as usize {
            if let Some(e) = self.get_in(Some(a), i) {
                a.set(noff + i as u32, e);
            }
        }
        if self.cap != 0 {
            a.free(self.cap.trailing_zeros() as u8, self.off);
        }
        self.off = noff;
        self.cap = ncap as u32;
        Ok(())
    }

    fn insert(&mut self, i: usize, e: extent::Extent, ctx: &u32) {
        let n = self.len as usize;
        if i > n || n >= self.capacity() {
            return;
        }
        #[cfg(rustfs_extent_trace)]
        trace_extent_insert(((n - i) * core::mem::size_of::<extent::Extent>()) as u64);
        if self.cap == 0 {
            let mut j = n;
            while j > i {
                self.inline[j] = self.inline[j - 1];
                j -= 1;
            }
            self.inline[i] = e;
            self.len += 1;
            return;
        }
        let Some(a) = arena_of(*ctx) else { return };
        let base = self.off as usize;
        a.shift_right(base + i, n - i);
        a.set((base + i) as u32, e);
        self.len += 1;
    }

    fn remove(&mut self, i: usize, ctx: &u32) {
        let n = self.len as usize;
        if i >= n {
            return;
        }
        #[cfg(rustfs_extent_trace)]
        trace_extent_remove(((n - i - 1) * core::mem::size_of::<extent::Extent>()) as u64);
        if self.cap != 0 {
            if let Some(a) = arena_of(*ctx) {
                let base = self.off as usize;
                a.shift_left(base + i, n - i - 1);
            }
        }
        self.len = (n - 1) as u32;
    }

    fn truncate(&mut self, n: usize, _ctx: &u32) {
        self.len = (self.len as usize).min(n) as u32;
    }
}

#[cfg(rustfs_extent_trace)]
const TRACE_SEEN_WRITE: u32 = 1;
#[cfg(rustfs_extent_trace)]
const TRACE_SEEN_TRUNC: u32 = 2;
#[cfg(rustfs_extent_trace)]
const TRACE_PRE_TRUNC: u32 = 4;
#[cfg(rustfs_extent_trace)]
const TRACE_SEEN_ALLOC: u32 = 8;

/// Evaluation-only per-file extent-generation trace. Never compiled into the
/// production module (the build adds `--cfg rustfs_extent_trace` only for the
/// trace experiment), so FileData stays 40 B and the normal hot path is
/// unchanged.
#[cfg(rustfs_extent_trace)]
#[derive(Clone, Copy)]
struct FileTrace {
    ino: u64,
    first_write_off: u64,
    first_write_len: u64,
    pre_trunc_size: u64,
    size: u64,
    max_end: u64,
    writes: u32,
    truncs: u32,
    allocs: u32,
    flags: u32,
    last_alloc_seq: u64,
    interleave_events: u32,
    interleave_allocs: u64,
    write_bytes: u64,
    overwrite_bytes: u64,
    new_bytes: u64,
    alloc_bytes: u64,
}

#[cfg(rustfs_extent_trace)]
impl FileTrace {
    const fn new() -> Self {
        Self {
            ino: 0,
            first_write_off: 0,
            first_write_len: 0,
            pre_trunc_size: 0,
            size: 0,
            max_end: 0,
            writes: 0,
            truncs: 0,
            allocs: 0,
            flags: 0,
            last_alloc_seq: 0,
            interleave_events: 0,
            interleave_allocs: 0,
            write_bytes: 0,
            overwrite_bytes: 0,
            new_bytes: 0,
            alloc_bytes: 0,
        }
    }
}

#[cfg(rustfs_extent_trace)]
const TRACE_WSIZE_BINS: usize = 12;
#[cfg(rustfs_extent_trace)]
const TRACE_OFFSET_BINS: usize = 4;
#[cfg(rustfs_extent_trace)]
const TRACE_ALIGN_BINS: usize = 3;

#[cfg(rustfs_extent_trace)]
struct TraceAgg {
    alloc_seq: u64,
    write_size: [u64; TRACE_WSIZE_BINS],
    offset: [u64; TRACE_OFFSET_BINS],
    align: [u64; TRACE_ALIGN_BINS],
    extent_inserts: u64,
    extent_removes: u64,
    extent_moved_bytes: u64,
    direct_maps: u64,
    direct_bytes: u64,
}

#[cfg(rustfs_extent_trace)]
impl TraceAgg {
    const fn new() -> Self {
        Self {
            alloc_seq: 0,
            write_size: [0; TRACE_WSIZE_BINS],
            offset: [0; TRACE_OFFSET_BINS],
            align: [0; TRACE_ALIGN_BINS],
            extent_inserts: 0,
            extent_removes: 0,
            extent_moved_bytes: 0,
            direct_maps: 0,
            direct_bytes: 0,
        }
    }
}

#[cfg(rustfs_extent_trace)]
static mut TRACE_AGG: TraceAgg = TraceAgg::new();

#[cfg(rustfs_extent_trace)]
fn trace_agg() -> &'static mut TraceAgg {
    unsafe { &mut *core::ptr::addr_of_mut!(TRACE_AGG) }
}

#[cfg(rustfs_extent_trace)]
fn trace_extent_insert(moved_bytes: u64) {
    let a = trace_agg();
    a.extent_inserts += 1;
    a.extent_moved_bytes += moved_bytes;
}

#[cfg(rustfs_extent_trace)]
fn trace_extent_remove(moved_bytes: u64) {
    let a = trace_agg();
    a.extent_removes += 1;
    a.extent_moved_bytes += moved_bytes;
}

#[cfg(rustfs_extent_trace)]
fn trace_direct_map(bytes: u64) {
    let a = trace_agg();
    a.direct_maps += 1;
    a.direct_bytes += bytes;
}

#[cfg(rustfs_extent_trace)]
fn trace_size_bin(len: u64) -> usize {
    if len <= 64 {
        0
    } else if len <= 256 {
        1
    } else if len <= 1024 {
        2
    } else if len <= 4096 {
        3
    } else if len <= 8192 {
        4
    } else if len <= 16384 {
        5
    } else if len <= 32768 {
        6
    } else if len <= 65536 {
        7
    } else if len <= 131072 {
        8
    } else if len <= 1_048_576 {
        9
    } else if len <= 16_777_216 {
        10
    } else {
        11
    }
}

#[cfg(rustfs_extent_trace)]
fn trace_prepare(ctx: u32, h: u32, pos: u64, len: u64) {
    let Some(files) = files_of(ctx) else { return };
    let Some(fd) = files.get_mut(h as usize) else { return };
    let mut covered = 0u64;
    for seg in fd.map.segments_ctx(pos, len, &ctx) {
        if seg.doff.is_some() {
            covered += seg.len;
        }
    }
    let end = pos.saturating_add(len);
    let t = &mut fd.trace;
    let off_kind = if pos == 0 {
        0
    } else if pos == t.max_end {
        1
    } else if pos < t.max_end {
        2
    } else {
        3
    };
    let align_kind = if pos & (PAGE_SIZE as u64 - 1) == 0 && len & (PAGE_SIZE as u64 - 1) == 0 {
        0
    } else if pos & 7 == 0 && len & 7 == 0 {
        1
    } else {
        2
    };
    if t.flags & TRACE_SEEN_WRITE == 0 {
        t.first_write_off = pos;
        t.first_write_len = len;
        t.flags |= TRACE_SEEN_WRITE;
    }
    t.writes += 1;
    t.write_bytes += len;
    t.overwrite_bytes += covered;
    t.new_bytes += len - covered;
    if end > t.max_end {
        t.max_end = end;
    }
    if end > t.size {
        t.size = end;
    }
    let a = trace_agg();
    a.write_size[trace_size_bin(len)] += 1;
    a.offset[off_kind] += 1;
    a.align[align_kind] += 1;
}

#[cfg(rustfs_extent_trace)]
fn trace_alloc(ctx: u32, h: u32, ino: u64, pos: u64, len: u64) {
    let Some(files) = files_of(ctx) else { return };
    let Some(fd) = files.get_mut(h as usize) else { return };
    let t = &mut fd.trace;
    t.ino = ino;
    let a = trace_agg();
    a.alloc_seq += 1;
    let seq = a.alloc_seq;
    if t.flags & TRACE_SEEN_ALLOC != 0 && seq > t.last_alloc_seq + 1 {
        t.interleave_events += 1;
        t.interleave_allocs += seq - t.last_alloc_seq - 1;
    }
    t.flags |= TRACE_SEEN_ALLOC;
    t.last_alloc_seq = seq;
    t.allocs += 1;
    t.alloc_bytes += len;
    if pos.saturating_add(len) > t.size {
        t.size = pos.saturating_add(len);
    }
    if pos.saturating_add(len) > t.max_end {
        t.max_end = pos.saturating_add(len);
    }
}

#[cfg(rustfs_extent_trace)]
fn trace_truncate(ctx: u32, h: u32, ino: u64, size: u64) {
    let Some(files) = files_of(ctx) else { return };
    let Some(fd) = files.get_mut(h as usize) else { return };
    let t = &mut fd.trace;
    t.ino = ino;
    if t.flags & TRACE_SEEN_WRITE == 0 {
        // Keep the last truncate before the first write: linkers often open
        // with O_TRUNC (size 0) and then ftruncate to the output size.
        t.pre_trunc_size = size;
        if size != 0 {
            t.flags |= TRACE_PRE_TRUNC;
        }
    }
    t.flags |= TRACE_SEEN_TRUNC;
    t.truncs += 1;
    t.size = size;
    if size < t.max_end {
        t.max_end = size;
    }
}

struct FileData {
    map: extent::ExtentMap<FileExtents>,
    #[cfg(rustfs_extent_trace)]
    trace: FileTrace,
}

#[cfg(not(rustfs_extent_trace))]
const _: () = assert!(core::mem::size_of::<FileData>() <= 40);

impl FileData {
    fn new() -> Self {
        Self {
            map: extent::ExtentMap::from_store(FileExtents::new()),
            #[cfg(rustfs_extent_trace)]
            trace: FileTrace::new(),
        }
    }
}

type FileVec = chunked::ChunkedVec<KernelSource, FileData, FILES_INLINE, FILES_INDEX>;
type FileFree = chunked::ChunkedVec<KernelSource, u32, 4, 8>;

// ---------------- per-mount contexts ----------------

/// One mount's engine state. The fields used to be module globals; they are
/// grouped here so several mounts can run at once. Accessors below take a
/// field's address from the static array directly, so two fields can be
/// borrowed at once without ever forming a `&mut Ctx` (which would alias
/// under the Rust memory model when clones share the image).
struct Ctx {
    files: FileVec,
    file_free: FileFree,
    arena: SharedExtents,
    ns: Ns,
    data_next: u64,
    clone: bool,
}

static mut CTX: [MaybeUninit<Ctx>; MAX_CTX] = [const { MaybeUninit::uninit() }; MAX_CTX];
static mut CTX_USED: [bool; MAX_CTX] = [false; MAX_CTX];

fn ctx_base(id: u32) -> Option<*mut Ctx> {
    let i = id as usize;
    if i >= MAX_CTX {
        return None;
    }
    unsafe {
        if !CTX_USED[i] {
            return None;
        }
        Some((core::ptr::addr_of_mut!(CTX) as *mut Ctx).add(i))
    }
}

macro_rules! ctx_field {
    ($id:expr, $f:ident) => {{
        match ctx_base($id) {
            // Safety: the caller is in an unsafe block; the slot is
            // initialized and this field pointer is derived from the static
            // array, not from a `&mut Ctx`.
            Some(c) => Some(core::ptr::addr_of_mut!((*c).$f)),
            None => None,
        }
    }};
}

/// Serializes engine/store calls for one mount context. The kernel can enter
/// the VFS concurrently; each mount has its own lock, and the only shared
/// state left is the chunk registry and the base image lifetime, which have
/// their own locks in the C shim.
struct Guard(u32);

impl Guard {
    fn new(ctx: u32) -> Self {
        unsafe { kfs_lock(ctx) };
        Guard(ctx)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        unsafe { kfs_unlock(self.0) };
    }
}

fn files_of(id: u32) -> Option<&'static mut FileVec> {
    // Safety: callers hold the engine lock, so the field is uniquely
    // borrowed for the duration of this call.
    unsafe { ctx_field!(id, files).map(|p| &mut *p) }
}

fn file_free_of(id: u32) -> Option<&'static mut FileFree> {
    unsafe { ctx_field!(id, file_free).map(|p| &mut *p) }
}

fn arena_of(id: u32) -> Option<&'static mut SharedExtents> {
    unsafe { ctx_field!(id, arena).map(|p| &mut *p) }
}

fn arena_ref_of(id: u32) -> Option<&'static SharedExtents> {
    unsafe { ctx_field!(id, arena).map(|p| &*p) }
}

fn ns_of(id: u32) -> Option<&'static mut Ns> {
    unsafe { ctx_field!(id, ns).map(|p| &mut *p) }
}

/// Dense payload placement: bytes are handed out sequentially, 8-byte
/// aligned for small extents and page aligned for extents >= 4 KiB so
/// backing pages can be mapped directly. A clone always allocates a fresh
/// private extent; it never reuses base data.
fn dense_alloc(id: u32, len: u64) -> Option<u64> {
    let len = (len + 7) & !7;
    let clone = clone_of(id);
    let align = PAGE_SIZE as u64;
    unsafe {
        let p = ctx_field!(id, data_next)?;
        let mut off = *p;
        if len >= PAGE_SIZE as u64 {
            off = off.checked_add(align - 1)? & !(align - 1);
        }
        let end = off.checked_add(len)?;
        if !clone && end >= BASE_LIMIT {
            return None;
        }
        *p = end;
        Some(if clone { BASE_LIMIT + off } else { off })
    }
}

/// Reserve one page-aligned virtual span for a pre-sized regular file. The
/// backing file is sparse, so no data blocks are allocated for unwritten
/// bytes; only the logical data-offset span is reserved. Returns None on a
/// clone (COW data must stay private) or when the span would cross the base
/// limit (the caller then falls back to ordinary extent allocation).
#[cfg(rustfs_direct_map)]
fn direct_reserve(id: u32, size: u64) -> Option<u64> {
    if clone_of(id) || size == 0 {
        return None;
    }
    let page = PAGE_SIZE as u64;
    let len = size.checked_add(page - 1)? & !(page - 1);
    unsafe {
        let p = ctx_field!(id, data_next)?;
        let off = (*p).checked_add(page - 1)? & !(page - 1);
        let end = off.checked_add(len)?;
        if end >= BASE_LIMIT {
            return None;
        }
        *p = end;
        Some(off)
    }
}

/// Map an uncovered file range directly onto a sparse reserved backing span.
/// Logical offsets inside the span are computed as `base + (foff - start)`;
/// unwritten holes stay sparse backing holes (zero reads, no disk blocks).
/// The span is capped at the next existing extent, and grows geometrically
/// from 4 KiB (up to 16 MiB) using the file's current mapped length. Returns
/// `(doff, covered_len)` for the current write; None means use the normal
/// extent allocator (clone, base-limit fallback, or no room).
#[cfg(rustfs_direct_map)]
fn direct_write_prepare(ctx: u32, h: u32, off: u64, end: u64) -> Option<(u64, u64)> {
    if clone_of(ctx) || off >= end {
        return None;
    }
    let files = files_of(ctx)?;
    let fd = files.get_mut(h as usize)?;
    let dist;
    {
        let mut segs = fd.map.segments_ctx(off, u64::MAX, &ctx);
        let seg = segs.next()?;
        if seg.doff.is_some() || seg.foff != off || seg.len == 0 {
            return None;
        }
        dist = seg.len;
    }
    let page = PAGE_SIZE as u64;
    let aligned = off & !(page - 1);
    let start = if aligned < off {
        let gap = off - aligned;
        let mut it = fd.map.segments_ctx(aligned, gap, &ctx);
        let safe = match it.next() {
            Some(s) => s.doff.is_none() && s.foff == aligned && s.len == gap,
            None => false,
        };
        if safe {
            aligned
        } else {
            off
        }
    } else {
        off
    };
    let next_exists = dist < u64::MAX - off;
    let map_len = fd.map.len();
    let mut total = 0u64;
    if map_len == 0 {
        // A one-shot small write already stays a single extent and dense
        // packing must not spend a whole page on tiny files.
        return None;
    } else if map_len <= 64 {
        for e in fd.map.extents_ctx(&ctx) {
            total = total.saturating_add(e.len);
        }
        if total < page {
            return None;
        }
    } else {
        total = u64::MAX;
    }
    let mut growth = page;
    let cap = 16 * 1024 * 1024u64;
    while growth <= total && growth < cap {
        growth <<= 1;
    }
    let needed = end - off;
    let mut target = core::cmp::max(needed, growth);
    if next_exists {
        target = core::cmp::min(target, dist);
    }
    if target == 0 {
        return None;
    }
    let rounded = target.checked_add(page - 1)? & !(page - 1);
    if !next_exists || rounded <= dist {
        target = rounded;
    }
    let l = core::cmp::min(target, needed);
    if l == 0 {
        return None;
    }
    let region_end = off.checked_add(target)?;
    let region_len = region_end.checked_sub(start)?;
    let base = direct_reserve(ctx, region_len)?;
    if fd.map.insert_ctx(start, base, region_len, &ctx).is_err() {
        return None;
    }
    #[cfg(rustfs_extent_trace)]
    trace_direct_map(region_len);
    let doff = base.checked_add(off - start)?;
    Some((doff, l))
}

fn clone_of(id: u32) -> bool {
    unsafe { ctx_field!(id, clone).is_some_and(|p| *p) }
}

// ---------------- namespace ----------------

// Chunk budgets are compile-time caps: exceeding one is an explicit
// allocation error, never a silent stop. The C shim's chunk registry is the
// hard ceiling shared by every store (RUSTFS_CHUNKS_MAX).
//
// They are small on purpose: the chunk tables are inline arrays, and this
// value is built on the kernel stack (16 KiB on x86_64). The probe needs
// single-digit nodes; large-scale namespace runs use the userspace harness.
// Growing past this needs in-place construction, not bigger constants.
const NS_INLINE: usize = 2;
// Node slots are the largest need (one node per file); tables and names
// need fewer chunks at 1M files. Kept small enough for the kernel stack.
const NS_NODE_INDEX: usize = 48;
const NS_INDEX: usize = 32;

type Ns = namespace_kernel::KernelNamespace<
    KernelSource,
    NS_INLINE,
    NS_NODE_INDEX,
    NS_INLINE,
    NS_INDEX,
    NS_INLINE,
    NS_INDEX,
>;

fn errno(e: Error) -> i64 {
    match e {
        Error::NoMem => -12,
        Error::Overflow => -75,
        Error::Invalid => -22,
        Error::NotFound => -2,
        Error::Exists => -17,
        Error::NotDir => -20,
        Error::IsDir => -21,
        Error::NotEmpty => -39,
    }
}

fn kind_code(k: namespace::Kind) -> u32 {
    match k {
        namespace::Kind::Dir => 0,
        namespace::Kind::File => 1,
        namespace::Kind::Symlink => 2,
    }
}

/// Borrow a dentry name for the duration of the call. The VFS owns it.
unsafe fn name_at<'a>(p: *const u8, len: usize) -> &'a [u8] {
    if p.is_null() || len == 0 || len > namespace::MAX_NAME {
        return &[];
    }
    core::slice::from_raw_parts(p, len)
}

#[no_mangle]
pub extern "C" fn rustfs_ns_root(_ctx: u32) -> u64 {
    namespace::ROOT
}

#[no_mangle]
pub extern "C" fn rustfs_ns_lookup(
    ctx: u32,
    parent: u64,
    name: *const u8,
    len: usize,
) -> u64 {
    let _g = Guard::new(ctx);
    let Some(ns) = ns_of(ctx) else { return 0 };
    match ns.lookup(parent, unsafe { name_at(name, len) }) {
        Ok(Some(ino)) => ino,
        _ => 0,
    }
}

#[no_mangle]
pub extern "C" fn rustfs_ns_create(
    ctx: u32,
    parent: u64,
    name: *const u8,
    len: usize,
    dir: bool,
    mode: u32,
) -> i64 {
    let _g = Guard::new(ctx);
    let Some(ns) = ns_of(ctx) else { return -5 };
    let name = unsafe { name_at(name, len) };
    let ino = match if dir {
        ns.mkdir(parent, name)
    } else {
        ns.create(parent, name, namespace::Kind::File)
    } {
        Ok(ino) => ino,
        Err(e) => return errno(e),
    };
    if mode != 0 {
        if let Err(e) = ns.set_mode(ino, (mode & 0o7777) as u16) {
            let _ = ns.unlink(parent, name);
            return errno(e);
        }
    }
    ino as i64
}

/// Look up a name, fetch inode metadata and mark the node open in one lock.
/// Returns 0 when the name does not exist, negative errno on error, or ino.
#[no_mangle]
pub extern "C" fn rustfs_ns_lookup_iget(
    ctx: u32,
    parent: u64,
    name: *const u8,
    len: usize,
    kind: *mut u32,
    nlink: *mut u32,
    size: *mut u64,
    mode: *mut u32,
    aux: *mut u64,
) -> i64 {
    let _g = Guard::new(ctx);
    let Some(ns) = ns_of(ctx) else { return -5 };
    let name = unsafe { name_at(name, len) };
    let ino = match ns.lookup(parent, name) {
        Ok(Some(ino)) => ino,
        Ok(None) => return 0,
        Err(e) => return errno(e),
    };
    let Some(st) = ns.stat(ino) else { return -2 };
    let auxv = match ns.aux(ino) {
        Ok(v) => v,
        Err(e) => return errno(e),
    };
    if let Err(e) = ns.open(ino) {
        return errno(e);
    }
    unsafe {
        if let Some(v) = kind.as_mut() {
            *v = kind_code(st.kind);
        }
        if let Some(v) = nlink.as_mut() {
            *v = st.nlink;
        }
        if let Some(v) = size.as_mut() {
            *v = st.size;
        }
        if let Some(v) = mode.as_mut() {
            *v = st.mode as u32;
        }
        if let Some(v) = aux.as_mut() {
            *v = auxv;
        }
    }
    ino as i64
}

/// Fetch inode metadata and mark the namespace node open in one lock. The VFS
/// calls this only when it creates a new inode object for a namespace node.
/// Look up a regular file and open it, or create it when absent, under one
/// per-mount lock. Sets *created to 1 when a new file and data handle were
/// created. Returns 0 when absent and create is false, negative errno on
/// error, or the inode number.
#[no_mangle]
pub extern "C" fn rustfs_ns_lookup_or_create_file(
    ctx: u32,
    parent: u64,
    name: *const u8,
    len: usize,
    mode: u32,
    create: bool,
    created: *mut u8,
    kind: *mut u32,
    nlink: *mut u32,
    size: *mut u64,
    fmode: *mut u32,
    aux: *mut u64,
) -> i64 {
    let _g = Guard::new(ctx);
    if created.is_null() {
        return -22;
    }
    let Some(ns) = ns_of(ctx) else { return -5 };
    let name = unsafe { name_at(name, len) };
    let mut made = 0u8;
    let (ino, k, nl, sz, md, ax) = match ns.lookup(parent, name) {
        Ok(Some(ino)) => {
            let Some(st) = ns.stat(ino) else { return -2 };
            let auxv = match ns.aux(ino) {
                Ok(v) => v,
                Err(e) => return errno(e),
            };
            if let Err(e) = ns.open(ino) {
                return errno(e);
            }
            (ino, kind_code(st.kind), st.nlink, st.size, st.mode as u32, auxv)
        }
        Ok(None) => {
            if !create {
                return 0;
            }
            let ino = match ns.create(parent, name, namespace::Kind::File) {
                Ok(ino) => ino,
                Err(e) => return errno(e),
            };
            let Some(h) = alloc_file_data(ctx) else {
                let _ = ns.unlink(parent, name);
                return -12;
            };
            if ns.set_created_meta(ino, (mode & 0o7777) as u16, h as u64 + 1, true).is_err() {
                if let Some(ff) = file_free_of(ctx) {
                    let _ = ff.push(h);
                }
                let _ = ns.unlink(parent, name);
                return -5;
            }
            made = 1;
            (ino, kind_code(namespace::Kind::File), 1u32, 0u64, mode & 0o7777, h as u64 + 1)
        }
        Err(e) => return errno(e),
    };
    unsafe {
        *created = made;
        if let Some(v) = kind.as_mut() {
            *v = k;
        }
        if let Some(v) = nlink.as_mut() {
            *v = nl;
        }
        if let Some(v) = size.as_mut() {
            *v = sz;
        }
        if let Some(v) = fmode.as_mut() {
            *v = md;
        }
        if let Some(v) = aux.as_mut() {
            *v = ax;
        }
    }
    ino as i64
}

#[no_mangle]
pub extern "C" fn rustfs_ns_iget(
    ctx: u32,
    ino: u64,
    kind: *mut u32,
    nlink: *mut u32,
    size: *mut u64,
    mode: *mut u32,
    aux: *mut u64,
) -> i64 {
    let _g = Guard::new(ctx);
    let Some(ns) = ns_of(ctx) else { return -5 };
    let Some(st) = ns.stat(ino) else { return -2 };
    let auxv = match ns.aux(ino) {
        Ok(v) => v,
        Err(e) => return errno(e),
    };
    if let Err(e) = ns.open(ino) {
        return errno(e);
    }
    unsafe {
        if let Some(v) = kind.as_mut() {
            *v = kind_code(st.kind);
        }
        if let Some(v) = nlink.as_mut() {
            *v = st.nlink;
        }
        if let Some(v) = size.as_mut() {
            *v = st.size;
        }
        if let Some(v) = mode.as_mut() {
            *v = st.mode as u32;
        }
        if let Some(v) = aux.as_mut() {
            *v = auxv;
        }
    }
    0
}

/// Reuse a file-table slot if one was freed, otherwise append. The slot is
/// always reset to a fresh empty extent map before being handed out.
fn alloc_file_data(ctx: u32) -> Option<u32> {
    let files = files_of(ctx)?;
    let file_free = file_free_of(ctx)?;
    let n = file_free.len();
    let reused = if n > 0 { file_free.remove_at(n - 1) } else { None };
    match reused {
        Some(h) => {
            *files.get_mut(h as usize)? = FileData::new();
            Some(h)
        }
        None => {
            let h = files.len();
            files.push(FileData::new()).ok()?;
            u32::try_from(h).ok()
        }
    }
}

/// Create a regular file and its data handle, set mode/aux, and mark the
/// namespace inode open in one per-mount lock acquisition. Returns the inode
/// number and writes aux = handle + 1 to `out_aux`; on failure no namespace or
/// file-table entry is left behind.
#[no_mangle]
pub extern "C" fn rustfs_ns_create_file(
    ctx: u32,
    parent: u64,
    name: *const u8,
    len: usize,
    mode: u32,
    out_aux: *mut u64,
) -> i64 {
    let _g = Guard::new(ctx);
    if out_aux.is_null() {
        return -22;
    }
    let Some(ns) = ns_of(ctx) else { return -5 };
    let name = unsafe { name_at(name, len) };
    let ino = match ns.create(parent, name, namespace::Kind::File) {
        Ok(i) => i,
        Err(e) => return errno(e),
    };
    let Some(h) = alloc_file_data(ctx) else {
        let _ = ns.unlink(parent, name);
        return -12;
    };
    if ns.set_created_meta(ino, (mode & 0o7777) as u16, h as u64 + 1, true).is_err() {
        if let Some(ff) = file_free_of(ctx) {
            let _ = ff.push(h);
        }
        let _ = ns.unlink(parent, name);
        return -5;
    }
    unsafe { *out_aux = h as u64 + 1 };
    ino as i64
}

#[no_mangle]
pub extern "C" fn rustfs_ns_unlink(
    ctx: u32,
    parent: u64,
    name: *const u8,
    len: usize,
    dir: bool,
) -> i64 {
    let _g = Guard::new(ctx);
    let Some(ns) = ns_of(ctx) else { return -5 };
    let name = unsafe { name_at(name, len) };
    let r = if dir {
        ns.rmdir(parent, name)
    } else {
        ns.unlink(parent, name)
    };
    match r {
        Ok(()) => 0,
        Err(e) => errno(e),
    }
}

#[no_mangle]
pub extern "C" fn rustfs_ns_rename(
    ctx: u32,
    old_parent: u64,
    old_name: *const u8,
    old_len: usize,
    new_parent: u64,
    new_name: *const u8,
    new_len: usize,
) -> i64 {
    let _g = Guard::new(ctx);
    let Some(ns) = ns_of(ctx) else { return -5 };
    let old = unsafe { name_at(old_name, old_len) };
    let new = unsafe { name_at(new_name, new_len) };
    match ns.rename(old_parent, old, new_parent, new) {
        Ok(()) => 0,
        Err(e) => errno(e),
    }
}

#[no_mangle]
pub extern "C" fn rustfs_ns_set_mode(ctx: u32, ino: u64, mode: u32) -> i64 {
    let _g = Guard::new(ctx);
    let Some(ns) = ns_of(ctx) else { return -5 };
    match ns.set_mode(ino, (mode & 0o7777) as u16) {
        Ok(()) => 0,
        Err(e) => errno(e),
    }
}

#[no_mangle]
pub extern "C" fn rustfs_ns_link(
    ctx: u32,
    parent: u64,
    name: *const u8,
    len: usize,
    ino: u64,
) -> i64 {
    let _g = Guard::new(ctx);
    let Some(ns) = ns_of(ctx) else { return -5 };
    match ns.link(ino, parent, unsafe { name_at(name, len) }) {
        Ok(()) => 0,
        Err(e) => errno(e),
    }
}

#[no_mangle]
pub extern "C" fn rustfs_ns_symlink(
    ctx: u32,
    parent: u64,
    name: *const u8,
    len: usize,
) -> i64 {
    let _g = Guard::new(ctx);
    let Some(ns) = ns_of(ctx) else { return -5 };
    match ns.create(parent, unsafe { name_at(name, len) }, namespace::Kind::Symlink) {
        Ok(ino) => ino as i64,
        Err(e) => errno(e),
    }
}

#[no_mangle]
pub extern "C" fn rustfs_ns_set_size(ctx: u32, ino: u64, size: u64) -> i64 {
    let _g = Guard::new(ctx);
    let Some(ns) = ns_of(ctx) else { return -5 };
    match ns.set_size(ino, size) {
        Ok(()) => 0,
        Err(e) => errno(e),
    }
}

#[no_mangle]
pub extern "C" fn rustfs_ns_close(ctx: u32, ino: u64) -> i64 {
    let _g = Guard::new(ctx);
    let Some(ns) = ns_of(ctx) else { return -5 };
    match ns.close(ino) {
        Ok(()) => 0,
        Err(e) => errno(e),
    }
}

#[no_mangle]
pub extern "C" fn rustfs_ns_set_aux(ctx: u32, ino: u64, aux: u64) -> i64 {
    let _g = Guard::new(ctx);
    let Some(ns) = ns_of(ctx) else { return -5 };
    match ns.set_aux(ino, aux) {
        Ok(()) => 0,
        Err(e) => errno(e),
    }
}

pub type EmitFn =
    extern "C" fn(*mut core::ffi::c_void, u64, u64, u32, *const u8, usize) -> bool;

#[no_mangle]
pub extern "C" fn rustfs_ns_readdir(
    ctx: u32,
    ino: u64,
    start: u64,
    emit_ctx: *mut core::ffi::c_void,
    emit: EmitFn,
) -> i64 {
    let _g = Guard::new(ctx);
    let Some(ns) = ns_of(ctx) else { return -5 };
    let nsr: &Ns = ns;
    let mut buf = [0u8; 255];
    let r = nsr.readdir_ranges_from(ino, start as usize, |slot, child, kind, c| {
        if let Some(s) = c.inline_name() {
            return emit(
                emit_ctx,
                slot as u64,
                child,
                kind_code(kind),
                s.as_ptr(),
                s.len(),
            );
        }
        let Some(range) = c.arena_range() else { return false };
        if let Some(s) = nsr.name_slice(range) {
            return emit(
                emit_ctx,
                slot as u64,
                child,
                kind_code(kind),
                s.as_ptr(),
                s.len(),
            );
        }
        if !nsr.name(range, &mut buf[..range.len as usize]) {
            return false;
        }
        emit(
            emit_ctx,
            slot as u64,
            child,
            kind_code(kind),
            buf.as_ptr(),
            range.len as usize,
        )
    });
    match r {
        Ok(()) => 0,
        Err(e) => errno(e),
    }
}

// ---------------- context lifecycle ----------------

/// Create the engine state for context `id`.
#[no_mangle]
pub extern "C" fn rustfs_ctx_create(id: u32, clone: bool) -> bool {
    let _g = Guard::new(id);
    if ctx_base(id).is_some() {
        return false;
    }
    let src = KernelSource;
    let Ok(ns) = Ns::new(src) else { return false };
    let files = FileVec::new(src);
    let file_free = FileFree::new(src);
    let arena = SharedExtents::new(src);
    unsafe {
        let c = (core::ptr::addr_of_mut!(CTX) as *mut Ctx).add(id as usize);
        // Write fields in place: a full Ctx temporary would be a large
        // kernel-stack object, and each field is independent.
        core::ptr::addr_of_mut!((*c).files).write(files);
        core::ptr::addr_of_mut!((*c).file_free).write(file_free);
        core::ptr::addr_of_mut!((*c).arena).write(arena);
        core::ptr::addr_of_mut!((*c).ns).write(ns);
        core::ptr::addr_of_mut!((*c).data_next).write(0);
        core::ptr::addr_of_mut!((*c).clone).write(clone);
        CTX_USED[id as usize] = true;
    }
    true
}

/// Bytes of one context and the fixed table size, for the mount-time report.
#[no_mangle]
pub extern "C" fn rustfs_ctx_size() -> u64 {
    core::mem::size_of::<Ctx>() as u64
}

#[no_mangle]
pub extern "C" fn rustfs_ctx_max() -> u64 {
    MAX_CTX as u64
}

#[no_mangle]
pub extern "C" fn rustfs_ctx_live() -> u32 {
    let mut n = 0u32;
    let mut i = 0usize;
    while i < MAX_CTX {
        if unsafe { CTX_USED[i] } {
            n += 1;
        }
        i += 1;
    }
    n
}

/// Drop one context and everything it owns: namespace stores, file extents
/// and the extent arena. Private chunks are returned to the kernel chunk
/// registry; chunks still shared with the base image are skipped by
/// `ChunkedVec`'s drop.
#[no_mangle]
pub extern "C" fn rustfs_ctx_destroy(id: u32) {
    let _g = Guard::new(id);
    let i = id as usize;
    if i < MAX_CTX {
        unsafe {
            if CTX_USED[i] {
                CTX_USED[i] = false;
                let c = (core::ptr::addr_of_mut!(CTX) as *mut Ctx).add(i);
                core::ptr::drop_in_place(c);
            }
        }
    }
}

/// Evaluation-only extent-count histogram (queried through the
/// rustfs_file_hist module parameter while the mount is idle). Counts
/// non-empty files by number of extents; no hot-path cost.
#[no_mangle]
pub extern "C" fn rustfs_file_hist(ctx: u32, counts: *mut u64, n: u32) -> i64 {
    let _g = Guard::new(ctx);
    if counts.is_null() || n == 0 {
        return -22;
    }
    let Some(files) = files_of(ctx) else { return -5 };
    let nb = n as usize;
    let mut total = 0i64;
    for i in 0..files.len() {
        let Some(fd) = files.get(i) else { continue };
        let e = fd.map.len();
        if e == 0 {
            continue;
        }
        let b = core::cmp::min(e, nb - 1);
        unsafe {
            let p = counts.add(b);
            *p = *p + 1;
        }
        total += 1;
    }
    total
}

#[cfg(rustfs_extent_trace)]
const TRACE_HEADER: usize = 24;

#[cfg(rustfs_extent_trace)]
fn trace_shape(fd: &FileData, ctx: &u32) -> (u64, u64, u64, u64) {
    let mut extents = 0u64;
    let mut mapped = 0u64;
    let mut phys_gap = 0u64;
    let mut logical_gap = 0u64;
    let mut prev: Option<extent::Extent> = None;
    for e in fd.map.extents_ctx(ctx) {
        extents += 1;
        mapped += e.len;
        if let Some(p) = prev {
            if p.end() == e.foff {
                if p.doff + p.len != e.doff {
                    phys_gap += 1;
                }
            } else {
                logical_gap += 1;
            }
        }
        prev = Some(e);
    }
    (extents, mapped, phys_gap, logical_gap)
}

#[cfg(rustfs_extent_trace)]
fn trace_active(t: &FileTrace) -> bool {
    t.writes != 0 || t.truncs != 0 || t.allocs != 0
}

#[cfg(rustfs_extent_trace)]
#[no_mangle]
pub extern "C" fn rustfs_trace_reset(ctx: u32) -> i64 {
    let _g = Guard::new(ctx);
    *trace_agg() = TraceAgg::new();
    let Some(files) = files_of(ctx) else { return -5 };
    for i in 0..files.len() {
        if let Some(fd) = files.get_mut(i) {
            fd.trace = FileTrace::new();
        }
    }
    0
}

#[cfg(rustfs_extent_trace)]
#[no_mangle]
pub extern "C" fn rustfs_trace_get(ctx: u32, out: *mut u64, n: usize) -> i64 {
    let _g = Guard::new(ctx);
    if out.is_null() || n < TRACE_HEADER + TRACE_WSIZE_BINS + TRACE_OFFSET_BINS + TRACE_ALIGN_BINS {
        return -22;
    }
    let Some(files) = files_of(ctx) else { return -5 };
    let dst = unsafe { core::slice::from_raw_parts_mut(out, n) };
    for v in dst.iter_mut() {
        *v = 0;
    }
    let mut h = [0u64; TRACE_HEADER];
    for i in 0..files.len() {
        let Some(fd) = files.get(i) else { continue };
        let t = fd.trace;
        if !trace_active(&t) {
            continue;
        }
        h[0] += 1;
        h[5] += t.writes as u64;
        h[6] += t.write_bytes;
        h[7] += t.overwrite_bytes;
        h[8] += t.new_bytes;
        h[9] += t.allocs as u64;
        h[10] += t.alloc_bytes;
        h[11] += t.interleave_events as u64;
        h[12] += t.interleave_allocs;
        let (extents, mapped, phys_gap, logical_gap) = trace_shape(fd, &ctx);
        h[13] += extents;
        h[14] += mapped;
        h[15] += t.size.saturating_sub(mapped);
        h[16] += phys_gap;
        h[17] += logical_gap;
        if extents > 1 {
            h[18] += 1;
        }
        if extents > 8 {
            h[19] += 1;
        }
        if extents > h[20] {
            h[20] = extents;
        }
        if t.flags & TRACE_PRE_TRUNC != 0 {
            h[1] += 1;
            h[21] += t.pre_trunc_size;
            h[22] += mapped;
            if t.pre_trunc_size == t.size {
                h[2] += 1;
            }
        } else if t.writes != 0 && t.truncs == 0 {
            h[3] += 1;
        } else if t.writes == 0 && t.truncs != 0 {
            h[4] += 1;
        }
    }
    dst[..TRACE_HEADER].copy_from_slice(&h);
    let a = trace_agg();
    for (i, v) in a.write_size.iter().enumerate() {
        dst[TRACE_HEADER + i] = *v;
    }
    let off = TRACE_HEADER + TRACE_WSIZE_BINS;
    for (i, v) in a.offset.iter().enumerate() {
        dst[off + i] = *v;
    }
    let al = off + TRACE_OFFSET_BINS;
    for (i, v) in a.align.iter().enumerate() {
        dst[al + i] = *v;
    }
    let extra = al + TRACE_ALIGN_BINS;
    dst[extra] = a.extent_inserts;
    dst[extra + 1] = a.extent_removes;
    dst[extra + 2] = a.extent_moved_bytes;
    dst[extra + 3] = a.direct_maps;
    dst[extra + 4] = a.direct_bytes;
    0
}

#[cfg(rustfs_extent_trace)]
#[no_mangle]
pub extern "C" fn rustfs_trace_file(ctx: u32, ino: u64, out: *mut u64, n: usize) -> i64 {
    let _g = Guard::new(ctx);
    if out.is_null() || n < 19 {
        return -22;
    }
    let Some(files) = files_of(ctx) else { return -5 };
    let dst = unsafe { core::slice::from_raw_parts_mut(out, n) };
    for v in dst.iter_mut() {
        *v = 0;
    }
    for i in 0..files.len() {
        let Some(fd) = files.get(i) else { continue };
        let t = fd.trace;
        if t.ino != ino || !trace_active(&t) {
            continue;
        }
        let (extents, mapped, phys_gap, logical_gap) = trace_shape(fd, &ctx);
        dst[0] = 1;
        dst[1] = t.ino;
        dst[2] = t.size;
        dst[3] = extents;
        dst[4] = mapped;
        dst[5] = t.size.saturating_sub(mapped);
        dst[6] = t.writes as u64;
        dst[7] = t.write_bytes;
        dst[8] = t.overwrite_bytes;
        dst[9] = t.new_bytes;
        dst[10] = t.allocs as u64;
        dst[11] = t.interleave_events as u64;
        dst[12] = t.interleave_allocs;
        dst[13] = t.flags as u64;
        dst[14] = t.pre_trunc_size;
        dst[15] = phys_gap;
        dst[16] = logical_gap;
        dst[17] = t.first_write_off;
        dst[18] = t.first_write_len;
        return 0;
    }
    -2
}

#[cfg(rustfs_extent_trace)]
#[no_mangle]
pub extern "C" fn rustfs_trace_top(
    ctx: u32,
    k: usize,
    inos: *mut u64,
    exts: *mut u64,
    sizes: *mut u64,
    mapped: *mut u64,
) -> i64 {
    let _g = Guard::new(ctx);
    if inos.is_null() || exts.is_null() || sizes.is_null() || mapped.is_null() || k == 0 {
        return -22;
    }
    let Some(files) = files_of(ctx) else { return -5 };
    let kk = core::cmp::min(k, 8);
    let mut ti = [0u64; 8];
    let mut te = [0u64; 8];
    let mut ts = [0u64; 8];
    let mut tm = [0u64; 8];
    let mut count = 0usize;
    for i in 0..files.len() {
        let Some(fd) = files.get(i) else { continue };
        let t = fd.trace;
        if !trace_active(&t) || t.ino == 0 {
            continue;
        }
        let (extents, mp, _, _) = trace_shape(fd, &ctx);
        let mut pos = count.min(kk);
        if pos == kk {
            let last = kk - 1;
            if extents < te[last] || (extents == te[last] && t.size <= ts[last]) {
                continue;
            }
            pos = last;
        } else {
            count += 1;
        }
        while pos > 0 && (extents > te[pos - 1] || (extents == te[pos - 1] && t.size > ts[pos - 1])) {
            ti[pos] = ti[pos - 1];
            te[pos] = te[pos - 1];
            ts[pos] = ts[pos - 1];
            tm[pos] = tm[pos - 1];
            pos -= 1;
        }
        ti[pos] = t.ino;
        te[pos] = extents;
        ts[pos] = t.size;
        tm[pos] = mp;
    }
    let out_i = unsafe { core::slice::from_raw_parts_mut(inos, kk) };
    let out_e = unsafe { core::slice::from_raw_parts_mut(exts, kk) };
    let out_s = unsafe { core::slice::from_raw_parts_mut(sizes, kk) };
    let out_m = unsafe { core::slice::from_raw_parts_mut(mapped, kk) };
    for j in 0..kk {
        out_i[j] = ti[j];
        out_e[j] = te[j];
        out_s[j] = ts[j];
        out_m[j] = tm[j];
    }
    count as i64
}

/// Backing-file data range of one file for range-scoped fsync.
#[no_mangle]
pub extern "C" fn rustfs_file_fsync_range(
    ctx: u32,
    h: u32,
    out_off: *mut u64,
    out_len: *mut u64,
) -> i64 {
    let _g = Guard::new(ctx);
    if out_off.is_null() || out_len.is_null() {
        return -22;
    }
    let Some(files) = files_of(ctx) else { return -5 };
    let Some(fd) = files.get(h as usize) else { return -5 };
    let clone = clone_of(ctx);
    let mut lo = u64::MAX;
    let mut hi = 0u64;
    for e in fd.map.extents_ctx(&ctx) {
        if e.len == 0 || (clone && e.doff < BASE_LIMIT) {
            continue;
        }
        if e.doff < lo {
            lo = e.doff;
        }
        let end = e.doff.saturating_add(e.len);
        if end > hi {
            hi = end;
        }
    }
    unsafe {
        if hi <= lo {
            *out_off = 0;
            *out_len = 0;
        } else {
            *out_off = lo;
            *out_len = hi - lo;
        }
    }
    0
}

// ---------------- checkpoint image ----------------

const CK_MAGIC: u64 = 0x3147_4d49_5346_5252; // "RRFSIMG1"
const CK_VERSION: u64 = 1;
const CK_NSEC: usize = 5;
const CK_HDR: usize = 32;
const CK_SEC: usize = 24;
const CK_PAYLOAD: usize = CK_HDR + CK_NSEC * CK_SEC;
const CK_SCALARS: u64 = 1;
const CK_FILES: u64 = 2;
const CK_FILE_FREE: u64 = 3;
const CK_ARENA: u64 = 4;
const CK_NAMESPACE: u64 = 5;

fn put64(dst: &mut [u8], off: usize, v: u64) {
    debug_assert!(off + 8 <= dst.len());
    // Safety: callers bound the destination; the kernel build has no panic
    // handlers, so this is a raw store rather than a checked slice.
    unsafe {
        core::ptr::write_unaligned(dst.as_mut_ptr().add(off) as *mut u64, v.to_le());
    }
}

fn get64(src: &[u8], off: usize) -> u64 {
    debug_assert!(off + 8 <= src.len());
    // Safety: callers bound the source; see put64.
    u64::from_le(unsafe { core::ptr::read_unaligned(src.as_ptr().add(off) as *const u64) })
}

/// Remaining bytes from off, or an empty slice (no panic path).
fn tail(dst: &mut [u8], off: usize) -> &mut [u8] {
    match dst.get_mut(off..) {
        Some(s) => s,
        None => &mut [],
    }
}

fn arena_image_len(a: &SharedExtents) -> usize {
    a.mem.image_len() + 8 * (MAX_EXTENT_ORDER as usize + 1) + 16
}

/// Serialize the engine state. With `dst == NULL` returns the required size;
/// otherwise writes the image and returns its length (negative on error).
#[no_mangle]
pub extern "C" fn rustfs_checkpoint(ctx: u32, dst: *mut u8, cap: usize) -> isize {
    let _g = Guard::new(ctx);
    if clone_of(ctx) {
        return -1;
    }
    let Some(files) = files_of(ctx) else { return -5 };
    let Some(ff) = file_free_of(ctx) else { return -5 };
    let Some(a) = arena_of(ctx) else { return -5 };
    let Some(ns) = ns_of(ctx) else { return -5 };

    let flen = files.image_len();
    let qlen = ff.image_len();
    let alen = arena_image_len(a);
    let nlen = ns.image_len();
    let need = CK_PAYLOAD + 16 + flen + qlen + alen + nlen;

    if dst.is_null() {
        return need as isize;
    }
    if cap < need {
        return -12;
    }
    let out = unsafe { core::slice::from_raw_parts_mut(dst, cap) };
    let mut off = CK_PAYLOAD;

    let data_next = unsafe {
        match ctx_field!(ctx, data_next) {
            Some(dn) => *dn,
            None => return -5,
        }
    };
    put64(out, off, 0);
    put64(out, off + 8, data_next);
    let scalars = off;
    off += 16;

    if files.image_write(tail(out, off)) != flen {
        return -11;
    }
    let foff = off;
    off += flen;

    if ff.image_write(tail(out, off)) != qlen {
        return -12;
    }
    let qoff = off;
    off += qlen;

    if a.mem.image_write(tail(out, off)) != a.mem.image_len() {
        return -13;
    }
    let mut p = off + a.mem.image_len();
    for v in a.free.iter() {
        put64(out, p, *v as u64);
        p += 8;
    }
    put64(out, p, a.bump as u64);
    put64(out, p + 8, a.live as u64);
    let aoff = off;
    off = p + 16;

    if ns.image_write(tail(out, off)) != nlen {
        return -14;
    }
    let noff = off;
    off += nlen;

    put64(out, 0, CK_MAGIC);
    put64(out, 8, CK_VERSION);
    put64(out, 16, off as u64);
    put64(out, 24, CK_NSEC as u64);
    let secs = [
        (CK_SCALARS, scalars, 16),
        (CK_FILES, foff, flen),
        (CK_FILE_FREE, qoff, qlen),
        (CK_ARENA, aoff, alen),
        (CK_NAMESPACE, noff, nlen),
    ];
    for (i, (t, o, l)) in secs.iter().enumerate() {
        let b = CK_HDR + i * CK_SEC;
        put64(out, b, *t);
        put64(out, b + 8, *o as u64);
        put64(out, b + 16, *l as u64);
    }
    off as isize
}

/// Restore the engine state from an image that must outlive the mount.
/// Every store points into the shared image and copies on first change.
#[no_mangle]
pub extern "C" fn rustfs_restore(ctx: u32, src: *const u8, len: usize) -> u32 {
    let _g = Guard::new(ctx);
    if src.is_null() || len < CK_PAYLOAD {
        return 1;
    }
    let clone = clone_of(ctx);
    let base = src as *mut u8;
    // Safety: [base, base + len) is the caller-owned image; each view is a
    // metadata range, disjoint from the chunk data ranges handed to stores.
    let meta = |off: usize, n: usize| -> &[u8] {
        unsafe { core::slice::from_raw_parts(base.add(off), n) }
    };

    let head = meta(0, CK_HDR);
    if get64(head, 0) != CK_MAGIC || get64(head, 8) != CK_VERSION {
        return 2;
    }
    let total = get64(head, 16) as usize;
    if get64(head, 24) as usize != CK_NSEC || total > len {
        return 3;
    }
    let tags = [CK_SCALARS, CK_FILES, CK_FILE_FREE, CK_ARENA, CK_NAMESPACE];
    let mut sec = [(0usize, 0usize); CK_NSEC];
    let mut i = 0;
    while i < CK_NSEC {
        let e = meta(CK_HDR + i * CK_SEC, CK_SEC);
        let o = get64(e, 8) as usize;
        let l = get64(e, 16) as usize;
        if Some(&get64(e, 0)) != tags.get(i)
            || o < CK_PAYLOAD
            || o.checked_add(l).map_or(true, |x| x > total)
        {
            return 4;
        }
        match sec.get_mut(i) {
            Some(s) => *s = (o, l),
            None => return 14,
        }
        i += 1;
    }
    let one = |i: usize| sec.get(i).copied().unwrap_or((0, 0));

    let (so, sl) = one(0);
    if sl != 16 {
        return 5;
    }
    let scal = meta(so, 16);
    let data_next = get64(scal, 8);

    // Arena tail: the slot image span comes from its own metadata.
    let (ao, al) = one(3);
    if al < 24 {
        return 6;
    }
    let Ok(amem) = ExtentVec::image_span_meta(meta(ao, 24)) else {
        return 7;
    };
    let tail = 8 * (MAX_EXTENT_ORDER as usize + 1) + 16;
    if amem + tail > al {
        return 8;
    }
    let at = meta(ao + amem, tail);
    let mut free = [0u32; MAX_EXTENT_ORDER as usize + 1];
    for (i, v) in free.iter_mut().enumerate() {
        *v = get64(at, i * 8) as u32;
    }
    let bump = get64(at, 8 * free.len()) as usize;
    let live = get64(at, 8 * free.len() + 8) as usize;

    let Some(files) = files_of(ctx) else { return 15 };
    let Some(ff) = file_free_of(ctx) else { return 15 };
    let Some(a) = arena_of(ctx) else { return 15 };
    let Some(ns) = ns_of(ctx) else { return 15 };

    if files.image_read(base, len, one(1).0).is_err() {
        return 9;
    }
    if ff.image_read(base, len, one(2).0).is_err() {
        return 10;
    }
    if a.mem.image_read(base, len, ao).is_err() {
        return 11;
    }
    // The namespace section is not at offset 0: shift the base to it.
    let (no, _nl) = one(4);
    match ns.image_read(unsafe { base.add(no) }, len.saturating_sub(no)) {
        Ok(_) => {}
        Err(_) => return 12,
    }
    if bump > a.mem.len() {
        return 13;
    }
    a.free = free;
    a.bump = bump;
    a.live = live;
    unsafe {
        match ctx_field!(ctx, data_next) {
            // A clone's writes start at its own private offset.
            Some(p) => *p = if clone { 0 } else { data_next },
            None => return 15,
        }
    }
    0
}

// ---------------- file data path ----------------

#[no_mangle]
pub extern "C" fn rustfs_new_file(ctx: u32) -> u32 {
    let _g = Guard::new(ctx);
    alloc_file_data(ctx).unwrap_or(u32::MAX)
}

fn release_file_data(ctx: u32, h: u32) {
    let Some(files) = files_of(ctx) else { return };
    let Some(fd) = files.get_mut(h as usize) else {
        return;
    };
    fd.map.store_mut().release(ctx);
    if let Some(f) = file_free_of(ctx) {
        let _ = f.push(h);
    }
}

#[no_mangle]
pub extern "C" fn rustfs_drop_file(ctx: u32, h: u32, size: u64) {
    let _ = size;
    let _g = Guard::new(ctx);
    release_file_data(ctx, h);
}

/// Release an inode on VFS eviction: optionally drop its file data handle and
/// close the namespace node under one lock.
#[no_mangle]
pub extern "C" fn rustfs_release_inode(
    ctx: u32,
    h: u32,
    ino: u64,
    drop_data: bool,
) -> i64 {
    let _g = Guard::new(ctx);
    if drop_data && h != u32::MAX {
        release_file_data(ctx, h);
    }
    let Some(ns) = ns_of(ctx) else { return -5 };
    match ns.close(ino) {
        Ok(()) => 0,
        Err(e) => errno(e),
    }
}

#[no_mangle]
pub extern "C" fn rustfs_truncate_file(ctx: u32, h: u32, ino: u64, size: u64) {
    let _g = Guard::new(ctx);
    if let Some(files) = files_of(ctx) {
        if let Some(fd) = files.get_mut(h as usize) {
            fd.map.truncate_ctx(size, &ctx);
        }
    }
    #[cfg(rustfs_extent_trace)]
    trace_truncate(ctx, h, ino, size);
    if let Some(ns) = ns_of(ctx) {
        let _ = ns.set_size(ino, size);
    }
}

// ---------------- direct data-path range APIs ----------------
//
// The VFS bridge uses these to process a contiguous file range in one call:
// the per-mount lock is taken only to snapshot allocations/mappings; the
// actual backing I/O runs without the lock and without a 4 KiB bounce buffer.

fn reusable_extent(ctx: u32, h: u32, off: u64) -> Option<(u64, u64)> {
    let files = files_of(ctx)?;
    let fd = files.get(h as usize)?;
    let (d, avail) = fd.map.lookup_ctx(off, &ctx)?;
    if !clone_of(ctx) || d >= BASE_LIMIT {
        Some((d, avail))
    } else {
        None
    }
}

fn next_reusable_start(ctx: u32, h: u32, off: u64, end: u64) -> u64 {
    let Some(files) = files_of(ctx) else { return end };
    let Some(fd) = files.get(h as usize) else { return end };
    let clone = clone_of(ctx);
    for seg in fd.map.segments_ctx(off, end - off, &ctx) {
        if let Some(d) = seg.doff {
            if !clone || d >= BASE_LIMIT {
                return seg.foff;
            }
        }
    }
    end
}

/// Resolve the contiguous mapped run at a page-aligned file position for
/// direct mmap. Returns backing data offset and available contiguous bytes.
/// -ENOENT when not covered/aligned.
#[no_mangle]
pub extern "C" fn rustfs_extent_run(
    ctx: u32,
    h: u32,
    pos: u64,
    out_off: *mut u64,
    out_len: *mut u64,
) -> i64 {
    let _g = Guard::new(ctx);
    if out_off.is_null() || out_len.is_null() {
        return -22;
    }
    let Some(files) = files_of(ctx) else { return -5 };
    let Some(fd) = files.get(h as usize) else { return -5 };
    if pos & 4095 != 0 {
        return -2;
    }
    if let Some((d, avail)) = fd.map.lookup_ctx(pos, &ctx) {
        if d & 4095 == 0 && avail >= 4096 {
            unsafe {
                *out_off = d;
                *out_len = avail;
            }
            return 0;
        }
    }
    -2
}

#[no_mangle]
pub extern "C" fn rustfs_read_segments(
    ctx: u32,
    h: u32,
    pos: u64,
    len: u64,
    doffs: *mut u64,
    lens: *mut u64,
    max: u32,
    count: *mut u32,
) -> i64 {
    let _g = Guard::new(ctx);
    unsafe { kfs_stat_extent() };
    if doffs.is_null() || lens.is_null() || count.is_null() || max == 0 {
        return -22;
    }
    let Some(files) = files_of(ctx) else { return -5 };
    let Some(fd) = files.get(h as usize) else { return -5 };
    let mut i = 0u32;
    let mut total = 0u64;
    for seg in fd.map.segments_ctx(pos, len, &ctx) {
        if i >= max {
            break;
        }
        unsafe {
            doffs
                .add(i as usize)
                .write(seg.doff.unwrap_or(u64::MAX));
            lens.add(i as usize).write(seg.len);
        }
        i += 1;
        total += seg.len;
    }
    unsafe { *count = i };
    total as i64
}

#[no_mangle]
pub extern "C" fn rustfs_write_prepare(
    ctx: u32,
    h: u32,
    pos: u64,
    len: u64,
    doffs: *mut u64,
    lens: *mut u64,
    is_new: *mut u8,
    max: u32,
    count: *mut u32,
) -> i64 {
    let _g = Guard::new(ctx);
    unsafe { kfs_stat_extent() };
    if doffs.is_null() || lens.is_null() || is_new.is_null() || count.is_null() || max == 0 {
        return -22;
    }
    let Some(end) = pos.checked_add(len) else { return -75 };
    #[cfg(rustfs_extent_trace)]
    trace_prepare(ctx, h, pos, len);
    let mut off = pos;
    let mut i = 0u32;
    let mut covered = 0u64;
    while off < end && i < max {
        let reuse = reusable_extent(ctx, h, off);
        if let Some((d, avail)) = reuse {
            let l = core::cmp::min(avail, end - off);
            unsafe {
                doffs.add(i as usize).write(d);
                lens.add(i as usize).write(l);
                is_new.add(i as usize).write(0);
            }
            off += l;
            covered += l;
            i += 1;
            continue;
        }
        let boundary = next_reusable_start(ctx, h, off, end);
        let gap = boundary - off;
        if gap == 0 {
            return -5;
        }
        #[cfg(rustfs_direct_map)]
        if let Some((d, l)) = direct_write_prepare(ctx, h, off, end) {
            debug_assert!(l > 0 && l <= gap);
            unsafe {
                doffs.add(i as usize).write(d);
                lens.add(i as usize).write(l);
                // The range is already mapped by the direct reservation;
                // backing I/O only updates pages in the sparse span.
                is_new.add(i as usize).write(0);
            }
            off += l;
            covered += l;
            i += 1;
            continue;
        }
        let Some(d) = dense_alloc(ctx, gap) else {
            return -12;
        };
        unsafe {
            doffs.add(i as usize).write(d);
            lens.add(i as usize).write(gap);
            is_new.add(i as usize).write(1);
        }
        off += gap;
        covered += gap;
        i += 1;
    }
    unsafe { *count = i };
    covered as i64
}

/// Extend namespace size after a direct-mapped write that reused an existing
/// reservation (no new extent commit was needed).
#[no_mangle]
pub extern "C" fn rustfs_write_set_size(ctx: u32, ino: u64, size: u64) -> i64 {
    let _g = Guard::new(ctx);
    let Some(ns) = ns_of(ctx) else { return -5 };
    if ns.stat(ino).is_some_and(|st| size > st.size) {
        if let Err(e) = ns.set_size(ino, size) {
            return errno(e);
        }
    }
    0
}

#[no_mangle]
pub extern "C" fn rustfs_write_commit(
    ctx: u32,
    h: u32,
    ino: u64,
    pos: u64,
    doff: u64,
    len: u64,
) -> i64 {
    let _g = Guard::new(ctx);
    unsafe { kfs_stat_extent() };
    let Some(files) = files_of(ctx) else { return -5 };
    let Some(fd) = files.get_mut(h as usize) else { return -5 };
    if let Err(e) = fd.map.insert_ctx(pos, doff, len, &ctx) {
        return errno(e);
    }
    #[cfg(rustfs_extent_trace)]
    trace_alloc(ctx, h, ino, pos, len);
    if let Some(ns) = ns_of(ctx) {
        let end = pos.saturating_add(len);
        if ns.stat(ino).is_some_and(|st| end > st.size) {
            let _ = ns.set_size(ino, end);
        }
    }
    0
}

#[no_mangle]
pub extern "C" fn rustfs_exit() {
    for id in 0..MAX_CTX as u32 {
        if unsafe { CTX_USED[id as usize] } {
            rustfs_ctx_destroy(id);
        }
    }
}
