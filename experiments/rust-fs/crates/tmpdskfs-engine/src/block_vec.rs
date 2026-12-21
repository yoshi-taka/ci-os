//! `Vec`-backed resident storage, kept out of `block.rs` so the store itself
//! has no `alloc` dependency and can be reused freestanding.

use alloc::vec::Vec;

use crate::block::{MemBlocks, SLOT};
use crate::{Error, Result};

impl MemBlocks for Vec<Vec<u8>> {
    fn slots(&self) -> usize {
        self.len()
    }

    fn try_reserve(&mut self, extra: usize) -> Result<()> {
        Vec::try_reserve(self, extra).map_err(|_| Error::NoMem)
    }

    fn push_zeroed(&mut self) -> Result<usize> {
        Vec::try_reserve(self, 1).map_err(|_| Error::NoMem)?;
        let mut slot = Vec::new();
        slot.try_reserve_exact(SLOT).map_err(|_| Error::NoMem)?;
        slot.resize(SLOT, 0);
        self.push(slot);
        Ok(self.len() - 1)
    }

    fn get(&self, i: usize) -> Option<&[u8]> {
        <[Vec<u8>]>::get(self, i).map(|v| v.as_slice())
    }

    fn get_mut(&mut self, i: usize) -> Option<&mut [u8]> {
        <[Vec<u8>]>::get_mut(self, i).map(|v| v.as_mut_slice())
    }
}
