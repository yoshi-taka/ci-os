//! Independent userspace benchmark for the kernel namespace storage layout.
//!
//! It uses the same `ChunkedVec`/`KernelNamespace` code as the module without
//! VFS, so hardware PMU counters measure Node/Table/NameArena access streams.
//!
//! Usage: ns_pmu <build|lookup|readdir> <n> <dirs> <ops> <reps>

use core::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use tmpdskfs_engine::namespace::{Kind, ROOT};
use tmpdskfs_engine::pool::Slot;
use tmpdskfs_engine_kernel::chunked::{ChunkSource, CHUNK_BYTES};
use tmpdskfs_engine_kernel::KernelNamespace;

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

impl tmpdskfs_engine::pool::ChunkSource<tmpdskfs_engine::Node> for LeakSource {
    fn chunk(&mut self) -> Option<&'static mut [Slot<tmpdskfs_engine::Node>]> {
        ALLOC_BYTES.fetch_add(CHUNK_BYTES, Ordering::Relaxed);
        let b: &'static mut [u64] = Box::leak(Box::new([0u64; CHUNK_BYTES / 8]));
        let p = NonNull::new(b.as_mut_ptr().cast::<Slot<tmpdskfs_engine::Node>>())?;
        let slots = CHUNK_BYTES / core::mem::size_of::<Slot<tmpdskfs_engine::Node>>();
        // Safety: the chunk is unique and aligned for Slot<Node>.
        Some(unsafe { core::slice::from_raw_parts_mut(p.as_ptr(), slots) })
    }
}

type Ns = KernelNamespace<LeakSource, 8, 128, 8, 128, 8, 128>;

fn fmt_name<'a>(i: usize, width: usize, out: &'a mut [u8; 64]) -> &'a [u8] {
    if width == 10 {
        out[0] = b'f';
        let mut v = i;
        let mut pos = 10;
        while pos > 1 {
            pos -= 1;
            out[pos] = b'0' + (v % 10) as u8;
            v /= 10;
        }
        return &out[..10];
    }
    for b in out[..width].iter_mut() {
        *b = b'x';
    }
    out[0] = b'f';
    let digits = core::cmp::min(6, width - 1);
    let mut v = i;
    let mut pos = 1 + digits;
    while pos > 1 {
        pos -= 1;
        out[pos] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    &out[..width]
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).map(String::as_str).unwrap_or("build");
    let n: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(10000);
    let dirs_arg: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(0);
    let ops_arg: usize = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(1_000_000);
    let reps_arg: usize = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(1);
    let name_len: usize = args.get(6).and_then(|s| s.parse().ok()).unwrap_or(10).clamp(2, 64);
    let dirs = if dirs_arg > 0 {
        dirs_arg.min(n.max(1))
    } else {
        (n / 100).clamp(1, 128)
    };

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

    let (mode_out, ops, elapsed_ns) = match mode {
        "build" => ("build", n as u64, build_ns),
        "lookup" => {
            let ops = ops_arg;
            let mut x = 0x9e37_79b9_7f4a_7c15u64;
            let mut sum = 0u64;
            let t = Instant::now();
            for _ in 0..ops {
                x ^= x << 7;
                x ^= x >> 9;
                x ^= x << 8;
                let i = (x as usize) % n;
                let dir = dir_inos[i % dirs];
                let nm = fmt_name(i, name_len, &mut buf);
                sum = sum.wrapping_add(ns.lookup(dir, nm).unwrap().unwrap_or(0));
            }
            let dt = t.elapsed().as_nanos() as u64;
            std::hint::black_box(sum);
            ("lookup", ops as u64, dt)
        }
        "readdir" | "readdir_nodes" => {
            let reps = reps_arg.max(1);
            let with_node = mode == "readdir_nodes";
            let mut count = 0u64;
            let mut sum = 0u64;
            let t = Instant::now();
            for _ in 0..reps {
                for &dir in &dir_inos {
                    ns.readdir_ranges(dir, |_slot, ino, kind, c| {
                        if with_node {
                            if let Some(st) = ns.stat(ino) {
                                sum += match st.kind {
                                    Kind::Dir => 1,
                                    Kind::File => 2,
                                    Kind::Symlink => 3,
                                };
                            }
                        } else {
                            sum += match kind {
                                Kind::Dir => 1,
                                Kind::File => 2,
                                Kind::Symlink => 3,
                            };
                        }
                        if let Some(s) = c.inline_name() {
                            sum += s.len() as u64;
                        } else if let Some(r) = c.arena_range() {
                            if let Some(s) = ns.name_slice(r) {
                                sum += s.len() as u64;
                            } else {
                                let mut local = [0u8; 255];
                                if ns.name(r, &mut local[..r.len as usize]) {
                                    sum += r.len as u64;
                                }
                            }
                        }
                        count += 1;
                        true
                    })
                    .unwrap();
                }
            }
            let dt = t.elapsed().as_nanos() as u64;
            std::hint::black_box(sum);
            ("readdir", count, dt)
        }
        other => panic!("unknown mode {other}"),
    };
    if mode_out != "build" && std::env::var("NS_PMU_BUILD_LINE").is_ok() {
        println!("mode=build,n={n},dirs={dirs},ops={n},ns={build_ns}");
    }
    let ns_per_op = elapsed_ns as f64 / ops.max(1) as f64;
    println!(
        "mode={mode_out},n={n},dirs={dirs},ops={ops},ns={elapsed_ns},ns_per_op={ns_per_op:.3},build_ns={build_ns},mem_bytes={}", ALLOC_BYTES.load(Ordering::Relaxed)
    );
}
