//! Namespace semantics: links, rename-over, open-unlink lifetime, errors.

use kfs_engine::namespace::{Kind, Namespace, ROOT};
use kfs_engine::Error;

fn ns() -> Namespace {
    Namespace::new().unwrap()
}

#[test]
fn create_lookup_readdir() {
    let mut n = ns();
    let a = n.create(ROOT, b"a", Kind::File).unwrap();
    let b = n.create(ROOT, b"b", Kind::File).unwrap();
    assert_eq!(n.lookup(ROOT, b"a").unwrap(), Some(a));
    assert_eq!(n.lookup(ROOT, b"b").unwrap(), Some(b));
    assert_eq!(n.lookup(ROOT, b"c").unwrap(), None);
    let mut names: Vec<_> = n
        .readdir(ROOT)
        .unwrap()
        .map(|(s, _)| n.stored_view(&s).unwrap().to_vec())
        .collect();
    names.sort();
    assert_eq!(names, vec![b"a".to_vec(), b"b".to_vec()]);
    assert_eq!(n.create(ROOT, b"a", Kind::File), Err(Error::Exists));
}

#[test]
fn mkdir_updates_parent_nlink() {
    let mut n = ns();
    let d = n.mkdir(ROOT, b"d").unwrap();
    assert_eq!(n.stat(ROOT).unwrap().nlink, 3);
    assert_eq!(n.stat(d).unwrap().nlink, 2);
    n.rmdir(ROOT, b"d").unwrap();
    assert_eq!(n.stat(ROOT).unwrap().nlink, 2);
}

#[test]
fn unlink_and_hardlink() {
    let mut n = ns();
    let f = n.create(ROOT, b"f", Kind::File).unwrap();
    n.link(f, ROOT, b"g").unwrap();
    assert_eq!(n.stat(f).unwrap().nlink, 2);
    n.unlink(ROOT, b"f").unwrap();
    assert_eq!(n.stat(f).unwrap().nlink, 1);
    assert_eq!(n.lookup(ROOT, b"g").unwrap(), Some(f));
    n.unlink(ROOT, b"g").unwrap();
    assert_eq!(n.stat(f), None);
}

#[test]
fn open_unlink_close_lifetime() {
    let mut n = ns();
    let f = n.create(ROOT, b"f", Kind::File).unwrap();
    n.open(f).unwrap();
    n.unlink(ROOT, b"f").unwrap();
    // still alive while open, but nameless
    assert_eq!(n.stat(f).unwrap().nlink, 0);
    assert_eq!(n.lookup(ROOT, b"f").unwrap(), None);
    n.close(f).unwrap();
    assert_eq!(n.stat(f), None);
}

#[test]
fn rmdir_requires_empty() {
    let mut n = ns();
    let d = n.mkdir(ROOT, b"d").unwrap();
    n.create(d, b"f", Kind::File).unwrap();
    assert_eq!(n.rmdir(ROOT, b"d"), Err(Error::NotEmpty));
    assert_eq!(n.unlink(ROOT, b"d"), Err(Error::IsDir));
}

#[test]
fn rename_within_and_across_dirs() {
    let mut n = ns();
    let d = n.mkdir(ROOT, b"d").unwrap();
    let f = n.create(ROOT, b"f", Kind::File).unwrap();
    n.rename(ROOT, b"f", ROOT, b"g").unwrap();
    assert_eq!(n.lookup(ROOT, b"g").unwrap(), Some(f));
    assert_eq!(n.lookup(ROOT, b"f").unwrap(), None);
    n.rename(ROOT, b"g", d, b"h").unwrap();
    assert_eq!(n.lookup(d, b"h").unwrap(), Some(f));
    assert_eq!(n.stat(f).unwrap().parent, d);
}

#[test]
fn rename_over_target() {
    let mut n = ns();
    let a = n.create(ROOT, b"a", Kind::File).unwrap();
    let b = n.create(ROOT, b"b", Kind::File).unwrap();
    n.rename(ROOT, b"a", ROOT, b"b").unwrap();
    assert_eq!(n.lookup(ROOT, b"b").unwrap(), Some(a));
    assert_eq!(n.stat(b), None);
}

