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
//! No `alloc` crate and no dependency on Rust for Linux.

#![no_std]

extern crate self as kfs_engine;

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
    fn kfs_backing_len() -> u64;
    fn kfs_backing_write(off: u64, buf: *const u8, len: usize) -> isize;
    fn kfs_backing_read(off: u64, buf: *mut u8, len: usize) -> isize;
    fn kfs_report(reloads: u64, evictions: u64, writeback: u64, written: u64, read: u64);
    fn kfs_report_data(
        write_calls: u64,
        write_bytes: u64,
        read_calls: u64,
        read_bytes: u64,
        data_alloc: u64,
        extents: u64,
    );
    fn kfs_lock();
    fn kfs_unlock();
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

// Extents stay inline for small files; only files that outgrow
// INLINE_EXTENTS take a range in the shared arena. Empty files hold no data
// management area at all.
const INLINE_EXTENTS: usize = 2;
const EXTENT_INLINE: usize = 8;
const EXTENT_INDEX: usize = 64;
const MAX_EXTENT_ORDER: u8 = 20;
const FILES_INLINE: usize = 8;
const FILES_INDEX: usize = 32;

/// Serializes engine/store calls and records the mount the call belongs to.
/// The kernel can enter the VFS concurrently; this is a correctness lock, not
/// the final design (contention is not yet measured). It is never held across
/// a VFS wait such as iget_locked().
struct Guard {
    prev: u32,
}

impl Guard {
    fn new(ctx: u32) -> Self {
        unsafe { kfs_lock() };
        let prev = unsafe { CURRENT };
        unsafe { CURRENT = ctx };
        Guard { prev }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        unsafe {
            CURRENT = self.prev;
            kfs_unlock();
        }
    }
}

#[derive(Clone, Copy)]
struct KernelSource;

impl chunked::ChunkSource for KernelSource {
    fn chunk(&mut self, bytes: usize) -> Option<NonNull<u8>> {
        NonNull::new(unsafe { kfs_chunk_alloc(bytes) })
    }

