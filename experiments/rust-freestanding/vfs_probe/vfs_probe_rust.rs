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
}

const CHUNK: usize = 4096;
const MAX_FILES: usize = 128;
const FILE_CHUNKS: usize = 8;
const DATA_CHUNKS: usize = 64;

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

struct FileData {
    map: extent::ExtentMap<chunked::ChunkedExtents<KernelSource, FILE_CHUNKS, 0>>,
}

type DataStore = block::BlockStore<FileBacking, chunked::ChunkedVec<KernelSource, u8, DATA_CHUNKS, 0>>;

static mut FILES: Option<pool::Pool<FileData, MAX_FILES>> = None;
static mut STORE: Option<DataStore> = None;
static mut NEXT_BLOCK: u64 = 1;

fn files() -> Option<&'static mut pool::Pool<FileData, MAX_FILES>> {
    unsafe { (*core::ptr::addr_of_mut!(FILES)).as_mut() }
}

fn store() -> Option<&'static mut DataStore> {
    unsafe { (*core::ptr::addr_of_mut!(STORE)).as_mut() }
}

fn next_block() -> u64 {
    unsafe {
        let b = NEXT_BLOCK;
        NEXT_BLOCK += 1;
        b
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
const NS_INLINE: usize = 8;
const NS_INDEX: usize = 128;

type Ns = namespace_kernel::KernelNamespace<
    KernelSource,
    NS_INLINE,
    NS_INDEX,
    NS_INLINE,
    NS_INDEX,
    NS_INLINE,
    NS_INDEX,
>;

static mut NAMESPACE: Option<Ns> = None;

fn ns() -> Option<&'static mut Ns> {
    unsafe { (*core::ptr::addr_of_mut!(NAMESPACE)).as_mut() }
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
pub extern "C" fn rustfs_ns_init() -> bool {
    match Ns::new(KernelSource) {
        Ok(n) => {
            unsafe { NAMESPACE = Some(n) };
            true
        }
        Err(_) => false,
    }
}

#[no_mangle]
pub extern "C" fn rustfs_ns_root() -> u64 {
    namespace::ROOT
}

#[no_mangle]
pub extern "C" fn rustfs_ns_lookup(parent: u64, name: *const u8, len: usize) -> u64 {
    let Some(ns) = ns() else { return 0 };
    match ns.lookup(parent, unsafe { name_at(name, len) }) {
        Ok(Some(ino)) => ino,
        _ => 0,
    }
}

#[no_mangle]
pub extern "C" fn rustfs_ns_create(parent: u64, name: *const u8, len: usize, dir: bool) -> i64 {
    let Some(ns) = ns() else { return -5 };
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
pub extern "C" fn rustfs_ns_unlink(parent: u64, name: *const u8, len: usize, dir: bool) -> i64 {
    let Some(ns) = ns() else { return -5 };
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
pub extern "C" fn rustfs_ns_stat(ino: u64, kind: *mut u32, nlink: *mut u32, size: *mut u64) -> i64 {
    let Some(ns) = ns() else { return -5 };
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
            }
            0
        }
        None => -2,
    }
}

#[no_mangle]
pub extern "C" fn rustfs_ns_set_size(ino: u64, size: u64) -> i64 {
    let Some(ns) = ns() else { return -5 };
    match ns.set_size(ino, size) {
        Ok(()) => 0,
        Err(e) => errno(e),
    }
}

#[no_mangle]
pub extern "C" fn rustfs_ns_open(ino: u64) -> i64 {
    let Some(ns) = ns() else { return -5 };
    match ns.open(ino) {
        Ok(()) => 0,
        Err(e) => errno(e),
    }
}

#[no_mangle]
pub extern "C" fn rustfs_ns_close(ino: u64) -> i64 {
    let Some(ns) = ns() else { return -5 };
    match ns.close(ino) {
        Ok(()) => 0,
        Err(e) => errno(e),
    }
}

#[no_mangle]
pub extern "C" fn rustfs_ns_set_aux(ino: u64, aux: u64) -> i64 {
    let Some(ns) = ns() else { return -5 };
    match ns.set_aux(ino, aux) {
        Ok(()) => 0,
        Err(e) => errno(e),
    }
}

#[no_mangle]
pub extern "C" fn rustfs_ns_aux(ino: u64) -> u64 {
    let Some(ns) = ns() else { return 0 };
    ns.aux(ino).unwrap_or(0)
}

pub type EmitFn =
    extern "C" fn(*mut core::ffi::c_void, u64, u64, u32, *const u8, usize) -> bool;

#[no_mangle]
pub extern "C" fn rustfs_ns_readdir(ino: u64, ctx: *mut core::ffi::c_void, emit: EmitFn) -> i64 {
    let Some(ns) = ns() else { return -5 };
    let nsr: &Ns = ns;
    let mut buf = [0u8; 255];
    let r = nsr.readdir_ranges(ino, |slot, child, kind, range| {
        if !nsr.name(range, &mut buf) {
            return false;
        }
        emit(
            ctx,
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
pub extern "C" fn rustfs_init(mem_blocks: u64) -> bool {
    unsafe {
        FILES = Some(pool::Pool::new());
        STORE = None;
    }
    if !rustfs_ns_init() {
        unsafe { FILES = None };
        return false;
    }
    if mem_blocks == 0 {
        // Minimal configuration: no Rust-side cache.
        return true;
    }
    let mem: chunked::ChunkedVec<KernelSource, u8, DATA_CHUNKS, 0> =
        chunked::ChunkedVec::new(KernelSource);
    let Ok(store) = block::BlockStore::new(FileBacking, mem, mem_blocks as usize) else {
        return false;
    };
    unsafe { STORE = Some(store) };
    true
}

#[no_mangle]
pub extern "C" fn rustfs_exit() {
    if let Some(st) = store() {
        let _ = st.flush();
    }
    unsafe {
        STORE = None;
        if let Some(f) = (*core::ptr::addr_of_mut!(FILES)).as_mut() {
            f.release(&mut KernelSource);
        }
        FILES = None;
        NAMESPACE = None;
    }
}

#[no_mangle]
pub extern "C" fn rustfs_stats() {
    if let Some(st) = store() {
        let s = st.stats();
        unsafe { kfs_report(s.reloads, s.evictions, s.writeback, s.bytes_written, s.bytes_read) };
    }
}

#[no_mangle]
pub extern "C" fn rustfs_new_file() -> u32 {
    let Some(files) = files() else {
        return u32::MAX;
    };
    let file = FileData {
        map: extent::ExtentMap::from_store(chunked::ChunkedExtents::new(KernelSource)),
    };

    match files.try_alloc(file, &mut KernelSource) {
        Ok(h) => h,
        Err(_) => u32::MAX,
    }
}

#[no_mangle]
pub extern "C" fn rustfs_drop_file(h: u32) {
    if let Some(files) = files() {
        drop(files.free(h));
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
pub extern "C" fn rustfs_read(h: u32, buf: *mut u8, n: usize, pos: u64) -> isize {
    if buf.is_null() {
        return -22;
    }
    let Some(files) = files() else {
        return -5;
    };
    let Some(fd) = files.get(h) else {
        return -5;
    };
    let cached = store().is_some();
    let mut done = 0;

    for seg in fd.map.segments(pos, n as u64) {
        let at = (seg.foff - pos) as usize;
        let l = seg.len as usize;

        match seg.doff {
            Some(d) if !cached => {
                let r = unsafe { kfs_backing_read(d, buf.add(at), l) };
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
                    let Some(st) = store() else {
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
pub extern "C" fn rustfs_write(h: u32, buf: *const u8, n: usize, pos: u64) -> isize {
    if buf.is_null() {
        return -22;
    }
    let Some(files) = files() else {
        return -5;
    };
    let Some(fd) = files.get_mut(h) else {
        return -5;
    };
    let mut done = 0;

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
                let id = next_block();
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

        match store() {
            None => {
                let r = unsafe {
                    kfs_backing_write(id * block::BLOCK as u64 + boff as u64, buf.add(done), take)
                };
                if r != take as isize {
                    return if done > 0 { done as isize } else { -5 };
                }
            }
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
