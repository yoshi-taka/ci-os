//! Standalone A/B prototype for file-data layout on a 4 KiB page backing store.
//!
//! A/B dimensions (2x2):
//!   allocation order: write-order append  vs  append-in-writeback-order
//!   representation:   sorted extents      vs  conditional 32-bit page table
//!
//! The backing store keeps one 8-byte data tag per physical page. Actual 4 KiB
//! payload bytes are modeled as disk bytes, not copied, so timing isolates
//! Core metadata work. Heap bytes and allocation counts are measured with a
//! counting global allocator. No filesystem code outside this directory is used.

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeMap;
use std::mem::size_of;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

const PAGE_BYTES: u64 = 4096;
const HOLE: u32 = u32::MAX; // page table sentinel; valid physical pages 0..=u32::MAX-2
const EXTENT_BYTES: usize = size_of::<Extent>();
const PT_HEADER_BYTES: usize = 24; // modeled per-table allocation/header cost
const FLUSH_BATCH: usize = 256; // dirty pages per writeback pass (1 MiB)
const N_PAGES: u64 = 8192; // 32 MiB file for sequential / out-of-order 4 KiB
const SMALL_FILES: usize = 10_000;

// ---------------------------------------------------------------------------
// Counting allocator (real heap bytes, not modeled struct guesses)
// ---------------------------------------------------------------------------