    fn index_chunk(&mut self) -> Option<NonNull<u8>> {
        NonNull::new(unsafe { kfs_chunk_alloc(CHUNK) })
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

struct FileBacking;

impl block::Backing for FileBacking {
    fn len(&mut self) -> Result<u64> {
        Ok(unsafe { kfs_backing_len() })
    }

    fn write(&mut self, off: u64, buf: &[u8]) -> Result<()> {
        let r = unsafe { kfs_backing_write(off, buf.as_ptr().cast(), buf.len()) };
        if r == buf.len() as isize {
            Ok(())
        } else {
            Err(Error::Invalid)
        }
    }

    fn read(&mut self, off: u64, buf: &mut [u8]) -> Result<usize> {
        let r = unsafe { kfs_backing_read(off, buf.as_mut_ptr().cast(), buf.len()) };
        if r < 0 {
            Err(Error::Invalid)
        } else {
            Ok(r as usize)
        }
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
}

// ---------------- mount contexts ----------------

/// Mounts are identified by a dense index into a fixed array; the C shim
/// keeps the id in `sb->s_fs_info` and passes it back on every call.
const MAX_CTX: usize = 64;
const NO_CTX: u32 = u32::MAX;

/// One mounted filesystem instance. Everything the engine owns lives here,
/// so mounts never share mutable state.
struct Ctx {
    used: bool,
    files: Option<FileVec>,
    file_free: Option<FileFree>,
    store: Option<DataStore>,
    arena: Option<SharedExtents>,
    ns: Option<Ns>,
    next_block: u64,
    data_next: u64,
    /// Checkpoint image this mount's stores point into. The shim owns the
    /// allocation and frees it after the context is gone.
    image: Option<Image>,
    /// Bytes reserved in the private half of the data space. Clone mounts
    /// fill this in when private backing lands; a plain mount has none.
    private: Option<u64>,
    counters: Counters,
}

/// A borrowed view of the checkpoint image (never a `&mut [u8]`: the stores
/// hold raw pointers into the same bytes and must not be invalidated).
#[derive(Clone, Copy)]
struct Image {
    base: *mut u8,
    len: usize,
}

impl Ctx {
    const fn new() -> Self {
        Self {
            used: false,
            files: None,
            file_free: None,
            store: None,
            arena: None,
            ns: None,
            next_block: 1,
            data_next: 0,
            image: None,
            private: None,
            counters: Counters::new(),
        }
    }
}

static mut CONTEXTS: [Ctx; MAX_CTX] = [const { Ctx::new() }; MAX_CTX];

/// Context of the running engine call, set by [`Guard`]. Extent storage needs
/// it to reach the mount's arena, and it is deliberately not part of any
/// checkpoint image.
static mut CURRENT: u32 = NO_CTX;

/// Raw pointer to a live context slot. Accessors borrow one field at a time
/// through this pointer, never the whole context.
unsafe fn ctx_base(id: u32) -> Option<*mut Ctx> {
    let i = id as usize;
    if i >= MAX_CTX {
        return None;
    }
    let p = core::ptr::addr_of_mut!(CONTEXTS[i]);
    if (*p).used {
        Some(p)
    } else {
        None
    }
}

macro_rules! ctx_field {
    ($id:expr, $field:ident) => {
        match unsafe { ctx_base($id) } {
            Some(base) => unsafe { core::ptr::addr_of_mut!((*base).$field).as_mut() },
            None => None,
        }
    };
}

/// Take a slot for a new mount; `None` means the fixed array is full.
fn ctx_alloc() -> Option<u32> {
    let mut i = 0;
    while i < MAX_CTX {
        let p = unsafe { core::ptr::addr_of_mut!(CONTEXTS[i]) };
        if !unsafe { (*p).used } {
            unsafe { (*p).used = true };
            return Some(i as u32);
        }
        i += 1;
    }
    None
}

/// Drop every store of a context and return its slot.
fn ctx_release(id: u32) {
    let Some(base) = (unsafe { ctx_base(id) }) else {
        return;
    };
    unsafe {
        (*base).files = None;
        (*base).file_free = None;
        (*base).store = None;
        (*base).arena = None;
        (*base).ns = None;
        (*base).next_block = 1;
        (*base).data_next = 0;
        if let Some(img) = (*base).image.take() {
            debug_assert!(img.len == 0 || !img.base.is_null());
        }
        let _ = (*base).private.take();
        (*base).counters = Counters::new();
        (*base).used = false;
    }
}

fn files_of(id: u32) -> Option<&'static mut FileVec> {
    ctx_field!(id, files).and_then(|f| f.as_mut())
}

fn file_free_of(id: u32) -> Option<&'static mut FileFree> {
    ctx_field!(id, file_free).and_then(|f| f.as_mut())
}

fn store_of(id: u32) -> Option<&'static mut DataStore> {
    ctx_field!(id, store).and_then(|s| s.as_mut())
}

fn next_block(id: u32) -> Option<u64> {
    let b = ctx_field!(id, next_block)?;
    let v = *b;
    *b += 1;
    Some(v)
}

fn arena_of(id: u32) -> Option<&'static mut SharedExtents> {
    ctx_field!(id, arena).and_then(|a| a.as_mut())
}

fn arena_ref_of(id: u32) -> Option<&'static SharedExtents> {
    ctx_field!(id, arena).and_then(|a| a.as_ref())
}

fn counters_of(id: u32) -> Option<&'static mut Counters> {
    ctx_field!(id, counters)
}

fn current_arena() -> Option<&'static mut SharedExtents> {
    arena_of(unsafe { CURRENT })
}

fn current_arena_ref() -> Option<&'static SharedExtents> {
    arena_ref_of(unsafe { CURRENT })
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

    /// Return a spilled range to the arena.
    fn release(&mut self) {
        if self.cap != 0 {
            if let Some(a) = current_arena() {
                a.free(self.cap.trailing_zeros() as u8, self.off);
            }
        }
        self.len = 0;
        self.off = 0;
        self.cap = 0;
    }
}

impl extent::ExtentStore for FileExtents {
    fn len(&self) -> usize {
        self.len as usize
    }

    fn get(&self, i: usize) -> Option<extent::Extent> {
        if i >= self.len as usize {
            return None;
        }
        self.get_in(current_arena_ref(), i)
    }

    fn set(&mut self, i: usize, e: extent::Extent) {
        if i < self.len as usize {
            self.set_in(current_arena(), i, e);
        }
    }

