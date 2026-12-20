//! Kernel-side storage for `kfs-engine`: chunked, no global allocator.
//!
//! The kernel supplies raw chunks (kmalloc with `GFP_KERNEL_ACCOUNT`); this
//! crate turns them into `ExtentStore` storage. This is the only place in the
//! engine stack that needs `unsafe`, and its safety argument is stated at
//! each operation.

#![cfg_attr(not(test), no_std)]

pub use kfs_engine::block;
pub use kfs_engine::extent;
pub use kfs_engine::namespace;
pub use kfs_engine::Error;

pub mod chunked;
pub mod namespace_kernel;

pub use chunked::{ChunkSource, ChunkedExtents, CHUNK_BYTES};
pub use namespace_kernel::{ChunkedNodes, ChunkedSlots, ChunkedTables, KernelNamespace};
