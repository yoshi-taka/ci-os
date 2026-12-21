//! Freestanding extent benchmark mirroring the C reference exactly.
//!
//! Fixed capacity, no allocator, no dependency on Rust for Linux, and no
//! panic paths or compiler libcalls: every array access is unchecked and the
//! shifting loops are volatile, so the object has no undefined symbols.
//! The map algorithm mirrors `tmpdskfs_engine::extent::ExtentMap`; this file
//! exists to compare C and Rust codegen on the same workload in the same
//! kernel.
//!
//! Safety: the module is single-threaded; `V`/`LEN`/`ERRORS` are only touched
//! from the module init path, and all indices are bounded by `LEN <= CAP`.

#![no_std]

use core::panic::PanicInfo;

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    // Make a panic visible as a kernel oops (with a call stack) instead of
    // spinning silently with interrupts masked.
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::asm!("ud2", options(noreturn));
    }
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("brk #0x1234", options(noreturn));
    }
    #[allow(unreachable_code)]
    loop {
        core::hint::spin_loop();
    }
}

const CAP: usize = 4096;

#[derive(Clone, Copy)]
struct Ext {
    foff: u64,
    doff: u64,
    len: u64,
}

static mut V: [Ext; CAP] = [
    Ext {
        foff: 0,
        doff: 0,
        len: 0,
    };
    CAP
];
static mut LEN: usize = 0;
static mut ERRORS: u64 = 0;
static mut ABORT: u64 = 0;

// Bounds guards: a runaway loop aborts and reports which one.
fn bail(id: u64, at: usize) {
    unsafe { ABORT = id * 1000000 + at as u64 };
}

#[inline(always)]
unsafe fn base() -> *mut Ext {
    core::ptr::addr_of_mut!(V) as *mut Ext
}

#[inline(always)]
unsafe fn get(i: usize) -> Ext {
    unsafe { base().add(i).read() }
}

#[inline(always)]
unsafe fn set(i: usize, e: Ext) {
    unsafe { base().add(i).write(e) }
}

// Volatile accesses keep these loops from being folded into memmove libcalls.
unsafe fn shift_right(from: usize, to: usize, count: usize) {
    let mut i = count;

    if count > CAP || from.max(to) + count > CAP {
        bail(2, count);
        return;
    }
    while i > 0 {
        i -= 1;
        let e = unsafe { base().add(from + i).read_volatile() };
        unsafe { base().add(to + i).write_volatile(e) };
    }
}

unsafe fn shift_left(from: usize, to: usize, count: usize) {
    let mut i = 0;

    if count > CAP || from.max(to) + count > CAP {
        bail(3, count);
        return;
    }
    while i < count {
        let e = unsafe { base().add(from + i).read_volatile() };
        unsafe { base().add(to + i).write_volatile(e) };
        i += 1;
    }
}

fn reset() {
    unsafe {
        LEN = 0;
        ERRORS = 0;
        ABORT = 0;
    }
}

unsafe fn insert(foff: u64, doff: u64, len: u64) -> Result<(), ()> {
    if len == 0 {
        return Ok(());
    }
    let end = foff.wrapping_add(len);
    let mut n = unsafe { LEN };
    let mut split = false;
    let mut k = 0;

    while k < n {
        let e = unsafe { get(k) };

        if e.foff < foff && e.foff.wrapping_add(e.len) > end {
            split = true;
            break;
        }
        k += 1;
    }
    if n + 1 + usize::from(split) > CAP {
        return Err(());
    }

    let mut i = 0;
    while i < n {
        if n > CAP || i > CAP {
            bail(1, i);
            return Err(());
        }
        let e = unsafe { get(i) };
        let eend = e.foff.wrapping_add(e.len);

        if eend <= foff || e.foff >= end {
            i += 1;
        } else if e.foff < foff && eend > end {
            unsafe { set(i, Ext { len: foff - e.foff, ..e }) };
            unsafe { shift_right(i + 1, i + 2, n - i - 1) };
            unsafe {
                set(
                    i + 1,
                    Ext {
                        foff: end,
                        doff: e.doff + (end - e.foff),
                        len: eend - end,
                    },
                )
            };
            n += 1;
            i += 2;
        } else if e.foff < foff {
            unsafe { set(i, Ext { len: foff - e.foff, ..e }) };
            i += 1;
        } else if eend > end {
            unsafe {
                set(
                    i,
                    Ext {
                        foff: end,
                        doff: e.doff + (end - e.foff),
                        len: eend - end,
                    },
                )
            };
            i += 1;
        } else {
            unsafe { shift_left(i + 1, i, n - i - 1) };
            n -= 1;
        }
    }

    let mut at = 0;
    while at < n {
        if unsafe { get(at) }.foff >= foff {
            break;
        }
        at += 1;
    }
    unsafe { shift_right(at, at + 1, n - at) };
    unsafe { set(at, Ext { foff, doff, len }) };
    n += 1;

    if at > 0 {
        let a = unsafe { get(at - 1) };
        let b = unsafe { get(at) };

        if a.foff.wrapping_add(a.len) == b.foff && a.doff.wrapping_add(a.len) == b.doff {
            unsafe { set(at - 1, Ext { len: a.len + b.len, ..a }) };
            unsafe { shift_left(at + 1, at, n - at - 1) };
            n -= 1;
            at -= 1;
        }
    }
    if at + 1 < n {
        let a = unsafe { get(at) };
        let b = unsafe { get(at + 1) };

        if a.foff.wrapping_add(a.len) == b.foff && a.doff.wrapping_add(a.len) == b.doff {
            unsafe { set(at, Ext { len: a.len + b.len, ..a }) };
            unsafe { shift_left(at + 2, at + 1, n - at - 2) };
            n -= 1;
        }
    }
    unsafe { LEN = n };
    Ok(())
}

