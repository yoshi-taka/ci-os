//! Benchmarks for the CI-OS ceiling experiments.
//!
//! Modes:
//!   engine  - drive the in-memory engine directly (no VFS/FUSE)
//!   path    - the same operation mix through the OS filesystem API
//!   null    - stat/open/read a fixed file (Level 0 FUSE null-FS floor)
//!
//! Usage:
//!   bench engine --files 50000 --threads 4
//!   bench path   --dir /mnt --files 20000 --threads 1
//!   bench null   --dir /mnt --iters 100000

use engine::conc::ConcFs;
use engine::{MemFs, ROOT};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Default)]
struct Ops {
    create: Vec<u64>,
    write: Vec<u64>,
    stat: Vec<u64>,
    read: Vec<u64>,
    rename: Vec<u64>,
    unlink: Vec<u64>,
}

impl Ops {
    fn merge(&mut self, mut o: Ops) {
        self.create.append(&mut o.create);
        self.write.append(&mut o.write);
        self.stat.append(&mut o.stat);
        self.read.append(&mut o.read);
        self.rename.append(&mut o.rename);
        self.unlink.append(&mut o.unlink);
    }
}

struct Args {
    mode: String,
    dir: PathBuf,
    files: usize,
    threads: usize,
    size: usize,
    iters: usize,
    shared: bool,
}

fn parse_args() -> Args {
    let mut a = Args {
        mode: "engine".to_string(),
        dir: PathBuf::from("/tmp/ci-os-rust-bench"),
        files: 10_000,
        threads: 1,
        size: 4096,
        iters: 10_000,
        shared: false,
    };
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if let Some(first) = argv.first() {
        if !first.starts_with("--") {
            a.mode = first.clone();
        }
    }
    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "--dir" if i + 1 < argv.len() => {
                a.dir = PathBuf::from(&argv[i + 1]);
                i += 2;
            }
            "--files" if i + 1 < argv.len() => {
                a.files = argv[i + 1].parse().unwrap_or(a.files);
                i += 2;
            }
            "--threads" if i + 1 < argv.len() => {
                a.threads = argv[i + 1].parse().unwrap_or(a.threads);
                i += 2;
            }
            "--size" if i + 1 < argv.len() => {
                a.size = argv[i + 1].parse().unwrap_or(a.size);
                i += 2;
            }
            "--iters" if i + 1 < argv.len() => {
                a.iters = argv[i + 1].parse().unwrap_or(a.iters);
                i += 2;
            }
            "--shared" => {
                a.shared = true;
                i += 1;
            }
            _ => i += 1,
        }
    }
    a
}

fn ns(t0: Instant) -> u64 {
    t0.elapsed().as_nanos() as u64
}

fn percentile(v: &mut [u64], p: f64) -> u64 {
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    let i = ((p * (v.len() as f64 - 1.0)) as usize).min(v.len() - 1);
    v[i]
}

fn report(mode: &str, threads: usize, name: &str, mut v: Vec<u64>) {
    if v.is_empty() {
        return;
    }
    let n = v.len();
    let mean = v.iter().sum::<u64>() as f64 / n as f64;
    let p50 = percentile(&mut v, 0.50);
    let p95 = percentile(&mut v, 0.95);
    let p99 = percentile(&mut v, 0.99);
    println!("{mode},{name},{threads},{n},{mean:.1},{p50},{p95},{p99}");
}

fn report_all(mode: &str, threads: usize, ops: Ops) {
    println!("mode,op,threads,n,mean_ns,p50_ns,p95_ns,p99_ns");
    report(mode, threads, "create", ops.create);
    report(mode, threads, "write", ops.write);
    report(mode, threads, "stat", ops.stat);
    report(mode, threads, "read", ops.read);
    report(mode, threads, "rename", ops.rename);
    report(mode, threads, "unlink", ops.unlink);
}

fn engine_bench(a: &Args) {
    let fs = Arc::new(Mutex::new(MemFs::new()));
    let mut handles = Vec::new();
    for t in 0..a.threads {
        let fs = Arc::clone(&fs);
        let files = a.files;
        let size = a.size;
        handles.push(std::thread::spawn(move || {
            let data = vec![b'x'; size];
            let dir = {
                let mut f = fs.lock().unwrap();
                f.mkdir(ROOT, &format!("t{t}"), 0o755).unwrap()
            };
            let mut r = Ops::default();
            for i in 0..files {
                let name = format!("f{i:07}");
                let t0 = Instant::now();
                let ino = { fs.lock().unwrap().create(dir, &name, 0o644, true).unwrap() };
                r.create.push(ns(t0));

                let t0 = Instant::now();
                { fs.lock().unwrap().write(ino, 0, &data).unwrap() };
                r.write.push(ns(t0));

                let t0 = Instant::now();
                { fs.lock().unwrap().stat(ino).unwrap() };
                r.stat.push(ns(t0));

                let t0 = Instant::now();
                { let _ = fs.lock().unwrap().read(ino, 0, size).unwrap(); }
                r.read.push(ns(t0));

                let renamed = format!("{name}.r");
                let t0 = Instant::now();
                { fs.lock().unwrap().rename(dir, &name, dir, &renamed, false).unwrap() };
                r.rename.push(ns(t0));

                let t0 = Instant::now();
                { fs.lock().unwrap().unlink(dir, &renamed).unwrap() };
                r.unlink.push(ns(t0));
            }
            r
        }));
    }
    let mut all = Ops::default();
    for h in handles {
        all.merge(h.join().unwrap());
    }
    report_all("engine", a.threads, all);
}

