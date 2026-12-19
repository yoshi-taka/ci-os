//! Namespace checkpoint round-trip: image out of one namespace, into a fresh
//! one, then ordinary reads, updates and deletes over the restored state.

use core::mem::MaybeUninit;
use core::ptr::NonNull;

use kfs_engine::namespace::{Kind, ROOT};
use kfs_engine_kernel::{ChunkSource, KernelNamespace, CHUNK_BYTES};

const CHUNKS: usize = 32;
static mut USED: usize = 0;
static mut ARENA: [MaybeUninit<u64>; CHUNKS * 512] =
    [const { MaybeUninit::uninit() }; CHUNKS * 512];

#[derive(Clone)]
struct Src;

impl ChunkSource for Src {
    fn chunk(&mut self, bytes: usize) -> Option<NonNull<u8>> {
        assert_eq!(bytes, CHUNK_BYTES);
        unsafe {
            if USED >= CHUNKS {
                return None;
            }
            let p = core::ptr::addr_of_mut!(ARENA[USED * 512]) as *mut u8;
            USED += 1;
            NonNull::new(p)
        }
    }
}

type Ns = KernelNamespace<Src, 2, 8, 2, 8, 2, 8>;

fn ns() -> Ns {
    Ns::new(Src).unwrap()
}

const IMG_MAX: usize = 1 << 16;
static mut IMG_A: [u64; IMG_MAX / 8] = [0; IMG_MAX / 8];
static mut IMG_B: [u64; IMG_MAX / 8] = [0; IMG_MAX / 8];

/// Image buffer (8-byte aligned is enough for every T). Each static is
/// handed out once so the mutable slices never alias.
fn image(which: *mut u64, len: usize) -> &'static mut [u8] {
    assert!(len <= IMG_MAX);
    unsafe { core::slice::from_raw_parts_mut(which as *mut u8, len) }
}

#[test]
fn namespace_image_round_trip() {
    let mut a = ns();
    let d = a.mkdir(ROOT, b"d").unwrap();
    let f = a.create(d, b"a", Kind::File).unwrap();
    a.set_size(f, 1234).unwrap();
    a.set_mode(f, 0o640).unwrap();
    a.set_aux(f, 7).unwrap();
    let b = a.create(ROOT, b"b", Kind::File).unwrap();
    let s = a.create(ROOT, b"s", Kind::Symlink).unwrap();
    a.set_size(s, 11).unwrap();
    a.link(b, ROOT, b"b2").unwrap();

    let len = a.image_len();
    assert!(len > 0);
    let img = image(core::ptr::addr_of_mut!(IMG_A) as *mut u64, len);
    assert_eq!(a.image_write(img), len);
    drop(a);

    let saved = img[..len].to_vec();
    let mut r = ns();
    let mut img: &'static mut [u8] = img;
    let used = r.image_read(&mut img).unwrap();
    assert_eq!(used, len);

    // Restored state.
    let d2 = r.lookup(ROOT, b"d").unwrap().unwrap();
    assert_eq!(d2, d);
    let f2 = r.lookup(d2, b"a").unwrap().unwrap();
    assert_eq!(f2, f);
    let st = r.stat(f2).unwrap();
    assert_eq!((st.size, st.mode, st.kind), (1234, 0o640, Kind::File));
    assert_eq!(r.aux(f2).unwrap(), 7);
    let s2 = r.lookup(ROOT, b"s").unwrap().unwrap();
    assert_eq!(r.stat(s2).unwrap().kind, Kind::Symlink);
    let b2 = r.lookup(ROOT, b"b2").unwrap().unwrap();
    assert_eq!(r.stat(b2).unwrap().nlink, 2);

    // Ordinary updates and deletes on the restored namespace.
    let n = r.create(d2, b"new", Kind::File).unwrap();
    r.set_size(n, 9).unwrap();
    r.unlink(ROOT, b"b2").unwrap();
    assert_eq!(r.stat(b2).unwrap().nlink, 1);
    r.rename(d2, b"new", ROOT, b"moved").unwrap();
    assert!(r.lookup(d2, b"new").unwrap().is_none());
    assert_eq!(r.lookup(ROOT, b"moved").unwrap(), Some(n));

    // A truncated image is rejected, not partially applied.
    let mut c = ns();
    let mut short: &'static mut [u8] = image(core::ptr::addr_of_mut!(IMG_B) as *mut u64, len - 8);
    short[..len - 8].copy_from_slice(&saved[..len - 8]);
    assert!(c.image_read(&mut short).is_err());
}
