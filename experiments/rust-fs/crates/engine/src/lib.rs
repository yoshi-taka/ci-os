//! Minimal in-memory namespace engine for CI-OS ceiling experiments.
//!
//! Levels:
//! - Level 1: namespace + metadata (lookup, stat, mkdir, create, readdir)
//! - Level 2: basic file operations (read, write, truncate, rename, unlink, rmdir)
//!
//! Level 3 (disk-backed log) and Level 4 (CI semantics) land in later rounds.
//! The engine is deliberately single-lock: the goal is to measure the cost of
//! the execution path (VFS/FUSE/direct), not to be the final concurrent design.

use std::collections::{BTreeMap, HashMap};

pub const ROOT: u64 = 1;

pub mod errno {
    pub const EPERM: i32 = 1;
    pub const ENOENT: i32 = 2;
    pub const EIO: i32 = 5;
    pub const EEXIST: i32 = 17;
    pub const ENOTDIR: i32 = 20;
    pub const EISDIR: i32 = 21;
    pub const EINVAL: i32 = 22;
    pub const ENOSYS: i32 = 38;
    pub const ENOTEMPTY: i32 = 39;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Dir,
    File,
    Symlink,
}

#[derive(Clone, Debug)]
pub struct Stat {
    pub ino: u64,
    pub parent: u64,
    pub kind: Kind,
    pub mode: u32,
    pub size: u64,
    pub nlink: u32,
    pub mtime: u64,
}

#[derive(Clone)]
struct Node {
    parent: u64,
    name: String,
    kind: Kind,
    mode: u32,
    data: Vec<u8>,
    target: String,
    children: BTreeMap<String, u64>,
    mtime: u64,
}

pub struct MemFs {
    nodes: HashMap<u64, Node>,
    next: u64,
    clock: u64,
}

impl Default for MemFs {
    fn default() -> Self {
        Self::new()
    }
}

impl MemFs {
    pub fn new() -> Self {
        let mut nodes = HashMap::new();
        nodes.insert(
            ROOT,
            Node {
                parent: ROOT,
                name: "/".to_string(),
                kind: Kind::Dir,
                mode: 0o755,
                data: Vec::new(),
                target: String::new(),
                children: BTreeMap::new(),
                mtime: 0,
            },
        );
        MemFs {
            nodes,
            next: 2,
            clock: 0,
        }
    }

    pub fn count(&self) -> usize {
        self.nodes.len()
    }

    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    fn get(&self, ino: u64) -> Result<&Node, i32> {
        self.nodes.get(&ino).ok_or(errno::ENOENT)
    }

    fn get_mut(&mut self, ino: u64) -> Result<&mut Node, i32> {
        self.nodes.get_mut(&ino).ok_or(errno::ENOENT)
    }

    pub fn lookup(&self, parent: u64, name: &str) -> Result<u64, i32> {
        let p = self.get(parent)?;
        if p.kind != Kind::Dir {
            return Err(errno::ENOTDIR);
        }
        p.children.get(name).copied().ok_or(errno::ENOENT)
    }

    pub fn stat(&self, ino: u64) -> Result<Stat, i32> {
        let n = self.get(ino)?;
        let nlink = match n.kind {
            Kind::Dir => {
                2 + n.children
                    .values()
                    .filter(|c| matches!(self.nodes.get(c), Some(x) if x.kind == Kind::Dir))
                    .count() as u32
            }
            _ => 1,
        };
        Ok(Stat {
            ino,
            parent: n.parent,
            kind: n.kind,
            mode: n.mode,
            size: if n.kind == Kind::Dir {
                0
            } else {
                n.data.len() as u64
            },
            nlink,
            mtime: n.mtime,
        })
    }

    fn make(&mut self, parent: u64, name: &str, kind: Kind, mode: u32) -> Result<u64, i32> {
        let ino = self.next;
        self.next += 1;
        let mtime = self.tick();
        self.nodes.insert(
            ino,
            Node {
                parent,
                name: name.to_string(),
                kind,
                mode,
                data: Vec::new(),
                target: String::new(),
                children: BTreeMap::new(),
                mtime,
            },
        );
        self.get_mut(parent)?.children.insert(name.to_string(), ino);
        Ok(ino)
    }

    pub fn create(&mut self, parent: u64, name: &str, mode: u32, excl: bool) -> Result<u64, i32> {
        let existing = {
            let p = self.get(parent)?;
            if p.kind != Kind::Dir {
                return Err(errno::ENOTDIR);
            }
            p.children.get(name).copied()
        };
        if let Some(ino) = existing {
            let kind = self.get(ino)?.kind;
            if kind == Kind::Dir {
                return Err(errno::EISDIR);
            }
            if excl {
                return Err(errno::EEXIST);
            }
            return Ok(ino);
        }
        self.make(parent, name, Kind::File, mode)
    }