    fn try_reserve(&mut self, extra: usize) -> Result<()> {
        let need = self.len as usize + extra;
        if need <= self.capacity() {
            return Ok(());
        }
        let ncap = need.next_power_of_two().max(4);
        let order = ncap.trailing_zeros() as u8;
        let Some(a) = current_arena() else {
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

    fn insert(&mut self, i: usize, e: extent::Extent) {
        let mut a = current_arena();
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

    fn remove(&mut self, i: usize) {
        let mut a = current_arena();
        let mut j = i;
        while j + 1 < self.len as usize {
            if let Some(x) = self.get_in(a.as_deref(), j + 1) {
                self.set_in(a.as_deref_mut(), j, x);
            }
            j += 1;
        }
        self.len = self.len.saturating_sub(1);
    }

    fn truncate(&mut self, n: usize) {
        self.len = (self.len as usize).min(n) as u32;
    }
}

struct FileData {
    map: extent::ExtentMap<FileExtents>,
}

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

// Dense payload placement for the direct path: bytes are handed out
// sequentially, 8-byte aligned, instead of one 4 KiB block per file block.
/// Reserve `len` bytes of backing space in one mount. Sequential writes make
/// consecutive reservations adjacent, so the extent map merges them.
fn dense_alloc(ctx: u32, len: u64) -> Option<u64> {
    let len = (len + 7) & !7;
    let data_next = ctx_field!(ctx, data_next)?;
    let off = *data_next;
    *data_next += len;
    if let Some(c) = counters_of(ctx) {
        c.data_alloc += len;
    }
    Some(off)
}

/// Per-mount data-path and extent statistics, reported when the mount goes.
struct Counters {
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

impl Counters {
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

// Extent distribution, collected when a file is dropped.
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
const NS_NODE_INDEX: usize = 32;
const NS_INDEX: usize = 8;

type Ns = namespace_kernel::KernelNamespace<
    KernelSource,
    NS_INLINE,
    NS_NODE_INDEX,
    NS_INLINE,
    NS_INDEX,
    NS_INLINE,
    NS_INDEX,
>;

fn ns_of(id: u32) -> Option<&'static mut Ns> {
    ctx_field!(id, ns).and_then(|n| n.as_mut())
}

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
pub extern "C" fn rustfs_ns_root(ctx: u32) -> u64 {
    let _g = Guard::new(ctx);
    if unsafe { ctx_base(ctx) }.is_some() {
        namespace::ROOT
    } else {
        0
    }
}

#[no_mangle]
pub extern "C" fn rustfs_ns_lookup(ctx: u32, parent: u64, name: *const u8, len: usize) -> u64 {
    let _g = Guard::new(ctx);
    let Some(ns) = ns_of(ctx) else { return 0 };
    match ns.lookup(parent, unsafe { name_at(name, len) }) {
        Ok(Some(ino)) => ino,
        _ => 0,
    }
}

#[no_mangle]
pub extern "C" fn rustfs_ns_create(ctx: u32, parent: u64, name: *const u8, len: usize, dir: bool) -> i64 {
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

#[no_mangle]
pub extern "C" fn rustfs_ns_unlink(ctx: u32, parent: u64, name: *const u8, len: usize, dir: bool) -> i64 {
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
pub extern "C" fn rustfs_ns_stat(ctx: u32, ino: u64, kind: *mut u32, nlink: *mut u32, size: *mut u64, mode: *mut u32) -> i64 {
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
pub extern "C" fn rustfs_ns_link(ctx: u32, parent: u64, name: *const u8, len: usize, ino: u64) -> i64 {
    let _g = Guard::new(ctx);
    let Some(ns) = ns_of(ctx) else { return -5 };
    match ns.link(ino, parent, unsafe { name_at(name, len) }) {
        Ok(()) => 0,
        Err(e) => errno(e),
    }
}

#[no_mangle]
pub extern "C" fn rustfs_ns_symlink(ctx: u32, parent: u64, name: *const u8, len: usize) -> i64 {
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
    emit_ctx: *mut core::ffi::c_void,
    emit: EmitFn,
) -> i64 {
    let _g = Guard::new(ctx);
    let Some(ns) = ns_of(ctx) else { return -5 };
    let nsr: &Ns = ns;
    let mut buf = [0u8; 255];
    let r = nsr.readdir_ranges(ino, |slot, child, kind, range| {
        if !nsr.name(range, &mut buf) {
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

#[no_mangle]
pub extern "C" fn rustfs_init(mem_blocks: u64) -> i32 {
    let _g = Guard::new(NO_CTX);
    let Some(id) = ctx_alloc() else {
        // The fixed context array is full: the mount must fail.
        return -28; // ENOSPC
    };
    if let Some(p) = ctx_field!(id, arena) {
        *p = Some(SharedExtents::new(KernelSource));
    }
    if let Some(p) = ctx_field!(id, files) {
        *p = Some(chunked::ChunkedVec::<KernelSource, FileData, FILES_INLINE, FILES_INDEX>::new(
            KernelSource,
        ));
    }
    if let Some(p) = ctx_field!(id, file_free) {
        *p = Some(chunked::ChunkedVec::<KernelSource, u32, 4, 8>::new(KernelSource));
    }
    match Ns::new(KernelSource) {
        Ok(n) => {
            if let Some(p) = ctx_field!(id, ns) {
                *p = Some(n);
            }
        }
        Err(_) => {
            ctx_release(id);
            return -12; // ENOMEM
        }
    }
    if mem_blocks != 0 {
        let mem: chunked::ChunkedVec<KernelSource, u8, DATA_CHUNKS, 0> =
            chunked::ChunkedVec::new(KernelSource);
        match block::BlockStore::new(FileBacking, mem, mem_blocks as usize) {
            Ok(store) => {
                if let Some(p) = ctx_field!(id, store) {
                    *p = Some(store);
                }
            }
            Err(_) => {
                ctx_release(id);
                return -12;
            }
        }
    }
    id as i32
}

#[no_mangle]
pub extern "C" fn rustfs_exit(ctx: u32) {
    let _g = Guard::new(ctx);
    if unsafe { ctx_base(ctx) }.is_none() {
        return;
    }
    if let Some(st) = store_of(ctx) {
        let _ = st.flush();
    }
    let (used, live) = match arena_ref_of(ctx) {
        Some(a) => (a.bump as u64, a.live as u64),
        None => (0, 0),
    };
    if let Some(c) = counters_of(ctx) {
        unsafe {
            kfs_report_extents(
                c.ext_files,
                c.ext_total,
                c.ext_spilled,
                used,
                live,
                c.ext_hist.as_ptr(),
                EXT_HIST_N as u32,
                c.size_hist.as_ptr(),
                SIZE_HIST_N as u32,
            );
            kfs_report_data(
                c.write_calls,
                c.write_bytes,
                c.read_calls,
                c.read_bytes,
                c.data_alloc,
                c.ext_total,
            );
        }
    }
    ctx_release(ctx);
}

#[no_mangle]
pub extern "C" fn rustfs_stats(ctx: u32) {
    let _g = Guard::new(ctx);
    if let Some(st) = store_of(ctx) {
        let s = st.stats();
        unsafe { kfs_report(s.reloads, s.evictions, s.writeback, s.bytes_written, s.bytes_read) };
    }
}

#[no_mangle]
pub extern "C" fn rustfs_new_file(ctx: u32) -> u32 {
    let _g = Guard::new(ctx);
    let Some(files) = files_of(ctx) else {
        return u32::MAX;
    };
    let reused = file_free_of(ctx).and_then(|f| {
        let n = f.len();
        if n == 0 {
            None
        } else {
            f.remove_at(n - 1)
        }
    });
    match reused {
        Some(h) => {
            if let Some(s) = files.get_mut(h as usize) {
                *s = FileData::new();
            }
            h
        }
        None => {
            let h = files.len();
            if files.push(FileData::new()).is_err() {
                return u32::MAX;
            }
            u32::try_from(h).unwrap_or(u32::MAX)
        }
    }
}

fn record(ctx: u32, h: u32, size: u64) {
    let Some(files) = files_of(ctx) else { return };
    let Some(fd) = files.get(h as usize) else {
        return;
    };
    let peak = fd.map.store().peak();
    let Some(c) = counters_of(ctx) else { return };
    c.ext_files += 1;
    c.ext_total += peak as u64;
    c.ext_hist[(peak as usize).min(EXT_HIST_N - 1)] += 1;
    if peak as usize > INLINE_EXTENTS {
        c.ext_spilled += 1;
    }
    c.size_hist[size_bucket(size)] += 1;
}

/// Record an evicted regular inode; its data stays while it is still linked.
#[no_mangle]
pub extern "C" fn rustfs_record_file(ctx: u32, h: u32, size: u64) {
    let _g = Guard::new(ctx);
    record(ctx, h, size);
}

#[no_mangle]
pub extern "C" fn rustfs_drop_file(ctx: u32, h: u32, size: u64) {
    let _g = Guard::new(ctx);
    record(ctx, h, size);
    let Some(files) = files_of(ctx) else { return };
    let Some(fd) = files.get_mut(h as usize) else {
        return;
    };
    fd.map.store_mut().release();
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

    for seg in fd.map.segments(pos, n as u64) {
        let at = (seg.foff - pos) as usize;
        let l = seg.len as usize;

        match seg.doff {
            Some(d) if !cached => {
                let r = unsafe { kfs_backing_read(d, buf.add(at), l) };
                if let Some(c) = counters_of(ctx) {
                    c.read_calls += 1;
                    if r > 0 {
                        c.read_bytes += r as u64;
                    }
                }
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
    fd.map.truncate(size);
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

    let (next_block, data_next) = match (ctx_field!(ctx, next_block), ctx_field!(ctx, data_next)) {
        (Some(nb), Some(dn)) => (*nb, *dn),
        _ => return -5,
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
#[no_mangle]
pub extern "C" fn rustfs_restore(ctx: u32, src: *const u8, len: usize) -> u32 {
    let _g = Guard::new(ctx);
    if src.is_null() || len < CK_PAYLOAD {
        return 1;
    }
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
    match ctx_field!(ctx, next_block) {
        Some(p) => *p = next_block,
        None => return 15,
    }
    match ctx_field!(ctx, data_next) {
        Some(p) => *p = data_next,
        None => return 15,
    }
    match ctx_field!(ctx, image) {
        Some(p) => {
            *p = Some(Image {
                base,
                len,
            })
        }
        None => return 15,
    }
    0
}

#[no_mangle]
pub extern "C" fn rustfs_write(ctx: u32, h: u32, buf: *const u8, n: usize, pos: u64) -> isize {
    let _g = Guard::new(ctx);
    if buf.is_null() {
        return -22;
    }
    let Some(files) = files_of(ctx) else {
        return -5;
    };
    let Some(fd) = files.get_mut(h as usize) else {
        return -5;
    };
    let mut done = 0;

    if store_of(ctx).is_none() {
        // Dense path: map exactly the written bytes and write them in one
        // call. A fully covered range reuses its mapping; otherwise the new
        // mapping wins over the overlapped part.
        let want = n as u64;
        let doff = match fd.map.lookup(pos) {
            Some((d, avail)) if avail >= want => d,
            _ => {
                let Some(d) = dense_alloc(ctx, want) else {
                    return -5;
                };
                if fd.map.insert(pos, d, want).is_err() {
                    return -12;
                }
                d
            }
        };
        let r = unsafe { kfs_backing_write(doff, buf, n) };
        if let Some(c) = counters_of(ctx) {
            c.write_calls += 1;
            if r > 0 {
                c.write_bytes += r as u64;
            }
        }
        return if r == n as isize { n as isize } else { -5 };
    }

    while done < n {
        let cur = pos + done as u64;
        let bstart = cur - cur % block::BLOCK as u64;
        let boff = (cur % block::BLOCK as u64) as usize;
        let take = core::cmp::min(block::BLOCK - boff, n - done);
        let mapped = fd
            .map
            .lookup(bstart)
            .filter(|(_, avail)| *avail >= block::BLOCK as u64)
            .map(|(d, _)| d / block::BLOCK as u64);
        let id = match mapped {
            Some(id) => id,
            None => {
                let Some(id) = next_block(ctx) else {
                    return if done > 0 { done as isize } else { -5 };
                };
                if fd
                    .map
                    .insert(bstart, id * block::BLOCK as u64, block::BLOCK as u64)
                    .is_err()
                {
                    return if done > 0 { done as isize } else { -12 };
                }
                id
            }
        };

        match store_of(ctx) {
            None => {}
            Some(st) => {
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
            }
        }
        done += take;
    }
    done as isize
}
