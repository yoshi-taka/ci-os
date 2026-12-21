//! Scaling of the namespace engine per operation: create, lookup, rename,
//! unlink and churn, with the directory count fixed or the density fixed.
//!
//! Ignored by default (it is a measurement, not a gate):
//! `cargo test -p tmpdskfs-engine --release --test namespace_scale -- --ignored --nocapture`
//! `N_LIST` and `DIRS_LIST` select sizes.

use std::time::{Duration, Instant};

use tmpdskfs_engine::namespace::{Ino, Kind, Namespace, Stats, ROOT};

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

fn measure(ns: &mut Namespace, f: impl FnOnce(&mut Namespace)) -> (Duration, Stats) {
    let before = ns.stats();
    let t = Instant::now();
    f(ns);
    let dt = t.elapsed();
    (dt, delta(before, ns.stats()))
}

fn report(label: &str, ops: usize, dt: Duration, d: Stats) {
    let us = dt.as_secs_f64() * 1e6 / ops.max(1) as f64;
    println!(
        "{label:<10} ops={ops:>8} ms={:>9.2} us/op={us:>7.3} probes/op={:>6.2} \
         max_probe={:>3} rehash={:>6} moves/op={:>7.2} slots/entry={:>5.2}",
        dt.as_secs_f64() * 1e3,
        d.probes as f64 / ops.max(1) as f64,
        d.probes_max,
        d.rehashes,
        d.rehash_moves as f64 / ops.max(1) as f64,
        d.slots as f64 / d.entries.max(1) as f64,
    );
}

fn name(i: usize) -> Vec<u8> {
    format!("f{i:09}").into_bytes()
}

fn run(n: usize, dirs: usize) {
    let mut ns = Namespace::new().unwrap();
    let mut d: Vec<Ino> = Vec::with_capacity(dirs);
    for i in 0..dirs {
        d.push(ns.mkdir(ROOT, format!("d{i:05}").as_bytes()).unwrap());
    }

    let (dt, s) = measure(&mut ns, |ns| {
        for i in 0..n {
            ns.create(d[i % dirs], &name(i), Kind::File).unwrap();
        }
    });
    report("create", n, dt, s);

    let (dt, s) = measure(&mut ns, |ns| {
        for i in 0..n {
            assert!(ns.lookup(d[i % dirs], &name(i)).unwrap().is_some());
        }
    });
    report("lookup", n, dt, s);

    // Rename every other entry within its directory: remove + insert.
    let half = n / 2;
    let (dt, s) = measure(&mut ns, |ns| {
        for i in (0..n).step_by(2) {
            let new = format!("r{i:09}").into_bytes();
            ns.rename(d[i % dirs], &name(i), d[i % dirs], &new)
                .unwrap();
        }
    });
    report("rename", half, dt, s);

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
    report("unlink", n, dt, s);

    // Churn: create and delete the same name repeatedly, so tombstones and
    // slot reuse dominate; memory must stay bounded.
    let rounds = n;
    let (dt, s) = measure(&mut ns, |ns| {
        for i in 0..rounds {
            let dir = d[i % dirs];
            let nm = format!("c{:09}", i % 64).into_bytes();
            let _ = ns.create(dir, &nm, Kind::File);
            let _ = ns.unlink(dir, &nm);
        }
    });
    report("churn", rounds, dt, s);

    let st = ns.stats();
    println!(
        "final      dirs={dirs:>6} nodes={:>9} entries={:>9} slots={:>9}",
        st.node_allocs, st.entries, st.slots
    );
}

#[test]
#[ignore]
fn scale() {
    let list = std::env::var("N_LIST").unwrap_or_else(|_| "10000 100000".into());
    let dirs = std::env::var("DIRS_LIST").unwrap_or_default();
    for n in list.split_whitespace().map(|s| s.parse().unwrap()) {
        if dirs.is_empty() {
            run(n, 100); // directory count fixed
            run(n, n / 100); // files per directory fixed at 100
        } else {
            for d in dirs.split_whitespace().map(|s| s.parse().unwrap()) {
                run(n, d);
            }
        }
    }
}