    pub fn mkdir(&mut self, parent: u64, name: &str, mode: u32) -> Result<u64, i32> {
        let existing = {
            let p = self.get(parent)?;
            if p.kind != Kind::Dir {
                return Err(errno::ENOTDIR);
            }
            p.children.get(name).copied()
        };
        if existing.is_some() {
            return Err(errno::EEXIST);
        }
        self.make(parent, name, Kind::Dir, mode)
    }

    pub fn read(&self, ino: u64, off: u64, size: usize) -> Result<Vec<u8>, i32> {
        let n = self.get(ino)?;
        if n.kind == Kind::Dir {
            return Err(errno::EISDIR);
        }
        let start = (off as usize).min(n.data.len());
        let end = (start + size).min(n.data.len());
        Ok(n.data[start..end].to_vec())
    }

    pub fn write(&mut self, ino: u64, off: u64, data: &[u8]) -> Result<usize, i32> {
        let mtime = self.tick();
        let n = self.get_mut(ino)?;
        if n.kind == Kind::Dir {
            return Err(errno::EISDIR);
        }
        let end = off as usize + data.len();
        if n.data.len() < end {
            n.data.resize(end, 0);
        }
        n.data[off as usize..end].copy_from_slice(data);
        n.mtime = mtime;
        Ok(data.len())
    }

    pub fn truncate(&mut self, ino: u64, size: u64) -> Result<(), i32> {
        let mtime = self.tick();
        let n = self.get_mut(ino)?;
        if n.kind == Kind::Dir {
            return Err(errno::EISDIR);
        }
        n.data.resize(size as usize, 0);
        n.mtime = mtime;
        Ok(())
    }

    pub fn set_mode(&mut self, ino: u64, mode: u32) -> Result<(), i32> {
        let n = self.get_mut(ino)?;
        n.mode = (n.mode & !0o7777) | (mode & 0o7777);
        Ok(())
    }

    pub fn set_mtime(&mut self, ino: u64, mtime: u64) -> Result<(), i32> {
        self.get_mut(ino)?.mtime = mtime;
        Ok(())
    }

    pub fn unlink(&mut self, parent: u64, name: &str) -> Result<(), i32> {
        let ino = self.lookup(parent, name)?;
        if self.get(ino)?.kind == Kind::Dir {
            return Err(errno::EISDIR);
        }
        self.get_mut(parent)?.children.remove(name);
        self.nodes.remove(&ino);
        Ok(())
    }

    pub fn rmdir(&mut self, parent: u64, name: &str) -> Result<(), i32> {
        let ino = self.lookup(parent, name)?;
        {
            let n = self.get(ino)?;
            if n.kind != Kind::Dir {
                return Err(errno::ENOTDIR);
            }
            if !n.children.is_empty() {
                return Err(errno::ENOTEMPTY);
            }
            if ino == ROOT {
                return Err(errno::EINVAL);
            }
        }
        self.get_mut(parent)?.children.remove(name);
        self.nodes.remove(&ino);
        Ok(())
    }

    pub fn rename(
        &mut self,
        p1: u64,
        n1: &str,
        p2: u64,
        n2: &str,
        noreplace: bool,
    ) -> Result<(), i32> {
        let ino = self.lookup(p1, n1)?;
        if self.get(p2)?.kind != Kind::Dir {
            return Err(errno::ENOTDIR);
        }
        // Refuse moving a directory into its own subtree.
        let mut cur = p2;
        loop {
            if cur == ino {
                return Err(errno::EINVAL);
            }
            let n = self.get(cur)?;
            if n.parent == cur {
                break;
            }
            cur = n.parent;
        }
        if let Ok(t) = self.lookup(p2, n2) {
            if t == ino {
                return Ok(());
            }
            if noreplace {
                return Err(errno::EEXIST);
            }
            let tk = self.get(t)?.kind;
            let ik = self.get(ino)?.kind;
            if tk == Kind::Dir && ik != Kind::Dir {
                return Err(errno::EISDIR);
            }
            if tk != Kind::Dir && ik == Kind::Dir {
                return Err(errno::ENOTDIR);
            }
            if tk == Kind::Dir && !self.get(t)?.children.is_empty() {
                return Err(errno::ENOTEMPTY);
            }
            self.nodes.remove(&t);
        }
        self.get_mut(p1)?.children.remove(n1);
        self.get_mut(p2)?.children.insert(n2.to_string(), ino);
        let n = self.get_mut(ino)?;
        n.parent = p2;
        n.name = n2.to_string();
        Ok(())
    }

