//! Log record codec: C-compatible golden vector, round trip, and robustness
//! against arbitrary bytes.

use tmpdskfs_engine::log::{decode, Rec, RecKind, Super, HDR, MAGIC};
use tmpdskfs_engine::Error;
use proptest::prelude::*;

fn kind_strategy() -> impl Strategy<Value = RecKind> {
    prop_oneof![
        Just(RecKind::Create),
        Just(RecKind::Mkdir),
        Just(RecKind::Unlink),
        Just(RecKind::Rmdir),
        Just(RecKind::Rename),
        Just(RecKind::Write),
        Just(RecKind::Truncate),
        Just(RecKind::Setattr),
        Just(RecKind::Link),
    ]
}

fn rec_strategy() -> impl Strategy<Value = (Rec, Vec<u8>)> {
    (
        kind_strategy(),
        any::<u64>(),
        any::<u64>(),
        any::<u64>(),
        any::<u64>(),
        any::<u64>(),
        any::<u32>(),
        any::<u32>(),
        prop::collection::vec(1u8..=255, 0..=16),
    )
        .prop_map(|(kind, ino, parent, foff, doff, len, mode, nlink, name)| {
            let rec = Rec {
                kind,
                ino,
                parent,
                foff,
                doff,
                len,
                mode,
                nlink,
            };
            (rec, name)
        })
}

#[test]
fn wire_format_matches_c_layout() {
    let rec = Rec {
        kind: RecKind::Create,
        ino: 1,
        parent: 1,
        foff: 0,
        doff: 0,
        len: 0,
        mode: 0o100644,
        nlink: 1,
    };
    let mut out = Vec::new();
    rec.encode(b"a", &mut out).unwrap();
    assert_eq!(out.len(), 64);
    let mut want = [0u8; 64];
    want[0..4].copy_from_slice(&MAGIC.to_le_bytes());
    want[4..6].copy_from_slice(&1u16.to_le_bytes());
    want[6..8].copy_from_slice(&1u16.to_le_bytes());
    want[8..16].copy_from_slice(&1u64.to_le_bytes());
    want[16..24].copy_from_slice(&1u64.to_le_bytes());
    want[48..52].copy_from_slice(&0o100644u32.to_le_bytes());
    want[52..56].copy_from_slice(&1u32.to_le_bytes());
    want[56] = b'a';
    assert_eq!(&out[..], &want[..]);
}

#[test]
fn decode_rejects_short_and_bad_magic() {
    assert_eq!(decode(&[]).unwrap_err(), Error::Invalid);
    assert_eq!(decode(&[0u8; HDR]).unwrap_err(), Error::Invalid);
    let mut buf = [0u8; 64];
    buf[0..4].copy_from_slice(&MAGIC.to_le_bytes());
    buf[4..6].copy_from_slice(&1u16.to_le_bytes()); // Create
                                                    // name_len 0, header only: decodes with zero-length name
    let d = decode(&buf[..HDR]).unwrap();
    assert_eq!(d.rec.kind, RecKind::Create);
    assert_eq!(d.name, b"");
    assert_eq!(d.consumed, HDR);
}

#[test]
fn super_round_trip() {
    let mut out = Vec::new();
    Super { root_ino: 7 }.encode(&mut out).unwrap();
    assert_eq!(out.len(), Super::LEN);
    assert_eq!(Super::decode(&out).unwrap(), Super { root_ino: 7 });
    out[0] ^= 0xff;
    assert_eq!(Super::decode(&out).unwrap_err(), Error::Invalid);
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: if cfg!(miri) { 8 } else { 256 },
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn record_round_trip((rec, name) in rec_strategy()) {
        let mut out = Vec::new();
        rec.encode(&name, &mut out).unwrap();
        prop_assert_eq!(out.len(), Rec::encoded_len(name.len()));
        let d = decode(&out).unwrap();
        prop_assert_eq!(d.rec, rec);
        prop_assert_eq!(d.name, &name[..]);
        prop_assert_eq!(d.consumed, out.len());
    }

    #[test]
    fn arbitrary_bytes_never_panic(data in prop::collection::vec(any::<u8>(), 0..256)) {
        if let Ok(d) = decode(&data) {
            prop_assert!(d.consumed <= data.len());
            prop_assert!(d.name.len() <= 255);
            prop_assert_eq!(d.consumed, Rec::encoded_len(d.name.len()));
        }
    }
}
