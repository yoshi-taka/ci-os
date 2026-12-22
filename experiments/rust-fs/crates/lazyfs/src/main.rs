//! Lazy backing file over an Azure Blob signed URL (GitHub cache service).
//!
//! Serves one read-only file via FUSE from a local sparse cache. The remote
//! blob is a concatenation of independent zstd frames; the index gives each
//! chunk's compressed offset/length and SHA-256. Missing chunks are fetched by
//! a worker pool over persistent HTTP connections, decompressed per frame,
//! verified, and only then served. Failures become EIO, never zeros.
//!
//! Usage: lazyfs <mnt> <url> <index> <cache> <stats>
//! Env: LAZY_CONCURRENCY (default 4), LAZY_PREFETCH, LAZY_MERGE (max chunks per
//!      request, 0 = one request per chunk), LAZY_MEM_MIB (in-flight budget)

use fuser::{
    FileAttr, FileType, Filesystem, MountOption, ReplyAttr, ReplyData, ReplyDirectory, ReplyEmpty,
    ReplyEntry, ReplyOpen, ReplyStatfs, Request,
};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::FileExt;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

const TTL: Duration = Duration::from_secs(1);
const ROOT: u64 = 1;
const FILE: u64 = 2;

struct Chunk {
    u_len: u64,
    c_off: u64,
    c_len: u64,
    hash: String,
}

#[derive(Clone, Copy, PartialEq)]
enum St {
    Missing,
    Fetching,
    Ready,
    Failed,
}

struct Inner {
    states: Vec<St>,
    queue: VecDeque<usize>,
    inflight: usize,
    fetched_u: u64,
    fetched_c: u64,
    requests: u64,
    shutdown: bool,
}

struct Shared {
    inner: Mutex<Inner>,
    cond: Condvar,
    size: u64,
    chunk: u64,
    chunks: Vec<Chunk>,
    cache: File,
    present_file: File,
    stats: Mutex<File>,
    agent: ureq::Agent,
    url: String,
    prefetch: usize,
    merge: usize,
}

struct LazyFs {
    sh: Arc<Shared>,
}

fn attr(ino: u64, kind: FileType, size: u64) -> FileAttr {
    let t = UNIX_EPOCH + Duration::from_secs(1);
    FileAttr {
        ino,
        size,
        blocks: (size + 511) / 512,
        atime: t,
        mtime: t,
        ctime: t,
        crtime: t,
        kind,
        perm: if kind == FileType::Directory { 0o755 } else { 0o444 },
        nlink: if kind == FileType::Directory { 2 } else { 1 },
        uid: unsafe { libc::getuid() },
        gid: unsafe { libc::getgid() },
        rdev: 0,
        blksize: 4096,
        flags: 0,
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

impl Shared {
    fn load(url: &str, index: &str, cache: &str, stats: &str) -> std::io::Result<Self> {
        let mut size: u64 = 0;
        let mut chunk: u64 = 0;
        let mut count: usize = 0;
        let mut chunks = Vec::new();
        for line in BufReader::new(File::open(index)?).lines() {
            let line = line?;
            let f: Vec<&str> = line.split_whitespace().collect();
            match f.first() {
                Some(&"size") => size = f.get(1).unwrap_or(&"0").parse().unwrap_or(0),
                Some(&"chunk") => chunk = f.get(1).unwrap_or(&"0").parse().unwrap_or(0),
                Some(&"count") => count = f.get(1).unwrap_or(&"0").parse().unwrap_or(0),
                Some(_) if f.len() == 4 => chunks.push(Chunk {
                    u_len: f[0].parse().unwrap_or(0),
                    c_off: f[1].parse().unwrap_or(0),
                    c_len: f[2].parse().unwrap_or(0),
                    hash: f[3].to_string(),
                }),
                _ => {}
            }
        }
        if chunk == 0 || size == 0 || chunks.len() != count {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("bad index: {} chunks, count {count}", chunks.len()),
            ));
        }
        let n = chunks.len();
        let cache_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(cache)?;
        if cache_file.metadata()?.len() < size {
            cache_file.set_len(size)?;
        }
        let pfile = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(format!("{cache}.present"))?;
        if pfile.metadata()?.len() < n as u64 {
            pfile.set_len(n as u64)?;
        }
        let mut states = vec![St::Missing; n];
        let mut pb = vec![0u8; n];
        pfile.read_exact_at(&mut pb, 0).ok();
        for (i, b) in pb.iter().enumerate() {
            if *b == b'1' {
                states[i] = St::Ready;
            }
        }
        let stats_file = OpenOptions::new().create(true).append(true).open(stats)?;
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout_read(Duration::from_secs(60))
            .build();
        Ok(Self {
            inner: Mutex::new(Inner {
                states,
                queue: VecDeque::new(),
                inflight: 0,
                fetched_u: 0,
                fetched_c: 0,
                requests: 0,
                shutdown: false,
            }),
            cond: Condvar::new(),
            size,
            chunk,
            chunks,
            cache: cache_file,
            present_file: pfile,
            stats: Mutex::new(stats_file),
            agent,
            url: url.to_string(),
            prefetch: env_usize("LAZY_PREFETCH", 0),
            merge: env_usize("LAZY_MERGE", 0),
        })
    }
}