    pub fn readdir(
        &self,
        ino: u64,
        offset: usize,
        sink: &mut Vec<(String, u64, Kind)>,
    ) -> Result<(), i32> {
        let n = self.get(ino)?;
        if n.kind != Kind::Dir {
            return Err(errno::ENOTDIR);
        }
        let mut all: Vec<(String, u64, Kind)> = Vec::with_capacity(n.children.len() + 2);
        all.push((".".to_string(), ino, Kind::Dir));
        all.push(("..".to_string(), n.parent, Kind::Dir));
        for (name, child) in &n.children {
            let kind = self.nodes.get(child).map(|x| x.kind).unwrap_or(Kind::File);
            all.push((name.clone(), *child, kind));
        }
        sink.extend(all.into_iter().skip(offset));
        Ok(())
    }

    pub fn symlink(&mut self, parent: u64, name: &str, target: &str) -> Result<u64, i32> {
        if self.lookup(parent, name).is_ok() {
            return Err(errno::EEXIST);
        }
        let ino = self.make(parent, name, Kind::Symlink, 0o777)?;
        self.get_mut(ino)?.target = target.to_string();
        Ok(ino)
    }

    pub fn readlink(&self, ino: u64) -> Result<String, i32> {
        let n = self.get(ino)?;
        if n.kind != Kind::Symlink {
            return Err(errno::EINVAL);
        }
        Ok(n.target.clone())
    }

    pub fn statfs(&self) -> (u64, u64, u64, u64) {
        let files = self.nodes.len() as u64;
        (1 << 20, 1 << 19, 1 << 19, files)
    }
}

