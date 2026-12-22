//! Typed pool: chunk growth, reuse and fallible exhaustion.
//!
//! Chunk sources hand out slices of static arenas; tests run single-threaded
//! and each chunk is handed out at most once.

use tmpdskfs_engine::pool::{ChunkSource, Pool, Slot};
use tmpdskfs_engine::Error;

const SLOTS: usize = 8;
const CHUNKS: usize = 2;

static mut ARENA: [Slot<u64>; SLOTS * CHUNKS] =
    [const { Slot::Free { next: u32::MAX } }; SLOTS * CHUNKS];

struct StaticSource {
    used: usize,
    max: usize,
}

impl StaticSource {
    fn new(max: usize) -> Self {
        Self { used: 0, max }
    }
}

impl ChunkSource<u64> for StaticSource {
    fn chunk(&mut self) -> Option<&'static mut [Slot<u64>]> {
        if self.used >= CHUNKS || self.used >= self.max {
            return None;
        }
        let i = self.used;
        self.used += 1;
        // Safety: single-threaded tests; each chunk is handed out once.
        Some(unsafe {
            let p = core::ptr::addr_of_mut!(ARENA[i * SLOTS]);
            core::slice::from_raw_parts_mut(p, SLOTS)
        })
    }
}

#[derive(Debug, PartialEq)]
struct Big {
    a: u64,
    b: u64,
    c: u64,
}

const BIG_SLOTS: usize = 4;
static mut BIG_ARENA: [Slot<Big>; BIG_SLOTS * 2] =
    [const { Slot::Free { next: u32::MAX } }; BIG_SLOTS * 2];

struct BigSource(usize);

impl ChunkSource<Big> for BigSource {
    fn chunk(&mut self) -> Option<&'static mut [Slot<Big>]> {
        if self.0 >= 2 {
            return None;
        }
        let i = self.0;
        self.0 += 1;
        Some(unsafe {
            let p = core::ptr::addr_of_mut!(BIG_ARENA[i * BIG_SLOTS]);
            core::slice::from_raw_parts_mut(p, BIG_SLOTS)
        })
    }
}

#[test]
fn grows_and_reuses() {
    let mut src = StaticSource::new(2);
    let mut p: Pool<u64, 4> = Pool::new();
    let a = p.try_alloc(10, &mut src).unwrap();
    let b = p.try_alloc(20, &mut src).unwrap();
    assert_eq!(p.chunks(), 1);
    assert_eq!(p.used(), 2);
    assert_eq!(p.get(a), Some(&10));
    assert_eq!(p.get(b), Some(&20));

    assert_eq!(p.free(a), Some(10));
    assert_eq!(p.free(a), None, "double free is rejected");
    assert_eq!(p.used(), 1);
    let c = p.try_alloc(30, &mut src).unwrap();
    assert_eq!(c, a, "freed slot is reused before growing");
    assert_eq!(p.chunks(), 1);
    *p.get_mut(c).unwrap() = 31;
    assert_eq!(p.get(c), Some(&31));
}

#[test]
fn exhaustion_is_fallible_and_leaves_state() {
    let mut src = StaticSource::new(1);
    let mut p: Pool<u64, 4> = Pool::new();
    for i in 0..SLOTS {
        p.try_alloc(i as u64, &mut src).unwrap();
    }
    let used = p.used();
    assert_eq!(p.try_alloc(99, &mut src), Err(Error::NoMem));
    assert_eq!(p.used(), used, "failed allocation must not change the pool");
}

#[test]
fn chunk_table_bound_is_reported() {
    let mut src = StaticSource::new(CHUNKS);
    let mut p: Pool<u64, 1> = Pool::new();
    for i in 0..SLOTS {
        p.try_alloc(i as u64, &mut src).unwrap();
    }
    assert_eq!(p.try_alloc(0, &mut src), Err(Error::NoMem));
}

#[test]
fn large_elements() {
    let mut src = BigSource(0);
    let mut p: Pool<Big, 2> = Pool::new();
    let h = p.try_alloc(Big { a: 1, b: 2, c: 3 }, &mut src).unwrap();
    assert_eq!(p.get(h), Some(&Big { a: 1, b: 2, c: 3 }));
    assert_eq!(p.free(h), Some(Big { a: 1, b: 2, c: 3 }));
}
