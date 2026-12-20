//! Lazy backing file over a range-capable HTTP source.
//!
//! Serves one read-only file via FUSE. Reads are satisfied from a local sparse
//! cache; missing chunks are fetched with an HTTP Range request, verified
//! against a SHA-256 manifest, and only then served. A fetch failure is an
//! error to the reader (never zeros or a short read).
//!
//! Usage: lazyfs <mnt> <url> <manifest> <cache> <stats>

use fuser::{
    FileAttr, FileType, Filesystem, MountOption, ReplyAttr, ReplyData, ReplyDirectory, ReplyEmpty,
    ReplyEntry, ReplyOpen, ReplyStatfs, Request,
};
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::FileExt;
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant, UNIX_EPOCH};

const TTL: Duration = Duration::from_secs(1);
const ROOT: u64 = 1;
const FILE: u64 = 2;

struct State {
    size: u64,
    chunk: u64,
    hashes: Vec<String>,
    present: Vec<bool>,
    failed: Vec<bool>,
    cache: File,
    present_file: File,
    stats: File,
    url: String,
    prefetch: usize,
    fetched_bytes: u64,
    fetched_chunks: u64,
    requests: u64,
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
    fn load(mnt: &str, url: &str, manifest: &str, cache: &str, stats: &str) -> std::io::Result<Self> {
        let mut size: u64 = 0;
        let mut chunk: u64 = 1 << 20;
        let mut hashes = Vec::new();
        for line in BufReader::new(File::open(manifest)?).lines() {
            let line = line?;
            let mut it = line.split_whitespace();
            match it.next() {
                Some("size") => size = it.next().unwrap_or("0").parse().unwrap_or(0),
                Some("chunk") => chunk = it.next().unwrap_or("0").parse().unwrap_or(0),
                Some(h) if !h.starts_with('#') => hashes.push(h.to_string()),
                _ => {}
            }
        }
        if chunk == 0 || size == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "bad manifest",
            ));
        }
        let n = size.div_ceil(chunk) as usize;
        if hashes.len() != n {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("manifest has {} hashes for {} chunks", hashes.len(), n),
            ));
        }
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
        let stats_file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(stats)?;
        let _ = mnt;
        Ok(Self {
            size,
            chunk,
            hashes,
            present,
            failed: vec![false; n],
            cache: cache_file,
            present_file: pfile,
            stats: stats_file,
            url: url.to_string(),
            prefetch: std::env::var("LAZY_PREFETCH")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            fetched_bytes: 0,
            fetched_chunks: 0,
            requests: 0,
        })
    }

    fn fetch(&mut self, c: usize) -> Result<(), ()> {
        let off = c as u64 * self.chunk;
        let len = (self.size - off).min(self.chunk);
        let t0 = Instant::now();
        eprintln!("lazyfs: fetch chunk={c} off={off} len={len}");
        let tmp = format!("/tmp/lazyfs-chunk-{}", std::process::id());
        let range = format!("{}-{}", off, off + len - 1);
        let status = Command::new("curl")
            .args([
                "-fsSL",
                "--max-time",
                "120",
                "-r",
                range.as_str(),
                "-o",
                tmp.as_str(),
                self.url.as_str(),
            ])
            .status();
        let ms = t0.elapsed().as_millis();
        self.fetched_chunks += 1;
        let ok = status.map(|s| s.success()).unwrap_or(false);
        if !ok {
            self.failed[c] = true;
            let _ = writeln!(self.stats, "fetch-fail {c} {ms}");
            return Err(());
        }
        let mut data = Vec::new();
        if File::open(&tmp)
            .and_then(|mut f| f.read_to_end(&mut data))
            .is_err()
            || data.len() as u64 != len
        {
            self.failed[c] = true;
            let _ = writeln!(self.stats, "fetch-short {c} {ms}");
            return Err(());
        }
        let _ = std::fs::remove_file(&tmp);
        let d = Sha256::digest(&data);
        let digest = hex(d.as_slice());
        if digest != self.hashes[c] {
            self.failed[c] = true;
            let _ = writeln!(self.stats, "fetch-bad-hash {c} {ms}");
            return Err(());
        }
        if self.cache.write_all_at(&data, off).is_err() {
            self.failed[c] = true;
            return Err(());
        }
        self.present[c] = true;
        self.fetched_bytes += len;
        let _ = self.present_file.write_all_at(b"1", c as u64);
        let _ = writeln!(
            self.stats,
            "fetch {c} {} {} {}",
            len,
            ms,
            self.fetched_bytes
        );
        Ok(())
    }

    fn ensure(&mut self, c: usize) -> Result<(), ()> {
        if c >= self.present.len() {
            return Err(());
        }
        if self.present[c] {
            return Ok(());
        }
        if self.failed[c] {
            return Err(());
        }
        self.requests += 1;
        self.fetch(c)?;
        for k in 1..=self.prefetch {
            let p = c + k;
            if p < self.present.len() && !self.present[p] && !self.failed[p] {
                let _ = self.fetch(p);
            }
        }
        Ok(())
    }
}

impl Filesystem for LazyFs {
    fn lookup(&mut self, _req: &Request, parent: u64, name: &OsStr, reply: ReplyEntry) {
        eprintln!("lazyfs: lookup parent={parent} name={name:?}");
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
        eprintln!("lazyfs: open ino={ino} flags={flags:#x}");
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
        eprintln!("lazyfs: read off={off} len={len}");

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
        let st = self.st.lock().unwrap();
        reply.statfs(0, 0, 0, 0, 0, 4096, 255, 4096);
        let _ = st.size;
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
        eprintln!("usage: lazyfs <mnt> <url> <manifest> <cache> <stats>");
        std::process::exit(2);
    }
    let st = State::load(&a[1], &a[2], &a[3], &a[4], &a[5]).unwrap_or_else(|e| {
        eprintln!("lazyfs: {e}");
        std::process::exit(1);
    });
    let size = st.size;
    let fs = LazyFs { st: Mutex::new(st) };
    let opts = [
        MountOption::FSName("lazyfs".into()),
        MountOption::DefaultPermissions,
    ];
    let _ = size;
    eprintln!("lazyfs: mounting {} url {}", a[1], a[2]);
    fuser::mount2(fs, std::path::Path::new(&a[1]), &opts).expect("lazyfs mount failed");
}
