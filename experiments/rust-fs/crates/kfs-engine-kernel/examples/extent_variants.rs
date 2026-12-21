//! Extent representation comparison at 1 / 2 / 8 / 100 / 1k / 25k / 100k.
//!
//! Variants:
//! - `array`: current sorted dense array (`ExtentMap<Vec<Extent>>` algorithm)
//! - `sparse`: dense array plus a 32-entry sparse first-offset index
//! - `chunked16` / `chunked32` / `chunked64`: independent sorted chunks with
//!   a pointer directory; splits move at most half a chunk + directory slots
//!
//! All variants implement the same ExtentMap overwrite/split/merge semantics.
//! Moved bytes count actual extent/directory/index writes during shifts and
//! splits; truncation drops tail elements without shifting, so it reports 0
//! moved bytes. `allocations` counts heap allocations for map growth/chunks.
//! This is an experiment; the production 0/1-extent path is unchanged.

use core::hint::black_box;
use std::time::Instant;

use kfs_engine::extent::{Extent, ExtentMap, ExtentStore};
use kfs_engine::Error;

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

fn empty_extent() -> Extent {
    Extent {
        foff: 0,
        doff: 0,
        len: 0,
    }
}

// ---------------- dense array (baseline) ----------------

struct CountingVec {
    v: Vec<Extent>,
    moved_bytes: u64,
    allocations: u64,
}

impl CountingVec {
    fn with_capacity(n: usize) -> Self {
        let allocations = u64::from(n != 0);
        Self {
            v: Vec::with_capacity(n),
            moved_bytes: 0,
            allocations,
        }
    }
}

impl ExtentStore for CountingVec {
    type Ctx = ();
    fn len(&self) -> usize {
        self.v.len()
    }
    fn get(&self, i: usize, _ctx: &()) -> Option<Extent> {
        <[Extent]>::get(&self.v, i).copied()
    }
    fn set(&mut self, i: usize, e: Extent, _ctx: &()) {
        if let Some(s) = self.v.get_mut(i) {
            *s = e;
        }
    }
    fn try_reserve(&mut self, extra: usize, _ctx: &()) -> Result<(), Error> {
        let old = self.v.capacity();
        if self.v.len() + extra > old {
            if self.v.try_reserve(extra).is_err() {
                return Err(Error::NoMem);
            }
            if self.v.capacity() != old {
                self.allocations += 1;
            }
        }
        Ok(())
    }
    fn insert(&mut self, i: usize, e: Extent, _ctx: &()) {
        self.moved_bytes += ((self.v.len() - i) * core::mem::size_of::<Extent>()) as u64;
        self.v.insert(i, e);
    }
    fn remove(&mut self, i: usize, _ctx: &()) {
        self.moved_bytes +=
            ((self.v.len() - 1 - i) * core::mem::size_of::<Extent>()) as u64;
        self.v.remove(i);
    }
    fn truncate(&mut self, n: usize, _ctx: &()) {
        self.v.truncate(n);
    }
}

// ---------------- sparse index over dense array ----------------

const SPARSE_K: usize = 32;

struct SparseStore {
    v: Vec<Extent>,
    idx: Vec<u64>,
    moved_bytes: u64,
    allocations: u64,
}

impl SparseStore {
    fn with_capacity(n: usize) -> Self {
        let nb = n.div_ceil(SPARSE_K);
        Self {
            v: Vec::with_capacity(n),
            idx: Vec::with_capacity(nb),
            moved_bytes: 0,
            allocations: u64::from(n != 0) + u64::from(nb != 0),
        }
    }

    fn refresh_index(&mut self, from_block: usize) {
        let need = self.v.len().div_ceil(SPARSE_K);
        let old = self.idx.len();
        if need > self.idx.capacity() {
            self.idx.reserve(need - self.idx.len());
            self.allocations += 1;
        }
        if need > old {
            self.idx.resize(need, 0);
        }
        let end = core::cmp::min(need, self.idx.len());
        let mut b = from_block;
        while b < end {
            self.idx[b] = self.v[b * SPARSE_K].foff;
            self.moved_bytes += 8;
            b += 1;
        }
        if need < self.idx.len() {
            self.idx.truncate(need);
        }
    }

