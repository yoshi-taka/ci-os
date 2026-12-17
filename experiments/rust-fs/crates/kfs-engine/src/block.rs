//! Disk-backed block store: memory-resident blocks with spill and reload.
//!
//! Resident blocks live in memory up to a configurable budget; everything else
//! lives in the backing store. Memory-resident and disk-resident data are kept
//! explicitly separate (`Mem` vs `Entry::Disk`), eviction is write-back, and a
//! failed backing write leaves the block resident and readable.
//!
//! Teardown is job-scoped: `discard` drops all in-memory state without walking
//! the backing store, which the caller deletes as a whole.

use alloc::vec::Vec;

use crate::{Error, Result};

pub const BLOCK: usize = 4096;

/// Byte-addressed backing store (a file or block device in the kernel).
pub trait Backing {
    /// Reserve `len` bytes and return their offset.
    fn alloc(&mut self, len: usize) -> Result<u64>;
    fn write(&mut self, off: u64, buf: &[u8]) -> Result<()>;
    fn read(&mut self, off: u64, buf: &mut [u8]) -> Result<()>;
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Stats {
    pub reloads: u64,
    pub evictions: u64,
    pub writeback: u64,
    pub bytes_written: u64,
    pub bytes_read: u64,
}

struct Mem {
    id: u64,
    data: Vec<u8>,
    dirty: bool,
    used: u64,
    disk: Option<u64>,
}

#[derive(Clone, Copy)]
enum Loc {
    Mem(usize),
    Disk(u64),
}

struct Entry {
    id: u64,
    loc: Loc,
}

pub struct BlockStore<B: Backing> {
    backing: B,
    budget: usize,
    resident: Vec<Mem>,
    entries: Vec<Entry>,
    clock: u64,
    stats: Stats,
}

impl<B: Backing> BlockStore<B> {
    pub fn new(backing: B, budget: usize) -> Result<Self> {
        if budget == 0 {
            return Err(Error::Invalid);
        }
        let mut resident = Vec::new();
        resident.try_reserve(budget).map_err(|_| Error::NoMem)?;
        Ok(Self {
            backing,
            budget,
            resident,
            entries: Vec::new(),
            clock: 0,
            stats: Stats::default(),
        })
    }

    pub fn stats(&self) -> Stats {
        self.stats
    }

    pub fn resident(&self) -> usize {
        self.resident.len()
    }

    pub fn backing(&self) -> &B {
        &self.backing
    }

    /// Read `out` from block `id`; absent blocks read as zeros.
    pub fn read_block(&mut self, id: u64, out: &mut [u8]) -> Result<()> {
        let n = out.len().min(BLOCK);
        let out = match out.get_mut(..n) {
            Some(o) => o,
            None => return Err(Error::Invalid),
        };
        if self.find(id).is_none() {
            out.fill(0);
            return Ok(());
        }
        let m = self.ensure_resident(id)?;
        match self.resident.get(m).and_then(|r| r.data.get(..n)) {
            Some(src) => {
                out.copy_from_slice(src);
                Ok(())
            }
            None => Err(Error::Invalid),
        }
    }

    /// Write `data` into block `id` (at most one block).
    pub fn write_block(&mut self, id: u64, data: &[u8]) -> Result<()> {
        if data.len() > BLOCK {
            return Err(Error::Invalid);
        }
        let m = self.ensure_resident(id)?;
        let Some(mem) = self.resident.get_mut(m) else {
            return Err(Error::Invalid);
        };
        let Some(dst) = mem.data.get_mut(..data.len()) else {
            return Err(Error::Invalid);
        };
        dst.copy_from_slice(data);
        mem.dirty = true;
        Ok(())
    }

    /// Write every dirty resident block back to disk.
    pub fn flush(&mut self) -> Result<()> {
        for m in 0..self.resident.len() {
            if self.resident[m].dirty {
                self.write_back(m)?;
            }
        }
        Ok(())
    }

    /// Drop all in-memory state; the backing store is left intact for the
    /// caller to discard as a whole.
    pub fn discard(&mut self) {
        self.resident.clear();
        self.entries.clear();
    }

