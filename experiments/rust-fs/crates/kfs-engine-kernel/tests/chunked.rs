//! Chunked kernel storage behaves like the Vec store and reports exhaustion.

use core::mem::MaybeUninit;
use core::ptr::NonNull;

use kfs_engine::extent::{Extent, ExtentMap, ExtentStore};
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

fn map(max_chunks: usize) -> ExtentMap<ChunkedExtents<StaticSource, MAX, 0>> {
    ExtentMap::from_store(ChunkedExtents::new(StaticSource::new(max_chunks)))
}

#[test]
fn chunked_store() {
    matches_vec_store();
    grows_across_chunks();
    insert_at_arbitrary_positions_matches_vec();
    exhaustion_is_fallible_and_leaves_state();
}

fn insert_at_arbitrary_positions_matches_vec() {
    let mut got = ChunkedExtents::<StaticSource, MAX, 0>::new(StaticSource::new(MAX));
    let mut want: Vec<Extent> = Vec::new();
    for n in 0..(SLOTS * MAX) {
        let pos = (n * 37) % (want.len() + 1);
        let e = Extent {
            foff: n as u64,
            doff: n as u64 * 3,
            len: 1,
        };
        got.try_reserve(1).unwrap();
        got.insert_at(pos, e);
        want.insert(pos, e);
        assert_eq!(got.len(), want.len());
        for (i, w) in want.iter().enumerate() {
            assert_eq!(got.get(i), Some(w), "insert n={n} i={i}");
        }
    }
    while !want.is_empty() {
        let pos = (want.len() * 29) % want.len();
        let removed = got.remove_at(pos);
        assert_eq!(removed, Some(want.remove(pos)));
        assert_eq!(got.len(), want.len());
        for (i, w) in want.iter().enumerate() {
            assert_eq!(got.get(i), Some(w), "remove len={} i={i}", want.len());
        }
    }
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

const BYTE_CHUNKS: usize = 4;
static mut BYTE_ARENA: [MaybeUninit<u8>; 4096 * BYTE_CHUNKS] =
    [const { MaybeUninit::uninit() }; 4096 * BYTE_CHUNKS];

struct ByteSource {
    used: usize,
}

impl ChunkSource for ByteSource {
    fn chunk(&mut self, bytes: usize) -> Option<NonNull<u8>> {
        assert_eq!(bytes, 4096);
        if self.used >= BYTE_CHUNKS {
            return None;
        }
        let i = self.used;
        self.used += 1;
        let p = unsafe { core::ptr::addr_of_mut!(BYTE_ARENA[i * 4096]) } as *mut u8;
        NonNull::new(p)
    }
}

const BYTE2_CHUNKS: usize = 4;
static mut BYTE2_ARENA: [MaybeUninit<u8>; 4096 * BYTE2_CHUNKS] =
    [const { MaybeUninit::uninit() }; 4096 * BYTE2_CHUNKS];

struct Byte2Source {
    used: usize,
}

impl ChunkSource for Byte2Source {
    fn chunk(&mut self, bytes: usize) -> Option<NonNull<u8>> {
        assert_eq!(bytes, 4096);
        if self.used >= BYTE2_CHUNKS {
            return None;
        }
        let i = self.used;
        self.used += 1;
        let p = unsafe { core::ptr::addr_of_mut!(BYTE2_ARENA[i * 4096]) } as *mut u8;
        NonNull::new(p)
    }
}

#[test]
fn byte_storage_bulk_ops_cross_chunk_boundaries() {
    use kfs_engine_kernel::chunked::ChunkedVec;

    let mut v = ChunkedVec::<Byte2Source, u8, BYTE2_CHUNKS, 0>::new(Byte2Source { used: 0 });
    let mut src = [0u8; 5000];
    for (i, b) in src.iter_mut().enumerate() {
        *b = (i % 251) as u8;
    }
    assert!(v.append_bytes(&src));
    assert_eq!(v.len(), 5000);

    // A range entirely inside one chunk has a zero-copy view; a range that
    // crosses the 4096-byte chunk edge does not.
    let mid = v.slice_bytes(100, 200).unwrap();
    assert_eq!(mid, &src[100..300]);
    assert!(v.slice_bytes(4000, 200).is_none());

    let mut dst = [0u8; 200];
    assert!(v.read_bytes(4000, &mut dst));
    assert_eq!(dst, src[4000..4200]);
    assert!(!v.read_bytes(4900, &mut dst));

    let patch = [0xaau8; 200];
    assert!(v.write_bytes(4000, &patch));
    assert!(v.read_bytes(4000, &mut dst));
    assert_eq!(dst, patch);
    assert!(v.read_bytes(3999, &mut dst[..1]));
    assert_eq!(dst[0], src[3999]);
}

#[test]
fn memblocks_slots_over_chunks() {
    use kfs_engine::block::MemBlocks;

    let mut v =
        kfs_engine_kernel::chunked::ChunkedVec::<ByteSource, u8, BYTE_CHUNKS, 0>::new(ByteSource {
            used: 0,
        });
    let i = v.push_zeroed().unwrap();
    assert_eq!(i, 0);
    assert_eq!(MemBlocks::get(&v, i).unwrap().len(), 4096);
    assert!(MemBlocks::get(&v, i).unwrap().iter().all(|&b| b == 0));
    MemBlocks::get_mut(&mut v, i).unwrap()[3] = 7;
    assert_eq!(MemBlocks::get(&v, i).unwrap()[3], 7);
    let j = v.push_zeroed().unwrap();
    assert_eq!(j, 1);
    assert_eq!(MemBlocks::get(&v, j).unwrap()[3], 0);
}

// ---------------- checkpoint image ----------------

// Raw 4096-byte chunks: an index chunk uses the full CHUNK_BYTES, which
// is more than SLOTS * size_of::<Extent>().
static mut IMG_ARENA: [u64; (CHUNK_BYTES * 16) / 8] = [0; (CHUNK_BYTES * 16) / 8];
static mut IMG_CHUNKS: usize = 0;
static mut IMG_IMAGE: [u64; (CHUNK_BYTES * 4) / 8] = [0; (CHUNK_BYTES * 4) / 8];

/// Separate arena so this test can run beside `chunked_store`.
#[derive(Clone)]
struct ImgSource;

impl ChunkSource for ImgSource {
    fn chunk(&mut self, bytes: usize) -> Option<NonNull<u8>> {
        assert_eq!(bytes, CHUNK_BYTES);
        unsafe {
            if IMG_CHUNKS >= 16 {
                return None;
            }
            let p = (core::ptr::addr_of_mut!(IMG_ARENA) as *mut u8)
                .add(IMG_CHUNKS * CHUNK_BYTES);
            IMG_CHUNKS += 1;
            NonNull::new(p)
        }
    }
}

fn image_bytes() -> &'static mut [u8] {
    unsafe {
        core::slice::from_raw_parts_mut(
            core::ptr::addr_of_mut!(IMG_IMAGE) as *mut u8,
            CHUNK_BYTES * 4,
        )
    }
}

