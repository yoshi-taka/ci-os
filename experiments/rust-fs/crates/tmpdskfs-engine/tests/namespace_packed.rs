//! Packed namespace layout: semantics, churn, reuse, fragmentation, memory.

use tmpdskfs_engine::namespace::{Kind, Namespace, PackedNamespace, PackedName, ROOT};
use tmpdskfs_engine::Error;

fn ns() -> PackedNamespace {
    PackedNamespace::new().unwrap()
}

fn names(n: &PackedNamespace, dir: u64) -> Vec<(Vec<u8>, u64, Kind)> {
    let mut v: Vec<_> = n
        .readdir(dir)
        .unwrap()
        .map(|(pn, ino, kind)| {
            let name = if let Some(s) = n.packed_name_slice(&pn) {
                s.to_vec()
            } else {
                let mut b = [0u8; 255];
                assert!(n.packed_name_copy(&pn, &mut b[..pn.len()]));
                b[..pn.len()].to_vec()
            };
            (name, ino, kind)
        })
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

fn make_long(n: usize) -> Vec<u8> {
    (0..n).map(|i| b'a' + (i % 26) as u8).collect()
}

#[test]
fn create_lookup_readdir_rename_unlink() {
    let mut n = ns();
    let short = b"0123456789";
    let long = make_long(77);
    let huge = make_long(255);
    let a = n.create(ROOT, short, Kind::File).unwrap();
    let b = n.create(ROOT, &long, Kind::File).unwrap();
    let c = n.create(ROOT, &huge, Kind::Symlink).unwrap();
    assert_eq!(n.lookup(ROOT, short).unwrap(), Some(a));
    assert_eq!(n.lookup(ROOT, &long).unwrap(), Some(b));
    assert_eq!(n.lookup(ROOT, &huge).unwrap(), Some(c));
    assert_eq!(n.lookup(ROOT, b"missing").unwrap(), None);
    let got = names(&n, ROOT);
    assert_eq!(got.len(), 3);
    assert_eq!(got[0].0, short.to_vec());
    assert_eq!(got[1].0, long.clone());
    assert_eq!(got[2].0, huge.clone());
    assert_eq!(got[2].2, Kind::Symlink);

    n.rename(ROOT, &long, ROOT, b"short").unwrap();
    assert_eq!(n.lookup(ROOT, &long).unwrap(), None);
    assert_eq!(n.lookup(ROOT, b"short").unwrap(), Some(b));
    n.rename(ROOT, b"short", ROOT, &long).unwrap();
    assert_eq!(n.lookup(ROOT, &long).unwrap(), Some(b));
    assert_eq!(n.lookup(ROOT, b"short").unwrap(), None);

    n.unlink(ROOT, short).unwrap();
    n.unlink(ROOT, &long).unwrap();
    n.unlink(ROOT, &huge).unwrap();
    assert_eq!(n.readdir(ROOT).unwrap().count(), 0);
    assert!(n.create(ROOT, short, Kind::File).is_ok());
}

#[test]
fn dirs_links_open_unlink_and_rmdir() {
    let mut n = ns();
    let d = n.mkdir(ROOT, b"dir").unwrap();
    let f = n.create(d, b"file", Kind::File).unwrap();
    assert_eq!(n.stat(ROOT).unwrap().nlink, 3);
    assert_eq!(n.stat(d).unwrap().nlink, 2);
    assert_eq!(n.unlink(ROOT, b"dir"), Err(Error::IsDir));
    assert_eq!(n.rmdir(ROOT, b"dir"), Err(Error::NotEmpty));
    assert_eq!(n.rmdir(d, b"file"), Err(Error::NotDir));
    n.link(f, ROOT, b"hard").unwrap();
    assert_eq!(n.stat(f).unwrap().nlink, 2);
    assert_eq!(n.lookup(ROOT, b"hard").unwrap(), Some(f));
    n.open(f).unwrap();
    n.unlink(ROOT, b"hard").unwrap();
    n.unlink(d, b"file").unwrap();
    assert_eq!(n.stat(f).unwrap().nlink, 0);
    assert_eq!(n.lookup(d, b"file").unwrap(), None);
    n.close(f).unwrap();
    assert_eq!(n.stat(f), None);
    assert_eq!(n.link(f, ROOT, b"stale"), Err(Error::NotFound));
    n.rmdir(ROOT, b"dir").unwrap();
    assert_eq!(n.stat(ROOT).unwrap().nlink, 2);
    assert_eq!(n.create(d, b"x", Kind::File), Err(Error::NotFound));
}

#[test]
fn rename_over_target_and_same_dir_rehash() {
    let mut n = ns();
    for i in 0..20 {
        n.create(ROOT, format!("f{i}").as_bytes(), Kind::File)
            .unwrap();
    }
    let old = n.lookup(ROOT, b"f0").unwrap().unwrap();
    let target = n.lookup(ROOT, b"f1").unwrap().unwrap();
    // Force a table growth on the rename path as well.
    n.rename(ROOT, b"f0", ROOT, b"renamed").unwrap();
    assert_eq!(n.lookup(ROOT, b"renamed").unwrap(), Some(old));
    n.rename(ROOT, b"f2", ROOT, b"f3").unwrap();
    assert_eq!(n.lookup(ROOT, b"f2").unwrap(), None);
    assert_eq!(n.stat(n.lookup(ROOT, b"f3").unwrap().unwrap()).is_some(), true);
    assert_eq!(n.stat(target).is_some(), true);
    assert_eq!(n.readdir(ROOT).unwrap().count(), 19);

    let d1 = n.mkdir(ROOT, b"d1").unwrap();
    let d2 = n.mkdir(ROOT, b"d2").unwrap();
    n.rename(ROOT, b"d1", ROOT, b"d2").unwrap();
    assert_eq!(n.lookup(ROOT, b"d2").unwrap(), Some(d1));
    assert_eq!(n.stat(d2), None);
    n.create(d1, b"child", Kind::File).unwrap();
    let d3 = n.mkdir(ROOT, b"d3").unwrap();
    assert_eq!(n.rename(ROOT, b"d3", ROOT, b"d2"), Err(Error::NotEmpty));
    assert_eq!(n.rename(ROOT, b"d2", d1, b"cycle"), Err(Error::Invalid));
    assert_eq!(n.rename(ROOT, b"d3", ROOT, b"d2"), Err(Error::NotEmpty));
    n.unlink(d1, b"child").unwrap();
    n.rename(ROOT, b"d3", ROOT, b"d2").unwrap();
    assert_eq!(n.lookup(ROOT, b"d2").unwrap(), Some(d3));
}

#[test]
fn readdir_visit_resumes_from_slot() {
    let mut n = ns();
    let count = if cfg!(miri) { 20 } else { 150 };
    for i in 0..count {
        n.create(ROOT, format!("entry-{i:03}").as_bytes(), Kind::File)
            .unwrap();
    }
    let mut all = Vec::new();
    n.readdir_visit(ROOT, 0, |slot, ino, kind, pn| {
        all.push((slot, ino, kind, pn.len()));
        true
    })
    .unwrap();
    assert_eq!(all.len(), count);
    let mut resumed = Vec::new();
    let mut start = 0;
    loop {
        let before = resumed.len();
        n.readdir_visit(ROOT, start, |slot, ino, kind, pn| {
            resumed.push((slot, ino, kind, pn.len()));
            start = slot + 1;
            resumed.len() - before < 11
        })
        .unwrap();
        if resumed.len() == before || resumed.len() == all.len() {
            break;
        }
    }
    assert_eq!(resumed, all);
}

#[test]
fn churn_reuses_records_and_slots_and_bounds_memory() {
    let mut n = ns();
    let d = n.mkdir(ROOT, b"work").unwrap();
    // Warm up every size class used by the name set.
    let n_names = if cfg!(miri) { 12 } else { 300 };
    let rounds = if cfg!(miri) { 2 } else { 40 };
    let mut names = Vec::new();
    for i in 0..n_names {
        let len = 1 + (i * 37) % 200;
        let mut name = format!("{i:03}").into_bytes();
        while name.len() < len {
            name.push(b'x');
        }
        names.push(name);
    }
    for name in &names {
        n.create(d, name, Kind::File).unwrap();
    }
    let arena_after_warm = n.record_memory().1;
    for name in &names {
        n.unlink(d, name).unwrap();
    }
    let (_, _, frees) = n.record_stats();
    assert_eq!(frees as usize, names.len());
    let free_after_unlink = n.record_memory();
    assert!(free_after_unlink.2 > 0, "freed blocks must be tracked");
    for _round in 0..rounds {
        for name in &names {
            n.create(d, name, Kind::File).unwrap();
        }
        for name in &names {
            n.unlink(d, name).unwrap();
        }
    }
    let (allocs, reuses, frees) = n.record_stats();
    assert!(reuses > 0, "records must be reused");
    assert_eq!(frees as usize, names.len() * (rounds + 1));
    assert!(
        reuses >= names.len() as u64 * (rounds - 1).max(1) as u64,
        "churn must reuse existing records: allocs={allocs} reuses={reuses}"
    );
    let arena_now = n.record_memory().1;
    assert_eq!(
        arena_now, arena_after_warm,
        "reuse must not grow the arena"
    );
    assert_eq!(n.readdir(d).unwrap().count(), 0);
    let st = n.stats();
    assert_eq!(st.entries, 1); // the live directory itself
    // Slots are reused too: directory table slot capacity stays bounded.
    let slots = n.tables().slots();
    assert!(slots < 4096);
}

#[test]
fn single_byte_names_are_reused_too() {
    let mut n = ns();
    let d = n.mkdir(ROOT, b"d").unwrap();
    n.create(d, b"a", Kind::File).unwrap();
    n.unlink(d, b"a").unwrap();
    let before = n.record_memory().1;
    let cycles = if cfg!(miri) { 20 } else { 1000 };
    for _ in 0..cycles {
        n.create(d, b"a", Kind::File).unwrap();
        n.unlink(d, b"a").unwrap();
    }
    assert_eq!(n.record_memory().1, before);
    let (allocs, reuses, _) = n.record_stats();
    assert!(reuses > cycles - 5, "short records must be reusable (allocs={allocs})");
}

#[test]
fn mixed_churn_fragmentation_is_measured_without_unbounded_growth() {
    // Long-lived entries pin every other free block; new records must still
    // find space in existing classes instead of growing without bound for a
    // repeated fixed-size mix.
    let mut n = ns();
    let d = n.mkdir(ROOT, b"mix").unwrap();
    let n_entries = if cfg!(miri) { 16 } else { 200 };
    let n_rounds = if cfg!(miri) { 2 } else { 30 };
    let mut live = Vec::new();
    for i in 0..n_entries {
        let name = format!("long-lived-entry-{i:04}").into_bytes();
        n.create(d, &name, Kind::File).unwrap();
        live.push(name);
    }
    let mut short = Vec::new();
    for i in 0..n_entries {
        let name = format!("s{i}").into_bytes();
        short.push(name);
    }
    for name in &short {
        n.create(d, name, Kind::File).unwrap();
    }
    let _warm = n.record_memory().1;
    for _ in 0..n_rounds {
        for name in &short {
            n.unlink(d, name).unwrap();
        }
        for name in &short {
            n.create(d, name, Kind::File).unwrap();
        }
    }
    let (live_bytes, arena, blocks, free_bytes) = n.record_memory();
    assert_eq!(blocks, 0, "all freed blocks were reused by the final round");
    assert_eq!(free_bytes, 0);
    assert!(arena < 200_000, "arena grew unexpectedly: {arena}");
    assert!(live_bytes <= arena as u64);
    // Fixed 8-byte classes bound slack per record; no split remainders.
    assert!(
        arena - (live_bytes as usize) < 20_000,
        "fragmentation too high: arena={arena} live={live_bytes} blocks={blocks} free={free_bytes}"
    );
    // After dropping the short set, every freed block is reusable.
    for name in &short {
        n.unlink(d, name).unwrap();
    }
    let (live_bytes, arena, blocks, free_bytes) = n.record_memory();
    assert!(blocks >= short.len());
    assert!(free_bytes >= blocks * 8);
    assert!((arena as u64) - live_bytes == free_bytes as u64);
    // Long-lived entries are still reachable after churn.
    for name in &live {
        assert!(n.lookup(d, name).unwrap().is_some());
    }
    for name in &short {
        assert!(n.lookup(d, name).unwrap().is_none());
    }
}

#[test]
fn packed_matches_fixed_on_common_operations() {
    let mut fixed = Namespace::new().unwrap();
    let mut packed = ns();
    let ops: Vec<(&str, &[u8], Option<&[u8]>)> = vec![
        ("create", b"alpha", None),
        ("create", b"a-very-long-file-name-for-coverage-0123456789", None),
        ("mkdir", b"sub", None),
        ("create", b"x", None),
        ("create", b"x", None),
        ("rename", b"x", Some(b"yy")),
        ("rename", b"alpha", Some(b"beta")),
        ("rename", b"beta", Some(b"x")),
        ("unlink", b"x", None),
        ("unlink", b"x", None),
        ("rename", b"missing", Some(b"z")),
    ];
    for (op, name, arg) in ops {
        let a = match op {
            "create" => fixed.create(ROOT, name, Kind::File).map(|_| ()),
            "mkdir" => fixed.mkdir(ROOT, name).map(|_| ()),
            "unlink" => fixed.unlink(ROOT, name),
            "rename" => fixed.rename(ROOT, name, ROOT, arg.unwrap()),
            _ => unreachable!(),
        };
        let b = match op {
            "create" => packed.create(ROOT, name, Kind::File).map(|_| ()),
            "mkdir" => packed.mkdir(ROOT, name).map(|_| ()),
            "unlink" => packed.unlink(ROOT, name),
            "rename" => packed.rename(ROOT, name, ROOT, arg.unwrap()),
            _ => unreachable!(),
        };
        assert_eq!(a, b, "operation {op} {name:?}");
    }
    let kc = |k: Kind| match k {
        Kind::Dir => 0u8,
        Kind::File => 1,
        Kind::Symlink => 2,
    };
    let mut fa: Vec<(Vec<u8>, Kind)> = fixed
        .readdir(ROOT)
        .unwrap()
        .map(|(s, _)| {
            (
                fixed.stored_view(&s).unwrap().to_vec(),
                match fixed.lookup(ROOT, fixed.stored_view(&s).unwrap()).unwrap() {
                    Some(ino) => fixed.stat(ino).unwrap().kind,
                    None => Kind::File,
                },
            )
        })
        .collect();
    let mut pa: Vec<(Vec<u8>, Kind)> = packed
        .readdir(ROOT)
        .unwrap()
        .map(|(p, _, kind)| {
            let name = if let Some(s) = packed.packed_name_slice(&p) {
                s.to_vec()
            } else {
                let mut b = [0u8; 255];
                assert!(packed.packed_name_copy(&p, &mut b[..p.len()]));
                b[..p.len()].to_vec()
            };
            (name, kind)
        })
        .collect();
    fa.sort_by(|a, b| a.0.cmp(&b.0).then(kc(a.1).cmp(&kc(b.1))));
    pa.sort_by(|a, b| a.0.cmp(&b.0).then(kc(a.1).cmp(&kc(b.1))));
    assert_eq!(fa, pa);
}

#[test]
fn invalid_names_rejected() {
    let mut n = ns();
    for name in [&b""[..], b".", b"..", b"a\0b"] {
        assert_eq!(n.create(ROOT, name, Kind::File), Err(Error::Invalid));
    }
    assert_eq!(
        n.create(ROOT, &make_long(256), Kind::File),
        Err(Error::Invalid)
    );
    assert_eq!(n.create(ROOT, b"f", Kind::Dir), Err(Error::Invalid));
    let f = n.create(ROOT, b"f", Kind::File).unwrap();
    assert!(matches!(n.readdir(f), Err(Error::NotDir)));
    assert_eq!(n.lookup(999, b"f"), Err(Error::NotFound));
    assert_eq!(n.close(f), Err(Error::Invalid));
    assert_eq!(n.rmdir(ROOT, b"f"), Err(Error::NotDir));
}

#[test]
fn created_meta_and_aux_roundtrip() {
    let mut n = ns();
    let f = n.create(ROOT, b"file", Kind::File).unwrap();
    n.set_created_meta(f, 0o640, 0xffff_ffff, true).unwrap();
    assert_eq!(n.aux(f).unwrap(), 0xffff_ffff);
    assert_eq!(n.mode(f).unwrap(), 0o640);
    n.set_mode(f, 0o755).unwrap();
    assert_eq!(n.mode(f).unwrap(), 0o755);
    n.set_size(f, 12345).unwrap();
    assert_eq!(n.stat(f).unwrap().size, 12345);
    assert_eq!(n.set_aux(f, 1u64 << 32), Err(Error::Overflow));
    n.close(f).unwrap();
    n.unlink(ROOT, b"file").unwrap();
    assert_eq!(n.stat(f), None);
}

// Keep the name type exercised in a generic context.
fn _name_len(n: &PackedName) -> usize {
    n.len()
}
