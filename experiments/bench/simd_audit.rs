// SIMD audit benchmark: scalar / SWAR / auto-vectorized / explicit SIMD.
//
// Standalone (std) benchmark for the kernels named in the audit. Run with
//   rustc -O experiments/bench/simd_audit.rs -o /tmp/simd_audit && /tmp/simd_audit
// It measures compute only: in-kernel SIMD additionally needs
// kernel_neon_begin/end (arm64) or kernel_fpu_begin/end (x86_64), whose cost
// is discussed in BENCHMARKS, not measured here.

use std::hint::black_box;
use std::time::Instant;

#[cfg(target_arch = "aarch64")]
use std::arch::aarch64::*;

const L2_FILES: usize = 256 * 1024; // fits L2
const DRAM_FILES: usize = 64 * 1024 * 1024; // does not fit L2

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

/// Time `f` on `bytes` and return GB/s (median of 7 runs).
fn bench(name: &str, bytes: usize, f: impl Fn(&[u8]) -> u64) -> f64 {
    let data: Vec<u8> = (0..bytes).map(|i| (i as u8).wrapping_mul(31) | 1).collect();
    let mut best = Vec::new();
    for _ in 0..7 {
        let t = Instant::now();
        black_box(f(black_box(&data)));
        let s = t.elapsed().as_secs_f64();
        best.push(bytes as f64 / s / 1e9);
    }
    let g = median(best);
    println!("{name:32} {:8.2} GB/s", g);
    g
}

// ---------------- bitmap scan: popcount ----------------

fn bits_scalar(w: &[u64]) -> u64 {
    let mut n = 0;
    for &x in w {
        n += x.count_ones() as u64;
    }
    black_box(n)
}

fn bits_swar(w: &[u64]) -> u64 {
    let mut n = 0;
    for &x in w {
        let mut v = x;
        v = v - ((v >> 1) & 0x5555_5555_5555_5555);
        v = (v & 0x3333_3333_3333_3333) + ((v >> 2) & 0x3333_3333_3333_3333);
        v = (v + (v >> 4)) & 0x0f0f_0f0f_0f0f_0f0f;
        n += (v.wrapping_mul(0x0101_0101_0101_0101)) >> 56;
    }
    black_box(n)
}

fn bits_auto(w: &[u64]) -> u64 {
    // Plain loop: leave the choice to LLVM.
    let mut n: u64 = 0;
    for (i, &x) in w.iter().enumerate() {
        n = n.wrapping_add(x.count_ones() as u64 ^ i as u64 & 0);
    }
    black_box(n)
}

#[cfg(target_arch = "aarch64")]
fn bits_simd(w: &[u64]) -> u64 {
    unsafe {
        let mut acc = vdupq_n_u8(0);
        for c in w.chunks_exact(2) {
            let v = vld1q_u8(c.as_ptr() as *const u8);
            acc = vaddq_u8(acc, vcntq_u8(v));
        }
        let n = vaddlvq_u8(acc) as u64;
        black_box(n)
    }
}

// ---------------- bulk hash ----------------

