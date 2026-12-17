//! Disk-backed block store: memory-resident blocks with spill and reload.
//!
//! Memory-resident and disk-resident data are kept explicitly separate: a
//! resident slot holds the block plus a small header (id, dirty, disk offset,
//! LRU stamp), everything else lives in the backing store. Block `id` maps to
//! the fixed disk offset `id * BLOCK`, so reloads need no side table.
//! The resident storage is a trait: `Vec<Vec<u8>>` in tests, chunks in the
//! kernel.
//!
//! This LRU is a working design to be compared against kernel mechanisms
//! (page cache / address_space) after integration, not a final policy.

use alloc::vec::Vec;

use crate::{Error, Result};

const HDR: usize = 32;
const META_ID: usize = 0; // u64, u64::MAX = free slot
const META_DIRTY: usize = 8; // u8
const META_DISK: usize = 16; // u64, u64::MAX = none
const META_USED: usize = 24; // u64

/// Bytes per resident slot (header plus payload).
pub const SLOT: usize = 4096;
/// Usable payload per slot.
pub const BLOCK: usize = SLOT - HDR;

/// Byte-addressed backing store (a file or block device in the kernel).
pub trait Backing {
    /// Current backing length in bytes.
    fn len(&mut self) -> Result<u64>;

    fn is_empty(&mut self) -> Result<bool> {
        Ok(self.len()? == 0)
    }
    fn write(&mut self, off: u64, buf: &[u8]) -> Result<()>;
    /// Read up to `buf.len()` bytes; returns the count actually read.
    fn read(&mut self, off: u64, buf: &mut [u8]) -> Result<usize>;
}

/// Resident slot storage: `slots()` fixed-size `SLOT`-byte regions.
pub trait MemBlocks {
    fn slots(&self) -> usize;
    fn try_reserve(&mut self, extra: usize) -> Result<()>;
    fn push_zeroed(&mut self) -> Result<usize>;
    fn get(&self, i: usize) -> Option<&[u8]>;
    fn get_mut(&mut self, i: usize) -> Option<&mut [u8]>;
}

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

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Stats {
    pub reloads: u64,
    pub evictions: u64,
    pub writeback: u64,
    pub bytes_written: u64,
    pub bytes_read: u64,
}

pub struct BlockStore<B: Backing, M: MemBlocks> {
    backing: B,
    mem: M,
    budget: usize,
    clock: u64,
    stats: Stats,
}

fn le64(b: &[u8], at: usize) -> u64 {
    let mut a = [0u8; 8];
    if let Some(s) = b.get(at..at + 8) {
        a.copy_from_slice(s);
    }
    u64::from_le_bytes(a)
}

fn put64(b: &mut [u8], at: usize, v: u64) {
    if let Some(s) = b.get_mut(at..at + 8) {
        s.copy_from_slice(&v.to_le_bytes());
    }
}

fn disk_off(id: u64) -> Result<u64> {
    id.checked_mul(BLOCK as u64).ok_or(Error::Overflow)
}

impl<B: Backing, M: MemBlocks> BlockStore<B, M> {
    pub fn new(backing: B, mem: M, budget: usize) -> Result<Self> {
        if budget == 0 {
            return Err(Error::Invalid);
        }
        Ok(Self {
            backing,
            mem,
            budget,
            clock: 0,
            stats: Stats::default(),
        })
    }

    pub fn stats(&self) -> Stats {
        self.stats
    }

    pub fn resident(&self) -> usize {
        (0..self.mem.slots())
            .filter(|&i| self.id_at(i) != u64::MAX)
            .count()
    }

    pub fn backing(&self) -> &B {
        &self.backing
    }

    /// Read `out` from block `id`; absent blocks read as zeros.
    pub fn read_block(&mut self, id: u64, out: &mut [u8]) -> Result<()> {
        let n = out.len().min(BLOCK);
        let Some(out) = out.get_mut(..n) else {
            return Err(Error::Invalid);
        };
        let i = match self.find(id) {
            Some(i) => i,
            None => {
                let off = disk_off(id)?;
                let end = off.checked_add(BLOCK as u64).ok_or(Error::Overflow)?;
                if self.backing.len()? < end {
                    out.fill(0);
                    return Ok(());
                }
                let i = self.alloc_slot(id)?;
                let Some(slot) = self.mem.get_mut(i) else {
                    return Err(Error::Invalid);
                };
                let Some(payload) = slot.get_mut(HDR..HDR + BLOCK) else {
                    return Err(Error::Invalid);
                };
                payload.fill(0);
                let got = self.backing.read(off, payload)?;
                self.stats.bytes_read += got as u64;
                self.stats.reloads += 1;
                put64(slot, META_DISK, off);
                i
            }
        };
        let Some(slot) = self.mem.get(i) else {
            return Err(Error::Invalid);
        };
        let Some(src) = slot.get(HDR..HDR + n) else {
            return Err(Error::Invalid);
        };
        out.copy_from_slice(src);
        self.touch(i);
        Ok(())
    }

