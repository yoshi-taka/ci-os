//! In-memory namespace engine: nodes, names and directory entries.
//!
//! Safe Rust, no_std. Every mutation reserves its resources before changing
//! state, so an allocation failure leaves the namespace untouched. Names are
//! stored in one byte arena with a coalescing free list; directory entries
//! are sorted arrays for cache-friendly lookup.

use alloc::vec::Vec;

pub type Ino = u64;

pub const ROOT: Ino = 1;
pub const MAX_NAME: usize = 255;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Dir,
    File,
    Symlink,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    NoMem,
    NotFound,
    Exists,
    NotDir,
    IsDir,
    NotEmpty,
    Invalid,
}

pub type Result<T> = core::result::Result<T, Error>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Stat {
    pub ino: Ino,
    pub parent: Ino,
    pub kind: Kind,
    pub nlink: u32,
    pub size: u64,
}

#[derive(Clone, Copy)]
struct Child {
    name_off: u32,
    name_len: u16,
    ino: Ino,
}

#[derive(Clone, Copy)]
struct NameRange {
    off: u32,
    len: u32,
}

struct Node {
    parent: Ino,
    kind: Kind,
    nlink: u32,
    opens: u32,
    size: u64,
    children: Vec<Child>,
}

impl Node {
    fn new(parent: Ino, kind: Kind) -> Self {
        Self {
            parent,
            kind,
            nlink: match kind {
                Kind::Dir => 2, // "." and the entry in the parent
                _ => 1,
            },
            opens: 0,
            size: 0,
            children: Vec::new(),
        }
    }
}

pub struct Namespace {
    nodes: Vec<Node>, // ino = index + 1
    free_nodes: Vec<Ino>,
    names: Vec<u8>,
    free_names: Vec<NameRange>,
}

impl Namespace {
    pub fn new() -> Result<Self> {
        let mut ns = Self {
            nodes: Vec::new(),
            free_nodes: Vec::new(),
            names: Vec::new(),
            free_names: Vec::new(),
        };
        ns.nodes.try_reserve(1).map_err(|_| Error::NoMem)?;
        ns.nodes.push(Node::new(ROOT, Kind::Dir));
        Ok(ns)
    }

    pub fn stat(&self, ino: Ino) -> Option<Stat> {
        let n = self.nodes.get(Self::idx(ino)?)?;
        // A fully freed slot is not observable; an open-unlinked node is.
        if n.nlink == 0 && n.opens == 0 {
            return None;
        }
        Some(Stat {
            ino,
            parent: n.parent,
            kind: n.kind,
            nlink: n.nlink,
            size: n.size,
        })
    }