struct CountingAlloc;
static CUR: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static ALLOCS: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = System.alloc(l);
        if !p.is_null() {
            let c = CUR.fetch_add(l.size(), Ordering::SeqCst) + l.size();
            PEAK.fetch_max(c, Ordering::SeqCst);
            ALLOCS.fetch_add(1, Ordering::SeqCst);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        System.dealloc(p, l);
        CUR.fetch_sub(l.size(), Ordering::SeqCst);
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new_size: usize) -> *mut u8 {
        let q = System.realloc(p, l, new_size);
        if !q.is_null() {
            if new_size >= l.size() {
                let c = CUR.fetch_add(new_size - l.size(), Ordering::SeqCst)
                    + (new_size - l.size());
                PEAK.fetch_max(c, Ordering::SeqCst);
            } else {
                CUR.fetch_sub(l.size() - new_size, Ordering::SeqCst);
            }
            ALLOCS.fetch_add(1, Ordering::SeqCst);
        }
        q
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

// ---------------------------------------------------------------------------
// Data model
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
#[repr(C)]
struct Extent {
    logical: u64,
    physical: u64,
    len: u32,
    _pad: u32,
}

impl Extent {
    fn end_logical(&self) -> u64 {
        self.logical + self.len as u64
    }
    fn end_physical(&self) -> u64 {
        self.physical + self.len as u64
    }
}

struct Disk {
    first_page: u64,
    next_page: u64,
    tags: Vec<u64>, // tag of physical page (index = page - first_page)
}

impl Disk {
    fn new(base_page: u64) -> Self {
        Self {
            first_page: base_page,
            next_page: base_page,
            tags: Vec::new(),
        }
    }
    fn can_alloc(&self) -> bool {
        // u32::MAX is the page-table hole sentinel.
        self.next_page < HOLE as u64
    }
    fn all_phys_fit_u32(&self) -> bool {
        // all allocated pages (max = next_page - 1) must be <= u32::MAX - 1
        self.next_page <= HOLE as u64
    }
    fn alloc_page(&mut self, tag: u64) -> u64 {
        let p = self.next_page;
        self.next_page += 1;
        self.tags.push(tag);
        p
    }
    fn tag_at(&self, phys: u64) -> u64 {
        self.tags[(phys - self.first_page) as usize]
    }
    fn set_tag(&mut self, phys: u64, tag: u64) {
        let i = (phys - self.first_page) as usize;
        self.tags[i] = tag;
    }
    fn data_bytes(&self) -> u64 {
        self.tags.len() as u64 * PAGE_BYTES
    }
    fn tag_vec_bytes(&self) -> usize {
        self.tags.capacity() * size_of::<u64>()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Policy {
    WriteOrder,
    WritebackOrder,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Repr {
    Extents,
    CondPt32,
}

enum Map {
    Extents(Vec<Extent>),
    Pt { table: Vec<u32>, runs: usize },
}

struct File {
    size: u64, // logical pages (EOF)
    map: Map,
    pending: BTreeMap<u64, u64>, // writeback-order dirty pages (sorted = writeback order)
    allow_pt: bool,
    promotions: u64,
    demotions: u64,
}

impl File {
    fn new(repr: Repr) -> Self {
        let map = match repr {
            Repr::Extents => Map::Extents(Vec::new()),
            Repr::CondPt32 => Map::Extents(Vec::new()),
        };
        Self {
            size: 0,
            map,
            pending: BTreeMap::new(),
            allow_pt: repr == Repr::CondPt32,
            promotions: 0,
            demotions: 0,
        }
    }
}

// --------------------------- extent operations ----------------------------

fn ext_find(v: &[Extent], page: u64) -> Option<u64> {
    let i = v.partition_point(|e| e.logical <= page);
    if i == 0 {
        return None;
    }
    let e = &v[i - 1];
    if page < e.end_logical() {
        Some(e.physical + (page - e.logical))
    } else {
        None
    }
}

fn ext_insert_page(v: &mut Vec<Extent>, logical: u64, physical: u64) {
    let idx = v.partition_point(|e| e.logical <= logical);
    // Merge with previous if both logical and physical are contiguous.
    if idx > 0 {
        let prev = &mut v[idx - 1];
        if prev.end_logical() == logical && prev.end_physical() == physical {
            prev.len += 1;
            let i = idx - 1;
            if i + 1 < v.len()
                && v[i].end_logical() == v[i + 1].logical
                && v[i].end_physical() == v[i + 1].physical
            {
                let next = v.remove(i + 1);
                v[i].len += next.len;
            }
            return;
        }
    }
    // Merge with next if contiguous.
    if idx < v.len() && logical + 1 == v[idx].logical && physical + 1 == v[idx].physical {
        v[idx].logical = logical;
        v[idx].physical = physical;
        v[idx].len += 1;
        return;
    }
    v.insert(
        idx,
        Extent {
            logical,
            physical,
            len: 1,
            _pad: 0,
        },
    );
}

fn ext_truncate(v: &mut Vec<Extent>, new_pages: u64) {
    let keep = v.partition_point(|e| e.logical < new_pages);
    v.truncate(keep);
    if let Some(last) = v.last_mut() {
        if last.end_logical() > new_pages {
            last.len = (new_pages - last.logical) as u32;
        }
    }
}

fn pt_runs(table: &[u32]) -> usize {
    let mut runs = 0usize;
    let mut prev = HOLE;
    for &v in table {
        if v != HOLE && (prev == HOLE || prev + 1 != v) {
            runs += 1;
        }
        prev = v;
    }
    runs
}

fn to_pt(v: &[Extent], span: usize) -> Vec<u32> {
    let mut t = vec![HOLE; span];
    for e in v {
        for k in 0..e.len {
            t[(e.logical + k as u64) as usize] = (e.physical + k as u64) as u32;
        }
    }
    t
}

fn from_pt(t: &[u32]) -> Vec<Extent> {
    let mut v = Vec::new();
    for (i, &val) in t.iter().enumerate() {
        if val == HOLE {
            continue;
        }
        let l = i as u64;
        let p = val as u64;
        if let Some(last) = v.last_mut() {
            let last: &mut Extent = last;
            if last.end_logical() == l && last.end_physical() == p {
                last.len += 1;
                continue;
            }
        }
        v.push(Extent {
            logical: l,
            physical: p,
            len: 1,
            _pad: 0,
        });
    }
    v
}

fn pt_cost(cap_pages: usize) -> usize {
    cap_pages * size_of::<u32>() + PT_HEADER_BYTES
}
fn ext_cost(extents: usize) -> usize {
    extents * EXTENT_BYTES
}

fn maybe_balance(f: &mut File, disk: &Disk) {
    // Pure extent representation never promotes; only CondPt32 uses the
    // conditional page table when its modeled footprint is cheaper.
    if !f.allow_pt {
        return;
    }
    let to_pt: Option<(Vec<u32>, usize)> = match &f.map {
        Map::Extents(v) => {
            if v.is_empty() {
                None
            } else {
                let span = v.last().unwrap().end_logical() as usize;
                if disk.all_phys_fit_u32() && pt_cost(span) < ext_cost(v.len()) {
                    Some((to_pt(v, span), v.len()))
                } else {
                    None
                }
            }
        }
        Map::Pt { .. } => None,
    };
    if let Some((table, runs)) = to_pt {
        f.map = Map::Pt { table, runs };
        f.promotions += 1;
        return;
    }
    let to_ext: Option<Vec<Extent>> = match &f.map {
        Map::Pt { table, runs } => {
            let span = table.len();
            let pt = pt_cost(table.capacity());
            if !disk.all_phys_fit_u32() || ext_cost(*runs) <= pt {
                Some(from_pt(table))
            } else {
                let _ = span;
                None
            }
        }
        Map::Extents(_) => None,
    };
    if let Some(v) = to_ext {
        f.map = Map::Extents(v);
        f.demotions += 1;
    }
}

// --------------------------- write / read operations -----------------------

fn write_now(f: &mut File, page: u64, tag: u64, disk: &mut Disk) {
    // Existing mapping: update page in place (no new extent / page).
    match &mut f.map {
        Map::Extents(v) => {
            if let Some(phys) = ext_find(v, page) {
                disk.set_tag(phys, tag);
                return;
            }
        }
        Map::Pt { table, .. } => {
            let i = page as usize;
            if i < table.len() && table[i] != HOLE {
                let phys = table[i] as u64;
                disk.set_tag(phys, tag);
                return;
            }
        }
    }
    // In page-table mode, a page that would exceed 32-bit page space forces
    // fallback to extents before allocation.
    let pt_mode = matches!(f.map, Map::Pt { .. });
    if pt_mode && !disk.can_alloc() {
        if let Map::Pt { table, .. } = &f.map {
            let v = from_pt(table);
            f.map = Map::Extents(v);
            f.demotions += 1;
        }
    }
    match &mut f.map {
        Map::Extents(v) => {
            let phys = disk.alloc_page(tag);
            ext_insert_page(v, page, phys);
        }
        Map::Pt { table, runs } => {
            let i = page as usize;
            let old_len = table.len();
            if i >= old_len {
                let new_len = i + 1;
                if new_len > table.capacity() {
                    table.reserve(new_len - table.len());
                }
                table.resize(new_len, HOLE);
            }
            debug_assert_eq!(table[i], HOLE);
            let phys = disk.alloc_page(tag) as u32;
            debug_assert_ne!(phys, HOLE);
            let left = i > 0 && table[i - 1] != HOLE && table[i - 1] + 1 == phys;
            let right = i + 1 < table.len() && table[i + 1] != HOLE && phys + 1 == table[i + 1];
            if left && right {
                *runs -= 1;
            } else if !left && !right {
                *runs += 1;
            }
            table[i] = phys;
        }
    }
    if match &f.map {
        Map::Extents(_) => true,
        Map::Pt { .. } => true,
    } {
        maybe_balance(f, disk);
    }
}

fn flush(f: &mut File, disk: &mut Disk) {
    if f.pending.is_empty() {
        return;
    }
    // BTreeMap iteration order is ascending logical page = writeback order.
    let pending = std::mem::take(&mut f.pending);
    for (page, tag) in pending {
        write_now(f, page, tag, disk);
    }
}

fn write_page(f: &mut File, page: u64, tag: u64, disk: &mut Disk, policy: Policy) {
    f.size = f.size.max(page + 1);
    match policy {
        Policy::WriteOrder => write_now(f, page, tag, disk),
        Policy::WritebackOrder => {
            f.pending.insert(page, tag);
            if f.pending.len() >= FLUSH_BATCH {
                flush(f, disk);
            }
        }
    }
}

fn truncate_pages(f: &mut File, new_pages: u64, disk: &mut Disk) {
    f.size = new_pages;
    // Drop deferred writes past the new EOF so old data cannot reappear.
    f.pending.retain(|&p, _| p < new_pages);
    match &mut f.map {
        Map::Extents(v) => ext_truncate(v, new_pages),
        Map::Pt { table, runs } => {
            if new_pages < table.len() as u64 {
                table.truncate(new_pages as usize);
            }
            if table.is_empty() {
                f.map = Map::Extents(Vec::new());
            } else {
                *runs = pt_runs(table);
            }
        }
    }
    // After truncation the layout may be empty; balance whether PT or extents.
    if matches!(f.map, Map::Pt { .. }) {
        let table_len = match &f.map {
            Map::Pt { table, .. } => table.len(),
            _ => 0,
        };
        if table_len == 0 {
            f.map = Map::Extents(Vec::new());
        }
    }
    maybe_balance(f, disk);
}

fn read_page(f: &File, page: u64, disk: &Disk) -> Option<u64> {
    if page >= f.size {
        return None;
    }
    if let Some(&tag) = f.pending.get(&page) {
        return Some(tag);
    }
    let phys = match &f.map {
        Map::Extents(v) => ext_find(v, page),
        Map::Pt { table, .. } => table
            .get(page as usize)
            .copied()
            .filter(|&x| x != HOLE)
            .map(|x| x as u64),
    };
    phys.map(|p| disk.tag_at(p))
}

fn map_snapshot(f: &File) -> (u64, usize) {
    match &f.map {
        Map::Extents(v) => (0, v.len()),
        Map::Pt { table, runs } => (table.len() as u64, *runs),
    }
}

// ---------------------------------------------------------------------------
// Workloads
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum Workload {
    Seq4k,
    Ooo4k,
    Sparse4k,
    Small10k,
}

const WORKLOADS: [Workload; 4] = [
    Workload::Seq4k,
    Workload::Ooo4k,
    Workload::Sparse4k,
    Workload::Small10k,
];

fn xorshift(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn shuffle(v: &mut [u64], seed: u64) {
    let mut s = seed | 1;
    for i in (1..v.len()).rev() {
        let j = (xorshift(&mut s) % (i as u64 + 1)) as usize;
        v.swap(i, j);
    }
}

fn tag_for(page: u64, ver: u64) -> u64 {
    page.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ ver.wrapping_mul(0xD1B5_4A32_D192_ED03) ^ 0xA5A5_5A5A_1234_5678
}

struct RunResult {
    ns_per_op: f64,
    ms: f64,
    ops: usize,
    disk_bytes: u64,
    meta_current: usize,
    meta_peak: usize,
    promotions: u64,
    demotions: u64,
    extents_or_runs: usize,
    table_span: u64,
    allocs: usize,
    verified: bool,
}

fn run_workload(w: Workload, repr: Repr, policy: Policy) -> RunResult {
    let base_cur = CUR.load(Ordering::SeqCst);
    PEAK.store(base_cur, Ordering::SeqCst);
    let base_allocs = ALLOCS.load(Ordering::SeqCst);

    let mut disk = Disk::new(0);
    let mut files: Vec<File> = Vec::new();
    let mut ops = 0usize;
    let start = Instant::now();

    match w {
        Workload::Seq4k => {
            let mut f = File::new(repr);
            for p in 0..N_PAGES {
                write_page(&mut f, p, tag_for(p, 1), &mut disk, policy);
                ops += 1;
            }
            flush(&mut f, &mut disk);
            files.push(f);
        }
        Workload::Ooo4k => {
            let mut order: Vec<u64> = (0..N_PAGES).collect();
            shuffle(&mut order, 0x1234_5678_9ABC_DEF0);
            let mut f = File::new(repr);
            for p in order {
                write_page(&mut f, p, tag_for(p, 1), &mut disk, policy);
                ops += 1;
            }
            flush(&mut f, &mut disk);
            files.push(f);
        }
        Workload::Sparse4k => {
            // 8192 random pages in a 32768-page (128 MiB) logical span = 25% density.
            let span = N_PAGES * 4;
            let mut order: Vec<u64> = (0..span).collect();
            shuffle(&mut order, 0x0FED_CBA9_8765_4321);
            let mut f = File::new(repr);
            for &p in order.iter().take(N_PAGES as usize) {
                write_page(&mut f, p, tag_for(p, 1), &mut disk, policy);
                ops += 1;
            }
            flush(&mut f, &mut disk);
            files.push(f);
        }
        Workload::Small10k => {
            files.reserve(SMALL_FILES);
            for i in 0..SMALL_FILES {
                let mut f = File::new(repr);
                let pages = if i % 5 == 0 { 4 } else { 1 };
                for p in 0..pages {
                    write_page(&mut f, p, tag_for(p, i as u64 + 1), &mut disk, policy);
                    ops += 1;
                }
                flush(&mut f, &mut disk);
                files.push(f);
            }
        }
    }
    let elapsed = start.elapsed();

    // Verify final mapped/hole contents outside the timed region.
    let verified = match w {
        Workload::Seq4k | Workload::Ooo4k => {
            let f = &files[0];
            let mut ok = f.size == N_PAGES;
            if ok {
                for p in 0..N_PAGES {
                    if read_page(f, p, &disk) != Some(tag_for(p, 1)) {
                        ok = false;
                        break;
                    }
                }
            }
            ok && read_page(f, N_PAGES, &disk).is_none()
        }
        Workload::Sparse4k => {
            let f = &files[0];
            let span = N_PAGES * 4;
            let mut ok = f.size <= span;
            if ok {
                // Verify by reading all span pages: either exact tag or hole.
                for p in 0..span {
                    match read_page(f, p, &disk) {
                        Some(t) => {
                            if t != tag_for(p, 1) {
                                ok = false;
                                break;
                            }
                        }
                        None => {}
                    }
                }
                // Ensure records match the deterministic selection.
                let mut order: Vec<u64> = (0..span).collect();
                shuffle(&mut order, 0x0FED_CBA9_8765_4321);
                for &p in order.iter().take(N_PAGES as usize) {
                    if read_page(f, p, &disk) != Some(tag_for(p, 1)) {
                        ok = false;
                        break;
                    }
                }
            }
            ok
        }
        Workload::Small10k => {
            let mut ok = files.len() == SMALL_FILES;
            if ok {
                for (i, f) in files.iter().enumerate() {
                    let pages = if i % 5 == 0 { 4 } else { 1 };
                    if f.size != pages {
                        ok = false;
                        break;
                    }
                    for p in 0..pages {
                        if read_page(f, p, &disk) != Some(tag_for(p, i as u64 + 1)) {
                            ok = false;
                            break;
                        }
                    }
                    if !ok {
                        break;
                    }
                }
            }
            ok
        }
    };

    let cur_now = CUR.load(Ordering::SeqCst);
    let peak_now = PEAK.load(Ordering::SeqCst);
    let tag_bytes = disk.tag_vec_bytes();
    let meta_current = cur_now.saturating_sub(base_cur).saturating_sub(tag_bytes);
    let meta_peak = peak_now.saturating_sub(base_cur).saturating_sub(tag_bytes);
    let allocs = ALLOCS.load(Ordering::SeqCst) - base_allocs;
    let (table_span, extents_or_runs) = match w {
        Workload::Small10k => {
            let mut prom = 0;
            let mut dem = 0;
            let mut ext = 0;
            let mut span = 0;
            for f in &files {
                prom += f.promotions;
                dem += f.demotions;
                let (s, n) = map_snapshot(f);
                span += s;
                ext += n;
            }
            let res = RunResult {
                ns_per_op: elapsed.as_nanos() as f64 / ops as f64,
                ms: elapsed.as_secs_f64() * 1000.0,
                ops,
                disk_bytes: disk.data_bytes(),
                meta_current,
                meta_peak,
                promotions: prom,
                demotions: dem,
                extents_or_runs: ext,
                table_span: span,
                allocs,
                verified,
            };
            drop(files);
            return res;
        }
        _ => map_snapshot(&files[0]),
    };
    let prom = files[0].promotions;
    let dem = files[0].demotions;
    drop(files);

    let res = RunResult {
        ns_per_op: elapsed.as_nanos() as f64 / ops as f64,
        ms: elapsed.as_secs_f64() * 1000.0,
        ops,
        disk_bytes: disk.data_bytes(),
        meta_current,
        meta_peak,
        promotions: prom,
        demotions: dem,
        extents_or_runs,
        table_span,
        allocs,
        verified,
    };
    res
}

// ---------------------------------------------------------------------------
// Differential correctness: overwrite / truncate / hole / 32-bit overflow
// ---------------------------------------------------------------------------

fn differential(seed: u64, base_page: u64, repr: Repr, policy: Policy, flush_each: bool) -> Result<(), String> {
    let mut disk = Disk::new(base_page);
    let mut f = File::new(repr);
    let mut s = seed | 1;
    let span = 96u64;
    let mut expected: Vec<Option<u64>> = vec![None; span as usize];
    let mut expected_size = 0u64;
    let mut writes = 0u64;
    let mut truncs = 0u64;

    for step in 0..4000u64 {
        let r = xorshift(&mut s);
        match r % 10 {
            0..=5 => {
                // Write (new, overwrite, or hole-filling) at random logical page.
                let p = xorshift(&mut s) % span;
                let ver = xorshift(&mut s);
                let tag = tag_for(p, ver) ^ step;
                write_page(&mut f, p, tag, &mut disk, policy);
                if (p as usize) < expected.len() {
                    expected[p as usize] = Some(tag);
                }
                expected_size = expected_size.max(p + 1);
                writes += 1;
            }
            6..=7 => {
                // Truncate: shrink or extend (extending leaves holes).
                let new_len = xorshift(&mut s) % (span + 16);
                truncate_pages(&mut f, new_len, &mut disk);
                expected_size = new_len;
                if new_len < expected.len() as u64 {
                    for e in expected[new_len as usize..].iter_mut() {
                        *e = None;
                    }
                }
                truncs += 1;
            },
            _ => {
                // Explicit truncate to current size or flush.
                if flush_each || step % 17 == 0 {
                    flush(&mut f, &mut disk);
                }
            }
        }
        if step % 250 == 0 {
            flush(&mut f, &mut disk);
            verify_state(step, &f, &disk, &expected, expected_size, span)?;
        }
    }
    flush(&mut f, &mut disk);
    verify_state(4000, &f, &disk, &expected, expected_size, span)?;

    // Explicit truncate-then-rewrite regression: old data must not reappear.
    let mut f2 = File::new(repr);
    let mut d2 = Disk::new(base_page);
    write_page(&mut f2, 0, 111, &mut d2, policy);
    write_page(&mut f2, 2, 222, &mut d2, policy);
    flush(&mut f2, &mut d2);
    if read_page(&f2, 1, &d2) != None {
        return Err("hole page 1 not zero before truncate".into());
    }
    if read_page(&f2, 2, &d2) != Some(222) {
        return Err("page 2 mismatch before truncate".into());
    }
    truncate_pages(&mut f2, 2, &mut d2);
    flush(&mut f2, &mut d2);
    if read_page(&f2, 2, &d2) != None {
        return Err("old page 2 resurrected after truncate".into());
    }
    // Write a far page after truncate: pages 2,3,4 must be holes.
    write_page(&mut f2, 5, 555, &mut d2, policy);
    flush(&mut f2, &mut d2);
    for p in [1u64, 2, 3, 4] {
        if read_page(&f2, p, &d2) != None {
            return Err(format!("hole page {p} not zero"));
        }
    }
    if read_page(&f2, 5, &d2) != Some(555) {
        return Err("page 5 mismatch after hole write".into());
    }
    if f2.size != 6 {
        return Err("size after truncate+hole write wrong".into());
    }
    let _ = (writes, truncs, &f.promotions, &f.demotions);
    Ok(())
}

fn verify_state(
    step: u64,
    f: &File,
    disk: &Disk,
    expected: &[Option<u64>],
    expected_size: u64,
    span: u64,
) -> Result<(), String> {
    if f.size != expected_size {
        return Err(format!(
            "step {step}: size {} != expected {expected_size}",
            f.size
        ));
    }
    for p in 0..(span + 16) {
        let want = if p < expected.len() as u64 {
            expected[p as usize]
        } else {
            None
        };
        if p >= expected_size {
            if read_page(f, p, disk).is_some() {
                return Err(format!("step {step}: read beyond EOF page {p}"));
            }
            continue;
        }
        let got = read_page(f, p, disk);
        if got != want {
            return Err(format!(
                "step {step}: page {p}: got {got:?}, want {want:?} (size {})",
                f.size
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Reporting
// ---------------------------------------------------------------------------

fn repr_name(r: Repr) -> &'static str {
    match r {
        Repr::Extents => "extent",
        Repr::CondPt32 => "cond_pt32",
    }
}
fn policy_name(p: Policy) -> &'static str {
    match p {
        Policy::WriteOrder => "write_order",
        Policy::WritebackOrder => "writeback_order",
    }
}
fn workload_name(w: Workload) -> &'static str {
    match w {
        Workload::Seq4k => "seq4k_32M",
        Workload::Ooo4k => "ooo4k_32M",
        Workload::Sparse4k => "sparse4k_25pct",
        Workload::Small10k => "small10k",
    }
}

fn variant_name(repr: Repr, policy: Policy) -> &'static str {
    match (repr, policy) {
        (Repr::Extents, Policy::WriteOrder) => "E-WO",
        (Repr::Extents, Policy::WritebackOrder) => "E-WB",
        (Repr::CondPt32, Policy::WriteOrder) => "C-WO",
        (Repr::CondPt32, Policy::WritebackOrder) => "C-WB",
    }
}

fn main() {
    assert_eq!(EXTENT_BYTES, 24, "extent must stay 24 B");

    // Correctness first: all 4 variants plus 32-bit physical-page overflow fallback.
    let variants = [
        (Repr::Extents, Policy::WriteOrder),
        (Repr::Extents, Policy::WritebackOrder),
        (Repr::CondPt32, Policy::WriteOrder),
        (Repr::CondPt32, Policy::WritebackOrder),
    ];
    let mut all_ok = true;
    for &(repr, policy) in &variants {
        for &flush_each in &[false, true] {
            match differential(0xC0FFEE ^ flush_each as u64, 0, repr, policy, flush_each) {
                Ok(()) => {}
                Err(e) => {
                    all_ok = false;
                    println!(
                        "FAIL differential {}/{} flush_each={}: {e}",
                        repr_name(repr),
                        policy_name(policy),
                        flush_each
                    );
                }
            }
        }
    }
    // High physical base: u32::MAX-1 allows only one page in 32-bit space;
    // the conditional table must fall back to 64-bit extents.
    for &(repr, policy) in &variants {
        match differential(0xBEEF, u32::MAX as u64 - 1, repr, policy, false) {
            Ok(()) => {}
            Err(e) => {
                all_ok = false;
                println!(
                    "FAIL high-base {}/{}: {e}",
                    repr_name(repr),
                    policy_name(policy)
                );
            }
        }
    }
    // Direct condition checks: single small file stays extent; fragmented promotes;
    // exceeding u32 space demotes.
    {
        let mut d = Disk::new(0);
        let mut f = File::new(Repr::CondPt32);
        write_page(&mut f, 0, 1, &mut d, Policy::WriteOrder);
        let one_page_ok = matches!(f.map, Map::Extents(ref v) if v.len() == 1);
        let mut f2 = File::new(Repr::CondPt32);
        for &p in &[0u64, 2, 4, 6, 8, 10] {
            write_page(&mut f2, p, p, &mut d, Policy::WriteOrder);
        }
        let promoted_ok = matches!(f2.map, Map::Pt { ref table, .. } if table.len() == 11);
        let mut d_hi = Disk::new(u32::MAX as u64 - 2);
        let mut f3 = File::new(Repr::CondPt32);
        for &p in &[0u64, 2, 4, 6] {
            write_page(&mut f3, p, p, &mut d_hi, Policy::WriteOrder);
        }
        let overflow_ok = matches!(f3.map, Map::Extents(_)) && f3.demotions > 0;
        if !(one_page_ok && promoted_ok && overflow_ok) {
            all_ok = false;
            println!(
                "FAIL condition checks: one_page_ok={one_page_ok} promoted_ok={promoted_ok} overflow_ok={overflow_ok}"
            );
        } else {
            println!(
                "condition checks OK: 1-page stays extent; 6 sparse pages promote to pt32; near-u32-max demotes to extents"
            );
        }
    }
    println!(
        "correctness differential (overwrite/truncate/hole/32-bit fallback): {}",
        if all_ok { "PASS" } else { "FAIL" }
    );
    if !all_ok {
        std::process::exit(1);
    }

    // A/B benchmark: randomized run order, 9 repetitions, report medians.
    let reps = 9usize;
    let mut order: Vec<(usize, usize)> = Vec::new();
    for vi in 0..variants.len() {
        for wi in 0..WORKLOADS.len() {
            for ri in 0..reps {
                order.push((vi, wi));
                let _ = ri;
            }
        }
    }
    let mut s = 0xDEAD_BEEF_CAFE_F00Du64;
    for i in (1..order.len()).rev() {
        let j = (xorshift(&mut s) % (i as u64 + 1)) as usize;
        order.swap(i, j);
    }

    // results[vi][wi][rep]
    let mut results: Vec<Vec<Vec<RunResult>>> = (0..variants.len())
        .map(|_| (0..WORKLOADS.len()).map(|_| Vec::new()).collect())
        .collect();
    let mut rep_counter: Vec<Vec<usize>> = (0..variants.len())
        .map(|_| vec![0usize; WORKLOADS.len()])
        .collect();
    for (vi, wi) in order {
        let r = rep_counter[vi][wi];
        rep_counter[vi][wi] += 1;
        let (repr, policy) = variants[vi];
        let res = run_workload(WORKLOADS[wi], repr, policy);
        if !res.verified {
            println!(
                "FAIL verification {} {} rep {}",
                variant_name(repr, policy),
                workload_name(WORKLOADS[wi]),
                r
            );
            std::process::exit(1);
        }
        results[vi][wi].push(res);
    }

    println!();
    println!("variant workload ops ns/op ms disk_MiB meta_cur_B meta_peak_B allocs prom dem span/runs verified");
    for (vi, &(repr, policy)) in variants.iter().enumerate() {
        for (wi, &w) in WORKLOADS.iter().enumerate() {
            let rs = &results[vi][wi];
            let mut ns: Vec<f64> = rs.iter().map(|r| r.ns_per_op).collect();
            ns.sort_by(|a, b| a.total_cmp(b));
            let med_ns = ns[ns.len() / 2];
            let mut ms: Vec<f64> = rs.iter().map(|r| r.ms).collect();
            ms.sort_by(|a, b| a.total_cmp(b));
            let med_ms = ms[ms.len() / 2];
            let mut mc: Vec<usize> = rs.iter().map(|r| r.meta_current).collect();
            mc.sort_unstable();
            let mut mp: Vec<usize> = rs.iter().map(|r| r.meta_peak).collect();
            mp.sort_unstable();
            let r = &rs[0];
            let verified = rs.iter().all(|x| x.verified);
            println!(
                "{} {} {} {:.1} {:.3} {:.2} {} {} {} {} {} {} {} {}",
                variant_name(repr, policy),
                workload_name(w),
                r.ops,
                med_ns,
                med_ms,
                r.disk_bytes as f64 / (1024.0 * 1024.0),
                mc[mc.len() / 2],
                mp[mp.len() / 2],
                r.allocs,
                r.promotions,
                r.demotions,
                r.table_span,
                r.extents_or_runs,
                if verified { "ok" } else { "BAD" }
            );
        }
    }

    // Summary deltas (median ns/op and meta_current) for effects.
    println!();
    println!("effect summary (median over 9 reps):");
    println!("workload alloc_policy_effect_ns(% E-WO->E-WB) repr_effect_ns(% E-WO->C-WO) combined_ns( E-WO->C-WB) meta_E-WO->C-WB");
    for wi in 0..WORKLOADS.len() {
        let med = |vi: usize| {
            let mut v: Vec<f64> = results[vi][wi].iter().map(|r| r.ns_per_op).collect();
            v.sort_by(|a, b| a.total_cmp(b));
            v[v.len() / 2]
        };
        let med_meta = |vi: usize| {
            let mut v: Vec<usize> = results[vi][wi].iter().map(|r| r.meta_current).collect();
            v.sort_unstable();
            v[v.len() / 2]
        };
        let ewo = med(0);
        let ewb = med(1);
        let cwo = med(2);
        let cwb = med(3);
        let pct = |a: f64, b: f64| (b / a - 1.0) * 100.0;
        println!(
            "{} {:.1} ({:+.1}%) {:.1} ({:+.1}%) {:.1} ({:+.1}%) {} -> {}",
            workload_name(WORKLOADS[wi]),
            ewb,
            pct(ewo, ewb),
            cwo,
            pct(ewo, cwo),
            cwb,
            pct(ewo, cwb),
            med_meta(0),
            med_meta(3)
        );
    }
}