    /// Write `data` into block `id` (at most one block).
    pub fn write_block(&mut self, id: u64, data: &[u8]) -> Result<()> {
        if data.len() > BLOCK {
            return Err(Error::Invalid);
        }
        let i = match self.find(id) {
            Some(i) => i,
            None => self.alloc_slot(id)?,
        };
        let Some(slot) = self.mem.get_mut(i) else {
            return Err(Error::Invalid);
        };
        let Some(dst) = slot.get_mut(HDR..HDR + data.len()) else {
            return Err(Error::Invalid);
        };
        dst.copy_from_slice(data);
        slot[META_DIRTY] = 1;
        self.touch(i);
        Ok(())
    }

    /// Write every dirty resident block back to disk.
    pub fn flush(&mut self) -> Result<()> {
        for i in 0..self.mem.slots() {
            if self.id_at(i) != u64::MAX && self.dirty_at(i) {
                self.write_back(i)?;
            }
        }
        Ok(())
    }

    /// Drop all in-memory state; the backing store is left for the caller to
    /// discard as a whole (job-scoped teardown).
    pub fn discard(&mut self) {
        for i in 0..self.mem.slots() {
            if let Some(slot) = self.mem.get_mut(i) {
                put64(slot, META_ID, u64::MAX);
            }
        }
    }

    fn id_at(&self, i: usize) -> u64 {
        self.mem
            .get(i)
            .map(|s| le64(s, META_ID))
            .unwrap_or(u64::MAX)
    }

    fn dirty_at(&self, i: usize) -> bool {
        self.mem
            .get(i)
            .and_then(|s| s.get(META_DIRTY))
            .is_some_and(|&d| d != 0)
    }

    fn find(&self, id: u64) -> Option<usize> {
        (0..self.mem.slots()).find(|&i| self.id_at(i) == id)
    }

    fn touch(&mut self, i: usize) {
        self.clock += 1;
        if let Some(slot) = self.mem.get_mut(i) {
            put64(slot, META_USED, self.clock);
        }
    }

    /// Get a free slot for `id`, evicting the LRU block when at budget.
    fn alloc_slot(&mut self, id: u64) -> Result<usize> {
        let mut free = (0..self.mem.slots()).find(|&i| self.id_at(i) == u64::MAX);
        if free.is_none() && self.resident() >= self.budget {
            self.evict_one()?;
            free = (0..self.mem.slots()).find(|&i| self.id_at(i) == u64::MAX);
        }
        let i = match free {
            Some(i) => i,
            None => self.mem.push_zeroed()?,
        };
        let Some(slot) = self.mem.get_mut(i) else {
            return Err(Error::Invalid);
        };
        put64(slot, META_ID, id);
        slot[META_DIRTY] = 0;
        put64(slot, META_DISK, u64::MAX);
        put64(slot, META_USED, self.clock);
        Ok(i)
    }

    fn evict_one(&mut self) -> Result<()> {
        let mut victim = None;
        let mut oldest = u64::MAX;
        for i in 0..self.mem.slots() {
            if self.id_at(i) == u64::MAX {
                continue;
            }
            let used = self.mem.get(i).map(|s| le64(s, META_USED)).unwrap_or(0);
            if used < oldest {
                oldest = used;
                victim = Some(i);
            }
        }
        let Some(v) = victim else {
            return Ok(());
        };
        if self.dirty_at(v) {
            self.write_back(v)?;
        }
        self.stats.evictions += 1;
        if let Some(slot) = self.mem.get_mut(v) {
            put64(slot, META_ID, u64::MAX);
        }
        Ok(())
    }

    fn write_back(&mut self, i: usize) -> Result<()> {
        let (id, disk) = match self.mem.get(i) {
            Some(s) => (le64(s, META_ID), le64(s, META_DISK)),
            None => return Err(Error::Invalid),
        };
        if id == u64::MAX {
            return Err(Error::Invalid);
        }
        let off = match disk {
            u64::MAX => disk_off(id)?,
            off => off,
        };
        let Some(data) = self.mem.get(i).and_then(|s| s.get(HDR..HDR + BLOCK)) else {
            return Err(Error::Invalid);
        };
        self.backing.write(off, data)?;
        self.stats.bytes_written += BLOCK as u64;
        self.stats.writeback += 1;
        if let Some(slot) = self.mem.get_mut(i) {
            slot[META_DIRTY] = 0;
            put64(slot, META_DISK, off);
        }
        Ok(())
    }
}