unsafe fn truncate(size: u64) {
    let mut n = unsafe { LEN };

    while n > 0 && unsafe { get(n - 1) }.foff >= size {
        n -= 1;
    }
    if n > 0 {
        let e = unsafe { get(n - 1) };

        if e.foff.wrapping_add(e.len) > size {
            let nlen = size - e.foff;

            if nlen == 0 {
                n -= 1;
            } else {
                unsafe { set(n - 1, Ext { len: nlen, ..e }) };
            }
        }
    }
    unsafe { LEN = n };
}

unsafe fn lookup(off: u64) -> Option<(u64, u64)> {
    let n = unsafe { LEN };
    let mut lo = 0;
    let mut hi = n;

    while lo < hi {
        let mid = (lo + hi) / 2;

        if unsafe { get(mid) }.foff <= off {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo == 0 {
        return None;
    }
    let e = unsafe { get(lo - 1) };

    if off < e.foff.wrapping_add(e.len) {
        Some((e.doff + (off - e.foff), e.foff.wrapping_add(e.len) - off))
    } else {
        None
    }
}

unsafe fn hash(mut h: u64) -> u64 {
    let n = unsafe { LEN };

    if n > CAP {
        bail(4, n);
        return 0;
    }
    h = h.wrapping_mul(31).wrapping_add(n as u64);
    let mut i = 0;
    while i < n {
        let e = unsafe { get(i) };

        h = h.wrapping_mul(31).wrapping_add(e.foff);
        h = h.wrapping_mul(31).wrapping_add(e.doff);
        h = h.wrapping_mul(31).wrapping_add(e.len);
        i += 1;
    }
    h
}

#[repr(C)]
pub struct BenchOp {
    pub kind: u32,
    pub foff: u64,
    pub doff: u64,
    pub len: u64,
}

#[no_mangle]
pub extern "C" fn rust_bench(ops: *const BenchOp, n: usize, mask: u64) -> u64 {
    reset();
    let mut h: u64 = 0;
    let mut i = 0;

    while i < n {
        let op = unsafe { ops.add(i).read() };
        let k = op.kind;

        if k == 0 && mask & 1 != 0 {
            if unsafe { insert(op.foff, op.doff, op.len) }.is_err() {
                unsafe { ERRORS += 1 };
            }
        } else if k == 1 && mask & 2 != 0 {
            unsafe { truncate(op.foff) };
        } else if k == 2 && mask & 4 != 0 {
            h = h.wrapping_mul(31);
            h = h.wrapping_add(match unsafe { lookup(op.foff) } {
                Some((d, a)) => d.wrapping_mul(3) ^ a,
                None => 0xdead,
            });
        }
        i += 1;
    }
    h = h.wrapping_mul(31).wrapping_add(unsafe { ERRORS });
    let r = if mask & 8 != 0 { unsafe { hash(h) } } else { h };

    if unsafe { ABORT } != 0 {
        return 0xAB0D_0000_0000_0000 | unsafe { ABORT };
    }
    r
}