#[test]
fn rename_dir_over_empty_dir_and_errors() {
    let mut n = ns();
    let d1 = n.mkdir(ROOT, b"d1").unwrap();
    let d2 = n.mkdir(ROOT, b"d2").unwrap();
    n.rename(ROOT, b"d1", ROOT, b"d2").unwrap();
    assert_eq!(n.lookup(ROOT, b"d2").unwrap(), Some(d1));
    assert_eq!(n.stat(d2), None);

    let d3 = n.mkdir(ROOT, b"d3").unwrap();
    n.create(d3, b"f", Kind::File).unwrap();
    let d4 = n.mkdir(ROOT, b"d4").unwrap();
    assert_eq!(n.rename(ROOT, b"d4", ROOT, b"d3"), Err(Error::NotEmpty));
    let f = n.create(ROOT, b"file", Kind::File).unwrap();
    assert_eq!(n.rename(ROOT, b"d4", ROOT, b"file"), Err(Error::NotDir));
    assert_eq!(n.rename(ROOT, b"file", ROOT, b"d3"), Err(Error::IsDir));
    assert_eq!(n.lookup(ROOT, b"d4").unwrap(), Some(d4));
    assert_eq!(n.lookup(ROOT, b"file").unwrap(), Some(f));
}

#[test]
fn inline_and_arena_names_roundtrip() {
    let mut n = ns();
    let short = b"0123456789"; // 10 bytes, inline
    let long = b"0123456789A"; // 11 bytes, arena
    let huge = [b'z'; 255];
    let fs = n.create(ROOT, short, Kind::File).unwrap();
    let fl = n.create(ROOT, long, Kind::File).unwrap();
    let fh = n.create(ROOT, &huge, Kind::File).unwrap();
    assert_eq!(n.lookup(ROOT, short).unwrap(), Some(fs));
    assert_eq!(n.lookup(ROOT, long).unwrap(), Some(fl));
    assert_eq!(n.lookup(ROOT, &huge).unwrap(), Some(fh));
    let mut names: Vec<Vec<u8>> = n
        .readdir(ROOT)
        .unwrap()
        .map(|(s, _)| n.stored_view(&s).unwrap().to_vec())
        .collect();
    names.sort();
    let mut want = vec![short.to_vec(), long.to_vec(), huge.to_vec()];
    want.sort();
    assert_eq!(names, want);
    n.rename(ROOT, long, ROOT, b"short2").unwrap();
    assert_eq!(n.lookup(ROOT, long).unwrap(), None);
    assert_eq!(n.lookup(ROOT, b"short2").unwrap(), Some(fl));
    n.unlink(ROOT, short).unwrap();
    n.unlink(ROOT, b"short2").unwrap();
    n.unlink(ROOT, &huge).unwrap();
    assert_eq!(n.readdir(ROOT).unwrap().count(), 0);
}

#[test]
fn rename_same_dir_survives_table_rehash() {
    let mut n = ns();
    for i in 0..6 {
        n.create(ROOT, format!("f{i}").as_bytes(), Kind::File).unwrap();
    }
    // cap=8 with 6 live entries: renaming in the same dir triggers a
    // rehash to cap=16 in child_reserve, which moves the old slot.
    n.rename(ROOT, b"f0", ROOT, b"g0").unwrap();
    assert_eq!(n.lookup(ROOT, b"f0").unwrap(), None);
    let ino = n.lookup(ROOT, b"g0").unwrap().unwrap();
    assert!(n.stat(ino).is_some());
    for i in 1..6 {
        assert!(n.lookup(ROOT, format!("f{i}").as_bytes()).unwrap().is_some());
    }
    let mut names: Vec<_> = n
        .readdir(ROOT)
        .unwrap()
        .map(|(name, _)| n.stored_view(&name).unwrap().to_vec())
        .collect();
    names.sort();
    let mut want = vec![b"g0".to_vec()];
    for i in 1..6 {
        want.push(format!("f{i}").into_bytes());
    }
    want.sort();
    assert_eq!(names, want);

    // Rename over an existing target in the same directory also rehashes.
    for i in 0..4 {
        n.create(ROOT, format!("k{i}").as_bytes(), Kind::File).unwrap();
    }
    n.create(ROOT, b"h0", Kind::File).unwrap();
    n.create(ROOT, b"h1", Kind::File).unwrap();
    assert_eq!(n.readdir(ROOT).unwrap().count(), 12);
    n.rename(ROOT, b"h0", ROOT, b"h1").unwrap();
    assert_eq!(n.lookup(ROOT, b"h0").unwrap(), None);
    assert!(n.lookup(ROOT, b"h1").unwrap().is_some());
    assert_eq!(n.readdir(ROOT).unwrap().count(), 11);
}

