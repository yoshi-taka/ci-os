//! Locality check: the chunk-backed namespace keeps all directory tables in
//! one contiguous arena, unlike the Vec store's per-directory allocations.
//!
//! Ignored by default:
//! `cargo test -p kfs-engine-kernel --release --test namespace_scale_kernel -- --ignored --nocapture`

use core::ptr::NonNull;
use std::time::Instant;

use kfs_engine::namespace::{Kind, ROOT};
use kfs_engine::pool::Slot;
use kfs_engine_kernel::chunked::{ChunkSource, CHUNK_BYTES};
use kfs_engine_kernel::KernelNamespace;

/// Chunks are leaked: the test process is the lifetime, and each store owns
/// its own source clone, so no two stores ever share a chunk.
#[derive(Clone)]
struct LeakSource;

impl ChunkSource for LeakSource {
    fn chunk(&mut self, bytes: usize) -> Option<NonNull<u8>> {
        assert_eq!(bytes, CHUNK_BYTES);
        let b: &'static mut [u64] = Box::leak(Box::new([0u64; CHUNK_BYTES / 8]));
        NonNull::new(b.as_mut_ptr().cast())
    }
}

impl kfs_engine::pool::ChunkSource<kfs_engine::Node> for LeakSource {
    fn chunk(&mut self) -> Option<&'static mut [Slot<kfs_engine::Node>]> {
        let b: &'static mut [u64] = Box::leak(Box::new([0u64; CHUNK_BYTES / 8]));
        let p = NonNull::new(b.as_mut_ptr().cast::<Slot<kfs_engine::Node>>())?;
        let slots = CHUNK_BYTES / core::mem::size_of::<Slot<kfs_engine::Node>>();
        Some(unsafe { core::slice::from_raw_parts_mut(p.as_ptr(), slots) })
    }
}

// Sized for 1M files with 10k directories (a few MB of chunk pointers).
type Ns = KernelNamespace<LeakSource, 32768, 16384, 8192>;

fn run(n: usize, dirs: usize) {
    let mut ns = Ns::new(LeakSource).unwrap();
    let mut d = Vec::with_capacity(dirs);
    for i in 0..dirs {
        let name = format!("d{i:05}");
        d.push(ns.mkdir(ROOT, name.as_bytes()).unwrap());
    }
    let base = ns.stats();

    let t = Instant::now();
    for i in 0..n {
        let name = format!("f{i:09}");
        ns.create(d[i % dirs], name.as_bytes(), Kind::File).unwrap();
    }
    let dt = t.elapsed();
    let s = ns.stats();

    // The measurement is only meaningful if every entry is really there.
    let mut total = 0;
    for &dir in &d {
        let mut c = 0;
        ns.readdir_ranges(dir, |_, _, _, _| {
            c += 1;
            true
        })
        .unwrap();
        assert_eq!(c, n / dirs, "entries in a directory");
        total += c;
    }
    assert_eq!(total, n);
    let mut slot = 0;
    while slot < n {
        let name = format!("f{slot:09}");
        assert!(
            ns.lookup(d[slot % dirs], name.as_bytes()).unwrap().is_some(),
            "lookup {name}"
        );
        slot += n / 1000;
    }

    println!(
        "kernel n={n:>7} dirs={dirs:>5} files/dir={:>5} create_ms={:>8.2} us/file={:>7.3} \
         lookup/file={:>5.2} probe/file={:>5.2} rehash/file={:>7.4} slots/file={:>5.2}",
        n / dirs.max(1),
        dt.as_secs_f64() * 1e3,
        dt.as_secs_f64() * 1e6 / n as f64,
        (s.lookups - base.lookups) as f64 / n as f64,
        (s.probes - base.probes) as f64 / n as f64,
        (s.rehashes - base.rehashes) as f64 / n as f64,
        s.slots as f64 / n as f64,
    );
}

#[test]
#[ignore]
fn scale() {
    let list = std::env::var("N_LIST").unwrap_or_else(|_| "100000".into());
    let dirs = std::env::var("DIRS_LIST").unwrap_or_else(|_| "100 10000".into());
    for n in list.split_whitespace().map(|s| s.parse().unwrap()) {
        for d in dirs.split_whitespace().map(|s| s.parse().unwrap()) {
            run(n, d);
        }
    }
}

