//! Real Core Engine layout benchmark (fixed inline vs packed records).
//!
//! Uses the production `KernelNamespace` / `PackedNamespaceOver` and kernel
//! `ChunkedVec` storage with a leaking source that counts every 4 KiB chunk.
//! No VFS adapter is involved.
//!
//! Usage: ns_engine <fixed16|packed> <build|lookup|readdir|rename|unlink|churn>
//!                  <workload> <n> [ops] [dist.csv]

use core::mem::MaybeUninit;
use core::ptr::NonNull;
use std::collections::HashSet;
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use tmpdskfs_engine::namespace::{
    Kind, PackedNamespaceOver, RecordArena, Stats, ROOT,
};
use tmpdskfs_engine_kernel::chunked::{ChunkSource, ChunkedVec, CHUNK_BYTES};
use tmpdskfs_engine_kernel::{ChunkedNodes, ChunkedSlots, KernelNamespace};

const NS_INLINE: usize = 8;
const NS_INDEX: usize = 128;
const DIR_ENTRIES: usize = 32;

static ALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone)]
struct LeakSource;

impl ChunkSource for LeakSource {
    fn chunk(&mut self, bytes: usize) -> Option<NonNull<u8>> {
        assert_eq!(bytes, CHUNK_BYTES);
        ALLOC_BYTES.fetch_add(bytes, Ordering::Relaxed);
        let b: &'static mut [u64] = Box::leak(Box::new([0u64; CHUNK_BYTES / 8]));
        NonNull::new(b.as_mut_ptr().cast())
    }
}

type FixedNs = KernelNamespace<
    LeakSource,
    NS_INLINE,
    NS_INDEX,
    NS_INLINE,
    NS_INDEX,
    NS_INLINE,
    NS_INDEX,
>;

type PackedNs = PackedNamespaceOver<
    ChunkedNodes<LeakSource, NS_INLINE, NS_INDEX>,
    ChunkedSlots<LeakSource, NS_INLINE, NS_INDEX>,
    ChunkedVec<LeakSource, u8, NS_INLINE, NS_INDEX>,
>;

#[derive(Default)]
struct Extra {
    table_slots: usize,
    record_live_bytes: u64,
    record_arena_bytes: usize,
    record_free_blocks: usize,
    record_free_bytes: usize,
    record_allocs: u64,
    record_reuses: u64,
    record_frees: u64,
    name_arena_bytes: usize,
    name_free_blocks: usize,
    name_free_bytes: usize,
}

trait BenchNs {
    fn op_new(src: LeakSource) -> Self;
    fn op_mkdir(&mut self, dir: u64, name: &[u8]) -> tmpdskfs_engine::Result<u64>;
    fn op_create(&mut self, dir: u64, name: &[u8], kind: Kind) -> tmpdskfs_engine::Result<u64>;
    fn op_lookup(&self, dir: u64, name: &[u8]) -> tmpdskfs_engine::Result<Option<u64>>;
    fn op_rename(&mut self, od: u64, on: &[u8], nd: u64, nn: &[u8]) -> tmpdskfs_engine::Result<()>;
    fn op_unlink(&mut self, dir: u64, name: &[u8]) -> tmpdskfs_engine::Result<()>;
    fn op_readdir(&self, dir: u64) -> tmpdskfs_engine::Result<u64>;
    fn op_stats(&self) -> Stats;
    fn op_extra(&self) -> Extra;
}

impl BenchNs for FixedNs {
    fn op_new(src: LeakSource) -> Self {
        FixedNs::new(src).unwrap()
    }
    fn op_mkdir(&mut self, dir: u64, name: &[u8]) -> tmpdskfs_engine::Result<u64> {
        self.mkdir(dir, name)
    }
    fn op_create(&mut self, dir: u64, name: &[u8], kind: Kind) -> tmpdskfs_engine::Result<u64> {
        self.create(dir, name, kind)
    }
    fn op_lookup(&self, dir: u64, name: &[u8]) -> tmpdskfs_engine::Result<Option<u64>> {
        self.lookup(dir, name)
    }
    fn op_rename(&mut self, od: u64, on: &[u8], nd: u64, nn: &[u8]) -> tmpdskfs_engine::Result<()> {
        self.rename(od, on, nd, nn)
    }
    fn op_unlink(&mut self, dir: u64, name: &[u8]) -> tmpdskfs_engine::Result<()> {
        self.unlink(dir, name)
    }
    fn op_readdir(&self, dir: u64) -> tmpdskfs_engine::Result<u64> {
        let mut sum = 0u64;
        let ns = self;
        ns.readdir_ranges(dir, |_slot, ino, _kind, c| {
            sum = sum.wrapping_add(ino);
            if let Some(s) = c.inline_name() {
                sum = sum.wrapping_add(s.len() as u64);
                if let Some(&b) = s.first() {
                    sum = sum.wrapping_add(b as u64);
                }
            } else if let Some(r) = c.arena_range() {
                sum = sum.wrapping_add(r.len as u64);
                if let Some(s) = ns.name_slice(r) {
                    if let Some(&b) = s.first() {
                        sum = sum.wrapping_add(b as u64);
                    }
                } else {
                    let mut buf = [0u8; 255];
                    if ns.name(r, &mut buf[..r.len as usize]) {
                        sum = sum.wrapping_add(buf[0] as u64);
                    }
                }
            }
            true
        })?;
        Ok(sum)
    }
    fn op_stats(&self) -> Stats {
        self.stats()
    }
    fn op_extra(&self) -> Extra {
        let (name_arena_bytes, name_free_blocks, name_free_bytes) = self.name_memory();
        Extra {
            table_slots: self.tables().arena().0,
            name_arena_bytes,
            name_free_blocks,
            name_free_bytes,
            ..Extra::default()
        }
    }
}

