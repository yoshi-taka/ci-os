//! Minimal VFS filesystem data path in freestanding no_std Rust.
//!
//! Two data paths share the same per-file extent isolation:
//! - direct: no Rust-side cache; the backing file's kernel page cache caches.
//! - lru: `BlockStore` keeps a bounded set of resident blocks in memory and
//!   spills the rest to the backing file.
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

#[path = "../../rust-fs/crates/kfs-engine/src/backend.rs"]
pub mod backend;
#[path = "../../rust-fs/crates/kfs-engine/src/block.rs"]
pub mod block;
#[path = "../../rust-fs/crates/kfs-engine/src/extent.rs"]
pub mod extent;
#[path = "../../rust-fs/crates/kfs-engine/src/pool.rs"]
pub mod pool;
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
    fn kfs_base_len(ctx: u32) -> u64;
    fn kfs_base_read(ctx: u32, off: u64, buf: *mut u8, len: usize) -> isize;
    fn kfs_base_write(ctx: u32, off: u64, buf: *const u8, len: usize) -> isize;
    fn kfs_priv_len(ctx: u32) -> u64;
    fn kfs_priv_read(ctx: u32, off: u64, buf: *mut u8, len: usize) -> isize;
    fn kfs_priv_write(ctx: u32, off: u64, buf: *const u8, len: usize) -> isize;
    fn kfs_data_align(ctx: u32) -> u64;
    fn kfs_data_shards(ctx: u32) -> u32;
    fn kfs_data_owner(ctx: u32) -> u64;
    fn kfs_report(reloads: u64, evictions: u64, writeback: u64, written: u64, read: u64);
    fn kfs_report_data(
        write_calls: u64,
        write_bytes: u64,
        read_calls: u64,
        read_bytes: u64,
        data_alloc: u64,
        extents: u64,
    );
    fn kfs_lock(ctx: u32);
    fn kfs_unlock(ctx: u32);
    fn kfs_trace(step: u32, a: u64, b: u64);
    fn kfs_stat_extent();
    fn kfs_report_extents(
        files: u64,
        extents: u64,
        spilled: u64,
        arena_used: u64,
        arena_live: u64,
        hist: *const u64,
        n: u32,
        size_hist: *const u64,
        sn: u32,
    );
}

const CHUNK: usize = 4096;
const DATA_CHUNKS: usize = 64;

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
        if p.is_null() {
            unsafe { kfs_trace(6, bytes as u64, 0) };
        }
        NonNull::new(p)
    }

    fn index_chunk(&mut self) -> Option<NonNull<u8>> {
        let p = unsafe { kfs_chunk_alloc(CHUNK) };
        if p.is_null() {
            unsafe { kfs_trace(7, CHUNK as u64, 0) };
        }
        NonNull::new(p)
    }

    fn free(&mut self, ptr: NonNull<u8>, bytes: usize) {
        unsafe { kfs_chunk_free(ptr.as_ptr(), bytes) }
    }
}

impl<T: 'static> pool::ChunkSource<T> for KernelSource {
    fn chunk(&mut self) -> Option<&'static mut [pool::Slot<T>]> {
        let size = core::mem::size_of::<pool::Slot<T>>();
        let align = core::mem::align_of::<pool::Slot<T>>();

        if size == 0 {
            return None;
        }
        let p = unsafe { kfs_chunk_alloc(CHUNK) };
        if p.is_null() || (p as usize) % align != 0 {
            return None;
        }
        // Safety: the kernel chunk is unique, writable and aligned; slots are
        // written before they are read (see pool::Slot).
        Some(unsafe { core::slice::from_raw_parts_mut(p.cast(), CHUNK / size) })
    }

    fn free(&mut self, ptr: NonNull<u8>, bytes: usize) {
        unsafe { kfs_chunk_free(ptr.as_ptr(), bytes) }
    }
}

/// The data backing of one mount: base file below BASE_LIMIT, private file
/// above it. The base file is never written by a clone mount.
struct FileBacking {
    ctx: u32,
    clone: bool,
}

impl block::Backing for FileBacking {
    fn len(&mut self) -> Result<u64> {
        Ok(unsafe {
            if self.clone {
                kfs_priv_len(self.ctx)
            } else {
                kfs_base_len(self.ctx)
            }
        })
    }

    fn write(&mut self, off: u64, buf: &[u8]) -> Result<()> {
        if self.clone && off < BASE_LIMIT {
            return Err(Error::Invalid);
        }
        let r = unsafe { write_at(self.ctx, off, buf.as_ptr(), buf.len()) };
        if r == buf.len() as isize {
            Ok(())
        } else {
            Err(Error::Invalid)
        }
    }

