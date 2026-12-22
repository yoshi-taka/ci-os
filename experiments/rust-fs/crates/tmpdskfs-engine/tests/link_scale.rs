//! Hardlink scale: cost of link/stat/unlink as a directory grows.
//!
//! `cargo test -p tmpdskfs-engine --release --test link_scale -- --ignored --nocapture`

use std::time::Instant;

use tmpdskfs_engine::namespace::{Kind, Namespace, ROOT};

fn bench(label: &str, n: usize, f: impl FnOnce()) {
    let t = Instant::now();
    f();
    let ns = t.elapsed().as_nanos() as f64 / n as f64;
    println!("{label:<10} n={n:>8} ns/op={ns:>9.1}");
}

fn run(n: usize) {
    let mut ns = Namespace::new().unwrap();
    let a = ns.mkdir(ROOT, b"a").unwrap();
    let b = ns.mkdir(ROOT, b"b").unwrap();
    let mut inos = Vec::with_capacity(n);

    bench("create", n, || {
        for i in 0..n {
            inos.push(
                ns.create(a, format!("f{i:08}").as_bytes(), Kind::File)
                    .unwrap(),
            );
        }
    });
    let s0 = ns.stats();
    bench("link", n, || {
        for (i, &ino) in inos.iter().enumerate() {
            ns.link(ino, b, format!("l{i:08}").as_bytes()).unwrap();
        }
    });
    let s1 = ns.stats();
    println!(
        "link-decomp n={n} probes/op={:.2} max_probe={} rehashes={} moves={} slots/entry={:.2}",
        (s1.probes - s0.probes) as f64 / n as f64,
        s1.probes_max,
        s1.rehashes - s0.rehashes,
        s1.rehash_moves - s0.rehash_moves,
        s1.slots as f64 / s1.entries.max(1) as f64
    );
    bench("stat", n, || {
        for i in 0..n {
            assert_eq!(ns.stat(inos[i]).unwrap().nlink, 2);
        }
    });
    bench("unlink", n, || {
        for i in 0..n {
            ns.unlink(b, format!("l{i:08}").as_bytes()).unwrap();
        }
    });

    // One inode linked repeatedly into one directory: table growth and
    // nlink increments on a hot node, without per-link name-arena growth of
    // distinct inodes.
    let one = inos[0];
    let c = ns.mkdir(ROOT, b"c").unwrap();
    bench("relink", n, || {
        for i in 0..n {
            ns.link(one, c, format!("r{i:08}").as_bytes()).unwrap();
        }
    });
    assert_eq!(ns.stat(one).unwrap().nlink as usize, n + 1);
}

#[test]
#[ignore]
fn link_scale() {
    for n in [1_000, 10_000, 100_000, 1_000_000] {
        run(n);
    }
}
