//! Byte-addressable storage backend contract for the data path.
//!
//! The core engine only owns namespace/extent/block structures and this
//! interface; it never names a backing file, block device or memory store.
//! The VFS adapter supplies a concrete implementation and the kernel shim
//! chooses the backend per mount.

/// Placement hints for dense data allocations. `align` keeps an extent in
/// one striped region; `owner` asks for the region owned by a CPU/thread;
/// `shards` is the number of backing regions.
#[derive(Clone, Copy, Debug)]
pub struct AllocHint {
    pub align: u64,
    pub owner: Option<u32>,
    pub shards: u32,
}

/// Data-plane byte I/O by logical data offset. Implementations map the
/// logical offset to their own storage (file, striped files, memory pages).
pub trait DataBackend {
    fn read_at(ctx: u32, doff: u64, buf: *mut u8, len: usize) -> isize;
    fn write_at(ctx: u32, doff: u64, buf: *const u8, len: usize) -> isize;
    fn alloc_hint(ctx: u32) -> AllocHint;
}
