//! Layout model comparison before implementing an adaptive namespace slot.
//!
//! Reads the actual CI workload name-length distribution
//! (`results/fs-body/workloads-names.csv`) and compares:
//! - arena: 12 B hash slot + name arena (pre-inline layout)
//! - fixed16: 16 B hash slot, <=10 B inline, longer in arena (current)
//! - packed: 4 B slot -> variable packed record `{ino,len,kind,name}`
//! - split: 4 B slot -> 16 B short record (<=10 B) or packed long record
//!
//! Usage: ns_layouts <npm|pnpm|cargo> <arena|fixed16|packed|split|all>
//!                  [entries] [dist.csv]

use std::collections::HashSet;
use std::hint::black_box;
use std::time::Instant;

const ALPHA: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
const DIR_ENTRIES: usize = 32;

fn fnv(name: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in name {
        h ^= b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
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
        let cnt: u64 = f[2].trim().parse().unwrap_or(0);
        if len >= 1 && len <= 64 && cnt > 0 {
            out.push((len, cnt));
        }
    }
    assert!(!out.is_empty(), "no distribution for {workload}");
    out.sort();
    out
}

fn gen_dirs(dist: &[(usize, u64)], n: usize) -> Vec<Vec<Vec<u8>>> {
    let total: u64 = dist.iter().map(|x| x.1).sum();
    let ndirs = (n + DIR_ENTRIES - 1) / DIR_ENTRIES;
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut dirs = Vec::with_capacity(ndirs);
    for d in 0..ndirs {
        let count = if d + 1 == ndirs {
            n - d * DIR_ENTRIES
        } else {
            DIR_ENTRIES
        };
        let mut seen = HashSet::new();
        let mut names = Vec::with_capacity(count);
        while names.len() < count {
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
            if seen.insert(nm.clone()) {
                names.push(nm);
            }
        }
        dirs.push(names);
    }
    dirs
}

#[derive(Clone, Copy)]
#[repr(C)]
struct ArenaSlot {
    off: u32,
    len: u16,
    kind: u8,
    _pad: u8,
    ino: u32,
}
const _: () = assert!(core::mem::size_of::<ArenaSlot>() == 12);

#[derive(Clone, Copy)]
#[repr(C)]
struct FixedSlot {
    ino: u32,
    meta: u16,
    name: [u8; 10],
}
const _: () = assert!(core::mem::size_of::<FixedSlot>() == 16);
const LONG: u16 = 0x400;

#[derive(Clone, Copy, Default)]
#[repr(C)]
struct ShortRec {
    ino: u32,
    meta: u16,
    name: [u8; 10],
}
const _: () = assert!(core::mem::size_of::<ShortRec>() == 16);

struct Model {
    layout: &'static str,
    table_slots: usize,
    table_bytes: usize,
    name_bytes: usize,
    probes: u64,
    lookups: u64,
    ns: u64,
}

fn next_cap(cap: usize, live: usize) -> usize {
    let mut c = cap.max(8);
    while (live + 1) * 4 > c * 3 {
        c *= 2;
    }
    c
}

