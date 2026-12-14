//! FUSE adapter for the CI-OS ceiling experiments.
//!
//! `fusefs --null <mnt>`: Level 0, constant replies with almost no logic.
//! `fusefs <mnt>`: Level 1/2, the in-memory engine behind FUSE.
//!
//! Usage: sudo is not required on GitHub-hosted runners (fusermount3 is
//! setuid), but the daemon and the benchmark must run as the same user.

use engine::{Kind, MemFs, ROOT};
use fuser::{
    FileAttr, FileType, Filesystem, MountOption, ReplyAttr, ReplyCreate, ReplyData, ReplyDirectory,
    ReplyEmpty, ReplyEntry, ReplyOpen, ReplyStatfs, ReplyWrite, Request, TimeOrNow,
};
use std::ffi::OsStr;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const TTL: Duration = Duration::from_secs(1);

fn ft(kind: Kind) -> FileType {
    match kind {
        Kind::Dir => FileType::Directory,
        Kind::File => FileType::RegularFile,
        Kind::Symlink => FileType::Symlink,
    }
}

fn ts(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs)
}

fn to_attr(st: &engine::Stat) -> FileAttr {
    let t = ts(st.mtime);
    FileAttr {
        ino: st.ino,
        size: st.size,
        blocks: (st.size + 511) / 512,
        atime: t,
        mtime: t,
        ctime: t,
        crtime: t,
        kind: ft(st.kind),
        perm: (st.mode & 0o7777) as u16,
        nlink: st.nlink,
        uid: unsafe { libc::getuid() },
        gid: unsafe { libc::getgid() },
        rdev: 0,
        blksize: 4096,
        flags: 0,
    }
}

fn null_attr(ino: u64, kind: FileType, size: u64) -> FileAttr {
    let t = ts(1);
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
        nlink: 1,
        uid: unsafe { libc::getuid() },
        gid: unsafe { libc::getgid() },
        rdev: 0,
        blksize: 4096,
        flags: 0,
    }
}

struct CiFs {
    fs: Mutex<MemFs>,
    null: bool,
}

impl CiFs {
    fn new(null: bool) -> Self {
        CiFs {
            fs: Mutex::new(MemFs::new()),
            null,
        }
    }
}

impl Filesystem for CiFs {
    fn lookup(&mut self, _req: &Request, parent: u64, name: &OsStr, reply: ReplyEntry) {
        if self.null {
            reply.entry(&TTL, &null_attr(2, FileType::RegularFile, 12), 0);
            return;
        }
        let name = name.to_string_lossy();
        let fs = self.fs.lock().unwrap();
        match fs.lookup(parent, &name) {
            Ok(ino) => match fs.stat(ino) {
                Ok(st) => reply.entry(&TTL, &to_attr(&st), 0),
                Err(e) => reply.error(e),
            },
            Err(e) => reply.error(e),
        }
    }

