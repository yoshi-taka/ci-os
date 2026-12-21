//! Working-set lookup benchmark using real CI name-length distributions.
//! Usage: ns_ws_dist <npm|pnpm|cargo> <random|sequential|local|ino> <n> <ops> [dist.csv]
//! Default operation is lookup (Child-only) followed by stat (Node access).

use core::hint::black_box;
use core::ptr::NonNull;
use std::collections::HashSet;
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
const ALPHA: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}
fn load_dist(path: &str, workload: &str) -> Vec<(usize, u64)> {
    let txt = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    let mut out = Vec::new();
    for line in txt.lines().skip(1) {
        let f: Vec<&str> = line.split(',').collect();
        if f.len() < 3 || f[0] != workload {
            continue;
        }
        let len: usize = f[1].parse().unwrap_or(0);
        let cnt: u64 = f[2].trim().parse().unwrap_or(0);
        if len >= 1 && len <= 64 && cnt > 0 {
            out.push((len, cnt));
        }
    }
    out.sort();
    assert!(!out.is_empty(), "no distribution for {workload}");
    out
}
fn sample_name(dist: &[(usize, u64)], total: u64, rng: &mut Rng) -> Vec<u8> {
    let pick = rng.next() % total;
    let mut acc = 0;
    let mut len = 8;
    for &(l, c) in dist {
        acc += c;
        if pick < acc {
            len = l;
            break;
        }
    }
    let mut nm = vec![0u8; len];
    for b in nm.iter_mut() {
        *b = ALPHA[(rng.next() as usize) % ALPHA.len()];
    }
    nm
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let workload = args.get(1).map(String::as_str).unwrap_or("cargo");
    let mode = args.get(2).map(String::as_str).unwrap_or("random");
    let n: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(100_000);
    let ops: usize = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(500_000);
    let dist_path = args.get(5).map(String::as_str)
        .unwrap_or("results/fs-body/workloads-names.csv");
    let dist = load_dist(dist_path, workload);
    let total: u64 = dist.iter().map(|x| x.1).sum();
    let dirs = core::cmp::max(1, core::cmp::min(128, n / 100));
    let mut ns = Ns::new(LeakSource).unwrap();
    let mut dir_inos = Vec::with_capacity(dirs);
    for d in 0..dirs {
        let nm = format!("d{d:05}");
        dir_inos.push(ns.mkdir(ROOT, nm.as_bytes()).unwrap());
    }
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut names: Vec<Vec<Vec<u8>>> = vec![Vec::new(); dirs];
    let mut seen: Vec<HashSet<Vec<u8>>> = vec![HashSet::new(); dirs];
    let t_build = Instant::now();
    for i in 0..n {
        let d = i % dirs;
        let nm = loop {
            let cand = sample_name(&dist, total, &mut rng);
            if seen[d].insert(cand.clone()) {
                ns.create(dir_inos[d], &cand, Kind::File).unwrap();
                break cand;
            }
        };
        names[d].push(nm);
    }
    let build_ns = t_build.elapsed().as_nanos() as u64;
    let mut rng = Rng(0x1234_5678_9abc_def0);
    let hot = core::cmp::max(1, n / 16);
    let ino_only = mode == "ino";
    let mut sum = 0u64;
    let t = Instant::now();
    for k in 0..ops {
        let i = match mode {
            "sequential" => k % n,
            "local" => {
                if rng.next() % 10 < 9 { (rng.next() as usize) % hot } else { (rng.next() as usize) % n }
            }
            "random" | "ino" => (rng.next() as usize) % n,
            other => panic!("unknown mode {other}"),
        };
        let d = i % dirs;
        let idx = i / dirs;
        let nm = &names[d][idx];
        let ino = ns.lookup(dir_inos[d], nm).unwrap().unwrap();
        if ino_only {
            sum = sum.wrapping_add(ino);
        } else {
            let st = ns.stat(ino).unwrap();
            sum = sum.wrapping_add(st.ino + st.size);
        }
    }
    let elapsed_ns = t.elapsed().as_nanos() as u64;
    black_box(sum);
    let ns_per_op = elapsed_ns as f64 / ops.max(1) as f64;
    println!(
        "workload={workload},mode={mode},n={n},dirs={dirs},ops={ops},ns_per_op={ns_per_op:.3},build_ns={build_ns},mem_bytes={}",
        ALLOC_BYTES.load(Ordering::Relaxed)
    );
}