fn hash_scalar(d: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in d {
        h ^= b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    black_box(h)
}

fn hash_swar(d: &[u8]) -> u64 {
    // Four independent FNV lanes over 64-bit words, combined at the end.
    let mut h = [0xcbf2_9ce4_8422_2325u64; 4];
    let mut it = d.chunks_exact(32);
    for c in &mut it {
        for (lane, w) in h.iter_mut().zip(c.chunks_exact(8)) {
            let x = u64::from_le_bytes(w.try_into().unwrap());
            *lane ^= x;
            *lane = lane.wrapping_mul(0x100_0000_01b3);
        }
    }
    let mut o = h[0];
    for &x in &h[1..] {
        o ^= x.rotate_left(17);
    }
    for &b in it.remainder() {
        o ^= b as u64;
        o = o.wrapping_mul(0x100_0000_01b3);
    }
    black_box(o)
}

fn hash_auto(d: &[u8]) -> u64 {
    // Vector-friendly: 32-bit lanes, multiply-add.
    let mut acc = [1u32; 8];
    for c in d.chunks_exact(32) {
        for (i, w) in c.chunks_exact(4).enumerate() {
            acc[i] = acc[i]
                .wrapping_mul(0x9e37_79b1)
                .wrapping_add(u32::from_le_bytes(w.try_into().unwrap()));
        }
    }
    black_box(acc.iter().fold(0u32, |a, &b| a ^ b) as u64)
}

#[cfg(target_arch = "aarch64")]
fn hash_simd(d: &[u8]) -> u64 {
    unsafe {
        let mut acc = vdupq_n_u32(1);
        let prime = vdupq_n_u32(0x9e37_79b1);
        for c in d.chunks_exact(16) {
            let v = vld1q_u32(c.as_ptr() as *const u32);
            acc = vaddq_u32(vmulq_u32(acc, prime), v);
        }
        let mut lanes = [0u32; 4];
        vst1q_u32(lanes.as_mut_ptr(), acc);
        black_box(lanes.iter().fold(0u32, |a, &b| a ^ b) as u64)
    }
}

// ---------------- checkpoint validation (xor-fold checksum) ----------------

fn sum_scalar(d: &[u8]) -> u64 {
    let mut s = 0u64;
    for &b in d {
        s = s.rotate_left(5) ^ b as u64;
    }
    black_box(s)
}

fn sum_swar(d: &[u8]) -> u64 {
    let mut s = 0u64;
    for c in d.chunks_exact(8) {
        s ^= u64::from_le_bytes(c.try_into().unwrap()).rotate_left(7);
    }
    black_box(s)
}

fn sum_auto(d: &[u8]) -> u64 {
    let mut s = [0u64; 4];
    for c in d.chunks_exact(32) {
        for (i, w) in c.chunks_exact(8).enumerate() {
            s[i] ^= u64::from_le_bytes(w.try_into().unwrap());
        }
    }
    black_box(s.iter().fold(0u64, |a, &b| a.rotate_left(9) ^ b))
}

#[cfg(target_arch = "aarch64")]
fn sum_simd(d: &[u8]) -> u64 {
    unsafe {
        let mut acc = vdupq_n_u64(0);
        for c in d.chunks_exact(16) {
            acc = veorq_u64(acc, vld1q_u64(c.as_ptr() as *const u64));
        }
        let mut lanes = [0u64; 2];
        vst1q_u64(lanes.as_mut_ptr(), acc);
        black_box(lanes[0] ^ lanes[1])
    }
}

// ---------------- extent search (binary search) ----------------

fn extent_scalar(t: &[(u64, u64)], q: u64) -> usize {
    let (mut lo, mut hi) = (0usize, t.len());
    while lo < hi {
        let mid = (lo + hi) / 2;
        if t[mid].0 <= q {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    black_box(lo)
}

fn extent_auto(t: &[(u64, u64)], q: u64) -> usize {
    // Branchless partition step, same probe count.
    let (mut lo, mut hi) = (0usize, t.len());
    while lo < hi {
        let mid = (lo + hi) / 2;
        let le = (t[mid].0 <= q) as usize;
        lo = mid + le;
        hi = hi - (1 - le);
    }
    black_box(lo)
}

// ---------------- namespace hash probe ----------------

fn probe_scalar(t: &[u64], k: u64) -> usize {
    let mask = t.len() - 1;
    let mut i = (k as usize) & mask;
    let mut n = 0;
    while t[i] != 0 && t[i] != k {
        i = (i + 1) & mask;
        n += 1;
    }
    black_box(n)
}

fn probe_swar(t: &[u64], k: u64) -> usize {
    // Compare four adjacent tags at once.
    let mask = t.len() - 1;
    let mut i = (k as usize) & mask;
    loop {
        let w = [t[i], t[(i + 1) & mask], t[(i + 2) & mask], t[(i + 3) & mask]];
        for (j, &v) in w.iter().enumerate() {
            if v == 0 || v == k {
                return black_box(i + j) & 0;
            }
        }
        i = (i + 4) & mask;
    }
}

fn main() {
    println!("== L2 resident ({} KiB) vs streaming ({} MiB)", L2_FILES / 1024, DRAM_FILES / 1024 / 1024);
    for &bytes in &[L2_FILES, DRAM_FILES] {
        println!("-- {} bytes", bytes);
        let n = bytes / 8;
        bench("bitmap scalar", bytes, |d| bits_scalar(bytemuck_u64(d, n)));
        bench("bitmap swar", bytes, |d| bits_swar(bytemuck_u64(d, n)));
        bench("bitmap auto", bytes, |d| bits_auto(bytemuck_u64(d, n)));
        #[cfg(target_arch = "aarch64")]
        bench("bitmap neon", bytes, |d| bits_simd(bytemuck_u64(d, n)));

        bench("bulk hash scalar", bytes, hash_scalar);
        bench("bulk hash swar", bytes, hash_swar);
        bench("bulk hash auto", bytes, hash_auto);
        #[cfg(target_arch = "aarch64")]
        bench("bulk hash neon", bytes, hash_simd);

        bench("checkpoint sum scalar", bytes, sum_scalar);
        bench("checkpoint sum swar", bytes, sum_swar);
        bench("checkpoint sum auto", bytes, sum_auto);
        #[cfg(target_arch = "aarch64")]
        bench("checkpoint sum neon", bytes, sum_simd);
    }

    // Per-operation kernels: one query per call, table resident.
    let table: Vec<(u64, u64)> = (0..(1 << 16)).map(|i| (i as u64 * 16, i as u64)).collect();
    for (name, f) in [
        ("extent search scalar", extent_scalar as fn(&[(u64, u64)], u64) -> usize),
        ("extent search branchless", extent_auto as fn(&[(u64, u64)], u64) -> usize),
    ] {
        let t = Instant::now();
        let mut s = 0;
        for i in 0..1_000_000u64 {
            s += f(black_box(&table), black_box(i % (1 << 16) * 16 + 1));
        }
        println!("{name:32} {:8.1} Mops/s", 1e6 / t.elapsed().as_secs_f64() / 1e6);
        black_box(s);
    }
    // Half empty so probe sequences terminate.
    let htab: Vec<u64> = (0..(1 << 16))
        .map(|i| if i % 2 == 0 { (i as u64 + 1) * 3 } else { 0 })
        .collect();
    for (name, f) in [
        ("hash probe scalar", probe_scalar as fn(&[u64], u64) -> usize),
        ("hash probe swar", probe_swar as fn(&[u64], u64) -> usize),
    ] {
        let t = Instant::now();
        let mut s = 0;
        for i in 0..1_000_000u64 {
            s += f(black_box(&htab), black_box(((i * 2) % (1 << 16)) * 3 + 3));
        }
        println!("{name:32} {:8.1} Mops/s", 1e6 / t.elapsed().as_secs_f64() / 1e6);
        black_box(s);
    }
}

fn bytemuck_u64(d: &[u8], n: usize) -> &[u64] {
    // Test data is aligned because Vec<u8> starts at the allocator's
    // alignment in practice; keep it explicit for the benchmark.
    assert_eq!(d.as_ptr() as usize % 8, 0);
    unsafe { core::slice::from_raw_parts(d.as_ptr() as *const u64, n) }
}