    fn getattr(&mut self, _req: &Request, ino: u64, _fh: Option<u64>, reply: ReplyAttr) {
        if self.null {
            let attr = if ino == ROOT {
                null_attr(ROOT, FileType::Directory, 0)
            } else {
                null_attr(2, FileType::RegularFile, 12)
            };
            reply.attr(&TTL, &attr);
            return;
        }
        let fs = self.fs.lock().unwrap();
        match fs.stat(ino) {
            Ok(st) => reply.attr(&TTL, &to_attr(&st)),
            Err(e) => reply.error(e),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn setattr(
        &mut self,
        _req: &Request,
        ino: u64,
        mode: Option<u32>,
        _uid: Option<u32>,
        _gid: Option<u32>,
        size: Option<u64>,
        _atime: Option<TimeOrNow>,
        mtime: Option<TimeOrNow>,
        _ctime: Option<SystemTime>,
        _fh: Option<u64>,
        _crtime: Option<SystemTime>,
        _chgtime: Option<SystemTime>,
        _bkuptime: Option<SystemTime>,
        _flags: Option<u32>,
        reply: ReplyAttr,
    ) {
        if self.null {
            reply.error(engine::errno::ENOSYS);
            return;
        }
        let mut fs = self.fs.lock().unwrap();
        if let Some(m) = mode {
            if let Err(e) = fs.set_mode(ino, m) {
                reply.error(e);
                return;
            }
        }
        if let Some(s) = size {
            if let Err(e) = fs.truncate(ino, s) {
                reply.error(e);
                return;
            }
        }
        if let Some(TimeOrNow::Time(t)) = mtime {
            let secs = t.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            if let Err(e) = fs.set_mtime(ino, secs) {
                reply.error(e);
                return;
            }
        }
        match fs.stat(ino) {
            Ok(st) => reply.attr(&TTL, &to_attr(&st)),
            Err(e) => reply.error(e),
        }
    }

    fn mkdir(
        &mut self,
        _req: &Request,
        parent: u64,
        name: &OsStr,
        mode: u32,
        _umask: u32,
        reply: ReplyEntry,
    ) {
        if self.null {
            reply.error(engine::errno::ENOSYS);
            return;
        }
        let name = name.to_string_lossy();
        let mut fs = self.fs.lock().unwrap();
        match fs.mkdir(parent, &name, mode) {
            Ok(ino) => match fs.stat(ino) {
                Ok(st) => reply.entry(&TTL, &to_attr(&st), 0),
                Err(e) => reply.error(e),
            },
            Err(e) => reply.error(e),
        }
    }

    fn create(
        &mut self,
        _req: &Request,
        parent: u64,
        name: &OsStr,
        mode: u32,
        _umask: u32,
        _flags: i32,
        reply: ReplyCreate,
    ) {
        if self.null {
            reply.error(engine::errno::ENOSYS);
            return;
        }
        let name = name.to_string_lossy();
        let mut fs = self.fs.lock().unwrap();
        match fs.create(parent, &name, mode, false) {
            Ok(ino) => match fs.stat(ino) {
                Ok(st) => reply.created(&TTL, &to_attr(&st), 0, 0, 0),
                Err(e) => reply.error(e),
            },
            Err(e) => reply.error(e),
        }
    }

    fn open(&mut self, _req: &Request, _ino: u64, _flags: i32, reply: ReplyOpen) {
        reply.opened(0, 0);
    }

    fn read(
        &mut self,
        _req: &Request,
        ino: u64,
        _fh: u64,
        offset: i64,
        size: u32,
        _flags: i32,
        _lock_owner: Option<u64>,
        reply: ReplyData,
    ) {
        if self.null {
            reply.data(b"hello ci-os\n");
            return;
        }
        if offset < 0 {
            reply.error(engine::errno::EINVAL);
            return;
        }
        let fs = self.fs.lock().unwrap();
        match fs.read(ino, offset as u64, size as usize) {
            Ok(data) => reply.data(&data),
            Err(e) => reply.error(e),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn write(
        &mut self,
        _req: &Request,
        ino: u64,
        _fh: u64,
        offset: i64,
        data: &[u8],
        _write_flags: u32,
        _flags: i32,
        _lock_owner: Option<u64>,
        reply: ReplyWrite,
    ) {
        if self.null {
            reply.written(data.len() as u32);
            return;
        }
        if offset < 0 {
            reply.error(engine::errno::EINVAL);
            return;
        }
        let mut fs = self.fs.lock().unwrap();
        match fs.write(ino, offset as u64, data) {
            Ok(n) => reply.written(n as u32),
            Err(e) => reply.error(e),
        }
    }

    fn unlink(&mut self, _req: &Request, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        if self.null {
            reply.ok();
            return;
        }
        let name = name.to_string_lossy();
        match self.fs.lock().unwrap().unlink(parent, &name) {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(e),
        }
    }

    fn rmdir(&mut self, _req: &Request, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        if self.null {
            reply.ok();
            return;
        }
        let name = name.to_string_lossy();
        match self.fs.lock().unwrap().rmdir(parent, &name) {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(e),
        }
    }

    fn rename(
        &mut self,
        _req: &Request,
        parent: u64,
        name: &OsStr,
        newparent: u64,
        newname: &OsStr,
        flags: u32,
        reply: ReplyEmpty,
    ) {
        if self.null {
            reply.ok();
            return;
        }
        let name = name.to_string_lossy();
        let newname = newname.to_string_lossy();
        match self.fs.lock().unwrap().rename(
            parent,
            &name,
            newparent,
            &newname,
            flags & 1 != 0,
        ) {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(e),
        }
    }

    fn readdir(
        &mut self,
        _req: &Request,
        ino: u64,
        _fh: u64,
        offset: i64,
        mut reply: ReplyDirectory,
    ) {
        if self.null {
            let _ = reply.add(ino, 1, FileType::Directory, ".");
            let _ = reply.add(ino, 2, FileType::Directory, "..");
            let _ = reply.add(2, 3, FileType::RegularFile, "hello");
            reply.ok();
            return;
        }
        let mut entries = Vec::new();
        let fs = self.fs.lock().unwrap();
        if fs.readdir(ino, offset.max(0) as usize, &mut entries).is_err() {
            reply.error(engine::errno::ENOENT);
            return;
        }
        for (i, (name, child, kind)) in entries.iter().enumerate() {
            let off = offset.max(0) as usize + i + 1;
            if reply.add(*child, off as i64, ft(*kind), name) {
                break;
            }
        }
        reply.ok();
    }

    fn statfs(&mut self, _req: &Request, _ino: u64, reply: ReplyStatfs) {
        let (blocks, bfree, bavail, files) = self.fs.lock().unwrap().statfs();
        reply.statfs(blocks, bfree, bavail, files, u64::MAX - files, 4096, 255, 4096);
    }

    fn flush(&mut self, _req: &Request, _ino: u64, _fh: u64, _lock_owner: u64, reply: ReplyEmpty) {
        reply.ok();
    }

    fn release(
        &mut self,
        _req: &Request,
        _ino: u64,
        _fh: u64,
        _flags: i32,
        _lock_owner: Option<u64>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        reply.ok();
    }

    fn fsync(&mut self, _req: &Request, _ino: u64, _fh: u64, _datasync: bool, reply: ReplyEmpty) {
        reply.ok();
    }

    fn access(&mut self, _req: &Request, _ino: u64, _mask: i32, reply: ReplyEmpty) {
        reply.ok();
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let null = args.iter().any(|a| a == "--null");
    let mountpoint = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .expect("usage: fusefs [--null] <mountpoint>");
    let fs = CiFs::new(null);
    let options = vec![
        MountOption::FSName("ci-os".to_string()),
        MountOption::AutoUnmount,
        MountOption::DefaultPermissions,
    ];
    fuser::mount2(fs, mountpoint, &options).expect("mount failed");
}
