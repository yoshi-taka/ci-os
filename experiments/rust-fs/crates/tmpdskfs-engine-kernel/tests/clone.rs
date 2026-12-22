//! Shared-image clones: one immutable image, many namespaces, COW isolation.
//!
//! This is the namespace half of instant clone: every clone points into the
//! same image and only pays index chunks plus the chunks it modifies. File
//! data extents are not part of this test (they live in the vfs_probe).

use core::mem::MaybeUninit;
use core::ptr::NonNull;

use tmpdskfs_engine::namespace::{Kind, ROOT};
use tmpdskfs_engine_kernel::{ChunkSource, KernelNamespace, CHUNK_BYTES};

const CHUNKS: usize = 8192;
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

fn used() -> usize {
    unsafe { USED }
}

fn image(len: usize) -> &'static mut [u8] {
    static mut IMG: [u64; 2 << 20] = [0; 2 << 20]; // 16 MiB

    assert!(len <= 16 << 20);
    unsafe { core::slice::from_raw_parts_mut(core::ptr::addr_of_mut!(IMG) as *mut u8, len) }
}

fn digest(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;

    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

#[test]
fn clones_share_one_image() {
    // 200 dirs x 500 files = 100k; miri only checks UB, so it runs small.
    let (ndirs, nfiles, nclones) = if cfg!(miri) {
        (2, 8, 3)
    } else {
        (200, 500, 64)
    };
    let mut base = Ns::new(Src).unwrap();
    let mut dirs = Vec::new();
    for d in 0..ndirs {
        let name = format!("d{d}");
        let ino = base.mkdir(ROOT, name.as_bytes()).unwrap();
        dirs.push(ino);
        for i in 0..nfiles {
            let name = format!("f{i}");
            let f = base.create(ino, name.as_bytes(), Kind::File).unwrap();
            base.set_size(f, 4096).unwrap();
        }
    }
    let len = base.image_len();
    let img = image(len);
    assert_eq!(base.image_write(img), len);
    let ptr = img.as_mut_ptr();
    let image_before = digest(img);
    println!("files={} image_bytes={len}", ndirs * nfiles);

    // 64 clones reference the same image.
    let mut clones = Vec::new();
    let before = used();
    let t0 = std::time::Instant::now();
    for _ in 0..nclones {
        let mut c = Ns::new(Src).unwrap();
        assert_eq!(c.image_read(ptr, len).unwrap(), len);
        clones.push(c);
    }
    let elapsed = t0.elapsed();
    let extra = used() - before;
    println!(
        "clones=64 clone_ms={} chunks_total={} chunks_per_clone={}",
        elapsed.as_millis(),
        extra,
        extra / nclones
    );
    // Every clone sees the whole tree.
    let d0 = base.lookup(ROOT, b"d0").unwrap().unwrap();
    let last = format!("f{}", nfiles - 1);
    for c in clones.iter_mut() {
        assert!(c.lookup(d0, last.as_bytes()).unwrap().is_some());
    }

    let n_chunks_before = used();

    // Isolation: create, unlink and rename in different clones.
    let n = clones[0].create(d0, b"new", Kind::File).unwrap();
    clones[0].set_size(n, 7).unwrap();
    assert!(base.lookup(d0, b"new").unwrap().is_none());
    assert!(clones[1].lookup(d0, b"new").unwrap().is_none());

    clones[1].unlink(d0, b"f0").unwrap();
    assert!(base.lookup(d0, b"f0").unwrap().is_some());
    assert!(clones[0].lookup(d0, b"f0").unwrap().is_some());

    clones[2].rename(d0, b"f1", d0, b"moved").unwrap();
    assert!(base.lookup(d0, b"f1").unwrap().is_some());
    assert!(clones[0].lookup(d0, b"moved").unwrap().is_none());

    println!("cow_chunks_for_3_clone_edits={}", used() - n_chunks_before);

    // Destroy one clone: the others and the base keep working.
    drop(clones.remove(0));
    assert!(clones[0].lookup(d0, b"f1").unwrap().is_some());
    assert!(base.lookup(d0, b"f2").unwrap().is_some());

    // Change rates on a fresh clone: chunk allocations scale with changes,
    // never with the image size.
    for pct in [0usize, 1, 10, 100] {
        let mut c = Ns::new(Src).unwrap();
        assert_eq!(c.image_read(ptr, len).unwrap(), len);
        let start = used();
        let n = ndirs * nfiles * pct / 100;
        let mut done = 0;
        'outer: for &d in &dirs {
            for i in 0..nfiles {
                if done >= n {
                    break 'outer;
                }
                let name = format!("f{i}");
                let f = c.lookup(d, name.as_bytes()).unwrap().unwrap();
                c.set_size(f, 12345).unwrap();
                c.set_mode(f, 0o600).unwrap();
                done += 1;
            }
        }
        println!("change_pct={pct} touched={done} cow_chunks={}", used() - start);
        drop(c);
    }

    // No clone is alive now; the image must be byte-identical (COW never
    // writes into it).
    drop(clones);
    assert_eq!(digest(img), image_before);
}
