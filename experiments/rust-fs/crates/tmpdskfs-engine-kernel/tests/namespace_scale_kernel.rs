//! Kernel-backed namespace per operation: the same phases as the Vec scale
//! test, plus buddy-arena amplification.
//!
//! Ignored by default:
//! `RUST_MIN_STACK=33554432 cargo test -p tmpdskfs-engine-kernel --release \
//!  --test namespace_scale_kernel -- --ignored --nocapture`

use core::ptr::NonNull;
use std::time::{Duration, Instant};

use tmpdskfs_engine::namespace::{Ino, Kind, Stats, ROOT};
use tmpdskfs_engine::pool::Slot;
use tmpdskfs_engine_kernel::chunked::{ChunkSource, CHUNK_BYTES};
use tmpdskfs_engine_kernel::KernelNamespace;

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

impl tmpdskfs_engine::pool::ChunkSource<tmpdskfs_engine::Node> for LeakSource {
    fn chunk(&mut self) -> Option<&'static mut [Slot<tmpdskfs_engine::Node>]> {
        let b: &'static mut [u64] = Box::leak(Box::new([0u64; CHUNK_BYTES / 8]));
        let p = NonNull::new(b.as_mut_ptr().cast::<Slot<tmpdskfs_engine::Node>>())?;
        let slots = CHUNK_BYTES / core::mem::size_of::<Slot<tmpdskfs_engine::Node>>();
        Some(unsafe { core::slice::from_raw_parts_mut(p.as_ptr(), slots) })
    }
}

// Small inline directories plus index chunks: capacity grows on demand
// (8 + 128 * 512 chunks per store) without a large value on the stack.
type Ns = KernelNamespace<LeakSource, 8, 128, 8, 128, 8, 128>;

fn delta(before: Stats, after: Stats) -> Stats {
    Stats {
        lookups: after.lookups - before.lookups,
        probes: after.probes - before.probes,
        inserts: after.inserts - before.inserts,
        rehashes: after.rehashes - before.rehashes,
        node_allocs: after.node_allocs - before.node_allocs,
        removes: after.removes - before.removes,
        rehash_moves: after.rehash_moves - before.rehash_moves,
        probes_max: after.probes_max.max(before.probes_max),
        slots: after.slots,
        entries: after.entries,
    }
}

fn measure(ns: &mut Ns, f: impl FnOnce(&mut Ns)) -> (Duration, Stats) {
    let before = ns.stats();
    let t = Instant::now();
    f(ns);
    let dt = t.elapsed();
    (dt, delta(before, ns.stats()))
}

fn report(label: &str, ops: usize, dt: Duration, d: Stats, arena: (usize, usize)) {
    let used = arena.0.saturating_sub(arena.1);
    println!(
        "{label:<10} ops={ops:>8} ms={:>9.2} us/op={:>7.3} probes/op={:>6.2} \
         max_probe={:>3} rehash={:>6} moves/op={:>7.2} slots/entry={:>5.2} \
         arena/live={:>5.2}",
        dt.as_secs_f64() * 1e3,
        dt.as_secs_f64() * 1e6 / ops.max(1) as f64,
        d.probes as f64 / ops.max(1) as f64,
        d.probes_max,
        d.rehashes,
        d.rehash_moves as f64 / ops.max(1) as f64,
        d.slots as f64 / d.entries.max(1) as f64,
        arena.0 as f64 / used.max(1) as f64,
    );
}

fn name(i: usize) -> Vec<u8> {
    format!("f{i:09}").into_bytes()
}

fn run(n: usize, dirs: usize) {
    let mut ns = Ns::new(LeakSource).unwrap();
    let mut d: Vec<Ino> = Vec::with_capacity(dirs);
    for i in 0..dirs {
        d.push(ns.mkdir(ROOT, format!("d{i:05}").as_bytes()).unwrap());
    }

    let (dt, s) = measure(&mut ns, |ns| {
        for i in 0..n {
            ns.create(d[i % dirs], &name(i), Kind::File).unwrap();
        }
    });
    report("create", n, dt, s, ns.tables().arena());

    // Every entry must really be there before reading the numbers.
    for (k, &dir) in d.iter().enumerate() {
        let mut c = 0;
        ns.readdir_ranges(dir, |_, _, _, _| {
            c += 1;
            true
        })
        .unwrap();
        assert_eq!(c, n / dirs, "entries in dir {k}");
    }

    let (dt, s) = measure(&mut ns, |ns| {
        for i in 0..n {
            assert!(ns.lookup(d[i % dirs], &name(i)).unwrap().is_some());
        }
    });
    report("lookup", n, dt, s, ns.tables().arena());

    let half = n / 2;
    let (dt, s) = measure(&mut ns, |ns| {
        for i in (0..n).step_by(2) {
            let new = format!("r{i:09}").into_bytes();
            ns.rename(d[i % dirs], &name(i), d[i % dirs], &new)
                .unwrap();
        }
    });
    report("rename", half, dt, s, ns.tables().arena());

    let (dt, s) = measure(&mut ns, |ns| {
        for i in 0..n {
            let dir = d[i % dirs];
            let nm = if i % 2 == 0 {
                format!("r{i:09}").into_bytes()
            } else {
                name(i)
            };
            ns.unlink(dir, &nm).unwrap();
        }
    });
    report("unlink", n, dt, s, ns.tables().arena());

    let rounds = n;
    let (dt, s) = measure(&mut ns, |ns| {
        for i in 0..rounds {
            let dir = d[i % dirs];
            let nm = format!("c{:09}", i % 64).into_bytes();
            let _ = ns.create(dir, &nm, Kind::File);
            let _ = ns.unlink(dir, &nm);
        }
    });
    report("churn", rounds, dt, s, ns.tables().arena());

    let st = ns.stats();
    let (total, free) = ns.tables().arena();
    println!(
        "final      dirs={dirs:>6} nodes={:>9} entries={:>9} slots={:>9} arena={total:>9} free={free:>9}",
        st.node_allocs, st.entries, st.slots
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

/// The product's chunk budget (vfs_probe_rust.rs NS_* consts): one directory
/// must still reach 1M entries after the arena has already grown to a smaller
/// workload's high-water mark (the real probe reuses one mount).
#[test]
#[ignore]
fn product_table_capacity() {
    type ProdNs = KernelNamespace<LeakSource, 2, 48, 2, 64, 2, 32>;

    let mut ns = ProdNs::new(LeakSource).unwrap();
    for round in [100_000u32, 1_000_000] {
        let d = ns.mkdir(ROOT, b"d").unwrap();
        for i in 0..round {
            ns.create(d, format!("f{i:07}").as_bytes(), Kind::File)
                .unwrap();
        }
        for i in 0..round {
            ns.unlink(d, format!("f{i:07}").as_bytes()).unwrap();
        }
        ns.rmdir(ROOT, b"d").unwrap();
        let (arena, free) = ns.tables().arena();
        println!("round={round} table_arena_slots={arena} free={free}");
    }
}
