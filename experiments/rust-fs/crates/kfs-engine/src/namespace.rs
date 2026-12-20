//! In-memory namespace engine: nodes, names and directory entries.
//!
//! Safe Rust, no_std. Every mutation reserves its resources before changing
//! state, so an allocation failure leaves the namespace untouched. Names are
//! stored in one byte arena with a coalescing free list; directory entries
//! are open-addressing hash slots, so lookup and insert stay O(1) expected
//! as a directory grows.
//!
//! Storage is split into three traits so the same semantics run in userspace
//! and in the kernel without a global allocator:
//! - [`NodeStore`]: node slots (`Vec` in userspace, `Pool` in the kernel),
//! - [`TableStore`]: per-directory hash tables (`Vec` or chunked buddy),
//! - [`ByteStorage`]: name bytes (`Vec` or `ChunkedVec`).
//!
//! Tables grow by doubling. Deletion shifts later entries back into the hole
//! (Knuth's algorithm R) instead of leaving tombstones, so probe sequences
//! stay short under remove-heavy workloads and no purge pass is needed.

#[cfg(not(kernel_build))]
use alloc::vec::Vec;
use core::cell::Cell;
use core::cmp::Ordering;

use crate::name_arena::{ByteStorage, NameArena, NameRange};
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
    /// Permission bits (07777); 0 means "no mode stored yet".
    pub mode: u16,
}

/// One open-addressing hash slot. meta == 0 is empty, u16::MAX is a
/// tombstone. Short names (<= 10 bytes) are stored inline in the slot, so a
/// lookup does not touch the name arena. Longer names keep a NameArena range
/// in the first four bytes of the inline area.
const INLINE_NAME_MAX: usize = 10;
const META_KIND_SHIFT: u16 = 8;
const META_LONG: u16 = 0x0400;

fn child_kind_tag(kind: Kind) -> u16 {
    (match kind {
        Kind::File => 0,
        Kind::Dir => 1,
        Kind::Symlink => 2,
    }) << META_KIND_SHIFT
}

#[derive(Clone, Copy)]
pub struct Child {
    pub ino: u32,
    pub meta: u16,
    pub name: [u8; INLINE_NAME_MAX],
}

/// Owned name view for readdir callers; short names do not reference the
/// arena and can be copied out of the hash slot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StoredName {
    Inline { len: u8, bytes: [u8; INLINE_NAME_MAX] },
    Arena(NameRange),
}

