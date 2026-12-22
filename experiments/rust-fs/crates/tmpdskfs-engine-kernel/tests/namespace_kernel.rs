//! Pool/chunk-backed namespace matches the Vec namespace and fails
//! explicitly when chunk storage runs out.

use core::mem::MaybeUninit;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicUsize, Ordering};

use tmpdskfs_engine::name_arena::ByteStorage;
use tmpdskfs_engine::namespace::{Ino, Kind, Namespace, NamespaceOver, NodeStore, TableStore, ROOT};
use tmpdskfs_engine::pool::Slot;
use tmpdskfs_engine::Error;
use tmpdskfs_engine_kernel::chunked::{ChunkSource, CHUNK_BYTES};
use tmpdskfs_engine_kernel::KernelNamespace;

const U64S: usize = CHUNK_BYTES / 8;

/// One chunked byte arena shared by the node pool, table store and name arena
/// through a single bump counter. `free` is a no-op: every chunk is handed out
/// exactly once and the arena lives for the whole test process.
macro_rules! arena_source {
    ($name:ident, $chunks:expr, $used:ident, $arena:ident) => {
        static $used: AtomicUsize = AtomicUsize::new(0);
        static mut $arena: [MaybeUninit<u64>; $chunks * U64S] =
            [const { MaybeUninit::uninit() }; $chunks * U64S];

        #[derive(Clone)]
        struct $name;

        impl $name {
            fn take() -> Option<NonNull<u8>> {
                let i = $used.fetch_add(1, Ordering::Relaxed);
                if i >= $chunks {
                    return None;
                }
                let base = unsafe { core::ptr::addr_of_mut!($arena[0]) } as *mut u8;
                // Safety: each index is handed out once, single-threaded test.
                NonNull::new(unsafe { base.add(i * CHUNK_BYTES) })
            }
        }

        impl ChunkSource for $name {
            fn chunk(&mut self, bytes: usize) -> Option<NonNull<u8>> {
                assert_eq!(bytes, CHUNK_BYTES);
                Self::take()
            }
        }

        impl tmpdskfs_engine::pool::ChunkSource<tmpdskfs_engine::Node> for $name {
            fn chunk(&mut self) -> Option<&'static mut [Slot<tmpdskfs_engine::Node>]> {
                const SLOTS: usize = CHUNK_BYTES / core::mem::size_of::<Slot<tmpdskfs_engine::Node>>();
                let p = Self::take()?;
                // Safety: the chunk is unique, writable and 8-byte aligned;
                // Slot<Node> is written before it is read (see pool::Slot).
                Some(unsafe {
                    core::slice::from_raw_parts_mut(p.as_ptr().cast::<Slot<tmpdskfs_engine::Node>>(), SLOTS)
                })
            }
        }
    };
}

arena_source!(Big, 48, BIG_USED, BIG_ARENA);
arena_source!(Tiny, 3, TINY_USED, TINY_ARENA);

type BigNs = KernelNamespace<Big, 24, 0, 24, 0, 24, 0>;
type TinyNs = KernelNamespace<Tiny, 2, 0, 2, 0, 2, 0>;

