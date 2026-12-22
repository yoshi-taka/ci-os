//! Property tests for the namespace engine: random operations must keep the
//! tree invariants (sorted unique entries, parent links, nlink accounting,
//! reachable nodes alive).

use std::collections::BTreeMap;

use tmpdskfs_engine::namespace::{Ino, Kind, Namespace, ROOT};
use proptest::prelude::*;

#[derive(Clone, Debug)]
enum Op {
    Create {
        dir: u64,
        name: u8,
        dir_kind: bool,
    },
    Unlink {
        dir: u64,
        name: u8,
    },
    Rmdir {
        dir: u64,
        name: u8,
    },
    Rename {
        from: u64,
        name: u8,
        to: u64,
        new: u8,
    },
    Link {
        src: u64,
        dir: u64,
        name: u8,
    },
    Open {
        ino: u64,
    },
    Close {
        ino: u64,
    },
}

fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        (1..=8u64, b'a'..=b'd', any::<bool>()).prop_map(|(dir, name, dir_kind)| Op::Create {
            dir,
            name,
            dir_kind
        }),
        (1..=8u64, b'a'..=b'd').prop_map(|(dir, name)| Op::Unlink { dir, name }),
        (1..=8u64, b'a'..=b'd').prop_map(|(dir, name)| Op::Rmdir { dir, name }),
        (1..=8u64, b'a'..=b'd', 1..=8u64, b'a'..=b'd').prop_map(|(from, name, to, new)| {
            Op::Rename {
                from,
                name,
                to,
                new,
            }
        }),
        (1..=8u64, 1..=8u64, b'a'..=b'd').prop_map(|(src, dir, name)| Op::Link { src, dir, name }),
        (1..=8u64).prop_map(|ino| Op::Open { ino }),
        (1..=8u64).prop_map(|ino| Op::Close { ino }),
    ]
}

fn check(n: &Namespace) {
    let mut entries: BTreeMap<Ino, u32> = BTreeMap::new();
    let mut stack = vec![ROOT];

    while let Some(ino) = stack.pop() {
        let st = n.stat(ino).expect("reachable node must be alive");
        if st.kind == Kind::Dir {
            let mut names: Vec<Vec<u8>> = Vec::new();
            let mut subdirs = 0;
            for (name, child) in n.readdir(ino).unwrap() {
                names.push(n.stored_view(&name).unwrap().to_vec());
                let cst = n.stat(child).expect("child must be alive");
                if cst.kind == Kind::Dir {
                    assert_eq!(cst.parent, ino, "parent link");
                }
                if cst.kind == Kind::Dir {
                    subdirs += 1;
                }
                *entries.entry(child).or_default() += 1;
                stack.push(child);
            }
            let mut unique = names.clone();
            unique.sort();
            unique.dedup();
            assert_eq!(unique.len(), names.len(), "children must be unique");
            assert_eq!(st.nlink, 2 + subdirs, "dir nlink = 2 + subdirs");
        }
    }
    for (ino, count) in entries {
        let st = n.stat(ino).unwrap();
        if st.kind != Kind::Dir {
            assert_eq!(st.nlink, count, "file nlink = number of entries");
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: if cfg!(miri) { 8 } else { 256 },
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn random_ops_keep_invariants(ops in prop::collection::vec(op_strategy(), 0..64)) {
        let mut n = Namespace::new().unwrap();
        let mut opened: Vec<Ino> = Vec::new();
        for op in ops {
            match op {
                Op::Create { dir, name, dir_kind } => {
                    let name = [name];
                    if dir_kind {
                        let _ = n.mkdir(dir, &name);
                    } else {
                        let _ = n.create(dir, &name, Kind::File);
                    }
                }
                Op::Unlink { dir, name } => { let _ = n.unlink(dir, &[name]); }
                Op::Rmdir { dir, name } => { let _ = n.rmdir(dir, &[name]); }
                Op::Rename { from, name, to, new } =>
                    { let _ = n.rename(from, &[name], to, &[new]); }
                Op::Link { src, dir, name } => { let _ = n.link(src, dir, &[name]); }
                Op::Open { ino } => { if n.open(ino).is_ok() { opened.push(ino); } }
                Op::Close { ino } => {
                    if let Some(i) = opened.iter().position(|&x| x == ino) {
                        opened.remove(i);
                        n.close(ino).unwrap();
                    }
                }
            }
            check(&n);
        }
        // Drop remaining opens. ino reuse makes exact bookkeeping here noisy;
        // the invariants checked above are the actual property.
        for ino in opened {
            let _ = n.close(ino);
        }
    }
}