/// One HTTP range request (with retries) for a run of chunks. Returns the
/// compressed bytes for the whole run.
fn fetch_range(sh: &Shared, first: usize, last: usize) -> Result<Vec<u8>, &'static str> {
    let base = sh.chunks[first].c_off;
    let end = sh.chunks[last].c_off + sh.chunks[last].c_len;
    let range = format!("bytes={}-{}", base, end - 1);
    let mut attempt = 0;
    loop {
        attempt += 1;
        match sh.agent.get(&sh.url).set("Range", &range).call() {
            Ok(r) => {
                if r.status() != 206 && base != 0 {
                    return Err("status");
                }
                let mut data = Vec::new();
                if r.into_reader()
                    .take(end - base + 1)
                    .read_to_end(&mut data)
                    .is_err()
                    || data.len() as u64 != end - base
                {
                    return Err("short");
                }
                return Ok(data);
            }
            Err(_) if attempt < 3 => {
                std::thread::sleep(Duration::from_millis(200 * attempt as u64));
            }
            Err(_) => return Err("http"),
        }
    }
}

/// Fetch one chunk or a merged run, verify every frame, write to the cache.
fn fetch_group(sh: &Shared, group: &[usize]) -> Vec<bool> {
    let t0 = Instant::now();
    let first = group[0];
    let last = *group.last().unwrap();
    let base = sh.chunks[first].c_off;
    let mut ok = vec![false; group.len()];
    let comp = match fetch_range(sh, first, last) {
        Ok(c) => c,
        Err(_) => return ok,
    };
    for (k, &c) in group.iter().enumerate() {
        let ch = &sh.chunks[c];
        let s = (ch.c_off - base) as usize;
        let e = s + ch.c_len as usize;
        let frame = match comp.get(s..e) {
            Some(f) => f,
            None => continue,
        };
        let mut dec = match ruzstd::StreamingDecoder::new(frame) {
            Ok(d) => d,
            Err(_) => continue,
        };
        let mut data = Vec::with_capacity(ch.u_len as usize);
        if dec.read_to_end(&mut data).is_err() || data.len() as u64 != ch.u_len {
            continue;
        }
        let d = Sha256::digest(&data);
        if hex(d.as_slice()) != ch.hash {
            continue;
        }
        if sh.cache.write_all_at(&data, c as u64 * sh.chunk).is_err() {
            continue;
        }
        let _ = sh.present_file.write_all_at(b"1", c as u64);
        ok[k] = true;
    }
    let ms = t0.elapsed().as_millis();
    let mut g = sh.inner.lock().unwrap();
    let mut c_bytes = 0;
    let mut u_bytes = 0;
    for (k, &c) in group.iter().enumerate() {
        if ok[k] {
            c_bytes += sh.chunks[c].c_len;
            u_bytes += sh.chunks[c].u_len;
        }
    }
    g.fetched_c += c_bytes;
    g.fetched_u += u_bytes;
    g.requests += 1;
    if let Ok(mut st) = sh.stats.lock() {
        let _ = writeln!(
            st,
            "fetch {} {} {} {} {} {} {}",
            first,
            group.len(),
            u_bytes,
            c_bytes,
            ms,
            g.fetched_u,
            g.fetched_c
        );
    }
    drop(g);
    ok
}

fn worker(sh: Arc<Shared>) {
    loop {
        let group = {
            let mut g = sh.inner.lock().unwrap();
            let c = loop {
                if g.shutdown {
                    return;
                }
                if let Some(c) = g.queue.pop_front() {
                    break c;
                }
                g = sh.cond.wait(g).unwrap();
            };
            let mut group = vec![c];
            if sh.merge > 1 {
                while group.len() < sh.merge {
                    let next = *group.last().unwrap() + 1;
                    if g.queue.front() == Some(&next) {
                        g.queue.pop_front();
                        group.push(next);
                    } else {
                        break;
                    }
                }
            }
            g.inflight += group.len();
            group
        };
        let ok = fetch_group(&sh, &group);
        let mut g = sh.inner.lock().unwrap();
        for (k, &c) in group.iter().enumerate() {
            g.states[c] = if ok[k] { St::Ready } else { St::Failed };
        }
        g.inflight -= group.len();
        sh.cond.notify_all();
    }
}

fn need(sh: &Shared, c: usize) -> bool {
    let mut g = sh.inner.lock().unwrap();
    loop {
        match g.states[c] {
            St::Ready => return true,
            St::Failed => return false,
            St::Missing => {
                g.states[c] = St::Fetching;
                g.queue.push_back(c);
                // Bounded prefetch: never queue far ahead of what is needed.
                for k in 1..=sh.prefetch {
                    let p = c + k;
                    if p < g.states.len() && g.states[p] == St::Missing && g.queue.len() < 64 {
                        g.states[p] = St::Fetching;
                        g.queue.push_back(p);
                    }
                }
                sh.cond.notify_all();
            }
            St::Fetching => {}
        }
        g = sh.cond.wait(g).unwrap();
    }
}