    fn lookup(&self, foff: u64) -> Option<(u64, u64)> {
        if self.v.is_empty() || self.idx.is_empty() {
            return None;
        }
        let mut lo = 0usize;
        let mut hi = self.idx.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.idx[mid] <= foff {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo == 0 {
            return None;
        }
        let start = (lo - 1) * SPARSE_K;
        let end = core::cmp::min(start + SPARSE_K, self.v.len());
        let mut l = start;
        let mut r = end;
        while l < r {
            let mid = l + (r - l) / 2;
            if self.v[mid].foff <= foff {
                l = mid + 1;
            } else {
                r = mid;
            }
        }
        if l == start {
            return None;
        }
        let e = self.v[l - 1];
        if foff < e.end() {
            Some((e.doff + (foff - e.foff), e.end() - foff))
        } else {
            None
        }
    }
}

impl ExtentStore for SparseStore {
    type Ctx = ();
    fn len(&self) -> usize {
        self.v.len()
    }
    fn get(&self, i: usize, _ctx: &()) -> Option<Extent> {
        <[Extent]>::get(&self.v, i).copied()
    }
    fn set(&mut self, i: usize, e: Extent, _ctx: &()) {
        if let Some(s) = self.v.get_mut(i) {
            *s = e;
            if i % SPARSE_K == 0 {
                if let Some(x) = self.idx.get_mut(i / SPARSE_K) {
                    *x = e.foff;
                    self.moved_bytes += 8;
                }
            }
        }
    }
    fn try_reserve(&mut self, extra: usize, _ctx: &()) -> Result<(), Error> {
        let need = self.v.len() + extra;
        let oldv = self.v.capacity();
        if need > oldv {
            if self.v.try_reserve(extra).is_err() {
                return Err(Error::NoMem);
            }
            if self.v.capacity() != oldv {
                self.allocations += 1;
            }
        }
        let need_idx = need.div_ceil(SPARSE_K);
        if need_idx > self.idx.capacity() {
            if self
                .idx
                .try_reserve(need_idx - self.idx.len())
                .is_err()
            {
                return Err(Error::NoMem);
            }
            self.allocations += 1;
        }
        Ok(())
    }
    fn insert(&mut self, i: usize, e: Extent, _ctx: &()) {
        self.moved_bytes += ((self.v.len() - i) * core::mem::size_of::<Extent>()) as u64;
        self.v.insert(i, e);
        self.refresh_index(i / SPARSE_K);
    }
    fn remove(&mut self, i: usize, _ctx: &()) {
        self.moved_bytes +=
            ((self.v.len() - 1 - i) * core::mem::size_of::<Extent>()) as u64;
        self.v.remove(i);
        self.refresh_index(i / SPARSE_K);
    }
    fn truncate(&mut self, n: usize, _ctx: &()) {
        if n < self.v.len() {
            self.v.truncate(n);
            let keep = n.div_ceil(SPARSE_K);
            if keep < self.idx.len() {
                self.idx.truncate(keep);
            }
        }
    }
}

// ---------------- independent sorted chunks ----------------

struct Chunk<const CAP: usize> {
    len: usize,
    e: [Extent; CAP],
}

impl<const CAP: usize> Chunk<CAP> {
    fn empty() -> Self {
        Self {
            len: 0,
            e: [empty_extent(); CAP],
        }
    }
}

struct ChunkedMap<const CAP: usize> {
    chunks: Vec<Box<Chunk<CAP>>>,
    len: usize,
    moved_bytes: u64,
    allocations: u64,
    frees: u64,
}

impl<const CAP: usize> ChunkedMap<CAP> {
    fn new() -> Self {
        Self {
            chunks: Vec::new(),
            len: 0,
            moved_bytes: 0,
            allocations: 0,
            frees: 0,
        }
    }