// ---------------------------------------------------------------------------
// Concurrent engine: sharded inode table, per-inode locks, batched allocator.
// The point is to remove the single global Mutex and to separate contention
// sources (inode map, directory children, file data, allocator).
// ---------------------------------------------------------------------------
pub mod conc {
    use super::{errno, Kind, ROOT};
    use std::collections::{BTreeMap, HashMap};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, RwLock};

    const NSHARDS: usize = 64;

    #[repr(align(64))]
    struct Shard(RwLock<HashMap<u64, Arc<Inode>>>);

    pub struct Inode {
        pub ino: u64,
        pub parent: AtomicU64,
        pub kind: Kind,
        pub mode: u32,
        pub size: AtomicU64,
        pub mtime: AtomicU64,
        pub data: RwLock<Vec<u8>>,
        pub children: Mutex<BTreeMap<String, u64>>,
    }

    pub struct ConcFs {
        shards: Vec<Shard>,
        next: AtomicU64,
        clock: AtomicU64,
    }

    impl Default for ConcFs {
        fn default() -> Self {
            Self::new()
        }
    }

    impl ConcFs {
        pub fn new() -> Self {
            let mut shards = Vec::with_capacity(NSHARDS);
            for _ in 0..NSHARDS {
                shards.push(Shard(RwLock::new(HashMap::new())));
            }
            let fs = ConcFs {
                shards,
                next: AtomicU64::new(2),
                clock: AtomicU64::new(1),
            };
            let root = Arc::new(Inode {
                ino: ROOT,
                parent: AtomicU64::new(ROOT),
                kind: Kind::Dir,
                mode: 0o755,
                size: AtomicU64::new(0),
                mtime: AtomicU64::new(0),
                data: RwLock::new(Vec::new()),
                children: Mutex::new(BTreeMap::new()),
            });
            fs.shards[(ROOT as usize) % NSHARDS]
                .0
                .write()
                .unwrap()
                .insert(ROOT, root);
            fs
        }

        /// Reserve a contiguous block of inode numbers (one atomic op per batch).
        pub fn next_batch(&self, n: u64) -> u64 {
            self.next.fetch_add(n, Ordering::Relaxed)
        }

        fn get(&self, ino: u64) -> Option<Arc<Inode>> {
            self.shards[(ino as usize) % NSHARDS]
                .0
                .read()
                .unwrap()
                .get(&ino)
                .cloned()
        }

        fn insert(&self, inode: Arc<Inode>) {
            self.shards[(inode.ino as usize) % NSHARDS]
                .0
                .write()
                .unwrap()
                .insert(inode.ino, inode);
        }

        fn remove(&self, ino: u64) -> Option<Arc<Inode>> {
            self.shards[(ino as usize) % NSHARDS]
                .0
                .write()
                .unwrap()
                .remove(&ino)
        }

        pub fn mkdir(&self, parent: u64, name: &str, mode: u32, ino: u64) -> Result<u64, i32> {
            let p = self.get(parent).ok_or(errno::ENOENT)?;
            if p.kind != Kind::Dir {
                return Err(errno::ENOTDIR);
            }
            let mut c = p.children.lock().unwrap();
            if let Some(x) = c.get(name) {
                return Ok(*x);
            }
            let node = Arc::new(Inode {
                ino,
                parent: AtomicU64::new(parent),
                kind: Kind::Dir,
                mode,
                size: AtomicU64::new(0),
                mtime: AtomicU64::new(0),
                data: RwLock::new(Vec::new()),
                children: Mutex::new(BTreeMap::new()),
            });
            self.insert(node);
            c.insert(name.to_string(), ino);
            Ok(ino)
        }

        pub fn create(&self, parent: u64, name: &str, mode: u32, ino: u64) -> Result<u64, i32> {
            let p = self.get(parent).ok_or(errno::ENOENT)?;
            if p.kind != Kind::Dir {
                return Err(errno::ENOTDIR);
            }
            let mut c = p.children.lock().unwrap();
            if let Some(x) = c.get(name) {
                return Ok(*x);
            }
            let node = Arc::new(Inode {
                ino,
                parent: AtomicU64::new(parent),
                kind: Kind::File,
                mode,
                size: AtomicU64::new(0),
                mtime: AtomicU64::new(0),
                data: RwLock::new(Vec::new()),
                children: Mutex::new(BTreeMap::new()),
            });
            self.insert(node);
            c.insert(name.to_string(), ino);
            Ok(ino)
        }

        pub fn write(&self, ino: u64, off: u64, data: &[u8]) -> Result<usize, i32> {
            let n = self.get(ino).ok_or(errno::ENOENT)?;
            let mut d = n.data.write().unwrap();
            let end = off as usize + data.len();
            if d.len() < end {
                d.resize(end, 0);
            }
            d[off as usize..end].copy_from_slice(data);
            n.size.fetch_max(end as u64, Ordering::Relaxed);
            n.mtime.fetch_add(1, Ordering::Relaxed);
            Ok(data.len())
        }

        pub fn read(&self, ino: u64, off: u64, size: usize) -> Result<Vec<u8>, i32> {
            let n = self.get(ino).ok_or(errno::ENOENT)?;
            let d = n.data.read().unwrap();
            let start = (off as usize).min(d.len());
            let end = (start + size).min(d.len());
            Ok(d[start..end].to_vec())
        }

        pub fn stat(&self, ino: u64) -> Result<(u64, u64), i32> {
            let n = self.get(ino).ok_or(errno::ENOENT)?;
            Ok((n.size.load(Ordering::Relaxed), n.mode as u64))
        }

        pub fn unlink(&self, parent: u64, name: &str) -> Result<(), i32> {
            let p = self.get(parent).ok_or(errno::ENOENT)?;
            let mut c = p.children.lock().unwrap();
            let ino = c.remove(name).ok_or(errno::ENOENT)?;
            drop(c);
            self.remove(ino);
            Ok(())
        }

        pub fn rename(&self, p1: u64, n1: &str, p2: u64, n2: &str) -> Result<(), i32> {
            let a = self.get(p1).ok_or(errno::ENOENT)?;
            let b = self.get(p2).ok_or(errno::ENOENT)?;
            if p1 == p2 {
                let mut c = a.children.lock().unwrap();
                if let Some(x) = c.remove(n1) {
                    c.insert(n2.to_string(), x);
                }
                return Ok(());
            }
            let (first, second) = if p1 < p2 { (a, b) } else { (b, a) };
            let mut c1 = first.children.lock().unwrap();
            let mut c2 = second.children.lock().unwrap();
            let (from, to, name_from, name_to) = if p1 < p2 {
                (&mut c1, &mut c2, n1, n2)
            } else {
                (&mut c2, &mut c1, n1, n2)
            };
            if let Some(x) = from.remove(name_from) {
                to.insert(name_to.to_string(), x);
            }
            Ok(())
        }

        pub fn readdir(&self, ino: u64) -> Result<Vec<(String, u64)>, i32> {
            let n = self.get(ino).ok_or(errno::ENOENT)?;
            if n.kind != Kind::Dir {
                return Err(errno::ENOTDIR);
            }
            let c = n.children.lock().unwrap();
            Ok(c.iter().map(|(k, v)| (k.clone(), *v)).collect())
        }
    }
}