fn run_arena(dirs: &[Vec<Vec<u8>>], ops: usize) -> Model {
    let mut tabs: Vec<Vec<ArenaSlot>> = Vec::new();
    let mut caps: Vec<usize> = Vec::new();
    let mut names: Vec<Vec<u8>> = Vec::new();
    let mut chains: Vec<Vec<(u64, usize)>> = Vec::new();
    let mut ino = 0u32;
    for d in dirs {
        let mut cap = 8usize;
        cap = next_cap(cap, d.len() - 1);
        let mut tab = vec![ArenaSlot { off: 0, len: 0, kind: 0, _pad: 0, ino: 0 }; cap];
        let mut arena = Vec::new();
        let mut chain = Vec::with_capacity(d.len());
        for nm in d {
            ino += 1;
            let h = fnv(nm);
            let off = arena.len() as u32;
            arena.extend_from_slice(nm);
            let mut i = (h as usize) & (cap - 1);
            while tab[i].len != 0 {
                i = (i + 1) & (cap - 1);
            }
            tab[i] = ArenaSlot { off, len: nm.len() as u16, kind: 0, _pad: 0, ino };
            chain.push((d.as_ptr() as usize as u64 ^ h, d.len()));
        }
        caps.push(cap);
        tabs.push(tab);
        names.push(arena);
        chains.push(chain);
    }
    let mut rng = Rng(0x1234_5678_9abc_def0);
    let nd = dirs.len();
    let mut probes = 0u64;
    let t = Instant::now();
    let mut sum = 0u64;
    for _ in 0..ops {
        let d = (rng.next() as usize) % nd;
        let idx = (rng.next() as usize) % dirs[d].len();
        let nm = &dirs[d][idx];
        let h = fnv(nm);
        let tab = &tabs[d];
        let mask = caps[d] - 1;
        let mut i = (h as usize) & mask;
        loop {
            probes += 1;
            let s = tab[i];
            if s.len == 0 {
                break;
            }
            let ar = &names[d][s.off as usize..s.off as usize + s.len as usize];
            if ar == &nm[..] {
                sum = sum.wrapping_add(s.ino as u64);
                break;
            }
            i = (i + 1) & mask;
        }
    }
    let dt = t.elapsed().as_nanos() as u64;
    black_box(sum);
    let table_bytes: usize = caps.iter().map(|c| c * 2 * 12).sum();
    Model {
        layout: "arena",
        table_slots: caps.iter().sum(),
        table_bytes,
        name_bytes: names.iter().map(|v| v.len()).sum(),
        probes,
        lookups: ops as u64,
        ns: dt,
    }
}

fn run_fixed16(dirs: &[Vec<Vec<u8>>], ops: usize) -> Model {
    let mut tabs: Vec<Vec<FixedSlot>> = Vec::new();
    let mut caps = Vec::new();
    let mut names: Vec<Vec<u8>> = Vec::new();
    let mut ino = 0u32;
    for d in dirs {
        let mut cap = 8usize;
        for (k, _) in d.iter().enumerate() {
            cap = next_cap(cap, k);
        }
        let mut tab = vec![FixedSlot { ino: 0, meta: 0, name: [0; 10] }; cap];
        let mut arena = Vec::new();
        for nm in d {
            ino += 1;
            let h = fnv(nm);
            let mut i = (h as usize) & (cap - 1);
            while tab[i].meta != 0 {
                i = (i + 1) & (cap - 1);
            }
            if nm.len() <= 10 {
                let mut s = FixedSlot { ino, meta: nm.len() as u16, name: [0; 10] };
                s.name[..nm.len()].copy_from_slice(nm);
                tab[i] = s;
            } else {
                let off = arena.len() as u32;
                arena.extend_from_slice(nm);
                let mut s = FixedSlot { ino, meta: (nm.len() as u16 & 0xff) | LONG, name: [0; 10] };
                s.name[..4].copy_from_slice(&off.to_le_bytes());
                tab[i] = s;
            }
        }
        caps.push(cap);
        tabs.push(tab);
        names.push(arena);
    }
    let mut rng = Rng(0x1234_5678_9abc_def0);
    let nd = dirs.len();
    let mut probes = 0u64;
    let t = Instant::now();
    let mut sum = 0u64;
    for _ in 0..ops {
        let d = (rng.next() as usize) % nd;
        let idx = (rng.next() as usize) % dirs[d].len();
        let nm = &dirs[d][idx];
        let h = fnv(nm);
        let tab = &tabs[d];
        let mask = caps[d] - 1;
        let mut i = (h as usize) & mask;
        loop {
            probes += 1;
            let s = tab[i];
            if s.meta == 0 {
                break;
            }
            if s.meta & LONG == 0 {
                if &s.name[..(s.meta & 0xff) as usize] == &nm[..] {
                    sum = sum.wrapping_add(s.ino as u64);
                    break;
                }
            } else {
                let off = u32::from_le_bytes([s.name[0], s.name[1], s.name[2], s.name[3]]);
                let l = (s.meta & 0xff) as usize;
                if &names[d][off as usize..off as usize + l] == &nm[..] {
                    sum = sum.wrapping_add(s.ino as u64);
                    break;
                }
            }
            i = (i + 1) & mask;
        }
    }
    let dt = t.elapsed().as_nanos() as u64;
    black_box(sum);
    let table_bytes: usize = caps.iter().map(|c| c * 2 * 16).sum();
    Model {
        layout: "fixed16",
        table_slots: caps.iter().sum(),
        table_bytes,
        name_bytes: names.iter().map(|v| v.len()).sum(),
        probes,
        lookups: ops as u64,
        ns: dt,
    }
}

