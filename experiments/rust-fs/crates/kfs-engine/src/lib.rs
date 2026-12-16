//! kfs filesystem engine, kernel-independent and `no_std`.
//!
//! The engine is safe Rust: fallible allocation is explicit, and every
//! mutation either succeeds completely or leaves the previous state intact.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod extent;
pub mod namespace;

pub use extent::{Error, Extent, ExtentMap, Segment};
pub use namespace::{Ino, Kind, Namespace, Stat};
