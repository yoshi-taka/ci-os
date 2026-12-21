//! ExtentMap scaling benchmark for 1..100k extents.
//!
//! Usage: extent_bench <lookup|insert_random|overwrite|truncate> <n> [ops]
//! Reports elapsed ns/op, element moves (and moved bytes), memory, and the
//! per-extent map operations measured. No new extent structure is introduced.

use std::hint::black_box;
use std::time::Instant;

use kfs_engine::extent::{Extent, ExtentMap};

struct CountingVec {
    v: Vec<Extent>,
    moved: u64,
}

impl CountingVec {
    fn with_capacity(n: usize) -> Self {
        Self { v: Vec::with_capacity(n), moved: 0 }
    }
    fn len(&self) -> usize { self.v.len() }
    fn get(&self, i: usize) -> Option<Extent> { self.v.get(i).copied() }
    fn set(&mut self, i: usize, e: Extent) { if let Some(s) = self.v.get_mut(i) { *s = e; } }
    fn try_reserve(&mut self, extra: usize) -> Result<(), kfs_engine::Error> {
        self.v.try_reserve(extra).map_err(|_| kfs_engine::Error::NoMem)
    }
    fn insert(&mut self, i: usize, e: Extent) {
        self.moved += (self.v.len() - i) as u64;
        self.v.insert(i, e);
    }
    fn remove(&mut self, i: usize) {
        self.moved += (self.v.len() - 1 - i) as u64;
        self.v.remove(i);
    }
    fn truncate(&mut self, n: usize) {
        if n < self.v.len() {
            self.moved += (self.v.len() - n) as u64;
            self.v.truncate(n);
        }
    }
}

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

impl kfs_engine::extent::ExtentStore for CountingVec {
    type Ctx = ();
    fn len(&self) -> usize { CountingVec::len(self) }
    fn get(&self, i: usize, _ctx: &()) -> Option<Extent> { CountingVec::get(self, i) }
    fn set(&mut self, i: usize, e: Extent, _ctx: &()) { CountingVec::set(self, i, e) }
    fn try_reserve(&mut self, extra: usize, _ctx: &()) -> Result<(), kfs_engine::Error> {
        CountingVec::try_reserve(self, extra)
    }
    fn insert(&mut self, i: usize, e: Extent, _ctx: &()) { CountingVec::insert(self, i, e) }
    fn remove(&mut self, i: usize, _ctx: &()) { CountingVec::remove(self, i) }
    fn truncate(&mut self, n: usize, _ctx: &()) { CountingVec::truncate(self, n) }
}

fn build(n: usize, random: bool, _ops: usize, _mutate: bool) -> (ExtentMap<CountingVec>, u64) {
    let mut map = ExtentMap::from_store(CountingVec::with_capacity(n));
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let t = Instant::now();
    if random {
        let mut slots: Vec<usize> = (0..n).collect();
        for i in (1..n).rev() {
            let j = (rng.next() as usize) % (i + 1);
            slots.swap(i, j);
        }
        for &s in &slots {
            let foff = (s as u64) * 16384;
            // Deliberately non-contiguous data offset so no merge can happen.
            let doff = (s as u64) * 8192;
            map.insert(foff, doff, 4096).unwrap();
        }
    } else {
        for i in 0..n {
            let foff = (i as u64) * 16384;
            let doff = (i as u64) * 8192;
            map.insert(foff, doff, 4096).unwrap();
        }
    }
    let ns = t.elapsed().as_nanos() as u64;
    (map, ns)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).map(String::as_str).unwrap_or("lookup");
    let n: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1000);
    let ops: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(200_000);
    let (mut map, build_ns) = if mode == "insert_random" {
        let t = Instant::now();
        let (m, _) = build(n, true, 0, true);
        (m, t.elapsed().as_nanos() as u64)
    } else {
        build(n, false, ops, false)
    };
    let mut rng = Rng(0x1234_5678_9abc_def0);
    let mut sum = 0u64;
    let t = Instant::now();
    match mode {
        "setup" => {}
        "insert_random" => {
            // Build/timed path is above; reread the store for a stable timing.
        }
        "lookup" => {
            for _ in 0..ops {
                let i = (rng.next() as usize) % n;
                let foff = (i as u64) * 16384 + 128;
                if let Some((d, l)) = map.lookup(foff) {
                    sum = sum.wrapping_add(d + l);
                }
            }
        }
        "overwrite" => {
            for _ in 0..ops {
                let i = (rng.next() as usize) % n;
                let foff = (i as u64) * 16384;
                map.insert(foff, (i as u64) * 8192, 4096).unwrap();
                sum = sum.wrapping_add(i as u64);
            }
        }
        "truncate" => {
            let cut = (n.max(2) / 2) as u64 * 16384;
            for _ in 0..ops {
                map.truncate(cut);
                sum = sum.wrapping_add(cut);
            }
        }
        other => panic!("unknown mode {other}"),
    }
    let elapsed_ns = t.elapsed().as_nanos() as u64;
    black_box(sum);
    let moved = map.store_mut().moved;
    let count = if mode == "insert_random" { n } else { ops };
    let ns_per_op = if count == 0 {
        0.0
    } else if mode == "insert_random" {
        build_ns as f64 / n as f64
    } else {
        elapsed_ns as f64 / ops as f64
    };
    let mem_bytes = map.store_mut().v.capacity() * core::mem::size_of::<Extent>();
    let moved_bytes = moved * core::mem::size_of::<Extent>() as u64;
    println!(
        "mode={mode},n={n},ops={count},ns_per_op={ns_per_op:.3},build_ns={build_ns},moved_elems={moved},moved_bytes={moved_bytes},mem_bytes={mem_bytes}"
    );
}