fn run_packed(dirs: &[Vec<Vec<u8>>], ops: usize) -> Model {
    let mut tabs: Vec<Vec<u32>> = Vec::new();
    let mut caps = Vec::new();
    let mut recs: Vec<Vec<u8>> = Vec::new();
    let mut ino = 0u32;
    for d in dirs {
        let mut cap = 8usize;
        for (k, _) in d.iter().enumerate() {
            cap = next_cap(cap, k);
        }
        let mut tab = vec![u32::MAX; cap];
        let mut rec = Vec::new();
        for nm in d {
            ino += 1;
            let h = fnv(nm);
            let mut i = (h as usize) & (cap - 1);
            while tab[i] != u32::MAX {
                i = (i + 1) & (cap - 1);
            }
            let off = rec.len() as u32;
            rec.extend_from_slice(&ino.to_le_bytes());
            rec.push(nm.len() as u8);
            rec.push(0);
            rec.extend_from_slice(nm);
            tab[i] = off;
        }
        caps.push(cap);
        tabs.push(tab);
        recs.push(rec);
    }
    let mut rng = Rng(0x1234_5678_9abc_def0);
    let nd = dirs.len();
    let mut probes = 0u64;
    let t = Instant::now();
    let mut sum = 0u64;
    for _ in 0..ops {
        let d = (rng.next() as usize) % nd;
        let idx = (rng.next() as usize) % dirs[d].len();
        let nm = &dirs[d][idx];
        let h = fnv(nm);
        let tab = &tabs[d];
        let rec = &recs[d];
        let mask = caps[d] - 1;
        let mut i = (h as usize) & mask;
        loop {
            probes += 1;
            let off = tab[i];
            if off == u32::MAX {
                break;
            }
            let p = off as usize;
            let l = rec[p + 4] as usize;
            if &rec[p + 6..p + 6 + l] == &nm[..] {
                let ino = u32::from_le_bytes([rec[p], rec[p + 1], rec[p + 2], rec[p + 3]]);
                sum = sum.wrapping_add(ino as u64);
                break;
            }
            i = (i + 1) & mask;
        }
    }
    let dt = t.elapsed().as_nanos() as u64;
    black_box(sum);
    let table_bytes: usize = caps.iter().map(|c| c * 2 * 4).sum();
    Model {
        layout: "packed",
        table_slots: caps.iter().sum(),
        table_bytes,
        name_bytes: recs.iter().map(|v| v.len()).sum(),
        probes,
        lookups: ops as u64,
        ns: dt,
    }
}