fn path_worker(dir: PathBuf, t: usize, files: usize, size: usize) -> Ops {
    let d = dir.join(format!("t{t}"));
    fs::create_dir_all(&d).unwrap();
    let data = vec![b'x'; size];
    let mut r = Ops::default();
    for i in 0..files {
        let name = format!("f{i:07}");
        let p = d.join(&name);

        let t0 = Instant::now();
        let mut f = File::create(&p).unwrap();
        r.create.push(ns(t0));

        let t0 = Instant::now();
        f.write_all(&data).unwrap();
        r.write.push(ns(t0));
        drop(f);

        let t0 = Instant::now();
        let _ = fs::metadata(&p).unwrap();
        r.stat.push(ns(t0));

        let t0 = Instant::now();
        let mut f = File::open(&p).unwrap();
        let mut buf = vec![0u8; size];
        f.read_exact(&mut buf).unwrap();
        r.read.push(ns(t0));

        let q = d.join(format!("{name}.r"));
        let t0 = Instant::now();
        fs::rename(&p, &q).unwrap();
        r.rename.push(ns(t0));

        let t0 = Instant::now();
        fs::remove_file(&q).unwrap();
        r.unlink.push(ns(t0));
    }
    r
}

fn path_bench(a: &Args) {
    fs::create_dir_all(&a.dir).unwrap();
    let mut handles = Vec::new();
    for t in 0..a.threads {
        let d = a.dir.clone();
        let files = a.files;
        let size = a.size;
        handles.push(std::thread::spawn(move || path_worker(d, t, files, size)));
    }
    let mut all = Ops::default();
    for h in handles {
        all.merge(h.join().unwrap());
    }
    report_all("path", a.threads, all);
}

fn null_bench(a: &Args) {
    let p = a.dir.join("hello");
    let mut st = Vec::with_capacity(a.iters);
    let mut rd = Vec::with_capacity(a.iters);
    for _ in 0..a.iters {
        let t0 = Instant::now();
        if fs::metadata(&p).is_err() {
            eprintln!("null bench: {} is not accessible; refusing to report", p.display());
            std::process::exit(1);
        }
        st.push(ns(t0));

        let t0 = Instant::now();
        match File::open(&p) {
            Ok(mut f) => {
                let mut b = [0u8; 64];
                let _ = f.read(&mut b);
            }
            Err(e) => {
                eprintln!("null bench: open failed: {e}");
                std::process::exit(1);
            }
        }
        rd.push(ns(t0));
    }
    println!("mode,op,threads,n,mean_ns,p50_ns,p95_ns,p99_ns");
    report("null", 1, "stat", st);
    report("null", 1, "open_read", rd);
}

fn conc_worker(fs: Arc<ConcFs>, t: usize, files: usize, size: usize, shared: bool) -> Ops {
    let data = vec![b'x'; size];
    let dir = if shared {
        let hint = fs.next_batch(1);
        fs.mkdir(ROOT, "shared", 0o755, hint).unwrap()
    } else {
        let hint = fs.next_batch(1);
        fs.mkdir(ROOT, &format!("t{t}"), 0o755, hint).unwrap()
    };
    let mut r = Ops::default();
    let mut base = 0u64;
    let mut left = 0u64;

    for i in 0..files {
        if left == 0 {
            base = fs.next_batch(1024);
            left = 1024;
        }
        let ino_hint = base;
        base += 1;
        left -= 1;

        let name = if shared {
            format!("f{t}_{i:07}")
        } else {
            format!("f{i:07}")
        };

        let t0 = Instant::now();
        let ino = fs.create(dir, &name, 0o644, ino_hint).unwrap();
        r.create.push(ns(t0));

        let t0 = Instant::now();
        fs.write(ino, 0, &data).unwrap();
        r.write.push(ns(t0));

        let t0 = Instant::now();
        fs.stat(ino).unwrap();
        r.stat.push(ns(t0));

        let t0 = Instant::now();
        fs.read(ino, 0, size).unwrap();
        r.read.push(ns(t0));

        let renamed = format!("{name}.r");
        let t0 = Instant::now();
        fs.rename(dir, &name, dir, &renamed).unwrap();
        r.rename.push(ns(t0));

        let t0 = Instant::now();
        fs.unlink(dir, &renamed).unwrap();
        r.unlink.push(ns(t0));
    }
    r
}

fn conc_bench(a: &Args) {
    let fs = Arc::new(ConcFs::new());
    let mut handles = Vec::new();
    for t in 0..a.threads {
        let fs = Arc::clone(&fs);
        let files = a.files;
        let size = a.size;
        let shared = a.shared;
        handles.push(std::thread::spawn(move || conc_worker(fs, t, files, size, shared)));
    }
    let mut all = Ops::default();
    for h in handles {
        all.merge(h.join().unwrap());
    }
    report_all(if a.shared { "conc-shared" } else { "conc-private" }, a.threads, all);
}

fn main() {
    let a = parse_args();
    match a.mode.as_str() {
        "engine" => engine_bench(&a),
        "conc" => conc_bench(&a),
        "path" => path_bench(&a),
        "null" => null_bench(&a),
        other => {
            eprintln!("unknown mode: {other}");
            std::process::exit(2);
        }
    }
}
