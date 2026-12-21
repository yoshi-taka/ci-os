#![no_main]

use libfuzzer_sys::fuzz_target;
use tmpdskfs_engine::log::{decode, Rec};

fuzz_target!(|data: &[u8]| {
    if let Ok(d) = decode(data) {
        assert!(d.consumed <= data.len());
        assert!(d.name.len() <= 255);
        assert_eq!(d.consumed, Rec::encoded_len(d.name.len()));
    }
});
