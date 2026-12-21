//! kfs filesystem engine, kernel-independent and `no_std`.
//!
//! The engine is safe Rust: fallible allocation is explicit, and every
//! mutation either succeeds completely or leaves the previous state intact.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

/// Engine-wide error, mapped to an errno by the kernel shim.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// An allocation needed for the operation failed.
    NoMem,
    /// A file or data range overflowed `u64`.
    Overflow,
    /// Malformed input or an operation the engine rejects.
    Invalid,
    NotFound,
    Exists,
    NotDir,
    IsDir,
    NotEmpty,
}

pub type Result<T> = core::result::Result<T, Error>;

pub mod backend;
pub mod block;
pub mod block_vec;
pub mod extent;
pub mod extent_vec;
pub mod log;
pub mod name_arena;
pub mod namespace;
pub mod pool;

pub use backend::{AllocHint, DataBackend};
pub use block::{Backing, BlockStore};
pub use extent::{Extent, ExtentMap, Segment};
pub use log::{Rec, RecKind, Super};
pub use name_arena::{ByteStorage, NameArena, NameRange};
#[cfg(not(kernel_build))]
pub use namespace::{Namespace, VecNodes, VecSlots, VecTables};
#[cfg(not(kernel_build))]
pub use namespace::{PackedNamespace, PackedNamespaceOver};
pub use namespace::{
    Child, Ino, Kind, Node, NodeStore, PackedName, RecordArena, SlotStore, Stat, Stats, TableStore,
};
pub use pool::Pool;
