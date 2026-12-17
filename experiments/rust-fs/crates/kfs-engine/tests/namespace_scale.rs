//! Scaling of the namespace engine: per-file cost and probe counts with the
//! directory count fixed versus the files-per-directory fixed.
//!
//! Ignored by default (it is a measurement, not a gate):
//! `cargo test -p kfs-engine --release --test namespace_scale -- --ignored --nocapture`

use std::time::Instant;

use kfs_engine::namespace::{Kind, Namespace, ROOT};

fn run(n: usize, dirs: usize) {
    let mut ns = Namespace::new().unwrap();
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

    let lookups = s.lookups - base.lookups;
    let probes = s.probes - base.probes;
    let rehashes = s.rehashes - base.rehashes;
    let us = dt.as_secs_f64() * 1e6 / n as f64;
    println!(
        "n={n:>7} dirs={dirs:>5} files/dir={:>5} create_ms={:>8.2} us/file={us:>7.3} \
         lookup/file={:>5.2} probe/file={:>5.2} rehash/file={:>7.4} slots/file={:>5.2}",
        n / dirs.max(1),
        dt.as_secs_f64() * 1e3,
        lookups as f64 / n as f64,
        probes as f64 / n as f64,
        rehashes as f64 / n as f64,
        s.slots as f64 / n as f64,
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