    fn read(&mut self, off: u64, buf: &mut [u8]) -> Result<usize> {
        let r = unsafe { read_at(self.ctx, off, buf.as_mut_ptr(), buf.len()) };
        if r < 0 {
            Err(Error::Invalid)
        } else {
            Ok(r as usize)
        }
    }
}

/// VFS adapter binding of the engine's storage contract to the C shim.
/// The shim decides single-file / striped / per-CPU / memory / block I/O;
/// nothing in the engine or this adapter depends on which one is active.
struct KernelBackend;

impl backend::DataBackend for KernelBackend {
    fn read_at(ctx: u32, doff: u64, buf: *mut u8, len: usize) -> isize {
        unsafe {
            if doff >= BASE_LIMIT {
                kfs_priv_read(ctx, doff - BASE_LIMIT, buf, len)
            } else {
                kfs_base_read(ctx, doff, buf, len)
            }
        }
    }

    fn write_at(ctx: u32, doff: u64, buf: *const u8, len: usize) -> isize {
        unsafe {
            if doff >= BASE_LIMIT {
                kfs_priv_write(ctx, doff - BASE_LIMIT, buf, len)
            } else {
                kfs_base_write(ctx, doff, buf, len)
            }
        }
    }

    fn alloc_hint(ctx: u32) -> backend::AllocHint {
        unsafe {
            let o = kfs_data_owner(ctx);

            backend::AllocHint {
                align: kfs_data_align(ctx),
                owner: if o == u64::MAX { None } else { Some(o as u32) },
                shards: kfs_data_shards(ctx),
            }
        }
    }
}

unsafe fn read_at(ctx: u32, doff: u64, buf: *mut u8, len: usize) -> isize {
    <KernelBackend as backend::DataBackend>::read_at(ctx, doff, buf, len)
}

unsafe fn write_at(ctx: u32, doff: u64, buf: *const u8, len: usize) -> isize {
    <KernelBackend as backend::DataBackend>::write_at(ctx, doff, buf, len)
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
}

/// Per-file extent storage: inline array first, shared arena range after.
struct FileExtents {
    len: u32,
    off: u32,
    /// 0 = inline; otherwise the arena range capacity (a power of two).
    cap: u32,
    /// High-water mark of `len`, for the extent distribution.
    peak: u16,
    inline: [extent::Extent; INLINE_EXTENTS],
}

