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

pub mod block;
pub mod block_vec;
pub mod extent;
pub mod extent_vec;
pub mod log;
pub mod name_arena;
pub mod namespace;
pub mod pool;

pub use block::{Backing, BlockStore};
pub use extent::{Extent, ExtentMap, Segment};
pub use log::{Rec, RecKind, Super};
pub use name_arena::{ByteStorage, NameArena, NameRange};
pub use namespace::{
    Child, Ino, Kind, Namespace, Node, NodeStore, Stat, Stats, TableStore, VecNodes, VecTables,
};
pub use pool::Pool;
