//! Hot-path A/B benchmark for fused NamespaceOver operations.
//!
//! Usage: ns_hotpaths <mode> [n] [dirs] [ops] [name_len]
//! Modes: lookup_old lookup_fused open_existing_old open_existing_fused
//!        stat_old stat_fused create_old create_fused
//!        write_size_old write_size_fused
//!
//! Old paths mirror the pre-fusion adapter sequence (lookup + stat + aux +
//! open, or lookup + create); fused paths call the combined Core methods.

use core::hint::black_box;
use core::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use kfs_engine::namespace::{Kind, ROOT};
use kfs_engine_kernel::chunked::{ChunkSource, CHUNK_BYTES};
use kfs_engine_kernel::KernelNamespace;

#[derive(Clone)]
struct LeakSource;

static ALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);

impl ChunkSource for LeakSource {
    fn chunk(&mut self, bytes: usize) -> Option<NonNull<u8>> {
        assert_eq!(bytes, CHUNK_BYTES);
        ALLOC_BYTES.fetch_add(bytes, Ordering::Relaxed);
        let b: &'static mut [u64] = Box::leak(Box::new([0u64; CHUNK_BYTES / 8]));
        NonNull::new(b.as_mut_ptr().cast())
    }
}

type Ns = KernelNamespace<LeakSource, 8, 128, 8, 128, 8, 128>;

