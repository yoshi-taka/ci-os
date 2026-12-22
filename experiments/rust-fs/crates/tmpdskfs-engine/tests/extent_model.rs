//! Model-based property tests: the extent map must agree with a byte-granular
//! reference model after every operation.

use tmpdskfs_engine::extent::{Extent, ExtentMap};
use proptest::prelude::*;

const MAX: usize = 512;

#[derive(Clone, Debug)]
enum Op {
    Insert { foff: u64, doff: u64, len: u64 },
    Punch { start: u64, end: u64 },
    Truncate(u64),
}

fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0..MAX as u64, 0..MAX as u64, 1..64u64).prop_map(|(foff, doff, len)| Op::Insert {
            foff,
            doff,
            len
        }),
        (0..MAX as u64, 0..MAX as u64).prop_map(|(start, end)| Op::Punch { start, end }),
        (0..MAX as u64).prop_map(Op::Truncate),
    ]
}

fn model_insert(model: &mut [Option<u64>], foff: u64, doff: u64, len: u64) {
    for i in 0..len {
        let off = (foff + i) as usize;
        if off < model.len() {
            model[off] = Some(doff + i);
        }
    }
}

fn check_model(map: &ExtentMap<Vec<Extent>>, model: &[Option<u64>]) {
    for off in 0..model.len() as u64 {
        match (map.lookup(off), model[off as usize]) {
            (Some((d, _)), Some(m)) => assert_eq!(d, m, "lookup at {off}"),
            (None, None) => {}
            (a, b) => panic!("lookup at {off}: engine {a:?}, model {b:?}"),
        }
    }

    let mut pos = 0;
    for seg in map.segments(0, MAX as u64) {
        assert_eq!(seg.foff, pos, "segments must cover the range contiguously");
        assert!(seg.len > 0);
        for i in 0..seg.len {
            let off = (seg.foff + i) as usize;
            if off >= model.len() {
                break;
            }
            match seg.doff {
                Some(d) => assert_eq!(model[off], Some(d + i), "segment at {off}"),
                None => assert_eq!(model[off], None, "hole at {off}"),
            }
        }
        pos += seg.len;
    }
    assert_eq!(pos, MAX as u64);
}

fn check_shape(map: &ExtentMap<Vec<Extent>>) {
    let extents: Vec<_> = map.extents().collect();
    for w in extents.windows(2) {
        assert!(w[0].foff + w[0].len <= w[1].foff, "extents overlap");
    }
    for e in &extents {
        assert!(e.len > 0);
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: if cfg!(miri) { 8 } else { 256 },
        // File persistence calls getcwd, which Miri's isolation rejects.
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn matches_model(ops in prop::collection::vec(op_strategy(), 0..64)) {
        let mut map = ExtentMap::new();
        let mut model: Vec<Option<u64>> = vec![None; MAX];
        for op in ops {
            match op {
                Op::Insert { foff, doff, len } => {
                    map.insert(foff, doff, len).unwrap();
                    model_insert(&mut model, foff, doff, len);
                }
                Op::Punch { start, end } => {
                    map.punch(start, end).unwrap();
                    let end = (end as usize).min(model.len());
                    for slot in &mut model[(start as usize).min(end)..end] {
                        *slot = None;
                    }
                }
                Op::Truncate(size) => {
                    map.truncate(size);
                    model.truncate(size as usize);
                }
            }
            check_model(&map, &model);
            check_shape(&map);
        }
    }
}

#[test]
fn overflow_is_rejected_without_change() {
    let mut map = ExtentMap::new();
    map.insert(0, 0, 16).unwrap();
    let before: Vec<_> = map.extents().collect();
    assert!(map.insert(u64::MAX - 3, 0, 8).is_err());
    assert!(map.insert(0, u64::MAX - 3, 8).is_err());
    assert_eq!(map.extents().collect::<Vec<_>>(), before);
}

#[test]
fn fuzz_crash_replay() {
    // Input [10, 0xff x 10] from the extent_ops fuzzer: one insert at the
    // end of the span with a large data offset and a 64-byte extent.
    let doff = u32::MAX as u64;
    let mut map = ExtentMap::new();
    map.insert(511, doff, 64).unwrap();
    assert_eq!(map.lookup(511), Some((doff, 64)));
    let segs: Vec<_> = map.segments(0, 512).collect();
    let last = segs.last().unwrap();
    assert_eq!((last.foff, last.len, last.doff), (511, 1, Some(doff)));
}

#[test]
fn zero_length_is_a_noop() {
    let mut map = ExtentMap::new();
    map.insert(4, 8, 0).unwrap();
    assert!(map.is_empty());
}

#[test]
fn append_and_contiguous_extension_merge() {
    let mut map = ExtentMap::new();
    map.insert(0, 100, 4096).unwrap();
    map.insert(4096, 4196, 4096).unwrap();
    assert_eq!(map.len(), 1);
    assert_eq!(map.lookup(8191), Some((8291, 1)));
    // A non-contiguous append stays a separate extent; a later overwrite
    // still wins over the appended mapping.
    map.insert(16384, 9000, 4096).unwrap();
    assert_eq!(map.len(), 2);
    map.insert(4096, 50000, 10).unwrap();
    assert_eq!(map.lookup(4096), Some((50000, 10)));
    assert_eq!(map.lookup(4106), Some((4206, 4096 - 10)));
    assert_eq!(map.lookup(16384), Some((9000, 4096)));
}