    /// Sorted `(name, ino)` entries of a directory, without "." and "..".
    pub fn readdir(&self, dir: Ino) -> Result<impl Iterator<Item = (&[u8], Ino)> + '_> {
        let n = self.node(dir)?;
        if n.kind != Kind::Dir {
            return Err(Error::NotDir);
        }
        Ok(n.children.iter().map(|c| (self.name_of(c), c.ino)))
    }

    pub fn lookup(&self, dir: Ino, name: &[u8]) -> Result<Option<Ino>> {
        let n = self.node(dir)?;
        if n.kind != Kind::Dir {
            return Err(Error::NotDir);
        }
        Ok(self.find(n, name).map(|i| n.children[i].ino))
    }

    pub fn create(&mut self, dir: Ino, name: &[u8], kind: Kind) -> Result<Ino> {
        check_name(name)?;
        if kind == Kind::Dir {
            return Err(Error::Invalid);
        }
        self.insert_child(dir, name, kind)
    }

    pub fn mkdir(&mut self, dir: Ino, name: &[u8]) -> Result<Ino> {
        check_name(name)?;
        let ino = self.insert_child(dir, name, Kind::Dir)?;
        Ok(ino)
    }

    pub fn unlink(&mut self, dir: Ino, name: &[u8]) -> Result<()> {
        let ino = self.child(dir, name)?;
        if self.nodes[Self::slot(ino)].kind == Kind::Dir {
            return Err(Error::IsDir);
        }
        self.remove_child(dir, name, ino);
        self.drop_link(ino);
        Ok(())
    }

    pub fn rmdir(&mut self, dir: Ino, name: &[u8]) -> Result<()> {
        let ino = self.child(dir, name)?;
        let n = &self.nodes[Self::slot(ino)];
        if n.kind != Kind::Dir {
            return Err(Error::NotDir);
        }
        if !n.children.is_empty() {
            return Err(Error::NotEmpty);
        }
        self.remove_child(dir, name, ino);
        self.nodes[Self::slot(dir)].nlink -= 1;
        self.drop_dir(ino);
        Ok(())
    }

    pub fn link(&mut self, ino: Ino, dir: Ino, name: &[u8]) -> Result<()> {
        check_name(name)?;
        let n = self.node(ino)?;
        if n.kind == Kind::Dir {
            return Err(Error::IsDir);
        }
        self.insert_entry(dir, name, ino)?;
        self.nodes[Self::slot(ino)].nlink += 1;
        Ok(())
    }

    /// Rename, replacing an existing target. Directories may only replace
    /// empty directories.
    pub fn rename(
        &mut self,
        old_dir: Ino,
        old_name: &[u8],
        new_dir: Ino,
        new_name: &[u8],
    ) -> Result<()> {
        check_name(new_name)?;
        let ino = self.child(old_dir, old_name)?;
        let kind = self.nodes[Self::slot(ino)].kind;
        if old_dir == new_dir && old_name == new_name {
            return Ok(());
        }
        if kind == Kind::Dir {
            // A directory cannot be moved into its own subtree.
            let mut p = new_dir;
            loop {
                if p == ino {
                    return Err(Error::Invalid);
                }
                if p == ROOT {
                    break;
                }
                p = self.node(p)?.parent;
            }
        }

        let target = self.lookup(new_dir, new_name)?;
        if let Some(t) = target {
            if t == ino {
                return Ok(());
            }
            let tn = &self.nodes[Self::slot(t)];
            match (kind, tn.kind) {
                (Kind::Dir, Kind::Dir) if tn.children.is_empty() => {}
                (Kind::Dir, Kind::Dir) => return Err(Error::NotEmpty),
                (Kind::Dir, _) => return Err(Error::NotDir),
                (_, Kind::Dir) => return Err(Error::IsDir),
                _ => {}
            }
        }

        // Reserve before mutating: the target directory's child array and the
        // new name bytes.
        self.nodes[Self::slot(new_dir)]
            .children
            .try_reserve(1)
            .map_err(|_| Error::NoMem)?;
        let name = self.name_alloc(new_name)?;

        if let Some(t) = target {
            self.remove_child(new_dir, new_name, t);
            if kind == Kind::Dir {
                self.nodes[Self::slot(new_dir)].nlink -= 1;
                self.drop_dir(t);
            } else {
                self.drop_link(t);
            }
        }
        self.remove_child(old_dir, old_name, ino);
        if kind == Kind::Dir {
            self.nodes[Self::slot(old_dir)].nlink -= 1;
            self.nodes[Self::slot(new_dir)].nlink += 1;
        }
        self.nodes[Self::slot(ino)].parent = new_dir;
        let child = Child {
            name_off: name.off,
            name_len: name.len as u16,
            ino,
        };
        self.insert_sorted(new_dir, child);
        Ok(())
    }

    pub fn open(&mut self, ino: Ino) -> Result<()> {
        let i = self.live(ino)?;
        self.nodes[i].opens += 1;
        Ok(())
    }

    pub fn close(&mut self, ino: Ino) -> Result<()> {
        let i = self.live(ino)?;
        if self.nodes[i].opens == 0 {
            return Err(Error::Invalid);
        }
        self.nodes[i].opens -= 1;
        if self.nodes[i].nlink == 0 && self.nodes[i].opens == 0 {
            self.free_node(ino);
        }
        Ok(())
    }

    pub fn set_size(&mut self, ino: Ino, size: u64) -> Result<()> {
        let i = self.live(ino)?;
        self.nodes[i].size = size;
        Ok(())
    }

    // ---------------- internals ----------------

    /// Index of a node that is still observable (linked or open).
    fn live(&self, ino: Ino) -> Result<usize> {
        let i = Self::idx(ino).ok_or(Error::NotFound)?;
        let n = self.nodes.get(i).ok_or(Error::NotFound)?;
        if n.nlink == 0 && n.opens == 0 {
            return Err(Error::NotFound);
        }
        Ok(i)
    }

    fn idx(ino: Ino) -> Option<usize> {
        usize::try_from(ino.checked_sub(1)?).ok()
    }

    fn slot(ino: Ino) -> usize {
        (ino - 1) as usize
    }

    fn node(&self, ino: Ino) -> Result<&Node> {
        Self::idx(ino)
            .and_then(|i| self.nodes.get(i))
            .ok_or(Error::NotFound)
    }

    fn name_of(&self, c: &Child) -> &[u8] {
        &self.names[c.name_off as usize..][..c.name_len as usize]
    }

    fn find(&self, n: &Node, name: &[u8]) -> Option<usize> {
        n.children
            .binary_search_by(|c| self.name_of(c).cmp(name))
            .ok()
    }

    fn child(&self, dir: Ino, name: &[u8]) -> Result<Ino> {
        let n = self.node(dir)?;
        if n.kind != Kind::Dir {
            return Err(Error::NotDir);
        }
        self.find(n, name)
            .map(|i| n.children[i].ino)
            .ok_or(Error::NotFound)
    }

    fn insert_child(&mut self, dir: Ino, name: &[u8], kind: Kind) -> Result<Ino> {
        {
            let n = self.node(dir)?;
            if n.kind != Kind::Dir {
                return Err(Error::NotDir);
            }
            if self.find(n, name).is_some() {
                return Err(Error::Exists);
            }
        }
        // Reserve without mutating: child slot, node slot, name bytes.
        self.nodes[Self::slot(dir)]
            .children
            .try_reserve(1)
            .map_err(|_| Error::NoMem)?;
        if self.free_nodes.is_empty() {
            self.nodes.try_reserve(1).map_err(|_| Error::NoMem)?;
        }
        let nr = self.name_alloc(name)?;

        let ino = self.node_alloc(Node::new(dir, kind));
        let child = Child {
            name_off: nr.off,
            name_len: nr.len as u16,
            ino,
        };
        self.insert_sorted(dir, child);
        if kind == Kind::Dir {
            self.nodes[Self::slot(dir)].nlink += 1;
        }
        Ok(ino)
    }

    fn insert_entry(&mut self, dir: Ino, name: &[u8], ino: Ino) -> Result<()> {
        {
            let n = self.node(dir)?;
            if n.kind != Kind::Dir {
                return Err(Error::NotDir);
            }
            if self.find(n, name).is_some() {
                return Err(Error::Exists);
            }
        }
        self.nodes[Self::slot(dir)]
            .children
            .try_reserve(1)
            .map_err(|_| Error::NoMem)?;
        let nr = self.name_alloc(name)?;
        let child = Child {
            name_off: nr.off,
            name_len: nr.len as u16,
            ino,
        };
        self.insert_sorted(dir, child);
        Ok(())
    }

    fn insert_sorted(&mut self, dir: Ino, child: Child) {
        let at = {
            let n = &self.nodes[Self::slot(dir)];
            let name = &self.names[child.name_off as usize..][..child.name_len as usize];
            n.children
                .binary_search_by(|c| self.name_of(c).cmp(name))
                .unwrap_or_else(|i| i)
        };
        self.nodes[Self::slot(dir)].children.insert(at, child);
    }

    fn remove_child(&mut self, dir: Ino, name: &[u8], ino: Ino) {
        let at = {
            let n = &self.nodes[Self::slot(dir)];
            self.find(n, name)
        };
        if let Some(i) = at {
            let c = self.nodes[Self::slot(dir)].children.remove(i);
            debug_assert_eq!(c.ino, ino);
            self.name_free(NameRange {
                off: c.name_off,
                len: c.name_len as u32,
            });
        }
    }

    fn drop_link(&mut self, ino: Ino) {
        let i = Self::slot(ino);
        self.nodes[i].nlink -= 1;
        if self.nodes[i].nlink == 0 && self.nodes[i].opens == 0 {
            self.free_node(ino);
        }
    }

    /// Drop an empty directory: its "." link disappears with the entry.
    fn drop_dir(&mut self, ino: Ino) {
        let i = Self::slot(ino);
        self.nodes[i].nlink = 0;
        if self.nodes[i].opens == 0 {
            self.free_node(ino);
        }
    }

    fn free_node(&mut self, ino: Ino) {
        // Best effort: a free-list push failure leaks the slot, never the data.
        if self.free_nodes.try_reserve(1).is_ok() {
            self.free_nodes.push(ino);
        }
    }

    fn node_alloc(&mut self, node: Node) -> Ino {
        if let Some(ino) = self.free_nodes.pop() {
            self.nodes[Self::slot(ino)] = node;
            ino
        } else {
            self.nodes.push(node);
            self.nodes.len() as Ino
        }
    }

    fn name_alloc(&mut self, name: &[u8]) -> Result<NameRange> {
        let mut best: Option<usize> = None;
        for (i, r) in self.free_names.iter().enumerate() {
            if r.len as usize >= name.len() && best.is_none_or(|b| self.free_names[b].len > r.len) {
                best = Some(i);
            }
        }
        if let Some(i) = best {
            let r = self.free_names[i];
            self.free_names[i] = NameRange {
                off: r.off + name.len() as u32,
                len: r.len - name.len() as u32,
            };
            if self.free_names[i].len == 0 {
                self.free_names.swap_remove(i);
            }
            self.names[r.off as usize..][..name.len()].copy_from_slice(name);
            return Ok(NameRange {
                off: r.off,
                len: name.len() as u32,
            });
        }
        self.names
            .try_reserve(name.len())
            .map_err(|_| Error::NoMem)?;
        let off = u32::try_from(self.names.len()).map_err(|_| Error::NoMem)?;
        self.names.extend_from_slice(name);
        Ok(NameRange {
            off,
            len: name.len() as u32,
        })
    }

    fn name_free(&mut self, r: NameRange) {
        let mut merged = r;
        let mut i = 0;
        while i < self.free_names.len() {
            let f = self.free_names[i];
            if f.off + f.len == merged.off {
                merged = NameRange {
                    off: f.off,
                    len: f.len + merged.len,
                };
                self.free_names.remove(i);
            } else if merged.off + merged.len == f.off {
                merged = NameRange {
                    off: merged.off,
                    len: merged.len + f.len,
                };
                self.free_names.remove(i);
            } else {
                i += 1;
            }
        }
        // Best effort: a push failure leaks the range but keeps correctness.
        if self.free_names.try_reserve(1).is_ok() {
            self.free_names.push(merged);
        }
    }
}

fn check_name(name: &[u8]) -> Result<()> {
    if name.is_empty()
        || name.len() > MAX_NAME
        || name.contains(&0)
        || name == b"."
        || name == b".."
    {
        return Err(Error::Invalid);
    }
    Ok(())
}