impl BenchNs for PackedNs {
    fn op_new(src: LeakSource) -> Self {
        let nodes = ChunkedNodes::new(src.clone());
        let tables = ChunkedSlots::new(src.clone());
        let arena = ChunkedVec::<LeakSource, u8, NS_INLINE, NS_INDEX>::new(src);
        PackedNs::with_stores(nodes, tables, RecordArena::new(arena)).unwrap()
    }
    fn op_mkdir(&mut self, dir: u64, name: &[u8]) -> tmpdskfs_engine::Result<u64> {
        self.mkdir(dir, name)
    }
    fn op_create(&mut self, dir: u64, name: &[u8], kind: Kind) -> tmpdskfs_engine::Result<u64> {
        self.create(dir, name, kind)
    }
    fn op_lookup(&self, dir: u64, name: &[u8]) -> tmpdskfs_engine::Result<Option<u64>> {
        self.lookup(dir, name)
    }
    fn op_rename(&mut self, od: u64, on: &[u8], nd: u64, nn: &[u8]) -> tmpdskfs_engine::Result<()> {
        self.rename(od, on, nd, nn)
    }
    fn op_unlink(&mut self, dir: u64, name: &[u8]) -> tmpdskfs_engine::Result<()> {
        self.unlink(dir, name)
    }
    fn op_readdir(&self, dir: u64) -> tmpdskfs_engine::Result<u64> {
        let mut sum = 0u64;
        self.readdir_visit(dir, 0, |_slot, ino, _kind, pn| {
            sum = sum.wrapping_add(ino);
            if let Some(s) = self.packed_name_slice(&pn) {
                sum = sum.wrapping_add(s.len() as u64);
                if let Some(&b) = s.first() {
                    sum = sum.wrapping_add(b as u64);
                }
            } else {
                let mut buf = [0u8; 255];
                if self.packed_name_copy(&pn, &mut buf[..pn.len()]) {
                    sum = sum.wrapping_add(buf[0] as u64);
                }
            }
            true
        })?;
        Ok(sum)
    }
    fn op_stats(&self) -> Stats {
        self.stats()
    }
    fn op_extra(&self) -> Extra {
        let (allocs, reuses, frees) = self.record_stats();
        let (live, arena, blocks, free_bytes) = self.record_memory();
        Extra {
            table_slots: self.tables().slots(),
            record_live_bytes: live,
            record_arena_bytes: arena,
            record_free_blocks: blocks,
            record_free_bytes: free_bytes,
            record_allocs: allocs,
            record_reuses: reuses,
            record_frees: frees,
            ..Extra::default()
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

const ALPHA: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

fn load_dist(path: &str, workload: &str) -> Vec<(usize, u64)> {
    let txt = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("read {path}: {e}"));
    let mut out = Vec::new();
    for line in txt.lines().skip(1) {
        let f: Vec<&str> = line.split(',').collect();
        if f.len() < 3 || f[0] != workload {
            continue;
        }
        let len: usize = f[1].parse().unwrap_or(0);
        let cnt: u64 = f[2].parse().unwrap_or(0);
        if len >= 1 && len <= 64 && cnt > 0 {
            out.push((len, cnt));
        }
    }
    assert!(!out.is_empty(), "no distribution for {workload}");
    out.sort();
    out
}

fn gen_name(rng: &mut Rng, len: usize) -> Vec<u8> {
    let mut nm = vec![0u8; len];
    for b in nm.iter_mut() {
        *b = ALPHA[(rng.next() as usize) % ALPHA.len()];
    }
    nm
}

fn pick_len(rng: &mut Rng, dist: &[(usize, u64)], total: u64) -> usize {
    let pick = rng.next() % total;
    let mut acc = 0u64;
    for &(l, c) in dist {
        acc += c;
        if pick < acc {
            return l;
        }
    }
    dist[0].0
}

fn gen_dirs(
    dist: &[(usize, u64)],
    n: usize,
    seed: u64,
) -> (Vec<Vec<Vec<u8>>>, Vec<Vec<Vec<u8>>>) {
    let total: u64 = dist.iter().map(|x| x.1).sum();
    let ndirs = (n + DIR_ENTRIES - 1) / DIR_ENTRIES;
    let mut rng = Rng(seed);
    let mut dirs = Vec::with_capacity(ndirs);
    let mut renamed = Vec::with_capacity(ndirs);
    for d in 0..ndirs {
        let count = if d + 1 == ndirs {
            n - d * DIR_ENTRIES
        } else {
            DIR_ENTRIES
        };
        let mut seen = HashSet::new();
        let mut names = Vec::with_capacity(count);
        while names.len() < count {
            let len = pick_len(&mut rng, dist, total);
            let nm = gen_name(&mut rng, len);
            if seen.insert(nm.clone()) {
                names.push(nm);
            }
        }
        let mut rseen = HashSet::new();
        let mut rnames = Vec::with_capacity(count);
        while rnames.len() < count {
            let len = pick_len(&mut rng, dist, total);
            let nm = gen_name(&mut rng, len);
            if rseen.insert(nm.clone()) {
                rnames.push(nm);
            }
        }
        dirs.push(names);
        renamed.push(rnames);
    }
    (dirs, renamed)
}

fn build<B: BenchNs>(ns: &mut B, dirs: &[Vec<Vec<u8>>]) -> (Vec<u64>, u64) {
    let mut dir_inos = Vec::with_capacity(dirs.len());
    for d in 0..dirs.len() {
        let nm = format!("d{d:05}");
        dir_inos.push(ns.op_mkdir(ROOT, nm.as_bytes()).unwrap());
    }
    let t = Instant::now();
    for (d, names) in dirs.iter().enumerate() {
        for name in names {
            ns.op_create(dir_inos[d], name, Kind::File).unwrap();
        }
    }
    let build_ns = t.elapsed().as_nanos() as u64;
    (dir_inos, build_ns)
}

fn print_line(
    layout: &str,
    mode: &str,
    workload: &str,
    n: usize,
    dirs: usize,
    ops: u64,
    ns: u64,
    build_ns: u64,
    st: &Stats,
    ex: &Extra,
    struct_bytes: u64,
) {
    let source = ALLOC_BYTES.load(Ordering::Relaxed) as u64;
    println!(
        "layout={layout},mode={mode},workload={workload},n={n},dirs={dirs},ops={ops},\
         ns={ns},ns_per_op={:.3},build_ns={build_ns},mem_bytes={},struct_bytes={struct_bytes},\
         table_slots={},record_live_bytes={},record_arena_bytes={},record_free_blocks={},\
         record_free_bytes={},record_allocs={},record_reuses={},record_frees={},\
         rehashes={},inserts={},removes={},probes={},lookups={},probes_max={},\
         name_arena_bytes={},name_free_blocks={},name_free_bytes={}",
        ns as f64 / ops.max(1) as f64,
        source,
        ex.table_slots,
        ex.record_live_bytes,
        ex.record_arena_bytes,
        ex.record_free_blocks,
        ex.record_free_bytes,
        ex.record_allocs,
        ex.record_reuses,
        ex.record_frees,
        st.rehashes,
        st.inserts,
        st.removes,
        st.probes,
        st.lookups,
        st.probes_max,
        ex.name_arena_bytes,
        ex.name_free_blocks,
        ex.name_free_bytes,
    );
}

fn run<B: BenchNs>(
    layout: &str,
    mode: &str,
    workload: &str,
    n: usize,
    dirs_in: &[Vec<Vec<u8>>],
    renamed: &[Vec<Vec<u8>>],
    ops_arg: u64,
) {
    let mut ns = B::op_new(LeakSource);
    let struct_bytes = core::mem::size_of::<B>() as u64;
    let (dir_inos, build_ns) = build(&mut ns, dirs_in);
    let dirs = dir_inos.len();
    let mut ops = n as u64;
    let elapsed;
    let mut sum = 0u64;
    let before = ns.op_stats();

    match mode {
        "build" => {
            elapsed = build_ns;
            ops = n as u64;
        }
        "lookup" => {
            let rounds = (ops_arg / n.max(1) as u64).max(1).min(10_000);
            ops = rounds * n as u64;
            let mut x = 0x9e37_79b9_7f4a_7c15u64;
            let t = Instant::now();
            for _ in 0..rounds {
                for _i in 0..n {
                    x ^= x << 7;
                    x ^= x >> 9;
                    x ^= x << 8;
                    let d = (x as usize) % dirs_in.len();
                    let k = (x as usize >> 16) % dirs_in[d].len();
                    sum = sum.wrapping_add(
                        ns.op_lookup(dir_inos[d], &dirs_in[d][k])
                            .unwrap()
                            .unwrap_or(0),
                    );
                }
            }
            elapsed = t.elapsed().as_nanos() as u64;
        }
        "readdir" => {
            let rounds = (ops_arg / n.max(1) as u64).max(1).min(10_000);
            ops = rounds * n as u64;
            let t = Instant::now();
            for _ in 0..rounds {
                for &d in &dir_inos {
                    sum = sum.wrapping_add(ns.op_readdir(d).unwrap());
                }
            }
            elapsed = t.elapsed().as_nanos() as u64;
        }
        "rename" => {
            let t = Instant::now();
            for (d, names) in dirs_in.iter().enumerate() {
                for (k, name) in names.iter().enumerate() {
                    ns.op_rename(dir_inos[d], name, dir_inos[d], &renamed[d][k])
                        .unwrap();
                }
            }
            elapsed = t.elapsed().as_nanos() as u64;
        }
        "unlink" => {
            let t = Instant::now();
            for (d, names) in dirs_in.iter().enumerate() {
                for name in names {
                    ns.op_unlink(dir_inos[d], name).unwrap();
                }
            }
            elapsed = t.elapsed().as_nanos() as u64;
        }
        "churn" => {
            // Create/unlink a rotating set of real-distribution names; the
            // record and slot arenas must reuse space instead of growing.
            let rounds = ops_arg.max(n as u64).min(20_000_000);
            ops = rounds;
            let cd = ns.op_mkdir(ROOT, b"churn").unwrap();
            let pool: Vec<Vec<u8>> = (0..256)
                .map(|i| {
                    let mut v = format!("churn-{i:04}-").into_bytes();
                    let extra = i % 40;
                    v.extend(std::iter::repeat_n(b'x', extra));
                    v
                })
                .collect();
            let t = Instant::now();
            for i in 0..rounds as usize {
                let nm = &pool[i % pool.len()];
                let ino = ns.op_create(cd, nm, Kind::File).unwrap();
                sum = sum.wrapping_add(ino);
                ns.op_unlink(cd, nm).unwrap();
            }
            elapsed = t.elapsed().as_nanos() as u64;
        }
        other => panic!("unknown mode {other}"),
    }
    black_box(sum);
    let after = ns.op_stats();
    let st = Stats {
        lookups: after.lookups.saturating_sub(before.lookups),
        probes: after.probes.saturating_sub(before.probes),
        inserts: after.inserts.saturating_sub(before.inserts),
        rehashes: after.rehashes,
        node_allocs: after.node_allocs,
        removes: after.removes.saturating_sub(before.removes),
        rehash_moves: after.rehash_moves,
        probes_max: after.probes_max.max(before.probes_max),
        slots: after.slots,
        entries: after.entries,
    };
    print_line(
        layout,
        mode,
        workload,
        n,
        dirs,
        ops,
        elapsed,
        build_ns,
        &st,
        &ns.op_extra(),
        struct_bytes,
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let layout = args.get(1).map(String::as_str).unwrap_or("fixed16");
    let mode = args.get(2).map(String::as_str).unwrap_or("build");
    let workload = args.get(3).map(String::as_str).unwrap_or("npm");
    let n: usize = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(10_000);
    let ops: u64 = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(0);
    let dist_path = args.get(6).map(String::as_str)
        .unwrap_or("results/fs-body/workloads-names.csv");
    let dist = load_dist(dist_path, workload);
    let (dirs, renamed) = gen_dirs(&dist, n, 0x9e37_79b9_7f4a_7c15);
    match layout {
        "fixed16" => run::<FixedNs>(layout, mode, workload, n, &dirs, &renamed, ops),
        "packed" => run::<PackedNs>(layout, mode, workload, n, &dirs, &renamed, ops),
        other => panic!("unknown layout {other}"),
    }
}

// Silence an unused import when the no_std kernel crate is built with tests.
#[allow(dead_code)]
fn _unused(_: MaybeUninit<u8>, _: &dyn Fn() -> usize) {}