/// Sorted `(name, kind)` view: inode numbers are opaque and differ between
/// stores (the pool encodes chunk and slot), so compare structure instead.
fn entries<N: NodeStore, T: TableStore, S: ByteStorage>(
    ns: &NamespaceOver<N, T, S>,
    dir: Ino,
) -> Vec<(Vec<u8>, Kind)> {
    let mut v = Vec::new();
    ns.readdir_ranges(dir, |_slot, ino, _kind, c| {
        let stored = c.stored();
        let mut buf = [0u8; 255];
        let name = if let Some(s) = ns.stored_view(&stored) {
            s.to_vec()
        } else if let Some(r) = stored.arena_range() {
            assert!(ns.name(r, &mut buf[..r.len as usize]));
            buf[..r.len as usize].to_vec()
        } else {
            Vec::new()
        };
        v.push((name, ns.stat(ino).unwrap().kind));
        true
    })
    .unwrap();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

#[test]
fn kernel_namespace_matches_vec_namespace() {
    let mut k = BigNs::new(Big).unwrap();
    let mut v = Namespace::new().unwrap();

    // Dense single directory: forces repeated table doubling and splitting.
    for i in 0..400 {
        let name = format!("f{i}");
        k.create(ROOT, name.as_bytes(), Kind::File).unwrap();
        v.create(ROOT, name.as_bytes(), Kind::File).unwrap();
    }
    assert_eq!(entries(&*k, ROOT), entries(&v, ROOT));

    // Free half, then reuse the slots.
    for i in (0..400).step_by(2) {
        let name = format!("f{i}");
        k.unlink(ROOT, name.as_bytes()).unwrap();
        v.unlink(ROOT, name.as_bytes()).unwrap();
    }
    for i in 400..600 {
        let name = format!("g{i}");
        k.create(ROOT, name.as_bytes(), Kind::File).unwrap();
        v.create(ROOT, name.as_bytes(), Kind::File).unwrap();
    }
    assert_eq!(entries(&*k, ROOT), entries(&v, ROOT));

    // Directories, nesting, rename and links.
    k.mkdir(ROOT, b"dir").unwrap();
    v.mkdir(ROOT, b"dir").unwrap();
    let kd = k.lookup(ROOT, b"dir").unwrap().unwrap();
    let vd = v.lookup(ROOT, b"dir").unwrap().unwrap();
    for i in 0..50 {
        let name = format!("n{i}");
        k.create(kd, name.as_bytes(), Kind::File).unwrap();
        v.create(vd, name.as_bytes(), Kind::File).unwrap();
    }
    assert_eq!(entries(&*k, kd), entries(&v, vd));
    k.rename(kd, b"n0", ROOT, b"moved").unwrap();
    v.rename(vd, b"n0", ROOT, b"moved").unwrap();
    assert_eq!(entries(&*k, ROOT), entries(&v, ROOT));

    let kf = k.lookup(ROOT, b"moved").unwrap().unwrap();
    let vf = v.lookup(ROOT, b"moved").unwrap().unwrap();
    k.link(kf, ROOT, b"hard").unwrap();
    v.link(vf, ROOT, b"hard").unwrap();
    assert_eq!(k.lookup(ROOT, b"hard"), k.lookup(ROOT, b"moved"));
    assert_eq!(v.lookup(ROOT, b"hard"), v.lookup(ROOT, b"moved"));

    // Open + unlink keeps the node until close.
    k.open(kf).unwrap();
    v.open(vf).unwrap();
    k.unlink(ROOT, b"moved").unwrap();
    v.unlink(ROOT, b"moved").unwrap();
    k.unlink(ROOT, b"hard").unwrap();
    v.unlink(ROOT, b"hard").unwrap();
    assert!(k.stat(kf).is_some());
    assert!(v.stat(vf).is_some());
    k.close(kf).unwrap();
    v.close(vf).unwrap();
    assert!(k.stat(kf).is_none());
    assert!(v.stat(vf).is_none());

    // VFS inode lifecycle: each inode instantiation opens the node and
    // records the data handle in aux; eviction closes it but a linked file
    // keeps its data, so a later lookup reattaches to the same handle.
    let a = k.create(ROOT, b"life", Kind::File).unwrap();
    k.open(a).unwrap();
    k.set_aux(a, 42).unwrap();
    k.close(a).unwrap(); // icache eviction while still linked
    assert_eq!(k.stat(a).unwrap().nlink, 1);
    k.open(a).unwrap(); // re-iget
    assert_eq!(k.aux(a).unwrap(), 42);
    k.unlink(ROOT, b"life").unwrap();
    assert!(k.stat(a).is_some(), "open-unlinked node stays observable");
    k.close(a).unwrap();
    assert!(k.stat(a).is_none(), "last close frees it");

    let s = k.stats();
    assert!(s.lookups > 0 && s.probes > 0, "{s:?}");
    assert!(s.rehashes > 0 && s.inserts > 0 && s.node_allocs > 0, "{s:?}");
}

#[test]
fn exhaustion_is_explicit_and_preserves_entries() {
    let mut k = TinyNs::new(Tiny).unwrap();
    let mut made: Vec<(String, u64)> = Vec::new();
    let mut failed = false;

    for i in 0..10_000 {
        let name = format!("n{i}");
        match k.create(ROOT, name.as_bytes(), Kind::File) {
            Ok(ino) => made.push((name, ino)),
            Err(e) => {
                assert_eq!(e, Error::NoMem);
                failed = true;
                break;
            }
        }
    }
    assert!(failed, "tiny arena must run out");
    for (name, ino) in &made {
        assert_eq!(
            k.lookup(ROOT, name.as_bytes()).unwrap(),
            Some(*ino),
            "lookup {name} after {n} creates",
            n = made.len()
        );
    }
    let mut count = 0;
    k.readdir_ranges(ROOT, |_, _, _, _| {
        count += 1;
        true
    })
    .unwrap();
    assert_eq!(count, made.len());
}
