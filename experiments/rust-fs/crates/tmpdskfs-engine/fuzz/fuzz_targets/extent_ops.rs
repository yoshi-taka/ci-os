#![no_main]

use libfuzzer_sys::fuzz_target;
use tmpdskfs_engine::extent::ExtentMap;

const SPAN: u64 = 512;

fuzz_target!(|data: &[u8]| {
    let mut map = ExtentMap::new();
    for op in data.chunks(9) {
        if op.len() < 9 {
            break;
        }
        let a = u32::from_le_bytes([op[1], op[2], op[3], op[4]]) as u64;
        let b = u32::from_le_bytes([op[5], op[6], op[7], op[8]]) as u64;
        if op[0] & 1 == 0 {
            // Errors are allowed (overflow); the map must stay consistent.
            let _ = map.insert(a % SPAN, b, (b % 64) + 1);
        } else {
            map.truncate(a % (SPAN + 1));
        }

        let extents: Vec<_> = map.extents().collect();
        for w in extents.windows(2) {
            assert!(w[0].foff + w[0].len <= w[1].foff, "overlapping extents");
        }
        let mut pos = 0;
        for seg in map.segments(0, SPAN) {
            assert_eq!(seg.foff, pos, "segments must cover contiguously");
            assert!(seg.len > 0);
            if let Some(d) = seg.doff {
                for i in 0..seg.len {
                    match map.lookup(seg.foff + i) {
                        Some((d2, avail)) => {
                            assert_eq!(d2, d + i, "data offset mismatch");
                            assert!(avail >= seg.len - i, "mapping shorter than segment");
                        }
                        None => panic!("segment byte not mapped"),
                    }
                }
            } else {
                for i in 0..seg.len {
                    assert_eq!(map.lookup(seg.foff + i), None, "hole must not be mapped");
                }
            }
            pos += seg.len;
        }
        assert_eq!(pos, SPAN, "segments must cover the whole range");
    }
});
