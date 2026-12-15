//! Freestanding no_std Rust object for a Linux kernel module probe.
//!
//! This object has no dependency on Rust for Linux: it talks to the kernel
//! only through `extern "C"` symbols that Kbuild/modpost resolve, and the C
//! side is a minimal connection layer.

#![no_std]

use core::panic::PanicInfo;

// rustc does not emit this for `*-none` targets; the kernel module linker
// otherwise assumes an executable stack.
#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(".pushsection .note.GNU-stack,\"\",@progbits\n.popsection");
#[cfg(target_arch = "aarch64")]
core::arch::global_asm!(".pushsection .note.GNU-stack,\"\",%progbits\n.popsection");

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    // No formatting and no kernel dependency: spin forever.
    loop {
        core::hint::spin_loop();
    }
}

/// Plain arithmetic round trip: proves the Rust object runs in kernel context.
#[no_mangle]
pub extern "C" fn rust_probe(x: u32) -> u32 {
    x.wrapping_mul(3).wrapping_add(1)
}

/// Fallible API: reports failure through the return value, never panics.
#[no_mangle]
pub unsafe extern "C" fn rust_checked_div(a: u32, b: u32, out: *mut u32) -> bool {
    match a.checked_div(b) {
        Some(v) => {
            unsafe { *out = v };
            true
        }
        None => false,
    }
}

const CAP: usize = 64;
static mut BUF: [u8; CAP] = [0; CAP];
static mut LEN: usize = 0;

/// Heap-free fallible allocation: returns false when the fixed pool is full.
#[no_mangle]
pub extern "C" fn rust_try_push(byte: u8) -> bool {
    unsafe {
        let len = core::ptr::addr_of!(LEN).read();
        if len >= CAP {
            return false;
        }
        let buf = core::ptr::addr_of_mut!(BUF) as *mut u8;
        buf.add(len).write(byte);
        core::ptr::addr_of_mut!(LEN).write(len + 1);
    }
    true
}

#[no_mangle]
pub extern "C" fn rust_try_len() -> usize {
    unsafe { core::ptr::addr_of!(LEN).read() }
}

static MSG: &[u8] = b"rust-freestanding\n";

/// VFS read body: copies from a Rust static into the kernel buffer.
#[no_mangle]
pub unsafe extern "C" fn rust_read(buf: *mut u8, n: usize, pos: *mut i64) -> isize {
    let off = unsafe { *pos };
    if off < 0 {
        return -22; // -EINVAL
    }
    let off = off as usize;
    if off >= MSG.len() {
        return 0;
    }
    let count = core::cmp::min(n, MSG.len() - off);
    // A volatile byte loop avoids Rust libcalls (memcpy), which x86_64
    // lowers to an indirect GOT call that the module loader rejects.
    let mut i = 0;
    while i < count {
        let b = unsafe { core::ptr::read_volatile(MSG.as_ptr().add(off + i)) };
        unsafe { core::ptr::write_volatile(buf.add(i), b) };
        i += 1;
    }
    unsafe {
        *pos += count as i64;
    }
    count as isize
}