fn run_split(dirs: &[Vec<Vec<u8>>], ops: usize) -> Model {
    let mut tabs: Vec<Vec<u32>> = Vec::new();
    let mut caps = Vec::new();
    let mut shorts: Vec<Vec<ShortRec>> = Vec::new();
    let mut longs: Vec<Vec<u8>> = Vec::new();
    let mut ino = 0u32;
    for d in dirs {
        let mut cap = 8usize;
        for (k, _) in d.iter().enumerate() {
            cap = next_cap(cap, k);
        }
        let mut tab = vec![u32::MAX; cap];
        let mut sp = Vec::new();
        let mut lp = Vec::new();
        for nm in d {
            ino += 1;
            let h = fnv(nm);
            let mut i = (h as usize) & (cap - 1);
            while tab[i] != u32::MAX {
                i = (i + 1) & (cap - 1);
            }
            if nm.len() <= 10 {
                let idx = sp.len() as u32;
                let mut s = ShortRec { ino, meta: nm.len() as u16, name: [0; 10] };
                s.name[..nm.len()].copy_from_slice(nm);
                sp.push(s);
                tab[i] = idx; /* high bit clear: short pool */
            } else {
                let off = lp.len() as u32;
                lp.extend_from_slice(&ino.to_le_bytes());
                lp.push(nm.len() as u8);
                lp.push(0);
                lp.extend_from_slice(nm);
                tab[i] = off | 0x8000_0000;
            }
        }
        caps.push(cap);
        tabs.push(tab);
        shorts.push(sp);
        longs.push(lp);
    }
    let mut rng = Rng(0x1234_5678_9abc_def0);
    let nd = dirs.len();
    let mut probes = 0u64;
    let t = Instant::now();
    let mut sum = 0u64;
    for _ in 0..ops {
        let d = (rng.next() as usize) % nd;
        let idx = (rng.next() as usize) % dirs[d].len();
        let nm = &dirs[d][idx];
        let h = fnv(nm);
        let tab = &tabs[d];
        let mask = caps[d] - 1;
        let mut i = (h as usize) & mask;
        loop {
            probes += 1;
            let r = tab[i];
            if r == u32::MAX {
                break;
            }
            if r & 0x8000_0000 == 0 {
                let s = shorts[d][r as usize];
                if &s.name[..s.meta as usize] == &nm[..] {
                    sum = sum.wrapping_add(s.ino as u64);
                    break;
                }
            } else {
                let p = (r & 0x7fff_ffff) as usize;
                let rec = &longs[d];
                let l = rec[p + 4] as usize;
                if &rec[p + 6..p + 6 + l] == &nm[..] {
                    let ino = u32::from_le_bytes([rec[p], rec[p + 1], rec[p + 2], rec[p + 3]]);
                    sum = sum.wrapping_add(ino as u64);
                    break;
                }
            }
            i = (i + 1) & mask;
        }
    }
    let dt = t.elapsed().as_nanos() as u64;
    black_box(sum);
    let table_bytes: usize = caps.iter().map(|c| c * 2 * 4).sum();
    let name_bytes = shorts.iter().map(|v| v.len() * 16).sum::<usize>()
        + longs.iter().map(|v| v.len()).sum::<usize>();
    Model {
        layout: "split",
        table_slots: caps.iter().sum(),
        table_bytes,
        name_bytes,
        probes,
        lookups: ops as u64,
        ns: dt,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let workload = args.get(1).map(String::as_str).unwrap_or("npm");
    let layout = args.get(2).map(String::as_str).unwrap_or("all");
    let n: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(200_000);
    let dist_path = args.get(4).map(String::as_str)
        .unwrap_or("results/fs-body/workloads-names.csv");
    let dist = load_dist(dist_path, workload);
    let dirs = gen_dirs(&dist, n);
    let ops = n * 10;
    let layouts: Vec<&str> = if layout == "all" {
        vec!["arena", "fixed16", "packed", "split"]
    } else {
        vec![layout]
    };
    println!("workload,layout,entries,dirs,cap_slots,table_bytes,name_bytes,total_bytes,lookup_ns,probes_per_lookup");
    for l in layouts {
        let m = match l {
            "arena" => run_arena(&dirs, ops),
            "fixed16" => run_fixed16(&dirs, ops),
            "packed" => run_packed(&dirs, ops),
            "split" => run_split(&dirs, ops),
            other => panic!("unknown layout {other}"),
        };
        let total = m.table_bytes + m.name_bytes;
        println!(
            "{workload},{},{n},{},{},{},{},{},{:.2},{:.2}",
            m.layout,
            dirs.len(),
            m.table_slots,
            m.table_bytes,
            m.name_bytes,
            total,
            m.ns as f64 / m.lookups as f64,
            m.probes as f64 / m.lookups as f64,
        );
    }
}