    fn find(&self, id: u64) -> Option<usize> {
        self.entries.binary_search_by_key(&id, |e| e.id).ok()
    }

    fn touch(&mut self, m: usize) {
        self.clock += 1;
        if let Some(r) = self.resident.get_mut(m) {
            r.used = self.clock;
        }
    }

    /// Make block `id` resident and return its slot. Reserves the entry before
    /// any eviction so a failed operation leaks nothing.
    fn ensure_resident(&mut self, id: u64) -> Result<usize> {
        if let Some(e) = self.find(id) {
            match self.entries[e].loc {
                Loc::Mem(m) => {
                    self.touch(m);
                    return Ok(m);
                }
                Loc::Disk(off) => {
                    let m = self.make_room()?;
                    let Some(mem) = self.resident.get_mut(m) else {
                        return Err(Error::Invalid);
                    };
                    let Some(data) = mem.data.get_mut(..) else {
                        return Err(Error::Invalid);
                    };
                    self.backing.read(off, data)?;
                    self.stats.bytes_read += BLOCK as u64;
                    self.stats.reloads += 1;
                    mem.id = id;
                    mem.dirty = false;
                    mem.disk = Some(off);
                    self.entries[e].loc = Loc::Mem(m);
                    self.touch(m);
                    return Ok(m);
                }
            }
        }
        // New block: reserve the entry first.
        self.entries.try_reserve(1).map_err(|_| Error::NoMem)?;
        let m = self.make_room()?;
        let Some(mem) = self.resident.get_mut(m) else {
            return Err(Error::Invalid);
        };
        mem.id = id;
        mem.data.fill(0);
        mem.dirty = false;
        mem.disk = None;
        self.touch(m);
        let at = self.entries.partition_point(|e| e.id < id);
        self.entries.insert(
            at,
            Entry {
                id,
                loc: Loc::Mem(m),
            },
        );
        Ok(m)
    }

    /// Return a resident slot, evicting the least recently used block.
    fn make_room(&mut self) -> Result<usize> {
        if self.resident.len() < self.budget {
            let mut data = Vec::new();
            data.try_reserve(BLOCK).map_err(|_| Error::NoMem)?;
            data.resize(BLOCK, 0);
            self.resident.try_reserve(1).map_err(|_| Error::NoMem)?;
            self.resident.push(Mem {
                id: u64::MAX,
                data,
                dirty: false,
                used: 0,
                disk: None,
            });
            return Ok(self.resident.len() - 1);
        }
        let mut victim = 0;
        for i in 1..self.resident.len() {
            if self.resident[i].used < self.resident[victim].used {
                victim = i;
            }
        }
        if self.resident[victim].dirty || self.resident[victim].disk.is_none() {
            self.write_back(victim)?;
        }
        let id = self.resident[victim].id;
        let e = self.find(id).ok_or(Error::Invalid)?;
        let off = self.resident[victim].disk.ok_or(Error::Invalid)?;
        self.entries[e].loc = Loc::Disk(off);
        self.stats.evictions += 1;
        Ok(victim)
    }

    fn write_back(&mut self, m: usize) -> Result<()> {
        let id = match self.resident.get(m) {
            Some(r) => r.id,
            None => return Err(Error::Invalid),
        };
        let e = self.find(id).ok_or(Error::Invalid)?;
        let off = match self.resident[m].disk {
            Some(off) => off,
            None => self.backing.alloc(BLOCK)?,
        };
        let Some(data) = self.resident.get(m).and_then(|r| r.data.get(..BLOCK)) else {
            return Err(Error::Invalid);
        };
        self.backing.write(off, data)?;
        self.stats.bytes_written += BLOCK as u64;
        self.stats.writeback += 1;
        let Some(mem) = self.resident.get_mut(m) else {
            return Err(Error::Invalid);
        };
        mem.dirty = false;
        mem.disk = Some(off);
        self.entries[e].loc = Loc::Mem(m);
        Ok(())
    }
}
