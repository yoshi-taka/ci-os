//! Lazy backing file over an Azure Blob signed URL (GitHub cache service).
//!
//! Serves one read-only file via FUSE from a local sparse cache. The remote
//! blob is a concatenation of independent zstd frames; the index gives each
//! chunk's compressed offset/length and SHA-256. A missing chunk is fetched
//! with one HTTP Range request over a persistent connection, decompressed on
//! its own, verified, and only then served. Failures become EIO, never zeros.
//!
//! Usage: lazyfs <mnt> <url> <index> <cache> <stats>
//! Env: LAZY_PREFETCH (bounded chunks after a miss)

use fuser::{
    FileAttr, FileType, Filesystem, MountOption, ReplyAttr, ReplyData, ReplyDirectory, ReplyEmpty,
    ReplyEntry, ReplyOpen, ReplyStatfs, Request,
};
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::FileExt;
use std::sync::Mutex;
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

struct State {
    size: u64,
    chunk: u64,
    chunks: Vec<Chunk>,
    present: Vec<bool>,
    failed: Vec<bool>,
    cache: File,
    present_file: File,
    stats: File,
    agent: ureq::Agent,
    url: String,
    prefetch: usize,
    fetched_u: u64,
    fetched_c: u64,
}

struct LazyFs {
    st: Mutex<State>,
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

impl State {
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
        let mut present = vec![false; n];
        let mut pb = vec![0u8; n];
        pfile.read_exact_at(&mut pb, 0).ok();
        for (i, b) in pb.iter().enumerate() {
            present[i] = *b == b'1';
        }
        let stats_file = OpenOptions::new().create(true).append(true).open(stats)?;
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout_read(Duration::from_secs(60))
            .build();
        Ok(Self {
            size,
            chunk,
            chunks,
            present,
            failed: vec![false; n],
            cache: cache_file,
            present_file: pfile,
            stats: stats_file,
            agent,
            url: url.to_string(),
            prefetch: std::env::var("LAZY_PREFETCH")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            fetched_u: 0,
            fetched_c: 0,
        })
    }

    fn fetch_comp(&self, range: &str, c_len: u64, c_off: u64) -> Result<Vec<u8>, &'static str> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            let r = self.agent.get(&self.url).set("Range", range).call();
            match r {
                Ok(r) => {
                    if r.status() != 206 && c_off != 0 && r.status() != 200 {
                        return Err("status");
                    }
                    let mut comp = Vec::new();
                    if r.into_reader()
                        .take(c_len + 1)
                        .read_to_end(&mut comp)
                        .is_err()
                        || comp.len() as u64 != c_len
                    {
                        return Err("short");
                    }
                    return Ok(comp);
                }
                Err(_) if attempt < 3 => {
                    std::thread::sleep(Duration::from_millis(200 * attempt));
                }
                Err(_) => return Err("http"),
            }
        }
    }

    fn fetch(&mut self, c: usize) -> Result<(), ()> {
        let (u_len, c_off, c_len, hash) = {
            let ch = &self.chunks[c];
            (ch.u_len, ch.c_off, ch.c_len, ch.hash.clone())
        };
        let t0 = Instant::now();
        let range = format!("bytes={}-{}", c_off, c_off + c_len - 1);
        let comp = match self.fetch_comp(&range, c_len, c_off) {
            Ok(comp) => comp,
            Err(why) => {
                self.fail(c, why, t0);
                return Err(());
            }
        };
        let mut dec = match ruzstd::StreamingDecoder::new(comp.as_slice()) {
            Ok(d) => d,
            Err(_) => {
                self.fail(c, "zstd", t0);
                return Err(());
            }
        };
        let mut data = Vec::with_capacity(u_len as usize);
        if dec.read_to_end(&mut data).is_err() || data.len() as u64 != u_len {
            self.fail(c, "decode", t0);
            return Err(());
        }
        let d = Sha256::digest(&data);
        if hex(d.as_slice()) != hash {
            self.fail(c, "hash", t0);
            return Err(());
        }
        if self.cache.write_all_at(&data, c as u64 * self.chunk).is_err() {
            self.fail(c, "cache", t0);
            return Err(());
        }
        self.present[c] = true;
        self.fetched_u += u_len;
        self.fetched_c += c_len;
        let _ = self.present_file.write_all_at(b"1", c as u64);
        let _ = writeln!(
            self.stats,
            "fetch {c} {u_len} {c_len} {} {} {}",
            t0.elapsed().as_millis(),
            self.fetched_u,
            self.fetched_c
        );
        Ok(())
    }

    fn fail(&mut self, c: usize, why: &str, t0: Instant) {
        self.failed[c] = true;
        let _ = writeln!(self.stats, "fetch-fail {c} {why} {}", t0.elapsed().as_millis());
    }

    fn ensure(&mut self, c: usize) -> Result<(), ()> {
        if c >= self.chunks.len() {
            return Err(());
        }
        if self.present[c] {
            return Ok(());
        }
        if self.failed[c] {
            return Err(());
        }
        // The state mutex serializes callers: a concurrent request for the
        // same chunk waits here and then sees present/failed.
        self.fetch(c)?;
        for k in 1..=self.prefetch {
            let p = c + k;
            if p < self.chunks.len() && !self.present[p] && !self.failed[p] {
                let _ = self.fetch(p);
            }
        }
        Ok(())
    }
}

impl Filesystem for LazyFs {
    fn lookup(&mut self, _req: &Request, parent: u64, name: &OsStr, reply: ReplyEntry) {
        if parent == ROOT && name == OsStr::new("backing") {
            let st = self.st.lock().unwrap();
            reply.entry(&TTL, &attr(FILE, FileType::RegularFile, st.size), 0);
        } else {
            reply.error(libc::ENOENT);
        }
    }

    fn getattr(&mut self, _req: &Request, ino: u64, reply: ReplyAttr) {
        let st = self.st.lock().unwrap();
        match ino {
            ROOT => reply.attr(&TTL, &attr(ROOT, FileType::Directory, 0)),
            FILE => reply.attr(&TTL, &attr(FILE, FileType::RegularFile, st.size)),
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
        let mut st = self.st.lock().unwrap();
        let off = offset as u64;
        if off >= st.size {
            reply.data(&[]);
            return;
        }
        let len = (st.size - off).min(size as u64);
        let first = (off / st.chunk) as usize;
        let last = ((off + len - 1) / st.chunk) as usize;
        for c in first..=last {
            if st.ensure(c).is_err() {
                reply.error(libc::EIO);
                return;
            }
        }
        let mut buf = vec![0u8; len as usize];
        if st.cache.read_exact_at(&mut buf, off).is_err() {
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
    let st = State::load(&a[2], &a[3], &a[4], &a[5]).unwrap_or_else(|e| {
        eprintln!("lazyfs: {e}");
        std::process::exit(1);
    });
    let fs = LazyFs { st: Mutex::new(st) };
    let opts = [
        MountOption::FSName("lazyfs".into()),
        MountOption::DefaultPermissions,
    ];
    fuser::mount2(fs, std::path::Path::new(&a[1]), &opts).expect("lazyfs mount failed");
}