    fn new_chunk(&mut self) -> Box<Chunk<CAP>> {
        self.allocations += 1;
        Box::new(Chunk::empty())
    }

    fn dir_insert(&mut self, ci: usize, chunk: Box<Chunk<CAP>>) {
        if self.chunks.len() == self.chunks.capacity() {
            self.allocations += 1;
        }
        self.moved_bytes +=
            ((self.chunks.len() - ci) * core::mem::size_of::<Box<Chunk<CAP>>>()) as u64;
        self.chunks.insert(ci, chunk);
    }

    fn dir_remove(&mut self, ci: usize) {
        self.moved_bytes += ((self.chunks.len() - 1 - ci)
            * core::mem::size_of::<Box<Chunk<CAP>>>()) as u64;
        self.chunks.remove(ci);
        self.frees += 1;
    }

    fn get(&self, ci: usize, ei: usize) -> Extent {
        self.chunks[ci].e[ei]
    }

    fn set(&mut self, ci: usize, ei: usize, e: Extent) {
        self.chunks[ci].e[ei] = e;
    }

    fn prev_loc(&self, (ci, ei): (usize, usize)) -> Option<(usize, usize)> {
        if ei > 0 {
            Some((ci, ei - 1))
        } else if ci > 0 {
            let p = ci - 1;
            Some((p, self.chunks[p].len - 1))
        } else {
            None
        }
    }

    fn next_loc(&self, (ci, ei): (usize, usize)) -> Option<(usize, usize)> {
        if ei + 1 < self.chunks[ci].len {
            Some((ci, ei + 1))
        } else if ci + 1 < self.chunks.len() {
            Some((ci + 1, 0))
        } else {
            None
        }
    }

