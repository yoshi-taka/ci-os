//! In-memory namespace engine: nodes, names and directory entries.
//!
//! Safe Rust, no_std. Every mutation reserves its resources before changing
//! state, so an allocation failure leaves the namespace untouched. Names are
//! stored in one byte arena with a coalescing free list; directory entries
//! are open-addressing hash slots, so lookup and insert stay O(1) expected
//! as a directory grows.

use alloc::vec::Vec;
use core::cmp::Ordering;

use crate::name_arena::{NameArena, NameRange};
use crate::{Error, Result};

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

impl Child {
    const EMPTY: Child = Child {
        name_off: 0,
        name_len: 0,
        ino: 0,
    };
    const TOMB: Child = Child {
        name_off: 0,
        name_len: u16::MAX,
        ino: 0,
    };

    fn is_live(&self) -> bool {
        self.name_len != 0 && self.name_len != u16::MAX
    }
}

struct Node {
    parent: Ino,
    kind: Kind,
    nlink: u32,
    opens: u32,
    size: u64,
    /// Open-addressing table: EMPTY stops a probe, TOMB continues it.
    children: Vec<Child>,
    children_len: u32,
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
            children_len: 0,
        }
    }
}

pub struct Namespace {
    nodes: Vec<Node>, // ino = index + 1
    free_nodes: Vec<Ino>,
    names: NameArena<Vec<u8>>,
}

impl Namespace {
    pub fn new() -> Result<Self> {
        let mut ns = Self {
            nodes: Vec::new(),
            free_nodes: Vec::new(),
            names: NameArena::new(Vec::new()),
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

    /// `(name, ino)` entries of a directory, without "." and "..".
    /// Order is unspecified (hash order), as POSIX allows.
    pub fn readdir(&self, dir: Ino) -> Result<impl Iterator<Item = (&[u8], Ino)> + '_> {
        let n = self.node(dir)?;
        if n.kind != Kind::Dir {
            return Err(Error::NotDir);
        }
        Ok(n.children
            .iter()
            .filter(|c| c.is_live())
            .map(|c| (self.name_of(c), c.ino)))
    }

    pub fn lookup(&self, dir: Ino, name: &[u8]) -> Result<Option<Ino>> {
        let n = self.node(dir)?;
        if n.kind != Kind::Dir {
            return Err(Error::NotDir);
        }
        Ok(self
            .find(n, name)
            .and_then(|i| n.children.get(i))
            .map(|c| c.ino))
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
        if n.children_len > 0 {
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
                (Kind::Dir, Kind::Dir) if tn.children_len == 0 => {}
                (Kind::Dir, Kind::Dir) => return Err(Error::NotEmpty),
                (Kind::Dir, _) => return Err(Error::NotDir),
                (_, Kind::Dir) => return Err(Error::IsDir),
                _ => {}
            }
        }

        // Reserve before mutating: hash table room and the new name bytes.
        self.child_reserve(new_dir, 1)?;
        let name = self.names.alloc(new_name)?;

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
        self.child_insert(new_dir, child);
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
        self.node(ino)?;
        Ok(Self::slot(ino))
    }

    fn idx(ino: Ino) -> Option<usize> {
        usize::try_from(ino.checked_sub(1)?).ok()
    }

    fn slot(ino: Ino) -> usize {
        (ino - 1) as usize
    }

    /// A node that is still observable. A freed slot is never handed out:
    /// its ino may be reused, so accepting it would alias two entries.
    fn node(&self, ino: Ino) -> Result<&Node> {
        let i = Self::idx(ino).ok_or(Error::NotFound)?;
        let n = self.nodes.get(i).ok_or(Error::NotFound)?;
        if n.nlink == 0 && n.opens == 0 {
            return Err(Error::NotFound);
        }
        Ok(n)
    }

    fn name_of(&self, c: &Child) -> &[u8] {
        self.names
            .slice(NameRange {
                off: c.name_off,
                len: c.name_len as u32,
            })
            .unwrap_or(&[])
    }

    fn hash_name(&self, name: &[u8]) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325u64;

