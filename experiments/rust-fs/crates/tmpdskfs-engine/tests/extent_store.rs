//! The extent map works over a non-Vec store with identical semantics, and a
//! capacity-limited store reports `NoMem` without changing state.

use tmpdskfs_engine::extent::{Extent, ExtentMap, ExtentStore};
use tmpdskfs_engine::Error;

const CAP: usize = 8;

struct Bounded {
    v: [Option<Extent>; CAP],
    len: usize,
}

impl Bounded {
    fn new() -> Self {
        Self {
            v: [None; CAP],
            len: 0,
        }
    }
}

impl ExtentStore for Bounded {
    type Ctx = ();

    fn len(&self) -> usize {
        self.len
    }

    fn get(&self, i: usize, _ctx: &()) -> Option<Extent> {
        self.v.get(i).copied().flatten()
    }

    fn set(&mut self, i: usize, e: Extent, _ctx: &()) {
        if let Some(s) = self.v.get_mut(i) {
            *s = Some(e);
        }
    }

    fn try_reserve(&mut self, extra: usize, _ctx: &()) -> Result<(), Error> {
        if self.len + extra > CAP {
            return Err(Error::NoMem);
        }
        Ok(())
    }

    fn insert(&mut self, i: usize, e: Extent, _ctx: &()) {
        if i > self.len || self.len == CAP {
            return;
        }
        self.v.copy_within(i..self.len, i + 1);
        self.v[i] = Some(e);
        self.len += 1;
    }

    fn remove(&mut self, i: usize, _ctx: &()) {
        if i >= self.len {
            return;
        }
        self.v.copy_within(i + 1..self.len, i);
        self.len -= 1;
        self.v[self.len] = None;
    }

    fn truncate(&mut self, n: usize, _ctx: &()) {
        let n = n.min(self.len);
        for i in n..self.len {
            self.v[i] = None;
        }
        self.len = n;
    }
}

#[test]
fn bounded_store_matches_vec() {
    let mut a = ExtentMap::new();
    let mut b = ExtentMap::from_store(Bounded::new());
    let ops = [
        (0u64, 10u64, 8u64),
        (4, 20, 8),
        (2, 30, 16),
        (0, 40, 4),
        (30, 50, 2),
    ];
    for (f, d, l) in ops {
        a.insert(f, d, l).unwrap();
        b.insert(f, d, l).unwrap();
        assert_eq!(
            a.extents().collect::<Vec<_>>(),
            b.extents().collect::<Vec<_>>()
        );
        for o in 0..40 {
            assert_eq!(a.lookup(o), b.lookup(o), "lookup at {o}");
        }
    }
    a.truncate(6);
    b.truncate(6);
    assert_eq!(
        a.extents().collect::<Vec<_>>(),
        b.extents().collect::<Vec<_>>()
    );
}

#[test]
fn bounded_store_reports_nomem_without_change() {
    let mut m = ExtentMap::from_store(Bounded::new());
    for i in 0..CAP as u64 {
        m.insert(i * 2, i, 1).unwrap();
    }
    let before: Vec<_> = m.extents().collect();
    assert_eq!(m.insert(100, 100, 2), Err(Error::NoMem));
    assert_eq!(m.extents().collect::<Vec<_>>(), before);
}