    /// First (chunk, offset) with extent.foff >= foff (or append position).
    fn lower_bound(&self, foff: u64) -> Option<(usize, usize)> {
        let n = self.chunks.len();
        if n == 0 {
            return None;
        }
        let mut lo = 0usize;
        let mut hi = n;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let c = &self.chunks[mid];
            if c.e[c.len - 1].foff < foff {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo == n {
            return None;
        }
        let c = &self.chunks[lo];
        let mut l = 0usize;
        let mut r = c.len;
        while l < r {
            let mid = l + (r - l) / 2;
            if c.e[mid].foff < foff {
                l = mid + 1;
            } else {
                r = mid;
            }
        }
        Some((lo, l))
    }

    fn lookup(&self, foff: u64) -> Option<(u64, u64)> {
        let n = self.chunks.len();
        if n == 0 {
            return None;
        }
        let mut lo = 0usize;
        let mut hi = n;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.chunks[mid].e[0].foff <= foff {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo == 0 {
            return None;
        }
        let c = &self.chunks[lo - 1];
        let mut l = 0usize;
        let mut r = c.len;
        while l < r {
            let mid = l + (r - l) / 2;
            if c.e[mid].foff <= foff {
                l = mid + 1;
            } else {
                r = mid;
            }
        }
        if l == 0 {
            return None;
        }
        let e = c.e[l - 1];
        if foff < e.end() {
            Some((e.doff + (foff - e.foff), e.end() - foff))
        } else {
            None
        }
    }

    fn insert_at(&mut self, mut ci: usize, mut ei: usize, e: Extent) -> (usize, usize) {
        if ci == self.chunks.len() {
            let mut c = self.new_chunk();
            c.e[0] = e;
            c.len = 1;
            self.dir_insert(ci, c);
            self.len += 1;
            return (ci, 0);
        }
        if ei == self.chunks[ci].len
            && ci + 1 == self.chunks.len()
            && self.chunks[ci].len == CAP
        {
            let mut c = self.new_chunk();
            c.e[0] = e;
            c.len = 1;
            self.dir_insert(ci + 1, c);
            self.len += 1;
            return (ci + 1, 0);
        }
        if self.chunks[ci].len == CAP {
            let mid = CAP / 2;
            let mut right = self.new_chunk();
            let moved = CAP - mid;
            let mut j = 0;
            while j < moved {
                right.e[j] = self.chunks[ci].e[mid + j];
                j += 1;
            }
            right.len = moved;
            self.chunks[ci].len = mid;
            self.moved_bytes += (moved * core::mem::size_of::<Extent>()) as u64;
            self.dir_insert(ci + 1, right);
            if ei >= mid {
                ci += 1;
                ei -= mid;
            }
        }
        let clen = self.chunks[ci].len;
        let shift = clen - ei;
        let mut j = clen;
        while j > ei {
            self.chunks[ci].e[j] = self.chunks[ci].e[j - 1];
            j -= 1;
        }
        self.moved_bytes += (shift * core::mem::size_of::<Extent>()) as u64;
        self.chunks[ci].e[ei] = e;
        self.chunks[ci].len += 1;
        self.len += 1;
        (ci, ei)
    }

    fn remove_at(&mut self, ci: usize, ei: usize) {
        let clen = self.chunks[ci].len;
        let shift = clen - 1 - ei;
        let mut j = ei;
        while j + 1 < clen {
            self.chunks[ci].e[j] = self.chunks[ci].e[j + 1];
            j += 1;
        }
        self.moved_bytes += (shift * core::mem::size_of::<Extent>()) as u64;
        self.chunks[ci].len -= 1;
        self.len -= 1;
        if self.chunks[ci].len == 0 {
            self.dir_remove(ci);
        }
    }

    fn insert(&mut self, foff: u64, doff: u64, len: u64) -> Result<(), Error> {
        if len == 0 {
            return Ok(());
        }
        let end = foff.checked_add(len).ok_or(Error::Overflow)?;
        doff.checked_add(len).ok_or(Error::Overflow)?;

        if self.len != 0 {
            let lc = self.chunks.len() - 1;
            let le = self.chunks[lc].len - 1;
            let last = self.get(lc, le);
            if foff >= last.end() {
                if foff == last.end() && doff == last.doff + last.len {
                    self.set(
                        lc,
                        le,
                        Extent {
                            len: last.len + len,
                            ..last
                        },
                    );
                } else if self.chunks[lc].len < CAP {
                    let ei = self.chunks[lc].len;
                    self.chunks[lc].e[ei] = Extent { foff, doff, len };
                    self.chunks[lc].len += 1;
                    self.len += 1;
                } else {
                    self.insert_at(lc, CAP, Extent { foff, doff, len });
                }
                return Ok(());
            }
        }

        let mut loc = self.lower_bound(foff);
        let prev = match loc {
            Some(l) => self.prev_loc(l),
            None if self.len != 0 => {
                let c = self.chunks.len() - 1;
                Some((c, self.chunks[c].len - 1))
            }
            None => None,
        };
        if let Some(p) = prev {
            if self.get(p.0, p.1).end() > foff {
                loc = Some(p);
            }
        }
        while let Some((ci, ei)) = loc {
            let e = self.get(ci, ei);
            if e.foff >= end {
                break;
            }
            let eend = e.end();
            match (e.foff.cmp(&foff), eend.cmp(&end)) {
                (core::cmp::Ordering::Less, core::cmp::Ordering::Greater) => {
                    self.set(
                        ci,
                        ei,
                        Extent {
                            len: foff - e.foff,
                            ..e
                        },
                    );
                    let right = Extent {
                        foff: end,
                        doff: e.doff + (end - e.foff),
                        len: eend - end,
                    };
                    self.insert_at(ci, ei + 1, right);
                    break;
                }
                (core::cmp::Ordering::Less, _) => {
                    self.set(
                        ci,
                        ei,
                        Extent {
                            len: foff - e.foff,
                            ..e
                        },
                    );
                    loc = self.next_loc((ci, ei));
                }
                (_, core::cmp::Ordering::Greater) => {
                    self.set(
                        ci,
                        ei,
                        Extent {
                            foff: end,
                            doff: e.doff + (end - e.foff),
                            len: eend - end,
                        },
                    );
                    break;
                }
                _ => {
                    self.remove_at(ci, ei);
                    loc = if ci < self.chunks.len() {
                        if ei < self.chunks[ci].len {
                            Some((ci, ei))
                        } else if ci + 1 < self.chunks.len() {
                            Some((ci + 1, 0))
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                }
            }
        }

        let at = self.lower_bound(foff).unwrap_or_else(|| {
            if self.chunks.is_empty() {
                (0, 0)
            } else {
                let c = self.chunks.len() - 1;
                (c, self.chunks[c].len)
            }
        });
        let mut loc = self.insert_at(at.0, at.1, Extent { foff, doff, len });
        if let Some(p) = self.prev_loc(loc) {
            let a = self.get(p.0, p.1);
            let b = self.get(loc.0, loc.1);
            if a.end() == b.foff && a.doff + a.len == b.doff {
                self.set(
                    p.0,
                    p.1,
                    Extent {
                        len: a.len + b.len,
                        ..a
                    },
                );
                self.remove_at(loc.0, loc.1);
                loc = p;
            }
        }
        if let Some(n) = self.next_loc(loc) {
            let a = self.get(loc.0, loc.1);
            let b = self.get(n.0, n.1);
            if a.end() == b.foff && a.doff + a.len == b.doff {
                self.set(
                    loc.0,
                    loc.1,
                    Extent {
                        len: a.len + b.len,
                        ..a
                    },
                );
                self.remove_at(n.0, n.1);
            }
        }
        Ok(())
    }

    fn truncate(&mut self, size: u64) {
        loop {
            let n = self.chunks.len();
            if n == 0 {
                return;
            }
            if self.chunks[n - 1].e[0].foff >= size {
                let c = self.chunks.pop().unwrap();
                self.len -= c.len;
                self.frees += 1;
                continue;
            }
            let mut l = 0usize;
            let mut r = self.chunks[n - 1].len;
            while l < r {
                let mid = l + (r - l) / 2;
                if self.chunks[n - 1].e[mid].foff < size {
                    l = mid + 1;
                } else {
                    r = mid;
                }
            }
            let old_len = self.chunks[n - 1].len;
            self.len -= old_len - l;
            self.chunks[n - 1].len = l;
            if l > 0 {
                let e = self.chunks[n - 1].e[l - 1];
                if e.end() > size {
                    let nlen = size - e.foff;
                    if nlen == 0 {
                        self.chunks[n - 1].len -= 1;
                        self.len -= 1;
                    } else {
                        self.chunks[n - 1].e[l - 1].len = nlen;
                    }
                }
            }
            if self.chunks[n - 1].len == 0 {
                self.chunks.pop();
                self.frees += 1;
            }
            return;
        }
    }

    fn collect(&self) -> Vec<Extent> {
        let mut out = Vec::with_capacity(self.len);
        for c in &self.chunks {
            for i in 0..c.len {
                out.push(c.e[i]);
            }
        }
        out
    }
}

// ---------------- benchmark ----------------

fn build_ops(n: usize, random: bool, rng: &mut Rng) -> Vec<(u64, u64, u64)> {
    let mut slots: Vec<usize> = (0..n).collect();
    if random {
        for i in (1..n).rev() {
            let j = (rng.next() as usize) % (i + 1);
            slots.swap(i, j);
        }
    }
    slots
        .into_iter()
        .map(|s| (s as u64 * 16384, s as u64 * 8192, 4096u64))
        .collect()
}

fn run_array(mode: &str, n: usize, ops: usize) -> (f64, u64, u64, u64, u64, usize) {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let random = mode == "insert_random";
    let seq = build_ops(n, random, &mut rng);
    let mut map = ExtentMap::from_store(CountingVec::with_capacity(n));
    let t = Instant::now();
    if random {
        for &(foff, doff, len) in &seq {
            map.insert(foff, doff, len).unwrap();
        }
    } else {
        for &(foff, doff, len) in &seq {
            map.insert(foff, doff, len).unwrap();
        }
    }
    let build_ns = t.elapsed().as_nanos() as u64;
    let build_moved = map.store().moved_bytes;
    let mut rng = Rng(0x1234_5678_9abc_def0);
    let mut sum = 0u64;
    let t = Instant::now();
    if random {
        // build_ns already is the timed insert path
    } else {
        match mode {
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
                    map.insert(i as u64 * 16384, i as u64 * 8192, 4096).unwrap();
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
            "setup" => {}
            other => panic!("unknown mode {other}"),
        }
    }
    let elapsed_ns = t.elapsed().as_nanos() as u64;
    black_box(sum);
    let count = if random { n } else { ops.max(1) };
    let ns_per_op = if random {
        build_ns as f64 / n.max(1) as f64
    } else {
        elapsed_ns as f64 / count as f64
    };
    let st = map.store();
    let moved = if random {
        st.moved_bytes
    } else {
        st.moved_bytes.saturating_sub(build_moved)
    };
    (
        ns_per_op,
        build_ns,
        moved,
        (st.v.capacity() * core::mem::size_of::<Extent>()) as u64,
        st.allocations,
        map.len(),
    )
}

fn run_sparse(mode: &str, n: usize, ops: usize) -> (f64, u64, u64, u64, u64, usize) {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let random = mode == "insert_random";
    let seq = build_ops(n, random, &mut rng);
    let mut map = ExtentMap::from_store(SparseStore::with_capacity(n));
    let t = Instant::now();
    for &(foff, doff, len) in &seq {
        map.insert(foff, doff, len).unwrap();
    }
    let build_ns = t.elapsed().as_nanos() as u64;
    let build_moved = map.store().moved_bytes;
    let mut rng = Rng(0x1234_5678_9abc_def0);
    let mut sum = 0u64;
    let t = Instant::now();
    if !random {
        match mode {
            "lookup" => {
                for _ in 0..ops {
                    let i = (rng.next() as usize) % n;
                    let foff = (i as u64) * 16384 + 128;
                    if let Some((d, l)) = map.store().lookup(foff) {
                        sum = sum.wrapping_add(d + l);
                    }
                }
            }
            "overwrite" => {
                for _ in 0..ops {
                    let i = (rng.next() as usize) % n;
                    map.insert(i as u64 * 16384, i as u64 * 8192, 4096).unwrap();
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
            "setup" => {}
            other => panic!("unknown mode {other}"),
        }
    }
    let elapsed_ns = t.elapsed().as_nanos() as u64;
    black_box(sum);
    let count = if random { n } else { ops.max(1) };
    let ns_per_op = if random {
        build_ns as f64 / n.max(1) as f64
    } else {
        elapsed_ns as f64 / count as f64
    };
    let st = map.store();
    let moved = if random {
        st.moved_bytes
    } else {
        st.moved_bytes.saturating_sub(build_moved)
    };
    (
        ns_per_op,
        build_ns,
        moved,
        (st.v.capacity() * core::mem::size_of::<Extent>()
            + st.idx.capacity() * core::mem::size_of::<u64>()) as u64,
        st.allocations,
        map.len(),
    )
}

fn run_chunked<const CAP: usize>(
    mode: &str,
    n: usize,
    ops: usize,
) -> (f64, u64, u64, u64, u64, usize) {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let random = mode == "insert_random";
    let seq = build_ops(n, random, &mut rng);
    let mut map = ChunkedMap::<CAP>::new();
    let t = Instant::now();
    for &(foff, doff, len) in &seq {
        map.insert(foff, doff, len).unwrap();
    }
    let build_ns = t.elapsed().as_nanos() as u64;
    let build_moved = map.moved_bytes;
    let mut rng = Rng(0x1234_5678_9abc_def0);
    let mut sum = 0u64;
    let t = Instant::now();
    if !random {
        match mode {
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
                    map.insert(i as u64 * 16384, i as u64 * 8192, 4096).unwrap();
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
            "setup" => {}
            other => panic!("unknown mode {other}"),
        }
    }
    let elapsed_ns = t.elapsed().as_nanos() as u64;
    black_box(sum);
    let count = if random { n } else { ops.max(1) };
    let ns_per_op = if random {
        build_ns as f64 / n.max(1) as f64
    } else {
        elapsed_ns as f64 / count as f64
    };
    let mem = (map.chunks.capacity() * core::mem::size_of::<Box<Chunk<CAP>>>()
        + map.chunks.len() * core::mem::size_of::<Chunk<CAP>>()) as u64;
    let moved = if random {
        map.moved_bytes
    } else {
        map.moved_bytes.saturating_sub(build_moved)
    };
    (
        ns_per_op,
        build_ns,
        moved,
        mem,
        map.allocations,
        map.len,
    )
}

fn check() {
    let mut rng = Rng(0xdead_beef_1234_5678);
    let mut array = ExtentMap::new();
    let mut sparse = ExtentMap::from_store(SparseStore::with_capacity(0));
    let mut c16 = ChunkedMap::<16>::new();
    let mut c32 = ChunkedMap::<32>::new();
    let mut c64 = ChunkedMap::<64>::new();
    for step in 0..8000 {
        if step % 7 == 0 {
            let size = (rng.next() % 2000) * 64;
            array.truncate(size);
            sparse.truncate(size);
            c16.truncate(size);
            c32.truncate(size);
            c64.truncate(size);
        } else {
            let foff = (rng.next() % 1600) * 32;
            let len = 1 + (rng.next() % 300);
            let doff = (rng.next() % 100000) * 32;
            array.insert(foff, doff, len).unwrap();
            sparse.insert(foff, doff, len).unwrap();
            c16.insert(foff, doff, len).unwrap();
            c32.insert(foff, doff, len).unwrap();
            c64.insert(foff, doff, len).unwrap();
        }
        let want: Vec<Extent> = array.extents().collect();
        for w in want.windows(2) {
            assert!(w[0].end() <= w[1].foff, "array overlap step {step}: {:?} {:?}", w[0], w[1]);
        }
        assert_eq!(sparse.extents().collect::<Vec<_>>(), want, "sparse step {step}");
        assert_eq!(c16.collect(), want, "chunked16 step {step}");
        assert_eq!(c32.collect(), want, "chunked32 step {step}");
        assert_eq!(c64.collect(), want, "chunked64 step {step}");
        for _ in 0..8 {
            let off = rng.next() % 120000;
            assert_eq!(sparse.store().lookup(off), array.lookup(off));
            assert_eq!(c16.lookup(off), array.lookup(off));
            assert_eq!(c32.lookup(off), array.lookup(off));
            assert_eq!(c64.lookup(off), array.lookup(off));
        }
    }
    println!("check=ok");
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let variant = args.get(1).map(String::as_str).unwrap_or("array");
    let mode = args.get(2).map(String::as_str).unwrap_or("lookup");
    let n: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(1000);
    let ops: usize = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(200_000);
    if mode == "check" {
        check();
        return;
    }
    let (ns_per_op, build_ns, moved_bytes, mem_bytes, allocations, extent_count) = match variant {
        "array" => run_array(mode, n, ops),
        "sparse" => run_sparse(mode, n, ops),
        "chunked16" => run_chunked::<16>(mode, n, ops),
        "chunked32" => run_chunked::<32>(mode, n, ops),
        "chunked64" => run_chunked::<64>(mode, n, ops),
        other => panic!("unknown variant {other}"),
    };
    let ops = if mode == "insert_random" { n } else { ops };
    println!(
        "variant={variant},mode={mode},n={n},ops={ops},ns_per_op={ns_per_op:.3},build_ns={build_ns},moved_bytes={moved_bytes},mem_bytes={mem_bytes},allocations={allocations},extent_count={extent_count}"
    );
}
