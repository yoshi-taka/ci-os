//! Allocation-failure atomicity: a failed insert must leave the map intact.
//!
//! The test binary installs a global allocator that can fail the n-th
//! allocation on demand. Run with `--test-threads=1` so the counter is not
//! consumed by other test threads.
#![cfg(not(miri))]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering};

use kfs_engine::extent::{Extent, ExtentMap};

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
