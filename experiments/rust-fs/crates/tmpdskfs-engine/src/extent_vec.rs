//! `Vec`-backed storage for `ExtentMap`, kept out of `extent.rs` so the map
//! itself has no `alloc` dependency and can be reused freestanding.

use alloc::vec::Vec;

use crate::extent::{Extent, ExtentMap, ExtentStore};
use crate::Error;

impl ExtentStore for Vec<Extent> {
    type Ctx = ();

    fn len(&self) -> usize {
        <[Extent]>::len(self)
    }

    fn get(&self, i: usize, _ctx: &()) -> Option<Extent> {
        <[Extent]>::get(self, i).copied()
    }

    fn set(&mut self, i: usize, e: Extent, _ctx: &()) {
        if let Some(s) = <[Extent]>::get_mut(self, i) {
            *s = e;
        }
    }

    fn try_reserve(&mut self, extra: usize, _ctx: &()) -> Result<(), Error> {
        Vec::try_reserve(self, extra).map_err(|_| Error::NoMem)
    }

    fn insert(&mut self, i: usize, e: Extent, _ctx: &()) {
        if i <= <[Extent]>::len(self) {
            Vec::insert(self, i, e);
        }
    }

    fn remove(&mut self, i: usize, _ctx: &()) {
        if i < <[Extent]>::len(self) {
            Vec::remove(self, i);
        }
    }

    fn truncate(&mut self, n: usize, _ctx: &()) {
        Vec::truncate(self, n);
    }
}

impl ExtentMap<Vec<Extent>> {
    pub const fn new() -> Self {
        Self::from_store(Vec::new())
    }
}
