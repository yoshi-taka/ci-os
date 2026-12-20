//! Name arena: reuse, coalescing, model-based random alloc/free, exhaustion.

use kfs_engine::name_arena::{ByteStorage, NameArena, NameRange};
use kfs_engine::{Error, Result};
use proptest::prelude::*;

fn get(a: &NameArena<Vec<u8>>, r: NameRange) -> Vec<u8> {
    let mut out = vec![0u8; r.len as usize];
    assert!(a.get(r, &mut out));
    out
}

#[test]
fn alloc_free_reuse() {
    let mut a = NameArena::new(Vec::new());
    let r1 = a.alloc(b"abcdefghij").unwrap();
    let r2 = a.alloc(b"ghij").unwrap();
    assert_ne!(r1.off, r2.off);
    a.free(r1);
    let r3 = a.alloc(b"xy").unwrap();
    assert_eq!(r3.off, r1.off, "freed range is reused");
    assert_eq!(get(&a, r3), b"xy");
    assert_eq!(get(&a, r2), b"ghij");
}

#[test]
fn reuses_a_freed_class_and_splits_larger_blocks() {
    let mut a = NameArena::new(Vec::new());
    let r1 = a.alloc(&[7u8; 16]).unwrap();
    let r2 = a.alloc(&[8u8; 16]).unwrap();
    a.free(r1);
    // Same class: the freed block comes back.
    let r3 = a.alloc(&[9u8; 16]).unwrap();
    assert_eq!(r3.off, r1.off);
    assert_ne!(r3.off, r2.off);
    // Smaller request: the block is split and the remainder stays usable.
    a.free(r2);
    let a1 = a.alloc(&[1u8; 8]).unwrap();
    let a2 = a.alloc(&[2u8; 8]).unwrap();
    assert_eq!(a1.off, r2.off);
    assert_eq!(a2.off, r2.off + 8);
}

#[test]
fn bulk_name_operations_and_hash_match() {
    let mut a = NameArena::new(Vec::new());
    let names: [&[u8]; 4] = [b"alpha", b"alphabet", b"beta", b"zeta"];
    let ranges: Vec<_> = names.iter().map(|n| a.alloc(n).unwrap()).collect();
    let fnv = |name: &[u8]| {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for &b in name {
            h ^= b as u64;
            h = h.wrapping_mul(0x100_0000_01b3);
        }
        h
    };
    for (name, r) in names.iter().zip(&ranges) {
        assert_eq!(a.hash(*r), fnv(name));
        assert_eq!(a.slice_ref(*r), Some(*name));
        assert_eq!(a.cmp(*r, name), core::cmp::Ordering::Equal);
        let mut out = [0u8; 16];
        assert!(a.get(*r, &mut out[..r.len as usize]));
        assert_eq!(&out[..r.len as usize], *name);
    }
    assert_eq!(a.cmp_range(ranges[0], ranges[1]), core::cmp::Ordering::Less);
    assert_eq!(a.cmp_range(ranges[1], ranges[0]), core::cmp::Ordering::Greater);
    assert_eq!(a.cmp_range(ranges[2], ranges[2]), core::cmp::Ordering::Equal);
}

#[test]
fn cmp_orders_names() {
    let mut a = NameArena::new(Vec::new());
    let r = a.alloc(b"abc").unwrap();
    assert_eq!(a.cmp(r, b"abc"), core::cmp::Ordering::Equal);
    assert_eq!(a.cmp(r, b"abd"), core::cmp::Ordering::Less);
    assert_eq!(a.cmp(r, b"ab"), core::cmp::Ordering::Greater);
    assert_eq!(a.cmp(r, b"abb"), core::cmp::Ordering::Greater);
}

struct Limited {
    data: Vec<u8>,
    cap: usize,
}

impl ByteStorage for Limited {
    fn len(&self) -> usize {
        self.data.len()
    }

    fn try_reserve(&mut self, extra: usize) -> Result<()> {
        if self.data.len() + extra > self.cap {
            return Err(Error::NoMem);
        }
        self.data.try_reserve(extra).map_err(|_| Error::NoMem)
    }

    fn resize(&mut self, new_len: usize, value: u8) {
        self.data.resize(new_len, value);
    }

    fn get(&self, off: usize) -> Option<u8> {
        self.data.as_slice().get(off).copied()
    }

    fn set(&mut self, off: usize, value: u8) {
        if let Some(s) = self.data.as_mut_slice().get_mut(off) {
            *s = value;
        }
    }
}

#[test]
fn exhaustion_is_fallible() {
    let mut a = NameArena::new(Limited {
        data: Vec::new(),
        cap: 16,
    });
    let r1 = a.alloc(b"1234567890").unwrap();
    assert_eq!(a.alloc(b"1234567890"), Err(Error::NoMem));
    // The earlier name is intact and its range can be reused.
    let mut out = [0u8; 10];
    assert!(a.get(r1, &mut out));
    assert_eq!(&out, b"1234567890");
    a.free(r1);
    assert!(a.alloc(b"abcdefghij").is_ok());
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: if cfg!(miri) { 8 } else { 128 },
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn random_alloc_free_matches_model(
        ops in prop::collection::vec(
            prop_oneof![
                prop::collection::vec(1u8..=255, 1..=12).prop_map(ModelOp::Alloc),
                (0usize..8).prop_map(ModelOp::FreeAt),
            ],
            0..64,
        )
    ) {
        let mut a = NameArena::new(Vec::new());
        let mut live: Vec<(NameRange, Vec<u8>)> = Vec::new();
        for op in ops {
            match op {
                ModelOp::Alloc(data) => {
                    let r = a.alloc(&data).unwrap();
                    live.push((r, data));
                }
                ModelOp::FreeAt(k) => {
                    if !live.is_empty() {
                        let (r, _) = live.swap_remove(k % live.len());
                        a.free(r);
                    }
                }
            }
            for (r, data) in &live {
                let mut out = vec![0u8; r.len as usize];
                prop_assert!(a.get(*r, &mut out));
                prop_assert_eq!(&out, data, "stored name changed");
            }
            for i in 0..live.len() {
                for j in i + 1..live.len() {
                    let (a1, b1) = (live[i].0, live[j].0);
                    prop_assert!(a1.off + a1.len <= b1.off || b1.off + b1.len <= a1.off,
                        "live ranges overlap");
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
enum ModelOp {
    Alloc(Vec<u8>),
    FreeAt(usize),
}