impl FileExtents {
    const fn new() -> Self {
        Self {
            len: 0,
            off: 0,
            cap: 0,
            peak: 0,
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

    fn peak(&self) -> u32 {
        core::cmp::max(self.peak as u32, self.len)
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
            unsafe { kfs_trace(4, need as u64, 0) };
            return Err(Error::NoMem);
        };
        let noff = match a.alloc(order) {
            Ok(off) => off,
            Err(e) => {
                unsafe { kfs_trace(5, order as u64, 0) };
                return Err(e);
            }
        };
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
        let mut a = arena_of(*ctx);
        let mut j = self.len as usize;
        while j > i {
            if let Some(x) = self.get_in(a.as_deref(), j - 1) {
                self.set_in(a.as_deref_mut(), j, x);
            }
            j -= 1;
        }
        self.set_in(a.as_deref_mut(), i, e);
        self.len += 1;
        if self.len > self.peak as u32 {
            self.peak = self.len.min(u16::MAX as u32) as u16;
        }
    }

    fn remove(&mut self, i: usize, ctx: &u32) {
        let mut a = arena_of(*ctx);
        let mut j = i;
        while j + 1 < self.len as usize {
            if let Some(x) = self.get_in(a.as_deref(), j + 1) {
                self.set_in(a.as_deref_mut(), j, x);
            }
            j += 1;
        }
        self.len = self.len.saturating_sub(1);
    }

    fn truncate(&mut self, n: usize, _ctx: &u32) {
        self.len = (self.len as usize).min(n) as u32;
    }
}

struct FileData {
    map: extent::ExtentMap<FileExtents>,
}

const _: () = assert!(core::mem::size_of::<FileData>() <= 40);

impl FileData {
    fn new() -> Self {
        Self {
            map: extent::ExtentMap::from_store(FileExtents::new()),
        }
    }
}

type DataStore = block::BlockStore<FileBacking, chunked::ChunkedVec<KernelSource, u8, DATA_CHUNKS, 0>>;
type FileVec = chunked::ChunkedVec<KernelSource, FileData, FILES_INLINE, FILES_INDEX>;
type FileFree = chunked::ChunkedVec<KernelSource, u32, 4, 8>;

// ---------------- per-mount contexts ----------------

/// Per-mount counters. They used to be module globals; with one lock per
/// mount they must live with the mount instead of racing across contexts.
struct CtxStats {
    data_alloc: u64,
    write_calls: u64,
    write_bytes: u64,
    read_calls: u64,
    read_bytes: u64,
    ext_files: u64,
    ext_total: u64,
    ext_spilled: u64,
    ext_hist: [u64; EXT_HIST_N],
    size_hist: [u64; SIZE_HIST_N],
}

impl CtxStats {
    const fn new() -> Self {
        Self {
            data_alloc: 0,
            write_calls: 0,
            write_bytes: 0,
            read_calls: 0,
            read_bytes: 0,
            ext_files: 0,
            ext_total: 0,
            ext_spilled: 0,
            ext_hist: [0; EXT_HIST_N],
            size_hist: [0; SIZE_HIST_N],
        }
    }
}

/// One mount's engine state. The fields used to be module globals; they are
/// grouped here so several mounts can run at once. Accessors below take a
/// field's address from the static array directly, so two fields can be
/// borrowed at once without ever forming a `&mut Ctx` (which would alias
/// under the Rust memory model when clones share the image).
struct Ctx {
    files: FileVec,
    file_free: FileFree,
    store: Option<DataStore>,
    arena: SharedExtents,
    ns: Ns,
    next_block: u64,
    data_next: u64,
    clone: bool,
    stats: CtxStats,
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

fn store_of(id: u32) -> Option<&'static mut DataStore> {
    unsafe { ctx_field!(id, store).and_then(|p| (*p).as_mut()) }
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

fn next_block(id: u32) -> u64 {
    unsafe {
        match ctx_field!(id, next_block) {
            Some(p) => {
                let b = *p;
                *p += 1;
                b
            }
            None => 0,
        }
    }
}

/// Dense payload placement for the direct path: bytes are handed out
/// sequentially, 8-byte aligned, instead of one 4 KiB block per file block.
/// A clone always allocates a fresh private extent; it never reuses base data.
fn dense_alloc(id: u32, len: u64) -> Option<u64> {
    let len = (len + 7) & !7;
    let clone = clone_of(id);
    let hint = <KernelBackend as backend::DataBackend>::alloc_hint(id);
    let align = core::cmp::max(hint.align, 8);
    let shards = hint.shards.max(1) as u64;
    unsafe {
        let p = ctx_field!(id, data_next)?;
        let mut off = *p;
        if align > 8 {
            if shards > 1 || len >= 4096 {
                off = off.checked_add(align - 1)? & !(align - 1);
            }
            if shards > 1 {
                if let Some(owner) = hint.owner {
                    let rem = (off / align) % shards;
                    let delta = ((owner as u64 + shards - rem) % shards) * align;

                    off = off.checked_add(delta)?;
                }
            }
        }
        let end = off.checked_add(len)?;
        if !clone && end >= BASE_LIMIT {
            return None;
        }
        *p = end;
        Some(if clone { BASE_LIMIT + off } else { off })
    }
}

fn clone_of(id: u32) -> bool {
    unsafe { ctx_field!(id, clone).is_some_and(|p| *p) }
}

fn stats_of(id: u32) -> Option<&'static mut CtxStats> {
    unsafe { ctx_field!(id, stats).map(|p| &mut *p) }
}

// ---------------- statistics ----------------

const EXT_HIST_N: usize = 16;
const SIZE_HIST_N: usize = 8;

/// Power-of-four size buckets starting at 4 KiB.
fn size_bucket(size: u64) -> usize {
    if size < 4096 {
        0
    } else {
        (1 + ((size.ilog2() as usize - 12) / 4)).min(SIZE_HIST_N - 1)
    }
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
) -> i64 {
    let _g = Guard::new(ctx);
    let Some(ns) = ns_of(ctx) else { return -5 };
    let name = unsafe { name_at(name, len) };
    let r = if dir {
        ns.mkdir(parent, name)
    } else {
        ns.create(parent, name, namespace::Kind::File)
    };
    match r {
        Ok(ino) => ino as i64,
        Err(e) => errno(e),
    }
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
pub extern "C" fn rustfs_ns_stat(
    ctx: u32,
    ino: u64,
    kind: *mut u32,
    nlink: *mut u32,
    size: *mut u64,
    mode: *mut u32,
) -> i64 {
    let _g = Guard::new(ctx);
    let Some(ns) = ns_of(ctx) else { return -5 };
    match ns.stat(ino) {
        Some(st) => {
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
            }
            0
        }
        None => -2,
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
pub extern "C" fn rustfs_ns_open(ctx: u32, ino: u64) -> i64 {
    let _g = Guard::new(ctx);
    let Some(ns) = ns_of(ctx) else { return -5 };
    match ns.open(ino) {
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

#[no_mangle]
pub extern "C" fn rustfs_ns_aux(ctx: u32, ino: u64) -> u64 {
    let _g = Guard::new(ctx);
    let Some(ns) = ns_of(ctx) else { return 0 };
    ns.aux(ino).unwrap_or(0)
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

/// Create the engine state for context `id`. Clone contexts are direct-only:
/// the LRU path does read-modify-write per block and would write base data.
#[no_mangle]
pub extern "C" fn rustfs_ctx_create(id: u32, mem_blocks: u64, clone: bool) -> bool {
    let _g = Guard::new(id);
    if ctx_base(id).is_some() || (clone && mem_blocks != 0) {
        return false;
    }
    let src = KernelSource;
    let Ok(ns) = Ns::new(src) else { return false };
    let files = FileVec::new(src);
    let file_free = FileFree::new(src);
    let arena = SharedExtents::new(src);
    let store = if mem_blocks == 0 {
        None
    } else {
        let mem = chunked::ChunkedVec::<KernelSource, u8, DATA_CHUNKS, 0>::new(src);
        match block::BlockStore::new(
            FileBacking { ctx: id, clone },
            mem,
            mem_blocks as usize,
        ) {
            Ok(s) => Some(s),
            Err(_) => return false,
        }
    };
    unsafe {
        let c = (core::ptr::addr_of_mut!(CTX) as *mut Ctx).add(id as usize);
        // Write fields in place: a full Ctx temporary would be a large
        // kernel-stack object, and each field is independent.
        core::ptr::addr_of_mut!((*c).files).write(files);
        core::ptr::addr_of_mut!((*c).file_free).write(file_free);
        core::ptr::addr_of_mut!((*c).store).write(store);
        core::ptr::addr_of_mut!((*c).arena).write(arena);
        core::ptr::addr_of_mut!((*c).ns).write(ns);
        core::ptr::addr_of_mut!((*c).next_block).write(1);
        core::ptr::addr_of_mut!((*c).data_next).write(0);
        core::ptr::addr_of_mut!((*c).clone).write(clone);
        core::ptr::addr_of_mut!((*c).stats).write(CtxStats::new());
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

/// Drop one context and everything it owns: namespace stores, file extents,
/// the extent arena, cached data blocks. Private chunks are returned to the
/// kernel chunk registry; chunks still shared with the base image are skipped
/// by `ChunkedVec`'s drop.
#[no_mangle]
pub extern "C" fn rustfs_ctx_destroy(id: u32) {
    let _g = Guard::new(id);
    {
        if let Some(st) = store_of(id) {
            let _ = st.flush();
            let s = st.stats();
            unsafe {
                kfs_report(
                    s.reloads,
                    s.evictions,
                    s.writeback,
                    s.bytes_written,
                    s.bytes_read,
                )
            };
        }
    }
    if let Some(s) = stats_of(id) {
        let (bump, live) = arena_ref_of(id)
            .map(|a| (a.bump as u64, a.live as u64))
            .unwrap_or((0, 0));
        unsafe {
            kfs_report_extents(
                s.ext_files,
                s.ext_total,
                s.ext_spilled,
                bump,
                live,
                s.ext_hist.as_ptr(),
                EXT_HIST_N as u32,
                s.size_hist.as_ptr(),
                SIZE_HIST_N as u32,
            );
            kfs_report_data(
                s.write_calls,
                s.write_bytes,
                s.read_calls,
                s.read_bytes,
                s.data_alloc,
                s.ext_total,
            );
        }
    }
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

/// Backing-file data range of one file for range-scoped fsync. Returns
/// -EOPNOTSUPP for the legacy LRU store (its backing blocks are not extents).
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
    if store_of(ctx).is_some() {
        return -95;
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

    let (next_block, data_next) = unsafe {
        match (ctx_field!(ctx, next_block), ctx_field!(ctx, data_next)) {
            (Some(nb), Some(dn)) => (*nb, *dn),
            _ => return -5,
        }
    };
    put64(out, off, next_block);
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
    let next_block = get64(scal, 0);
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
        match ctx_field!(ctx, next_block) {
            Some(p) => *p = next_block,
            None => return 15,
        }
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

#[no_mangle]
pub extern "C" fn rustfs_drop_file(ctx: u32, h: u32, size: u64) {
    let _ = size;
    let _g = Guard::new(ctx);
    let Some(files) = files_of(ctx) else { return };
    let Some(fd) = files.get_mut(h as usize) else {
        return;
    };
    fd.map.store_mut().release(ctx);
    if let Some(f) = file_free_of(ctx) {
        let _ = f.push(h);
    }
}

fn fill_zeros(buf: *mut u8, from: usize, len: usize) {
    let mut i = from;
    while i < from + len {
        unsafe { buf.add(i).write(0) };
        i += 1;
    }
}

#[no_mangle]
pub extern "C" fn rustfs_read(ctx: u32, h: u32, buf: *mut u8, n: usize, pos: u64) -> isize {
    let _g = Guard::new(ctx);
    unsafe { kfs_stat_extent() };
    if buf.is_null() {
        return -22;
    }
    let Some(files) = files_of(ctx) else {
        return -5;
    };
    let Some(fd) = files.get(h as usize) else {
        return -5;
    };
    let cached = store_of(ctx).is_some();
    let mut done = 0;

    for seg in fd.map.segments_ctx(pos, n as u64, &ctx) {
        let at = (seg.foff - pos) as usize;
        let l = seg.len as usize;

        match seg.doff {
            Some(d) if !cached => {
                let r = unsafe { read_at(ctx, d, buf.add(at), l) };
                if r < 0 {
                    return if done > 0 { done as isize } else { -5 };
                }
                fill_zeros(buf, at + r as usize, l - r as usize);
            }
            Some(d) => {
                let mut i = 0;

                while i < l {
                    let linear = d + i as u64;
                    let id = linear / block::BLOCK as u64;
                    let boff = (linear % block::BLOCK as u64) as usize;
                    let take = core::cmp::min(block::BLOCK - boff, l - i);
                    let Some(st) = store_of(ctx) else {
                        return if done > 0 { done as isize } else { -5 };
                    };
                    let mut tmp = [0u8; block::BLOCK];
                    if st.read_block(id, &mut tmp).is_err() {
                        return if done > 0 { done as isize } else { -5 };
                    }
                    unsafe {
                        core::ptr::copy_nonoverlapping(
                            tmp.as_ptr().add(boff),
                            buf.add(at + i),
                            take,
                        )
                    };
                    i += take;
                }
            }
            None => unsafe { core::ptr::write_bytes(buf.add(at), 0, l) },
        }
        done += l;
    }
    done as isize
}

#[no_mangle]
pub extern "C" fn rustfs_truncate_file(ctx: u32, h: u32, size: u64) {
    let _g = Guard::new(ctx);
    let Some(files) = files_of(ctx) else { return };
    let Some(fd) = files.get_mut(h as usize) else {
        return;
    };
    fd.map.truncate_ctx(size, &ctx);
}

// ---------------- direct data-path range APIs ----------------
//
// The VFS bridge uses these to process a contiguous file range in one call:
// the per-mount lock is taken only to snapshot allocations/mappings; the
// actual backing I/O runs without the lock and without a 4 KiB bounce buffer.
// LRU mode keeps the legacy 4 KiB path (returns -95 so C falls back).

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
/// -EOPNOTSUPP for the LRU store, -ENOENT when not covered/aligned.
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
    if store_of(ctx).is_some() {
        return -95;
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
    if store_of(ctx).is_some() {
        return -95;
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
    if store_of(ctx).is_some() {
        return -95;
    }
    let Some(end) = pos.checked_add(len) else { return -75 };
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

#[no_mangle]
pub extern "C" fn rustfs_write_commit(
    ctx: u32,
    h: u32,
    pos: u64,
    doff: u64,
    len: u64,
) -> i64 {
    let _g = Guard::new(ctx);
    unsafe { kfs_stat_extent() };
    if store_of(ctx).is_some() {
        return -95;
    }
    let Some(files) = files_of(ctx) else { return -5 };
    let Some(fd) = files.get_mut(h as usize) else { return -5 };
    match fd.map.insert_ctx(pos, doff, len, &ctx) {
        Ok(()) => 0,
        Err(e) => errno(e),
    }
}

/// Direct-path write: a clone never reuses a base extent, so a partial
/// overwrite splits the map and leaves the untouched base parts in place.
fn dense_write(ctx: u32, h: u32, buf: *const u8, n: usize, pos: u64) -> isize {
    unsafe { kfs_stat_extent() };
    let want = n as u64;
    let clone = clone_of(ctx);
    let mut reuse = None;
    {
        let Some(files) = files_of(ctx) else { return -5 };
        let Some(fd) = files.get(h as usize) else { return -5 };
        if let Some((d, avail)) = fd.map.lookup_ctx(pos, &ctx) {
            if avail >= want && (!clone || d >= BASE_LIMIT) {
                reuse = Some(d);
            }
        }
    }
    if let Some(d) = reuse {
        let r = unsafe { write_at(ctx, d, buf, n) };
        return if r == n as isize { n as isize } else { -5 };
    }

    let Some(d) = dense_alloc(ctx, want) else {
        unsafe { kfs_trace(1, ctx as u64, want) };
        return -12;
    };
    // Write first: if the backing write fails the old mapping is untouched.
    let r = unsafe { write_at(ctx, d, buf, n) };
    if r != n as isize {
        unsafe { kfs_trace(2, ctx as u64, r as u64) };
        return -5;
    }
    let Some(files) = files_of(ctx) else { return -5 };
    let Some(fd) = files.get_mut(h as usize) else {
        return -5;
    };
    if fd.map.insert_ctx(pos, d, want, &ctx).is_err() {
        unsafe { kfs_trace(3, ctx as u64, want) };
        return -28;
    }
    n as isize
}

#[no_mangle]
pub extern "C" fn rustfs_write(
    ctx: u32,
    h: u32,
    buf: *const u8,
    n: usize,
    pos: u64,
) -> isize {
    let _g = Guard::new(ctx);
    if buf.is_null() {
        return -22;
    }
    if store_of(ctx).is_none() {
        return dense_write(ctx, h, buf, n, pos);
    }
    let mut done = 0;

    while done < n {
        let cur = pos + done as u64;
        let bstart = cur - cur % block::BLOCK as u64;
        let boff = (cur % block::BLOCK as u64) as usize;
        let take = core::cmp::min(block::BLOCK - boff, n - done);
        let mapped = {
            let Some(files) = files_of(ctx) else { return -5 };
            let Some(fd) = files.get(h as usize) else { return -5 };
            fd.map
                .lookup_ctx(bstart, &ctx)
                .filter(|(_, avail)| *avail >= block::BLOCK as u64)
                .map(|(d, _)| d / block::BLOCK as u64)
        };
        let id = match mapped {
            Some(id) => id,
            None => {
                let id = next_block(ctx);
                let Some(files) = files_of(ctx) else { return -5 };
                let Some(fd) = files.get_mut(h as usize) else { return -5 };
                if fd
                    .map
                    .insert_ctx(bstart, id * block::BLOCK as u64, block::BLOCK as u64, &ctx)
                    .is_err()
                {
                    return if done > 0 { done as isize } else { -12 };
                }
                id
            }
        };

        let Some(st) = store_of(ctx) else {
            return if done > 0 { done as isize } else { -5 };
        };
        let mut tmp = [0u8; block::BLOCK];

        // A whole-block overwrite needs no read-modify-write.
        if !(boff == 0 && take == block::BLOCK) && st.read_block(id, &mut tmp).is_err() {
            return if done > 0 { done as isize } else { -5 };
        }
        unsafe {
            core::ptr::copy_nonoverlapping(buf.add(done), tmp.as_mut_ptr().add(boff), take)
        };
        if st.write_block(id, &tmp).is_err() {
            return if done > 0 { done as isize } else { -12 };
        }
        done += take;
    }
    done as isize
}

// ---------------- module-wide reporting ----------------

#[no_mangle]
pub extern "C" fn rustfs_stats() {
    for id in 0..MAX_CTX as u32 {
        if let Some(st) = store_of(id) {
            let s = st.stats();
            unsafe {
                kfs_report(
                    s.reloads,
                    s.evictions,
                    s.writeback,
                    s.bytes_written,
                    s.bytes_read,
                )
            };
        }
    }
}

#[no_mangle]
pub extern "C" fn rustfs_exit() {
    // Each context reports its own counters when it is destroyed.
    for id in 0..MAX_CTX as u32 {
        rustfs_ctx_destroy(id);
    }
}
