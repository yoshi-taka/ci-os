//! Allocation-failure atomicity: a failed insert must leave the map intact.
//!
//! The test binary installs a global allocator that can fail the n-th
//! allocation on demand. The counter is process-global, so the tests hold
//! `TEST_LOCK` while it is armed; `cargo test` may still run them on
//! multiple threads, but only one at a time enters an injection loop.
#![cfg(not(miri))]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Mutex;

static TEST_LOCK: Mutex<()> = Mutex::new(());

fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

use tmpdskfs_engine::extent::{Extent, ExtentMap};

struct FailingAlloc;

/// -1 disarmed; n >= 0 fails the (n+1)-th allocation.
static FAIL_AFTER: AtomicIsize = AtomicIsize::new(-1);

fn should_fail() -> bool {
    let n = FAIL_AFTER.load(Ordering::SeqCst);
    if n < 0 {
        return false;
    }
    if n == 0 {
        return true;
    }
    FAIL_AFTER.store(n - 1, Ordering::SeqCst);
    false
}

unsafe impl GlobalAlloc for FailingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if should_fail() {
            return std::ptr::null_mut();
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if should_fail() {
            return std::ptr::null_mut();
        }
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if should_fail() {
            return std::ptr::null_mut();
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOC: FailingAlloc = FailingAlloc;

fn snapshot(map: &ExtentMap<Vec<Extent>>) -> Vec<Extent> {
    map.extents().collect()
}

fn rebuild(extents: &[Extent]) -> ExtentMap<Vec<Extent>> {
    let mut map = ExtentMap::new();
    for e in extents {
        map.insert(e.foff, e.doff, e.len).unwrap();
    }
    map
}

#[test]
fn failed_insert_preserves_state() {
    let _serial = test_lock();
    // Three extents: Vec capacity is 4, so an insert needing a split reserves
    // two more nodes and must allocate.
    let mut base = ExtentMap::new();
    base.insert(0, 0, 10).unwrap();
    base.insert(20, 100, 10).unwrap();
    base.insert(40, 200, 10).unwrap();
    let before = snapshot(&base);
    let lookups: Vec<_> = (0..64).map(|o| base.lookup(o)).collect();
    assert_eq!(before.len(), 3);

    let mut saw_failure = false;
    for n in 0..64 {
        let mut map = rebuild(&before);
        FAIL_AFTER.store(n, Ordering::SeqCst);
        // strictly inside [0, 10): forces a split, i.e. try_reserve(2)
        let result = map.insert(2, 500, 4);
        FAIL_AFTER.store(-1, Ordering::SeqCst);
        if result.is_err() {
            saw_failure = true;
            assert_eq!(snapshot(&map), before, "failed insert changed extents");
            assert_eq!(
                (0..64).map(|o| map.lookup(o)).collect::<Vec<_>>(),
                lookups,
                "failed insert changed lookups"
            );
        }
    }
    assert!(saw_failure, "allocation failure was never injected");
}

use tmpdskfs_engine::namespace::{Kind, PackedNamespace, ROOT};

fn packed_snapshot(n: &PackedNamespace, dir: u64) -> Vec<(Vec<u8>, u64, Kind, u32)> {
    let mut v: Vec<_> = n
        .readdir(dir)
        .unwrap()
        .filter_map(|(pn, ino, _kind)| {
            let name = if let Some(s) = n.packed_name_slice(&pn) {
                s.to_vec()
            } else {
                let mut b = [0u8; 255];
                if !n.packed_name_copy(&pn, &mut b[..pn.len()]) {
                    return None;
                }
                b[..pn.len()].to_vec()
            };
            let st = n.stat(ino)?;
            Some((name, ino, st.kind, st.nlink))
        })
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

#[test]
fn failed_packed_create_and_rename_preserve_state() {
    let _serial = test_lock();
    let mut base = PackedNamespace::new().unwrap();
    let d = base.mkdir(ROOT, b"d").unwrap();
    for i in 0..23 {
        base.create(ROOT, format!("long-file-name-{i:03}").as_bytes(), Kind::File)
            .unwrap();
        base.create(d, format!("f{i}").as_bytes(), Kind::File).unwrap();
    }
    let before_ro = packed_snapshot(&base, ROOT);
    let before_d = packed_snapshot(&base, d);
    let old = base.lookup(ROOT, b"long-file-name-000").unwrap().unwrap();

    let mut saw_create_fail = false;
    for n in 0..400 {
        let mut ns = PackedNamespace::new().unwrap();
        let d2 = ns.mkdir(ROOT, b"d").unwrap();
        for i in 0..23 {
            ns.create(ROOT, format!("long-file-name-{i:03}").as_bytes(), Kind::File)
                .unwrap();
            ns.create(d2, format!("f{i}").as_bytes(), Kind::File).unwrap();
        }
        let snap_r = packed_snapshot(&ns, ROOT);
        let snap_d = packed_snapshot(&ns, d2);
        FAIL_AFTER.store(n, Ordering::SeqCst);
        let r = ns.create(ROOT, b"new-name-0123456789-abcdefghij", Kind::File);
        FAIL_AFTER.store(-1, Ordering::SeqCst);
        if r.is_err() {
            saw_create_fail = true;
            assert_eq!(packed_snapshot(&ns, ROOT), snap_r, "create fail at {n}");
            assert_eq!(packed_snapshot(&ns, d2), snap_d, "create fail at {n}");
            assert_eq!(ns.lookup(ROOT, b"new-name-0123456789-abcdefghij").unwrap(), None);
        }
    }
    assert!(saw_create_fail, "packed create allocation failure not injected");

    let mut saw_rename_fail = false;
    for n in 0..400 {
        let mut ns = PackedNamespace::new().unwrap();
        let d2 = ns.mkdir(ROOT, b"d").unwrap();
        for i in 0..23 {
            ns.create(ROOT, format!("long-file-name-{i:03}").as_bytes(), Kind::File)
                .unwrap();
            ns.create(d2, format!("f{i}").as_bytes(), Kind::File).unwrap();
        }
        FAIL_AFTER.store(n, Ordering::SeqCst);
        let r = ns.rename(ROOT, b"long-file-name-000", ROOT, b"renamed-long-0123456789");
        FAIL_AFTER.store(-1, Ordering::SeqCst);
        if r.is_err() {
            saw_rename_fail = true;
            assert_eq!(packed_snapshot(&ns, ROOT), before_ro, "rename fail at {n}");
            assert_eq!(packed_snapshot(&ns, d2), before_d, "rename fail at {n}");
            assert_eq!(ns.lookup(ROOT, b"long-file-name-000").unwrap().is_some(), true);
        }
    }
    assert!(saw_rename_fail, "packed rename allocation failure not injected");
    // Base namespace stayed functional and unchanged as a reference.
    assert_eq!(base.lookup(ROOT, b"long-file-name-000").unwrap(), Some(old));
    assert_eq!(packed_snapshot(&base, ROOT), before_ro);
}