impl Filesystem for LazyFs {
    fn lookup(&mut self, _req: &Request, parent: u64, name: &OsStr, reply: ReplyEntry) {
        if parent == ROOT && name == OsStr::new("backing") {
            reply.entry(
                &TTL,
                &attr(FILE, FileType::RegularFile, self.sh.size),
                0,
            );
        } else {
            reply.error(libc::ENOENT);
        }
    }

    fn getattr(&mut self, _req: &Request, ino: u64, reply: ReplyAttr) {
        match ino {
            ROOT => reply.attr(&TTL, &attr(ROOT, FileType::Directory, 0)),
            FILE => reply.attr(&TTL, &attr(FILE, FileType::RegularFile, self.sh.size)),
            _ => reply.error(libc::ENOENT),
        }
    }

    fn open(&mut self, _req: &Request, ino: u64, flags: i32, reply: ReplyOpen) {
        if ino != FILE {
            reply.error(libc::ENOENT);
        } else if flags & (libc::O_WRONLY | libc::O_RDWR) != 0 {
            reply.error(libc::EROFS);
        } else {
            reply.opened(0, 0);
        }
    }

    fn read(
        &mut self,
        _req: &Request,
        ino: u64,
        _fh: u64,
        offset: i64,
        size: u32,
        _flags: i32,
        _lock: Option<u64>,
        reply: ReplyData,
    ) {
        if ino != FILE {
            reply.error(libc::ENOENT);
            return;
        }
        let off = offset as u64;
        if off >= self.sh.size {
            reply.data(&[]);
            return;
        }
        let len = (self.sh.size - off).min(size as u64);
        let first = (off / self.sh.chunk) as usize;
        let last = ((off + len - 1) / self.sh.chunk) as usize;
        for c in first..=last {
            if !need(&self.sh, c) {
                reply.error(libc::EIO);
                return;
            }
        }
        let mut buf = vec![0u8; len as usize];
        if self.sh.cache.read_exact_at(&mut buf, off).is_err() {
            reply.error(libc::EIO);
            return;
        }
        reply.data(&buf);
    }

    fn readdir(
        &mut self,
        _req: &Request,
        ino: u64,
        _fh: u64,
        offset: i64,
        mut reply: ReplyDirectory,
    ) {
        if ino != ROOT {
            reply.error(libc::ENOENT);
            return;
        }
        let entries = [
            (ROOT, FileType::Directory, "."),
            (ROOT, FileType::Directory, ".."),
            (FILE, FileType::RegularFile, "backing"),
        ];
        for (i, e) in entries.iter().enumerate().skip(offset as usize) {
            if reply.add(e.0, (i + 1) as i64, e.1, e.2) {
                break;
            }
        }
        reply.ok();
    }

    fn statfs(&mut self, _req: &Request, _ino: u64, reply: ReplyStatfs) {
        reply.statfs(0, 0, 0, 0, 0, 4096, 255, 4096);
    }

    fn access(&mut self, _req: &Request, ino: u64, mask: i32, reply: ReplyEmpty) {
        if ino == ROOT || (ino == FILE && mask & libc::W_OK == 0) {
            reply.ok();
        } else {
            reply.error(libc::EACCES);
        }
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() != 6 {
        eprintln!("usage: lazyfs <mnt> <url> <index> <cache> <stats>");
        std::process::exit(2);
    }
    let sh = Arc::new(Shared::load(&a[2], &a[3], &a[4], &a[5]).unwrap_or_else(|e| {
        eprintln!("lazyfs: {e}");
        std::process::exit(1);
    }));
    // Explicit in-flight budget: each worker may hold one compressed frame
    // plus one uncompressed chunk.
    let mem_mib = env_usize("LAZY_MEM_MIB", 256) as u64;
    let per_worker = (1 + sh.merge.max(1) as u64) * sh.chunk.max(1);
    let by_mem = (mem_mib * 1024 * 1024 / per_worker).max(1) as usize;
    let workers = env_usize("LAZY_CONCURRENCY", 4).min(by_mem).max(1);
    eprintln!(
        "lazyfs: workers={workers} chunk={} prefetch={} merge={}",
        sh.chunk, sh.prefetch, sh.merge
    );
    for _ in 0..workers {
        let s = sh.clone();
        std::thread::spawn(move || worker(s));
    }
    let fs = LazyFs { sh };
    let opts = [
        MountOption::FSName("lazyfs".into()),
        MountOption::DefaultPermissions,
    ];
    fuser::mount2(fs, std::path::Path::new(&a[1]), &opts).expect("lazyfs mount failed");
}
