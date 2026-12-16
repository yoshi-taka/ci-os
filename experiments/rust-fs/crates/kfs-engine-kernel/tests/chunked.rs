//! Chunked kernel storage behaves like the Vec store and reports exhaustion.

use core::mem::MaybeUninit;
use core::ptr::NonNull;

use kfs_engine::extent::{Extent, ExtentMap};
use kfs_engine::Error;
use kfs_engine_kernel::{ChunkSource, ChunkedExtents, CHUNK_BYTES};

const SLOTS: usize = CHUNK_BYTES / core::mem::size_of::<Extent>();
const MAX: usize = 3;

static mut ARENA: [MaybeUninit<Extent>; SLOTS * MAX] =
    [const { MaybeUninit::uninit() }; SLOTS * MAX];

struct StaticSource {
    used: usize,
    max: usize,
}

impl StaticSource {
    fn new(max: usize) -> Self {
        Self { used: 0, max }
    }
}

impl ChunkSource for StaticSource {
    fn chunk(&mut self, bytes: usize) -> Option<NonNull<u8>> {
        assert_eq!(bytes, CHUNK_BYTES);
        if self.used >= self.max || self.used >= MAX {
            return None;
        }
        let i = self.used;
        self.used += 1;
        // Safety: single-threaded tests; each chunk is handed out once.
        let p = unsafe { core::ptr::addr_of_mut!(ARENA[i * SLOTS]) } as *mut u8;
        NonNull::new(p)
    }
}

fn map(max_chunks: usize) -> ExtentMap<ChunkedExtents<StaticSource, MAX>> {
    ExtentMap::from_store(ChunkedExtents::new(StaticSource::new(max_chunks)))
}

#[test]
fn chunked_store() {
    matches_vec_store();
    grows_across_chunks();
    exhaustion_is_fallible_and_leaves_state();
}

fn matches_vec_store() {
    let mut a = ExtentMap::new();
    let mut b = map(MAX);
    let ops = [
        (0u64, 10u64, 8u64),
        (4, 20, 8),
        (2, 30, 16),
        (0, 40, 4),
        (30, 50, 2),
        (100, 60, 1),
    ];
    for (f, d, l) in ops {
        a.insert(f, d, l).unwrap();
        b.insert(f, d, l).unwrap();
        assert_eq!(
            a.extents().collect::<Vec<_>>(),
            b.extents().collect::<Vec<_>>()
        );
        for o in 0..120 {
            assert_eq!(a.lookup(o), b.lookup(o), "lookup at {o}");
        }
    }
    a.truncate(5);
    b.truncate(5);
    assert_eq!(
        a.extents().collect::<Vec<_>>(),
        b.extents().collect::<Vec<_>>()
    );
}

fn grows_across_chunks() {
    let mut b = map(MAX);
    for i in 0..(SLOTS as u64 * 2) {
        b.insert(i * 2, i, 1).unwrap();
    }
    assert_eq!(b.len(), SLOTS * 2);
    assert_eq!(b.lookup(0), Some((0, 1)));
    assert_eq!(
        b.lookup(SLOTS as u64 * 2 * 2 - 2),
        Some((SLOTS as u64 * 2 - 1, 1))
    );
}

fn exhaustion_is_fallible_and_leaves_state() {
    let mut b = map(1);
    for i in 0..SLOTS as u64 {
        b.insert(i * 2, i, 1).unwrap();
    }
    let before: Vec<_> = b.extents().collect();
    assert_eq!(b.insert(10_000, 10_000, 2), Err(Error::NoMem));
    assert_eq!(b.extents().collect::<Vec<_>>(), before);
}