#[test]
fn readdir_ranges_reports_kinds_without_node_lookup() {
    let mut n = ns();
    let f = n.create(ROOT, b"file", Kind::File).unwrap();
    let l = n.create(ROOT, b"link", Kind::Symlink).unwrap();
    let d = n.mkdir(ROOT, b"dir").unwrap();
    let mut seen = Vec::new();
    n.readdir_ranges(ROOT, |_slot, ino, kind, c| {
        let stored = c.stored();
        let name = n.stored_view(&stored).unwrap();
        seen.push((name.to_vec(), ino, kind));
        true
    })
    .unwrap();
    seen.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[0], (b"dir".to_vec(), d, Kind::Dir));
    assert_eq!(seen[1], (b"file".to_vec(), f, Kind::File));
    assert_eq!(seen[2], (b"link".to_vec(), l, Kind::Symlink));
    n.rename(ROOT, b"dir", ROOT, b"dir2").unwrap();
    n.link(f, ROOT, b"hard").unwrap();
    let mut kinds = Vec::new();
    n.readdir_ranges(ROOT, |_slot, ino, kind, _| {
        kinds.push((ino, kind));
        true
    })
    .unwrap();
    assert!(kinds.contains(&(d, Kind::Dir)));
    assert!(kinds.contains(&(f, Kind::File)));
    assert!(kinds.contains(&(l, Kind::Symlink)));
}

#[test]
fn readdir_ranges_can_resume_from_a_saved_slot() {
    let mut n = ns();
    for i in 0..120 {
        let name = format!("entry-{i:03}");
        n.create(ROOT, name.as_bytes(), Kind::File).unwrap();
    }
    let mut all = Vec::new();
    n.readdir_ranges(ROOT, |slot, ino, kind, c| {
        all.push((slot, ino, kind, c.name_len()));
        true
    })
    .unwrap();
    assert_eq!(all.len(), 120);

    let mut resumed = Vec::new();
    let mut start = 0;
    loop {
        let before = resumed.len();
        n.readdir_ranges_from(ROOT, start, |slot, ino, kind, c| {
            resumed.push((slot, ino, kind, c.name_len()));
            start = slot + 1;
            resumed.len() - before < 7
        })
        .unwrap();
        if resumed.len() == before || resumed.len() == all.len() {
            break;
        }
    }
    assert_eq!(resumed, all);
}

#[test]
fn invalid_names_and_ops() {
    let mut n = ns();
    assert_eq!(n.create(ROOT, b"", Kind::File), Err(Error::Invalid));
    assert_eq!(n.create(ROOT, b".", Kind::File), Err(Error::Invalid));
    assert_eq!(n.create(ROOT, b"..", Kind::File), Err(Error::Invalid));
    assert_eq!(n.create(ROOT, b"a\0b", Kind::File), Err(Error::Invalid));
    assert_eq!(
        n.create(ROOT, &[b'x'; 256], Kind::File),
        Err(Error::Invalid)
    );
    let f = n.create(ROOT, b"f", Kind::File).unwrap();
    assert!(matches!(n.readdir(f), Err(Error::NotDir)));
    assert_eq!(n.lookup(999, b"x"), Err(Error::NotFound));
    assert_eq!(n.close(f), Err(Error::Invalid));
}

#[test]
fn names_are_reused_after_unlink() {
    let mut n = ns();
    for i in 0..100 {
        let name = format!("file-{i}").into_bytes();
        let f = n.create(ROOT, &name, Kind::File).unwrap();
        n.unlink(ROOT, &name).unwrap();
        assert_eq!(n.stat(f), None);
    }
    // The arena must not grow by 100 names: the free list is reused.
    let f = n.create(ROOT, b"small", Kind::File).unwrap();
    assert!(n.stat(f).is_some());
}