        for &b in name {
            h ^= b as u64;
            h = h.wrapping_mul(0x100_0000_01b3);
        }
        h
    }

    fn hash_child(&self, c: &Child) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325u64;

        for i in 0..c.name_len as usize {
            if let Some(b) =
                crate::name_arena::ByteStorage::get(self.names.storage(), c.name_off as usize + i)
            {
                h ^= b as u64;
                h = h.wrapping_mul(0x100_0000_01b3);
            }
        }
        h
    }

    fn find(&self, n: &Node, name: &[u8]) -> Option<usize> {
        let mask = n.children.len().checked_sub(1)?;
        if !n.children.len().is_power_of_two() {
            return None;
        }
        let mut i = (self.hash_name(name) as usize) & mask;
        for _ in 0..n.children.len() {
            match n.children.get(i) {
                Some(c) if c.name_len == 0 => return None,
                Some(c) if c.name_len == u16::MAX => {}
                Some(c) => {
                    if self.names.cmp(
                        NameRange {
                            off: c.name_off,
                            len: c.name_len as u32,
                        },
                        name,
                    ) == Ordering::Equal
                    {
                        return Some(i);
                    }
                }
                None => return None,
            }
            i = (i + 1) & mask;
        }
        None
    }

    fn child(&self, dir: Ino, name: &[u8]) -> Result<Ino> {
        let n = self.node(dir)?;
        if n.kind != Kind::Dir {
            return Err(Error::NotDir);
        }
        self.find(n, name)
            .and_then(|i| n.children.get(i))
            .map(|c| c.ino)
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
        // Reserve without mutating: hash table room, node slot, name bytes.
        self.child_reserve(dir, 1)?;
        if self.free_nodes.is_empty() {
            self.nodes.try_reserve(1).map_err(|_| Error::NoMem)?;
        }
        let nr = self.names.alloc(name)?;

        let ino = self.node_alloc(Node::new(dir, kind));
        let child = Child {
            name_off: nr.off,
            name_len: nr.len as u16,
            ino,
        };
        self.child_insert(dir, child);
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
        self.child_reserve(dir, 1)?;
        let nr = self.names.alloc(name)?;
        let child = Child {
            name_off: nr.off,
            name_len: nr.len as u16,
            ino,
        };
        self.child_insert(dir, child);
        Ok(())
    }

    /// Ensure the hash table can take `extra` more entries (fallible).
    fn child_reserve(&mut self, dir: Ino, extra: usize) -> Result<()> {
        let (cap, live, tombs) = {
            let n = self.nodes.get(Self::slot(dir)).ok_or(Error::NotFound)?;
            (
                n.children.len(),
                n.children_len as usize,
                n.children.iter().filter(|c| c.name_len == u16::MAX).count(),
            )
        };
        if cap == 0 {
            return self.rehash(dir, 8);
        }
        if (live + tombs + extra) * 4 > cap * 3 {
            let ncap = cap.checked_mul(2).ok_or(Error::NoMem)?;
            return self.rehash(dir, ncap);
        }
        Ok(())
    }

    /// Replace the table with a larger one. Allocations happen before the swap.
    fn rehash(&mut self, dir: Ino, ncap: usize) -> Result<()> {
        if !ncap.is_power_of_two() {
            return Err(Error::Invalid);
        }
        let mut table: Vec<Child> = Vec::new();
        table.try_reserve_exact(ncap).map_err(|_| Error::NoMem)?;
        table.resize(ncap, Child::EMPTY);
        let old = core::mem::replace(&mut self.nodes[Self::slot(dir)].children, table);
        let mask = ncap - 1;

        for c in old {
            if !c.is_live() {
                continue;
            }
            let mut i = (self.hash_child(&c) as usize) & mask;
            loop {
                let slot = self.nodes[Self::slot(dir)].children.get(i);
                match slot {
                    Some(s) if !s.is_live() => {
                        if let Some(s) = self.nodes[Self::slot(dir)].children.get_mut(i) {
                            *s = c;
                        }
                        break;
                    }
                    Some(_) => i = (i + 1) & mask,
                    None => break,
                }
            }
        }
        Ok(())
    }

    /// Insert into a table with spare capacity (no allocation).
    fn child_insert(&mut self, dir: Ino, c: Child) {
        let cap = match self.nodes.get(Self::slot(dir)) {
            Some(n) => n.children.len(),
            None => return,
        };
        if cap == 0 {
            return;
        }
        let mask = cap - 1;
        let mut i = (self.hash_child(&c) as usize) & mask;
        let mut tomb = None;

        for _ in 0..cap {
            match self.nodes[Self::slot(dir)].children.get(i) {
                Some(s) if s.name_len == 0 => {
                    let at = tomb.unwrap_or(i);
                    if let Some(s) = self.nodes[Self::slot(dir)].children.get_mut(at) {
                        *s = c;
                    }
                    self.nodes[Self::slot(dir)].children_len += 1;
                    return;
                }
                Some(s) if s.name_len == u16::MAX => {
                    if tomb.is_none() {
                        tomb = Some(i);
                    }
                }
                Some(_) => {}
                None => return,
            }
            i = (i + 1) & mask;
        }
        if let Some(at) = tomb {
            if let Some(s) = self.nodes[Self::slot(dir)].children.get_mut(at) {
                *s = c;
            }
            self.nodes[Self::slot(dir)].children_len += 1;
        }
    }

    fn remove_child(&mut self, dir: Ino, name: &[u8], ino: Ino) {
        let at = match self.nodes.get(Self::slot(dir)) {
            Some(n) => self.find(n, name),
            None => None,
        };
        let Some(i) = at else {
            return;
        };
        let n = &mut self.nodes[Self::slot(dir)];
        let c = match n.children.get(i) {
            Some(c) => *c,
            None => return,
        };
        debug_assert_eq!(c.ino, ino);
        if let Some(s) = n.children.get_mut(i) {
            *s = Child::TOMB;
        }
        n.children_len -= 1;
        self.names.free(NameRange {
            off: c.name_off,
            len: c.name_len as u32,
        });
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
