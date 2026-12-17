//! Minimal VFS filesystem data path in freestanding no_std Rust.
//!
//! The C shim owns the VFS objects (superblock, inodes, dentries, file ops);
//! Rust owns file data: extents mapping file offsets to blocks, and the block
//! pool. No `alloc` crate and no dependency on Rust for Linux.

#![no_std]

#[path = "../../rust-fs/crates/kfs-engine/src/extent.rs"]
mod extent;
#[path = "../../rust-fs/crates/kfs-engine/src/pool.rs"]
mod pool;
#[path = "../../rust-fs/crates/kfs-engine-kernel/src/chunked.rs"]
mod chunked;

use core::panic::PanicInfo;
use core::ptr::NonNull;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    NoMem,
    Overflow,
    Invalid,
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
}

const CHUNK: usize = 4096;
const BLOCK: usize = 512;
const MAX_FILES: usize = 128;
const FILE_CHUNKS: usize = 8;
const BLOCK_CHUNKS: usize = 64;

struct KernelSource;

impl chunked::ChunkSource for KernelSource {
    fn chunk(&mut self, bytes: usize) -> Option<NonNull<u8>> {
        NonNull::new(unsafe { kfs_chunk_alloc(bytes) })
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

struct FileData {
    map: extent::ExtentMap<chunked::ChunkedExtents<KernelSource, FILE_CHUNKS>>,
}

static mut FILES: Option<pool::Pool<FileData, MAX_FILES>> = None;
static mut DATA: Option<pool::Pool<[u8; BLOCK], BLOCK_CHUNKS>> = None;

fn files() -> Option<&'static mut pool::Pool<FileData, MAX_FILES>> {
    unsafe { (*core::ptr::addr_of_mut!(FILES)).as_mut() }
}

fn data() -> Option<&'static mut pool::Pool<[u8; BLOCK], BLOCK_CHUNKS>> {
    unsafe { (*core::ptr::addr_of_mut!(DATA)).as_mut() }
}

fn slots() -> usize {
    data().map(|p| p.slots_per_chunk()).unwrap_or(0)
}

fn handle(dense: u32) -> u32 {
    let s = slots() as u32;

    if s == 0 {
        return u32::MAX;
    }
    ((dense / s) << 16) | (dense % s)
}

fn block(dense: u32) -> Option<&'static [u8; BLOCK]> {
    let d = data()?;

    d.get(handle(dense)).map(|b| &*b)
}

fn block_mut(dense: u32) -> Option<&'static mut [u8; BLOCK]> {
    let d = data()?;

    d.get_mut(handle(dense))
}

#[no_mangle]
pub extern "C" fn rustfs_init() -> bool {
    unsafe {
        FILES = Some(pool::Pool::new());
        DATA = Some(pool::Pool::new());
    }
    true
}

#[no_mangle]
pub extern "C" fn rustfs_exit() {
    unsafe {
        if let Some(f) = (*core::ptr::addr_of_mut!(FILES)).as_mut() {
            f.release(&mut KernelSource);
        }
        if let Some(d) = (*core::ptr::addr_of_mut!(DATA)).as_mut() {
            d.release(&mut KernelSource);
        }
        FILES = None;
        DATA = None;
    }
}

#[no_mangle]
pub extern "C" fn rustfs_new_file() -> u32 {
    let Some(files) = files() else {
        return u32::MAX;
    };
    if data().is_none() {
        return u32::MAX;
    }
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

#[no_mangle]
pub extern "C" fn rustfs_read(h: u32, buf: *mut u8, n: usize, pos: u64) -> isize {
    let Some(files) = files() else {
        return -5;
    };
    let Some(fd) = files.get(h) else {
        return -5;
    };
    if buf.is_null() {
        return -22;
    }
    let out = unsafe { core::slice::from_raw_parts_mut(buf, n) };
    let mut done = 0;

    for seg in fd.map.segments(pos, n as u64) {
        let at = (seg.foff - pos) as usize;
        let l = seg.len as usize;

        match seg.doff {
            Some(d) => {
                let mut i = 0;

                while i < l {
                    let linear = d + i as u64;
                    let dense = (linear / BLOCK as u64) as u32;
                    let boff = (linear % BLOCK as u64) as usize;
                    let take = core::cmp::min(BLOCK - boff, l - i);
                    let Some(b) = block(dense) else {
                        return if done > 0 { done as isize } else { -5 };
                    };

                    unsafe {
                        core::ptr::copy_nonoverlapping(
                            b.as_ptr().add(boff),
                            out.as_mut_ptr().add(at + i),
                            take,
                        )
                    };
                    i += take;
                }
            }
            None => unsafe {
                core::ptr::write_bytes(out.as_mut_ptr().add(at), 0, l);
            },
        }
        done += l;
    }
    done as isize
}

#[no_mangle]
pub extern "C" fn rustfs_write(h: u32, buf: *const u8, n: usize, pos: u64) -> isize {
    let Some(files) = files() else {
        return -5;
    };
    let Some(fd) = files.get_mut(h) else {
        return -5;
    };
    if buf.is_null() {
        return -22;
    }
    let src = unsafe { core::slice::from_raw_parts(buf, n) };
    let mut done = 0;

    while done < n {
        let cur = pos + done as u64;
        let bstart = cur - cur % BLOCK as u64;
        let boff = (cur % BLOCK as u64) as usize;
        let take = core::cmp::min(BLOCK - boff, n - done);

        let mapped = fd
            .map
            .lookup(bstart)
            .filter(|(_, avail)| *avail >= BLOCK as u64)
            .map(|(d, _)| (d / BLOCK as u64) as u32);

        let dense = match mapped {
            Some(dense) => dense,
            None => {
                // Read-modify-write of one block: keep old bytes, install the
                // full-block extent, then overwrite the new range.
                let mut tmp = [0u8; BLOCK];

                for seg in fd.map.segments(bstart, BLOCK as u64) {
                    if let Some(d) = seg.doff {
                        let from = (seg.foff - bstart) as usize;

                        for i in 0..seg.len as usize {
                            let linear = d + i as u64;
                            let Some(b) = block((linear / BLOCK as u64) as u32) else {
                                return if done > 0 { done as isize } else { -5 };
                            };

                            unsafe {
                                *tmp.get_unchecked_mut(from + i) =
                                    *b.get_unchecked((linear % BLOCK as u64) as usize);
                            }
                        }
                    }
                }
                let Some(d) = data() else {
                    return if done > 0 { done as isize } else { -5 };
                };
                let bh = match d.try_alloc(tmp, &mut KernelSource) {
                    Ok(b) => b,
                    Err(_) => return if done > 0 { done as isize } else { -12 },
                };
                let dense = (bh >> 16) * d.slots_per_chunk() as u32 + (bh & 0xffff);

                if fd
                    .map
                    .insert(bstart, dense as u64 * BLOCK as u64, BLOCK as u64)
                    .is_err()
                {
                    return if done > 0 { done as isize } else { -12 };
                }
                dense
            }
        };

        let Some(b) = block_mut(dense) else {
            return if done > 0 { done as isize } else { -5 };
        };
        unsafe {
            core::ptr::copy_nonoverlapping(
                src.as_ptr().add(done),
                b.as_mut_ptr().add(boff),
                take,
            )
        };
        done += take;
    }
    done as isize
}
