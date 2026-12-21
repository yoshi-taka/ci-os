//! Disk-backed block store: spill, reload, failure atomicity, bulk discard.

use tmpdskfs_engine::block::{Backing, BlockStore, BLOCK};
use tmpdskfs_engine::{Error, Result};

#[derive(Default)]
struct Mock {
    data: Vec<u8>,
    fail_write: bool,
}

impl Backing for Mock {
    fn len(&mut self) -> Result<u64> {
        Ok(self.data.len() as u64)
    }

    fn write(&mut self, off: u64, buf: &[u8]) -> Result<()> {
        if self.fail_write {
            return Err(Error::NoMem);
        }
        let off = off as usize;
        if self.data.len() < off + buf.len() {
            self.data.resize(off + buf.len(), 0);
        }
        self.data[off..off + buf.len()].copy_from_slice(buf);
        Ok(())
    }

    fn read(&mut self, off: u64, buf: &mut [u8]) -> Result<usize> {
        let off = off as usize;
        if off >= self.data.len() {
            return Ok(0);
        }
        let n = buf.len().min(self.data.len() - off);
        buf[..n].copy_from_slice(&self.data[off..off + n]);
        Ok(n)
    }
}

fn block(fill: u8) -> Vec<u8> {
    vec![fill; BLOCK]
}

fn store(budget: usize) -> BlockStore<Mock, Vec<Vec<u8>>> {
    BlockStore::new(Mock::default(), Vec::new(), budget).unwrap()
}

#[test]
fn spills_and_reloads_without_losing_data() {
    let mut s = store(2);
    for i in 0..10u8 {
        s.write_block(i as u64, &block(i)).unwrap();
    }
    assert!(s.resident() <= 2, "budget must bound resident blocks");
    for i in 0..10u8 {
        let mut out = vec![0u8; BLOCK];
        s.read_block(i as u64, &mut out).unwrap();
        assert_eq!(out, block(i), "block {i}");
    }
    let st = s.stats();
    assert!(st.evictions > 0 && st.reloads > 0, "{st:?}");
}

#[test]
fn failed_writeback_keeps_data_readable() {
    let mut s = BlockStore::new(
        Mock {
            fail_write: true,
            ..Mock::default()
        },
        Vec::new(),
        1,
    )
    .unwrap();
    s.write_block(0, &block(7)).unwrap();
    // Forcing block 1 in evicts block 0; the write-back fails.
    assert_eq!(s.write_block(1, &block(8)), Err(Error::NoMem));
    let mut out = vec![0u8; BLOCK];
    s.read_block(0, &mut out).unwrap();
    assert_eq!(out, block(7), "block 0 must survive a failed eviction");
}

#[test]
fn discard_drops_memory_only() {
    let mut s = store(2);
    for i in 0..4u8 {
        s.write_block(i as u64, &block(i)).unwrap();
    }
    s.flush().unwrap();
    s.discard();
    assert_eq!(s.resident(), 0);
    // The backing store still holds the data; the caller discards it as a
    // whole at job end.
    let mut out = vec![0u8; BLOCK];
    s.read_block(2, &mut out).unwrap();
    assert_eq!(out, block(2));
}

#[test]
fn holes_read_as_zero() {
    let mut s = store(1);
    let mut out = vec![1u8; BLOCK];
    s.read_block(42, &mut out).unwrap();
    assert_eq!(out, vec![0u8; BLOCK]);
}