#[test]
fn freed_ino_is_rejected_and_never_aliases_a_reused_slot() {
    let mut n = ns();
    let a = n.create(ROOT, b"a", Kind::File).unwrap();
    n.unlink(ROOT, b"a").unwrap();
    // The slot is free (and may be reused): a stale handle must not revive it.
    assert_eq!(n.link(a, ROOT, b"b"), Err(Error::NotFound));
    let c = n.create(ROOT, b"c", Kind::File).unwrap();
    assert_eq!(n.lookup(ROOT, b"b").unwrap(), None);
    assert_eq!(n.stat(c).unwrap().nlink, 1);
}

#[test]
fn freed_dir_ino_is_rejected() {
    let mut n = ns();
    let d = n.mkdir(ROOT, b"d").unwrap();
    n.rmdir(ROOT, b"d").unwrap();
    assert_eq!(n.create(d, b"x", Kind::File), Err(Error::NotFound));
    assert_eq!(n.mkdir(d, b"y"), Err(Error::NotFound));
}

#[test]
fn dead_open_dir_rejects_new_entries() {
    let mut n = ns();
    let d = n.mkdir(ROOT, b"d").unwrap();
    let f = n.create(ROOT, b"f", Kind::File).unwrap();
    n.open(d).unwrap();
    n.rmdir(ROOT, b"d").unwrap();
    // Still observable through the open, but no longer part of the tree.
    assert!(n.stat(d).is_some());
    assert_eq!(n.create(d, b"x", Kind::File), Err(Error::NotFound));
    assert_eq!(n.link(f, d, b"y"), Err(Error::NotFound));
    n.close(d).unwrap();
}

#[test]
fn node40_parent_aux_and_create_meta() {
    let mut n = ns();
    let d = n.mkdir(ROOT, b"dir").unwrap();
    let f = n.create(d, b"file", Kind::File).unwrap();
    n.set_created_meta(f, 0o640, 0xffff_ffff, true).unwrap();
    assert_eq!(n.aux(f).unwrap(), 0xffff_ffff);
    n.set_aux(f, 123).unwrap();
    assert_eq!(n.aux(f).unwrap(), 123);
    assert_eq!(n.set_aux(f, 1u64 << 32), Err(Error::Overflow));
    let st = n.stat(f).unwrap();
    assert_eq!((st.parent, st.mode, st.nlink), (d, 0o640, 1));
    n.close(f).unwrap();
    n.unlink(d, b"file").unwrap();
    assert_eq!(n.stat(f), None);
}

#[test]
fn fused_lookup_open_and_create_paths_match_base_semantics() {
    let mut n = ns();
    let d = n.mkdir(ROOT, b"dir").unwrap();
    // lookup_or_create creates once, then reports the existing inode.
    let (f, created) = n.lookup_or_create(d, b"file", Kind::File).unwrap();
    assert!(created);
    let (f2, created2) = n.lookup_or_create(d, b"file", Kind::File).unwrap();
    assert_eq!((f, f2, created2), (f, f, false));
    assert_eq!(n.lookup_or_create(d, b"", Kind::File), Err(Error::Invalid));
    assert_eq!(n.lookup_or_create(d, b"x", Kind::Dir), Err(Error::Invalid));

    n.set_created_meta(f, 0o640, 77, true).unwrap();
    let st = n.lookup_open(d, b"file").unwrap().unwrap();
    assert_eq!((st.ino, st.parent, st.kind, st.mode, st.aux), (f, d, Kind::File, 0o640, 77));
    assert_eq!(n.lookup_open(d, b"missing").unwrap(), None);
    // lookup_open / open_stat each opened the node once.
    n.close(f).unwrap();
    n.close(f).unwrap();
    let st2 = n.open_stat(f).unwrap().unwrap();
    assert_eq!(st2.size, 0);
    n.set_size_if_larger(f, 100).unwrap();
    n.set_size_if_larger(f, 50).unwrap();
    assert_eq!(n.stat(f).unwrap().size, 100);
    n.close(f).unwrap();

    // open_stat returns None once an unlinked node has no openers.
    n.unlink(d, b"file").unwrap();
    assert_eq!(n.stat(f), None);
    assert_eq!(n.open_stat(f).unwrap(), None);
}
