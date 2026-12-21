//! Working-set lookup latency curve for the Core Engine namespace.
//!
//! Usage: ns_ws <random|sequential|local|ino> <n> <dirs> <ops> [name_len]
//! `ino` is the random Child-only lookup (no Node fetch/open); the other
//! modes return Stat through `lookup_open`. Outputs ns/op and actual allocated metadata bytes for the requested entry
//! count. This deliberately reports latency and working-set size rather than
//! guessing unavailable L2/LLC miss counts.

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
    for b in out[..width].iter_mut() {
        *b = b'x';
    }
    out[0] = b'f';
    let mut v = i;
    let mut pos = width;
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
    let mode = args.get(1).map(String::as_str).unwrap_or("random");
    let n: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(100_000);
    let dirs_arg: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(128);
    let ops: usize = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(2_000_000);
    let name_len: usize = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(10).clamp(2, 32);
    let dirs = dirs_arg.max(1).min(n.max(1));

    let mut ns = Ns::new(LeakSource).unwrap();
    let mut dir_inos = Vec::with_capacity(dirs);
    for d in 0..dirs {
        let nm = format!("d{d:05}");
        dir_inos.push(ns.mkdir(ROOT, nm.as_bytes()).unwrap());
    }
    let mut buf = [0u8; 64];
    let t_build = Instant::now();
    for i in 0..n {
        let dir = dir_inos[i % dirs];
        let nm = fmt_name(i, name_len, &mut buf);
        ns.create(dir, nm, Kind::File).unwrap();
    }
    let build_ns = t_build.elapsed().as_nanos() as u64;

    let mut rng = Rng(0x1234_5678_9abc_def0);
    let hot = core::cmp::max(1, n / 16);
    let mut sum = 0u64;
    let t = Instant::now();
    let ino_only = mode == "ino";
    for k in 0..ops {
        let i = match mode {
            "sequential" => k % n,
            "local" => {
                if rng.next() % 10 < 9 {
                    rng.next() % hot
                } else {
                    rng.next() % n
                }
            }
            "random" | "ino" => rng.next() % n,
            other => panic!("unknown mode {other}"),
        };
        let dir = dir_inos[i % dirs];
        let nm = fmt_name(i, name_len, &mut buf);
        if ino_only {
            let ino = ns.lookup(dir, nm).unwrap().unwrap();
            sum = sum.wrapping_add(ino);
        } else {
            let ino = ns.lookup(dir, nm).unwrap().unwrap();
            let st = ns.stat(ino).unwrap();
            sum = sum.wrapping_add(st.ino + st.size);
        }
    }
    let elapsed_ns = t.elapsed().as_nanos() as u64;
    black_box(sum);
    let ns_per_op = elapsed_ns as f64 / ops.max(1) as f64;
    println!(
        "mode={mode},n={n},dirs={dirs},ops={ops},name_len={name_len},ns={elapsed_ns},ns_per_op={ns_per_op:.3},build_ns={build_ns},mem_bytes={}",
        ALLOC_BYTES.load(Ordering::Relaxed)
    );
}