fn fmt_name(i: usize, width: usize, out: &mut [u8; 64]) -> &[u8] {
    if width == 10 {
        out[0] = b'f';
        let mut v = i;
        let mut pos = 10;
        while pos > 1 {
            pos -= 1;
            out[pos] = b'0' + (v % 10) as u8;
            v /= 10;
        }
        return &out[..10];
    }
    for b in out[..width].iter_mut() {
        *b = b'x';
    }
    out[0] = b'f';
    let digits = core::cmp::min(6, width - 1);
    let mut v = i;
    let mut pos = 1 + digits;
    while pos > 1 {
        pos -= 1;
        out[pos] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    &out[..width]
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> usize {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x as usize
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).map(String::as_str).unwrap_or("lookup_fused");
    let n: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(100_000);
    let dirs_arg: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(128);
    let ops: usize = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(2_000_000);
    let name_len: usize = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(10).clamp(2, 64);
    let dirs = dirs_arg.max(1).min(n.max(1));

    let mut ns = Ns::new(LeakSource).unwrap();
    let mut dir_inos = Vec::with_capacity(dirs);
    for d in 0..dirs {
        let nm = format!("d{d:05}");
        dir_inos.push(ns.mkdir(ROOT, nm.as_bytes()).unwrap());
    }

    let mut file_inos = Vec::with_capacity(n);
    let mut buf = [0u8; 64];
    let t_build = Instant::now();
    for i in 0..n {
        let dir = dir_inos[i % dirs];
        let nm = fmt_name(i, name_len, &mut buf);
        let ino = ns.create(dir, nm, Kind::File).unwrap();
        file_inos.push(ino);
    }
    let build_ns = t_build.elapsed().as_nanos() as u64;

    let mut rng = Rng(0x1234_5678_9abc_def0);
    let mut sum = 0u64;
    let t = Instant::now();
    match mode {
        "setup" => {}
        "lookup_old" => {
            for _ in 0..ops {
                let i = rng.next() % n;
                let dir = dir_inos[i % dirs];
                let nm = fmt_name(i, name_len, &mut buf);
                let ino = ns.lookup(dir, nm).unwrap().unwrap();
                let st = ns.stat(ino).unwrap();
                let aux = ns.aux(ino).unwrap();
                ns.open(ino).unwrap();
                sum = sum.wrapping_add(ino + st.size + aux + st.nlink as u64);
            }
        }
        "lookup_fused" => {
            for _ in 0..ops {
                let i = rng.next() % n;
                let dir = dir_inos[i % dirs];
                let nm = fmt_name(i, name_len, &mut buf);
                let st = ns.lookup_open(dir, nm).unwrap().unwrap();
                sum = sum.wrapping_add(st.ino + st.size + st.aux as u64 + st.nlink as u64);
            }
        }
        "open_existing_old" => {
            for _ in 0..ops {
                let i = rng.next() % n;
                let dir = dir_inos[i % dirs];
                let nm = fmt_name(i, name_len, &mut buf);
                match ns.lookup(dir, nm).unwrap() {
                    Some(ino) => {
                        let st = ns.stat(ino).unwrap();
                        let aux = ns.aux(ino).unwrap();
                        ns.open(ino).unwrap();
                        sum = sum.wrapping_add(ino + st.size + aux);
                    }
                    None => sum = sum.wrapping_add(1),
                }
            }
        }
        "open_existing_fused" => {
            for _ in 0..ops {
                let i = rng.next() % n;
                let dir = dir_inos[i % dirs];
                let nm = fmt_name(i, name_len, &mut buf);
                let ino = ns.lookup_or_create(dir, nm, Kind::File).unwrap().0;
                let st = ns.open_stat(ino).unwrap().unwrap();
                sum = sum.wrapping_add(st.ino + st.size + st.aux as u64);
            }
        }
        "stat_old" => {
            for _ in 0..ops {
                let ino = file_inos[rng.next() % n];
                let st = ns.stat(ino).unwrap();
                let aux = ns.aux(ino).unwrap();
                ns.open(ino).unwrap();
                sum = sum.wrapping_add(st.size + st.nlink as u64 + aux);
            }
        }
        "stat_fused" => {
            for _ in 0..ops {
                let ino = file_inos[rng.next() % n];
                let st = ns.open_stat(ino).unwrap().unwrap();
                sum = sum.wrapping_add(st.size + st.nlink as u64 + st.aux as u64);
            }
        }
        "create_old" => {
            let dir = ns.mkdir(ROOT, b"create-work").unwrap();
            for k in 0..ops {
                let nm = fmt_name(k & 63, name_len, &mut buf);
                let _ = ns.lookup(dir, nm).unwrap();
                let ino = ns.create(dir, nm, Kind::File).unwrap();
                ns.set_created_meta(ino, 0o644, 1, true).unwrap();
                ns.close(ino).unwrap();
                ns.unlink(dir, nm).unwrap();
                sum = sum.wrapping_add(ino);
            }
        }
        "create_fused" => {
            let dir = ns.mkdir(ROOT, b"create-work").unwrap();
            for k in 0..ops {
                let nm = fmt_name(k & 63, name_len, &mut buf);
                let (ino, _) = ns.lookup_or_create(dir, nm, Kind::File).unwrap();
                ns.set_created_meta(ino, 0o644, 1, true).unwrap();
                ns.close(ino).unwrap();
                ns.unlink(dir, nm).unwrap();
                sum = sum.wrapping_add(ino);
            }
        }
        "write_size_old" => {
            for k in 0..ops {
                let ino = file_inos[rng.next() % n];
                let end = k as u64 + 1;
                if ns.stat(ino).is_some_and(|st| end > st.size) {
                    ns.set_size(ino, end).unwrap();
                }
                sum = sum.wrapping_add(ino);
            }
        }
        "write_size_fused" => {
            for k in 0..ops {
                let ino = file_inos[rng.next() % n];
                let end = k as u64 + 1;
                ns.set_size_if_larger(ino, end).unwrap();
                sum = sum.wrapping_add(ino);
            }
        }
        other => panic!("unknown mode {other}"),
    }
    let elapsed_ns = t.elapsed().as_nanos() as u64;
    black_box(sum);
    let ns_per_op = elapsed_ns as f64 / ops.max(1) as f64;
    println!(
        "mode={mode},n={n},dirs={dirs},ops={ops},ns={elapsed_ns},ns_per_op={ns_per_op:.3},build_ns={build_ns},mem_bytes={}",
        ALLOC_BYTES.load(Ordering::Relaxed)
    );
}