#[test]
fn image_import_is_copy_on_write() {
    type Store = ChunkedExtents<ImgSource, 1, 1>;
    let mut a = Store::new(ImgSource);
    for i in 0..(SLOTS + 10) {
        a.push(Extent {
            foff: i as u64,
            doff: i as u64,
            len: 1,
        })
        .unwrap();
    }
    let (n, slots, len) = a.image_meta();
    assert_eq!(n, 2);
    assert_eq!(len, SLOTS + 10);

    let per = a.chunk_data_bytes();
    assert_eq!(a.export_chunks(image_bytes()), n * per);

    // Import points into the image: no element copy, only allocator state.
    let mut b = Store::import_image(ImgSource, image_bytes(), n, slots, len).unwrap();
    for i in 0..len {
        assert_eq!(ExtentStore::get(&b, i, &()).unwrap().foff, i as u64);
    }
    // A mutation copies its chunk; the image stays untouched.
    b.set(0, Extent {
        foff: 999,
        doff: 0,
        len: 0,
    }, &());
    assert_eq!(ExtentStore::get(&b, 0, &()).unwrap().foff, 999);
    let first = unsafe {
        core::ptr::read_unaligned(core::ptr::addr_of!(IMG_IMAGE) as *const u64)
    };
    assert_eq!(first, 0);
    // The rest of the chunk came along with the copy.
    assert_eq!(ExtentStore::get(&b, 1, &()).unwrap().foff, 1);
    // Growth after import still works.
    b.push(Extent {
        foff: 7,
        doff: 7,
        len: 7,
    })
    .unwrap();
    assert_eq!(ExtentStore::get(&b, len, &()).unwrap().foff, 7);

    // Validation: bad slots, len past capacity, short image.
    assert!(Store::import_image(ImgSource, image_bytes(), n, slots + 1, len).is_err());
    assert!(Store::import_image(ImgSource, image_bytes(), n, slots, n * slots + 1).is_err());
    assert!(Store::import_image(ImgSource, image_bytes(), n + 3, slots, len).is_err());

    image_read_points_into_the_buffer();
}

fn image_read_points_into_the_buffer() {
    type Store = ChunkedExtents<ImgSource, 1, 1>;
    let mut a = Store::new(ImgSource);
    for i in 0..(SLOTS + 10) {
        a.push(Extent {
            foff: i as u64,
            doff: i as u64,
            len: 1,
        })
        .unwrap();
    }
    let len = a.image_len();
    let img = image_bytes();
    assert_eq!(a.image_write(img), len);
    let base = img.as_mut_ptr();
    let mut b = Store::new(ImgSource);
    let used = b.image_read(base, img.len(), 0).unwrap();
    assert_eq!(used, len);
    for i in 0..(SLOTS + 10) {
        assert_eq!(ExtentStore::get(&b, i, &()).unwrap().foff, i as u64);
    }
    b.set(0, Extent {
        foff: 42,
        doff: 0,
        len: 0,
    }, &());
    assert_eq!(ExtentStore::get(&b, 0, &()).unwrap().foff, 42);
}