impl StoredName {
    pub fn len(&self) -> usize {
        match self {
            StoredName::Inline { len, .. } => *len as usize,
            StoredName::Arena(r) => r.len as usize,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn inline(&self) -> Option<&[u8]> {
        match self {
            StoredName::Inline { len, bytes } => Some(&bytes[..*len as usize]),
            StoredName::Arena(_) => None,
        }
    }

    pub fn arena_range(&self) -> Option<NameRange> {
        match self {
            StoredName::Arena(r) => Some(*r),
            StoredName::Inline { .. } => None,
        }
    }
}

impl Child {
    pub const EMPTY: Child = Child {
        ino: 0,
        meta: 0,
        name: [0; INLINE_NAME_MAX],
    };
    pub const TOMB: Child = Child {
        ino: 0,
        meta: u16::MAX,
        name: [0; INLINE_NAME_MAX],
    };

    pub fn is_live(&self) -> bool {
        self.meta != 0 && self.meta != u16::MAX
    }

    pub fn name_len(&self) -> usize {
        (self.meta & 0xff) as usize
    }

    /// Entry kind cached in the hash slot, so readdir does not touch the
    /// node pool for every entry.
    pub fn kind(&self) -> Kind {
        match (self.meta >> META_KIND_SHIFT) & 3 {
            1 => Kind::Dir,
            2 => Kind::Symlink,
            _ => Kind::File,
        }
    }

    pub fn new_inline(name: &[u8], ino: u32, kind: Kind) -> Self {
        let mut bytes = [0u8; INLINE_NAME_MAX];
        bytes[..name.len()].copy_from_slice(name);
        Child {
            ino,
            meta: name.len() as u16 | child_kind_tag(kind),
            name: bytes,
        }
    }

    pub fn new_arena(r: NameRange, ino: u32, kind: Kind) -> Self {
        let mut name = [0u8; INLINE_NAME_MAX];
        name[..4].copy_from_slice(&r.off.to_le_bytes());
        Child {
            ino,
            meta: (r.len as u16 & 0xff) | child_kind_tag(kind) | META_LONG,
            name,
        }
    }

    pub fn inline_name(&self) -> Option<&[u8]> {
        if self.meta & META_LONG == 0 {
            Some(&self.name[..self.name_len()])
        } else {
            None
        }
    }

    pub fn arena_range(&self) -> Option<NameRange> {
        if self.meta & META_LONG != 0 {
            let off = u32::from_le_bytes([self.name[0], self.name[1], self.name[2], self.name[3]]);
            Some(NameRange {
                off,
                len: self.name_len() as u32,
            })
        } else {
            None
        }
    }

    pub fn stored(&self) -> StoredName {
        if let Some(s) = self.inline_name() {
            let mut bytes = [0u8; INLINE_NAME_MAX];
            bytes[..s.len()].copy_from_slice(s);
            StoredName::Inline {
                len: s.len() as u8,
                bytes,
            }
        } else {
            StoredName::Arena(self.arena_range().unwrap_or(NameRange { off: 0, len: 0 }))
        }
    }

    pub fn free_header(tag: u16, next: u32, prev: u32) -> Self {
        let mut name = [0u8; INLINE_NAME_MAX];
        name[..4].copy_from_slice(&prev.to_le_bytes());
        Child {
            ino: next,
            meta: tag,
            name,
        }
    }

    pub fn free_prev(&self) -> u32 {
        u32::from_le_bytes([self.name[0], self.name[1], self.name[2], self.name[3]])
    }

    pub fn set_free_prev(&mut self, prev: u32) {
        self.name[..4].copy_from_slice(&prev.to_le_bytes());
    }
}

const _: () = assert!(core::mem::size_of::<Child>() == 16);

pub struct Node {
    parent: u32,
    kind: Kind,
    nlink: u32,
    opens: u32,
    size: u64,
    /// Hash table token; 0 means no table yet.
    table: u64,
    /// Live entries in `table`.
    children_len: u32,
    /// Permission bits (07777), stored so a re-iget keeps them.
    mode: u16,
    /// Caller payload (e.g. a file-data handle + 1); fits in u32.
    aux: u32,
}

impl Node {
    pub fn new(parent: Ino, kind: Kind) -> Self {
        Self {
            parent: parent as u32,
            kind,
            nlink: match kind {
                Kind::Dir => 2, // "." and the entry in the parent
                _ => 1,
            },
            opens: 0,
            size: 0,
            table: 0,
            children_len: 0,
            mode: 0,
            aux: 0,
        }
    }
}

// Nodes dominate memory at 1M+ files. parent and aux fit in u32 (ino and
// kernel file handles are u32-derived), keeping the slot at 40 B so a 16 B
// inline-name Child costs no extra total memory at 1M entries.
const _: () = assert!(core::mem::size_of::<Node>() == 40);

/// Node slots. `alloc` returns a reusable handle (never `u32::MAX`).
pub trait NodeStore {
    fn alloc(&mut self, node: Node) -> Result<u32>;
    fn get(&self, h: u32) -> Option<&Node>;
    fn get_mut(&mut self, h: u32) -> Option<&mut Node>;
    fn free(&mut self, h: u32);

    /// Checkpoint image support; stores that cannot be imaged keep the
    /// defaults and `NamespaceOver::image_read` fails.
    fn image_len(&self) -> usize {
        0
    }
    fn image_write(&self, _dst: &mut [u8]) -> usize {
        0
    }
    fn image_read(&mut self, _base: *mut u8, _span: usize, _off: usize) -> Result<usize> {
        Err(Error::Invalid)
    }
}

/// Per-directory hash tables. A token is opaque to the namespace; 0 is
/// reserved for "no table" and is never passed to the implementation.
pub trait TableStore {
    /// Allocate a table with at least `min` slots; capacity is a power of 2.
    fn alloc(&mut self, min: usize) -> Result<u64>;
    fn cap(&self, t: u64) -> usize;
    fn get(&self, t: u64, i: usize) -> Option<Child>;
    fn set(&mut self, t: u64, i: usize, c: Child);
    fn free(&mut self, t: u64);

    /// Checkpoint image support (see [\`NodeStore\`]).
    fn image_len(&self) -> usize {
        0
    }
    fn image_write(&self, _dst: &mut [u8]) -> usize {
        0
    }
    fn image_read(&mut self, _base: *mut u8, _span: usize, _off: usize) -> Result<usize> {
        Err(Error::Invalid)
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Stats {
    /// Directory searches (one per lookup/insert/remove probe sequence).
    pub lookups: u64,
    /// Hash slots examined by those searches.
    pub probes: u64,
    /// Entries inserted (create, mkdir, link, rename).
    pub inserts: u64,
    /// Table rebuilds (growth or tombstone purge).
    pub rehashes: u64,
    /// Node slots handed out.
    pub node_allocs: u64,
    /// Entries removed (unlink, rename-over, rmdir).
    pub removes: u64,
    /// Entries moved while rebuilding a table.
    pub rehash_moves: u64,
    /// Longest probe sequence seen at any search.
    pub probes_max: u64,
    /// Directory-table slots currently allocated.
    pub slots: u64,
    /// Live directory entries currently stored.
    pub entries: u64,
}

#[derive(Default)]
struct Counters {
    lookups: Cell<u64>,
    probes: Cell<u64>,
    inserts: Cell<u64>,
    rehashes: Cell<u64>,
    node_allocs: Cell<u64>,
    removes: Cell<u64>,
    rehash_moves: Cell<u64>,
    probes_max: Cell<u64>,
    slots: Cell<u64>,
    entries: Cell<u64>,
}

pub struct NamespaceOver<N: NodeStore, T: TableStore, S: ByteStorage> {
    nodes: N,
    tables: T,
    names: NameArena<S>,
    counters: Counters,
}

/// Userspace default: `Vec` storage everywhere.
#[cfg(not(kernel_build))]
pub type Namespace = NamespaceOver<VecNodes, VecTables, Vec<u8>>;

#[cfg(not(kernel_build))]
impl Namespace {
    pub fn new() -> Result<Self> {
        Self::with_stores(
            VecNodes::default(),
            VecTables::default(),
            NameArena::new(Vec::new()),
        )
    }
}

impl<N: NodeStore, T: TableStore, S: ByteStorage> NamespaceOver<N, T, S> {
    /// Build a namespace over explicit storage. The node store must hand out
    /// handle 0 for the root, so the root keeps inode number [`ROOT`].
    pub fn with_stores(nodes: N, tables: T, names: NameArena<S>) -> Result<Self> {
        let mut ns = Self {
            nodes,
            tables,
            names,
            counters: Counters::default(),
        };
        let h = ns.nodes.alloc(Node::new(ROOT, Kind::Dir))?;
        if h != 0 {
            return Err(Error::Invalid);
        }
        Ok(ns)
    }

    /// Directory-table storage (for backend-specific measurements).
    pub fn tables(&self) -> &T {
        &self.tables
    }

    pub fn stats(&self) -> Stats {
        Stats {
            lookups: self.counters.lookups.get(),
            probes: self.counters.probes.get(),
            inserts: self.counters.inserts.get(),
            rehashes: self.counters.rehashes.get(),
            node_allocs: self.counters.node_allocs.get(),
            removes: self.counters.removes.get(),
            rehash_moves: self.counters.rehash_moves.get(),
            probes_max: self.counters.probes_max.get(),
            slots: self.counters.slots.get(),
            entries: self.counters.entries.get(),
        }
    }

    /// Bytes of the namespace checkpoint image (nodes, tables, names).
    /// Counters are statistics only; they restart at zero after a restore.
    pub fn image_len(&self) -> usize {
        self.nodes.image_len() + self.tables.image_len() + self.names.image_len()
    }

    pub fn image_write(&self, dst: &mut [u8]) -> usize {
        if dst.len() < self.image_len() {
            return 0;
        }
        let a = self.nodes.image_write(dst);
        if a == 0 {
            return 0;
        }
        let Some(rest) = dst.get_mut(a..) else {
            return 0;
        };
        let b = self.tables.image_write(rest);
        if b == 0 {
            return 0;
        }
        let Some(rest) = dst.get_mut(a + b..) else {
            return 0;
        };
        let c = self.names.image_write(rest);
        if c == 0 {
            return 0;
        }
        a + b + c
    }

    /// Restore from an image written by [\`image_write\`]. Stores point into
    /// \`raw\`, which must outlive the namespace.
    pub fn image_read(&mut self, base: *mut u8, span: usize) -> Result<usize> {
        let a = self.nodes.image_read(base, span, 0)?;
        let b = self.tables.image_read(base, span, a)?;
        let c = self.names.image_read(base, span, a + b)?;
        Ok(a + b + c)
    }

    pub fn stat(&self, ino: Ino) -> Option<Stat> {
        let n = self.nodes.get(Self::handle(ino).ok()?)?;
        // A fully freed slot is not observable; an open-unlinked node is.
        if n.nlink == 0 && n.opens == 0 {
            return None;
        }
        Some(Stat {
            ino,
            parent: n.parent as u64,
            kind: n.kind,
            nlink: n.nlink,
            size: n.size,
            mode: n.mode,
        })
    }

    /// `(name, ino)` entries of a directory, without "." and "..".
    /// Order is unspecified (hash order), as POSIX allows.
    pub fn readdir(
        &self,
        dir: Ino,
    ) -> Result<impl Iterator<Item = (StoredName, Ino)> + '_> {
        let n = self.dir(dir)?;
        let cap = self.cap(n);
        Ok((0..cap).filter_map(move |i| {
            let c = self.table_get(n, i)?;
            if !c.is_live() {
                return None;
            }
            Some((c.stored(), c.ino as Ino + 1))
        }))
    }

    /// Visit live entries without materializing name slices (kernel-safe).
    /// `visit` gets the table slot (a stable readdir offset), the child ino,
    /// its kind and the name range; it returns false to stop early.
    pub fn readdir_ranges(
        &self,
        dir: Ino,
        visit: impl FnMut(usize, Ino, Kind, Child) -> bool,
    ) -> Result<()> {
        self.readdir_ranges_from(dir, 0, visit)
    }

    /// Visit live entries starting at a saved table slot. The slot is the
    /// stable cursor passed back to the caller between getdents calls.
    pub fn readdir_ranges_from(
        &self,
        dir: Ino,
        start: usize,
        mut visit: impl FnMut(usize, Ino, Kind, Child) -> bool,
    ) -> Result<()> {
        let n = self.dir(dir)?;
        let cap = self.cap(n);
        let first = start.min(cap);
        for i in first..cap {
            let Some(c) = self.table_get(n, i) else {
                continue;
            };
            if !c.is_live() {
                continue;
            }
            let kind = c.kind();
            if !visit(i, c.ino as Ino + 1, kind, c) {
                break;
            }
        }
        Ok(())
    }

    /// Resolve a readdir name view to a contiguous slice when available.
    pub fn stored_view<'a>(&'a self, n: &'a StoredName) -> Option<&'a [u8]> {
        match n {
            StoredName::Inline { len, bytes } => Some(&bytes[..*len as usize]),
            StoredName::Arena(r) => self.names.slice_ref(*r),
        }
    }

    pub fn stored_get(&self, n: &StoredName, out: &mut [u8]) -> bool {
        match n {
            StoredName::Inline { len, bytes } => {
                if out.len() < *len as usize {
                    return false;
                }
                out[..*len as usize].copy_from_slice(&bytes[..*len as usize]);
                true
            }
            StoredName::Arena(r) => self.names.get(*r, out),
        }
    }

    /// Copy a stored name into `out`.
    pub fn name(&self, r: NameRange, out: &mut [u8]) -> bool {
        self.names.get(r, out)
    }

    /// Zero-copy stored-name view when the arena has it contiguous.
    pub fn name_slice(&self, r: NameRange) -> Option<&[u8]> {
        self.names.slice_ref(r)
    }

    /// Caller payload attached to a node (the engine never interprets it).
    pub fn aux(&self, ino: Ino) -> Result<u64> {
        Ok(self.node(ino)?.aux as u64)
    }

    pub fn set_aux(&mut self, ino: Ino, aux: u64) -> Result<()> {
        let aux = u32::try_from(aux).map_err(|_| Error::Overflow)?;
        self.node_mut(ino)?.aux = aux;
        Ok(())
    }

    pub fn lookup(&self, dir: Ino, name: &[u8]) -> Result<Option<Ino>> {
        let n = self.dir(dir)?;
        Ok(self
            .find(n, name)
            .and_then(|i| self.table_get(n, i))
            .map(|c| c.ino as Ino + 1))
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
        self.insert_child(dir, name, Kind::Dir)
    }

    pub fn unlink(&mut self, dir: Ino, name: &[u8]) -> Result<()> {
        let (at, c) = self.child_slot(dir, name)?;
        let ino = c.ino as Ino + 1;
        if self.node(ino)?.kind == Kind::Dir {
            return Err(Error::IsDir);
        }
        self.remove_child_at(dir, at, c);
        self.drop_link(ino);
        Ok(())
    }

    pub fn rmdir(&mut self, dir: Ino, name: &[u8]) -> Result<()> {
        let (at, c) = self.child_slot(dir, name)?;
        let ino = c.ino as Ino + 1;
        let n = self.node(ino)?;
        if n.kind != Kind::Dir {
            return Err(Error::NotDir);
        }
        if n.children_len > 0 {
            return Err(Error::NotEmpty);
        }
        self.remove_child_at(dir, at, c);
        if let Some(p) = self.nodes.get_mut(Self::handle(dir)?) {
            p.nlink -= 1;
        }
        self.drop_dir(ino);
        Ok(())
    }

    pub fn link(&mut self, ino: Ino, dir: Ino, name: &[u8]) -> Result<()> {
        check_name(name)?;
        let n = self.node(ino)?;
        if n.kind == Kind::Dir {
            return Err(Error::IsDir);
        }
        self.insert_entry(dir, name, ino, n.kind)?;
        if let Some(n) = self.nodes.get_mut(Self::handle(ino)?) {
            n.nlink += 1;
        }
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
        let new_hash = self.hash_name(new_name);
        let (mut old_at, mut old_c) = self.child_slot(old_dir, old_name)?;
        let ino = old_c.ino as Ino + 1;
        let kind = self.node(ino)?.kind;
        let old_table = self.node(old_dir)?.table;
        if old_dir == new_dir && same_bytes(old_name, new_name) {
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
                p = self.node(p)?.parent as u64;
            }
        }

        let target = self.lookup(new_dir, new_name)?;
        if let Some(t) = target {
            if t == ino {
                return Ok(());
            }
            let tn = self.node(t)?;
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
        // A same-directory reserve can rehash the table and move slots.
        if old_dir == new_dir && self.node(old_dir)?.table != old_table {
            let (at, c) = self.child_slot(old_dir, old_name)?;
            old_at = at;
            old_c = c;
        }
        let name_range = if new_name.len() <= INLINE_NAME_MAX {
            None
        } else {
            Some(self.names.alloc(new_name)?)
        };

        if let Some(t) = target {
            // Target lookup may have shifted if old_dir == new_dir only after
            // removing old; remove old first when same dir? Removing old
            // shifts slots, so remove target by name before old slot shift if
            // different dirs; recompute old slot after target removal when
            // same dir is avoided by removing old first and finding target
            // again only if needed.
            if old_dir != new_dir {
                self.remove_child(new_dir, new_name, t);
                self.remove_child_at(old_dir, old_at, old_c);
            } else {
                // Remove old first; target slot may shift.
                self.remove_child_at(old_dir, old_at, old_c);
                self.remove_child(new_dir, new_name, t);
            }
            if kind == Kind::Dir {
                if let Some(p) = self.nodes.get_mut(Self::handle(new_dir)?) {
                    p.nlink -= 1;
                }
                self.drop_dir(t);
            } else {
                self.drop_link(t);
            }
        } else if old_dir != new_dir {
            self.remove_child_at(old_dir, old_at, old_c);
        } else {
            self.remove_child_at(old_dir, old_at, old_c);
        }
        if kind == Kind::Dir {
            if let Some(p) = self.nodes.get_mut(Self::handle(old_dir)?) {
                p.nlink -= 1;
            }
            if let Some(p) = self.nodes.get_mut(Self::handle(new_dir)?) {
                p.nlink += 1;
            }
        }
        if let Some(n) = self.nodes.get_mut(Self::handle(ino)?) {
            n.parent = u32::try_from(new_dir).map_err(|_| Error::Overflow)?;
        }
        let ino_h = Self::handle(ino)?;
        let child = match name_range {
            Some(r) => Child::new_arena(r, ino_h, kind),
            None => Child::new_inline(new_name, ino_h, kind),
        };
        self.child_insert(new_dir, child, new_hash);
        Ok(())
    }

    pub fn open(&mut self, ino: Ino) -> Result<()> {
        let n = self.node_mut(ino)?;
        n.opens += 1;
        Ok(())
    }

    pub fn close(&mut self, ino: Ino) -> Result<()> {
        let h = Self::handle(ino)?;
        let n = self.node_mut(ino)?;
        if n.opens == 0 {
            return Err(Error::Invalid);
        }
        n.opens -= 1;
        if n.nlink == 0 && n.opens == 0 {
            self.nodes.free(h);
        }
        Ok(())
    }

    pub fn set_size(&mut self, ino: Ino, size: u64) -> Result<()> {
        self.node_mut(ino)?.size = size;
        Ok(())
    }

    pub fn mode(&self, ino: Ino) -> Result<u16> {
        Ok(self.node(ino)?.mode)
    }

    pub fn set_mode(&mut self, ino: Ino, mode: u16) -> Result<()> {
        self.node_mut(ino)?.mode = mode & 0o7777;
        Ok(())
    }

    /// Apply create-time metadata and mark a new node open in one node lookup.
    pub fn set_created_meta(&mut self, ino: Ino, mode: u16, aux: u64, open: bool) -> Result<()> {
        let aux = u32::try_from(aux).map_err(|_| Error::Overflow)?;
        let n = self.node_mut(ino)?;
        n.mode = mode & 0o7777;
        n.aux = aux;
        if open {
            n.opens += 1;
        }
        Ok(())
    }

    // ---------------- internals ----------------

    fn handle(ino: Ino) -> Result<u32> {
        let h = ino.checked_sub(1).ok_or(Error::NotFound)?;
        u32::try_from(h).map_err(|_| Error::NotFound)
    }

    /// A node that is still observable (linked or open). A freed slot is
    /// never handed out: its ino may be reused, so accepting it would alias
    /// two directory entries to one node.
    fn node(&self, ino: Ino) -> Result<&Node> {
        let n = self.nodes.get(Self::handle(ino)?).ok_or(Error::NotFound)?;
        if n.nlink == 0 && n.opens == 0 {
            return Err(Error::NotFound);
        }
        Ok(n)
    }

    fn node_mut(&mut self, ino: Ino) -> Result<&mut Node> {
        let n = self
            .nodes
            .get_mut(Self::handle(ino)?)
            .ok_or(Error::NotFound)?;
        if n.nlink == 0 && n.opens == 0 {
            return Err(Error::NotFound);
        }
        Ok(n)
    }

    /// A directory that is still linked into the tree. An open-unlinked
    /// directory is dead: accepting new entries would resurrect a subtree
    /// that is unreachable from the root.
    fn dir(&self, ino: Ino) -> Result<&Node> {
        let n = self.node(ino)?;
        if n.kind != Kind::Dir {
            return Err(Error::NotDir);
        }
        if n.nlink == 0 {
            return Err(Error::NotFound);
        }
        Ok(n)
    }

    fn cap(&self, n: &Node) -> usize {
        if n.table == 0 {
            0
        } else {
            self.tables.cap(n.table)
        }
    }

    fn table_get(&self, n: &Node, i: usize) -> Option<Child> {
        if n.table == 0 {
            None
        } else {
            self.tables.get(n.table, i)
        }
    }

    fn name_matches(&self, c: &Child, name: &[u8]) -> bool {
        if let Some(s) = c.inline_name() {
            s == name
        } else if let Some(r) = c.arena_range() {
            self.names.cmp(r, name) == Ordering::Equal
        } else {
            false
        }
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
        if let Some(s) = c.inline_name() {
            self.hash_name(s)
        } else if let Some(r) = c.arena_range() {
            self.names.hash(r)
        } else {
            0
        }
    }

    fn find_with_hash(&self, n: &Node, name: &[u8], hash: u64) -> Option<usize> {
        #[cfg(not(kernel_build))]
        self.counters.lookups.set(self.counters.lookups.get() + 1);
        let cap = self.cap(n);
        let mask = cap.checked_sub(1)?;
        if !cap.is_power_of_two() {
            return None;
        }
        let mut i = (hash as usize) & mask;
        #[cfg(not(kernel_build))]
        let mut run = 0u64;
        for _ in 0..cap {
            match self.table_get(n, i) {
                Some(c) if c.name_len() == 0 => return None,
                Some(c) => {
                    #[cfg(not(kernel_build))]
                    {
                        run += 1;
                        self.counters.probes.set(self.counters.probes.get() + 1);
                        if run > self.counters.probes_max.get() {
                            self.counters.probes_max.set(run);
                        }
                    }
                    if self.name_matches(&c, name) {
                        return Some(i);
                    }
                }
                None => return None,
            }
            i = (i + 1) & mask;
        }
        None
    }

    fn find(&self, n: &Node, name: &[u8]) -> Option<usize> {
        let hash = self.hash_name(name);
        self.find_with_hash(n, name, hash)
    }

    fn child_slot(&self, dir: Ino, name: &[u8]) -> Result<(usize, Child)> {
        let n = self.dir(dir)?;
        let hash = self.hash_name(name);
        let at = self.find_with_hash(n, name, hash).ok_or(Error::NotFound)?;
        let c = self.table_get(n, at).ok_or(Error::NotFound)?;
        Ok((at, c))
    }

    fn insert_child(&mut self, dir: Ino, name: &[u8], kind: Kind) -> Result<Ino> {
        let hash = self.hash_name(name);
        {
            let n = self.dir(dir)?;
            if self.find_with_hash(n, name, hash).is_some() {
                return Err(Error::Exists);
            }
        }
        // Reserve without mutating: hash table room, node slot, name bytes.
        self.child_reserve(dir, 1)?;
        let h = self.nodes.alloc(Node::new(dir, kind))?;
        #[cfg(not(kernel_build))]
        self.counters
            .node_allocs
            .set(self.counters.node_allocs.get() + 1);
        let child = if name.len() <= INLINE_NAME_MAX {
            Child::new_inline(name, h, kind)
        } else {
            let nr = match self.names.alloc(name) {
                Ok(nr) => nr,
                Err(e) => {
                    self.nodes.free(h);
                    return Err(e);
                }
            };
            Child::new_arena(nr, h, kind)
        };
        self.child_insert(dir, child, hash);
        if kind == Kind::Dir {
            if let Some(n) = self.nodes.get_mut(Self::handle(dir)?) {
                n.nlink += 1;
            }
        }
        Ok(h as Ino + 1)
    }

    fn insert_entry(&mut self, dir: Ino, name: &[u8], ino: Ino, kind: Kind) -> Result<()> {
        let hash = self.hash_name(name);
        {
            let n = self.dir(dir)?;
            if self.find_with_hash(n, name, hash).is_some() {
                return Err(Error::Exists);
            }
        }
        self.child_reserve(dir, 1)?;
        let range = if name.len() <= INLINE_NAME_MAX {
            None
        } else {
            Some(self.names.alloc(name)?)
        };
        let ino_h = Self::handle(ino)?;
        let child = match range {
            Some(r) => Child::new_arena(r, ino_h, kind),
            None => Child::new_inline(name, ino_h, kind),
        };
        self.child_insert(dir, child, hash);
        Ok(())
    }

    /// Ensure the hash table can take `extra` more entries (fallible).
    fn child_reserve(&mut self, dir: Ino, extra: usize) -> Result<()> {
        let (cap, live) = {
            let n = self.dir(dir)?;
            (self.cap(n), n.children_len as usize)
        };
        if cap == 0 {
            return self.rehash(dir, 8);
        }
        if (live + extra).saturating_mul(4) > cap.saturating_mul(3) {
            let ncap = cap.checked_mul(2).ok_or(Error::NoMem)?;
            return self.rehash(dir, ncap);
        }
        Ok(())
    }

    /// Replace the table with one of `ncap` slots. Allocations happen
    /// before the swap, so a failure leaves the directory untouched.
    fn rehash(&mut self, dir: Ino, ncap: usize) -> Result<()> {
        if !ncap.is_power_of_two() || ncap < 8 {
            return Err(Error::Invalid);
        }
        let old = self.node(dir)?.table;
        let new = self.tables.alloc(ncap)?;
        // The store may hand back a larger reusable table.
        let ncap = self.tables.cap(new);
        let mask = ncap - 1;

        if old != 0 {
            for i in 0..self.tables.cap(old) {
                let Some(c) = self.tables.get(old, i) else {
                    continue;
                };
                if !c.is_live() {
                    continue;
                }
                #[cfg(not(kernel_build))]
                self.counters
                    .rehash_moves
                    .set(self.counters.rehash_moves.get() + 1);
                let mut j = (self.hash_child(&c) as usize) & mask;
                loop {
                    match self.tables.get(new, j) {
                        Some(s) if !s.is_live() => {
                            self.tables.set(new, j, c);
                            break;
                        }
                        Some(_) => j = (j + 1) & mask,
                        None => break,
                    }
                }
            }
        }
        if let Some(n) = self.nodes.get_mut(Self::handle(dir)?) {
            n.table = new;
        }
        #[cfg(not(kernel_build))]
        let old_cap = if old != 0 { self.tables.cap(old) } else { 0 };
        if old != 0 {
            self.tables.free(old);
        }
        #[cfg(not(kernel_build))]
        {
            let slots = self.counters.slots.get();
            self.counters
                .slots
                .set(slots + (ncap as u64).saturating_sub(old_cap as u64));
            self.counters.rehashes.set(self.counters.rehashes.get() + 1);
        }
        Ok(())
    }

    /// Insert into a table with spare capacity (no allocation).
    fn child_insert(&mut self, dir: Ino, c: Child, hash: u64) {
        let Ok(h) = Self::handle(dir) else {
            return;
        };
        let Some(table) = self.nodes.get(h).map(|n| n.table) else {
            return;
        };
        if table == 0 {
            return;
        }
        let cap = self.tables.cap(table);
        if cap == 0 || !cap.is_power_of_two() {
            return;
        }
        let mask = cap - 1;
        let mut i = (hash as usize) & mask;

        for _ in 0..cap {
            match self.tables.get(table, i) {
                Some(s) if s.name_len() == 0 => {
                    self.tables.set(table, i, c);
                    if let Some(n) = self.nodes.get_mut(h) {
                        n.children_len += 1;
                    }
                    #[cfg(not(kernel_build))]
                    {
                        self.counters
                            .inserts
                            .set(self.counters.inserts.get() + 1);
                        self.counters
                            .entries
                            .set(self.counters.entries.get() + 1);
                    }
                    return;
                }
                Some(_) => {}
                None => return,
            }
            i = (i + 1) & mask;
        }
    }

    fn remove_child(&mut self, dir: Ino, name: &[u8], ino: Ino) {
        let Ok(h) = Self::handle(dir) else {
            return;
        };
        let (at, c) = {
            let Some(n) = self.nodes.get(h) else {
                return;
            };
            let Some(i) = self.find(n, name) else {
                return;
            };
            let Some(c) = self.table_get(n, i) else {
                return;
            };
            (i, c)
        };
        debug_assert_eq!(c.ino as Ino + 1, ino);
        self.remove_child_at(dir, at, c);
    }

    fn remove_child_at(&mut self, dir: Ino, at: usize, c: Child) {
        let Ok(h) = Self::handle(dir) else {
            return;
        };
        let Some(table) = self.nodes.get(h).map(|n| n.table) else {
            return;
        };
        let cap = self.tables.cap(table);
        if cap == 0 || at >= cap {
            return;
        }
        let mask = cap - 1;
        let mut hole = at;
        let mut j = at;
        loop {
            j = (j + 1) & mask;
            let Some(slot) = self.tables.get(table, j) else {
                break;
            };
            if slot.name_len() == 0 {
                break;
            }
            let home = (self.hash_child(&slot) as usize) & mask;
            // If the home lies in the cyclic range (hole, j], moving the
            // entry to `hole` would break its probe chain.
            let stays = if hole <= j {
                hole < home && home <= j
            } else {
                hole < home || home <= j
            };
            if stays {
                continue;
            }
            self.tables.set(table, hole, slot);
            hole = j;
        }
        self.tables.set(table, hole, Child::EMPTY);
        if let Some(n) = self.nodes.get_mut(h) {
            n.children_len -= 1;
        }
        #[cfg(not(kernel_build))]
        {
            self.counters.removes.set(self.counters.removes.get() + 1);
            self.counters
                .entries
                .set(self.counters.entries.get().saturating_sub(1));
        }
        if let Some(r) = c.arena_range() {
            self.names.free(r);
        }
    }

    fn drop_link(&mut self, ino: Ino) {
        let Ok(h) = Self::handle(ino) else {
            return;
        };
        let Some(n) = self.nodes.get_mut(h) else {
            return;
        };
        n.nlink -= 1;
        if n.nlink == 0 && n.opens == 0 {
            self.nodes.free(h);
        }
    }

    /// Drop an empty directory: its "." link disappears with the entry.
    fn drop_dir(&mut self, ino: Ino) {
        let Ok(h) = Self::handle(ino) else {
            return;
        };
        let Some(n) = self.nodes.get_mut(h) else {
            return;
        };
        n.nlink = 0;
        if n.opens == 0 {
            self.nodes.free(h);
        }
    }
}

/// `NodeStore` over a `Vec` with a reuse free list (userspace default).
#[cfg(not(kernel_build))]
#[derive(Default)]
pub struct VecNodes {
    nodes: Vec<Node>,
    free: Vec<u32>,
}

#[cfg(not(kernel_build))]
impl NodeStore for VecNodes {
    fn alloc(&mut self, node: Node) -> Result<u32> {
        if let Some(h) = self.free.pop() {
            self.nodes[h as usize] = node;
            return Ok(h);
        }
        let h = u32::try_from(self.nodes.len()).map_err(|_| Error::NoMem)?;
        if h == u32::MAX {
            return Err(Error::NoMem);
        }
        self.nodes.try_reserve(1).map_err(|_| Error::NoMem)?;
        self.nodes.push(node);
        Ok(h)
    }

    fn get(&self, h: u32) -> Option<&Node> {
        self.nodes.get(h as usize)
    }

    fn get_mut(&mut self, h: u32) -> Option<&mut Node> {
        self.nodes.get_mut(h as usize)
    }

    fn free(&mut self, h: u32) {
        // Best effort: a free-list push failure leaks the slot, never data.
        if self.free.try_reserve(1).is_ok() {
            self.free.push(h);
        }
    }
}

/// `TableStore` over per-table `Vec`s (userspace default).
#[cfg(not(kernel_build))]
#[derive(Default)]
pub struct VecTables {
    tables: Vec<Vec<Child>>,
    free: Vec<u32>,
}

#[cfg(not(kernel_build))]
impl TableStore for VecTables {
    fn alloc(&mut self, min: usize) -> Result<u64> {
        let cap = min.max(8).next_power_of_two();
        if let Some(k) = self.free.iter().position(|&i| {
            self.tables
                .get(i as usize)
                .is_some_and(|t| t.len() >= cap)
        }) {
            let i = self.free.swap_remove(k);
            let t = &mut self.tables[i as usize];
            for s in t.iter_mut() {
                *s = Child::EMPTY;
            }
            return Ok(i as u64 + 1);
        }
        let i = u32::try_from(self.tables.len()).map_err(|_| Error::NoMem)?;
        if i == u32::MAX {
            return Err(Error::NoMem);
        }
        let mut t: Vec<Child> = Vec::new();
        t.try_reserve_exact(cap).map_err(|_| Error::NoMem)?;
        t.resize(cap, Child::EMPTY);
        self.tables.try_reserve(1).map_err(|_| Error::NoMem)?;
        self.tables.push(t);
        Ok(i as u64 + 1)
    }

    fn cap(&self, t: u64) -> usize {
        t.checked_sub(1)
            .and_then(|i| self.tables.get(i as usize))
            .map_or(0, |t| t.len())
    }

    fn get(&self, t: u64, i: usize) -> Option<Child> {
        self.tables.get(t.checked_sub(1)? as usize)?.get(i).copied()
    }

    fn set(&mut self, t: u64, i: usize, c: Child) {
        if let Some(s) = t
            .checked_sub(1)
            .and_then(|x| self.tables.get_mut(x as usize))
            .and_then(|t| t.get_mut(i))
        {
            *s = c;
        }
    }

    fn free(&mut self, t: u64) {
        let Ok(i) = u32::try_from(t.saturating_sub(1)) else {
            return;
        };
        if self.free.try_reserve(1).is_ok() {
            self.free.push(i);
        }
    }
}

/// Slice equality without pulling in `memcmp` (the kernel module build
/// avoids libcalls it does not link).
fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x == y)
}

fn check_name(name: &[u8]) -> Result<()> {
    if name.is_empty()
        || name.len() > MAX_NAME
        || name.iter().any(|&b| b == 0)
        || name == b"."
        || name == b".."
    {
        return Err(Error::Invalid);
    }
    Ok(())
}
