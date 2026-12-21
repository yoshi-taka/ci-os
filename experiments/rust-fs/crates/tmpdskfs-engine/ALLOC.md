# alloc inventory and typed-pool direction

## Time-boxed investigation: keeping alloc without the ZeroFS path

Codegen conditions tried on `x86_64-unknown-none` (all inspected in the ELF
object):

| condition | result |
|---|---|
| default | extern calls use `R_X86_64_GOTPCREL` (fno-plt); loader rejects |
| `-C relocation-model=static -C code-model=kernel` | calls still GOTPCREL |
| `-C llvm-args=--x86-relax-relocations` | relocation stays GOTPCREL (type 9) |
| `-Z plt=yes` (nightly) | calls become direct PLT32 |

With `-Z plt=yes` two undefined symbols remain for any `alloc` user:
`alloc::raw_vec::handle_error` (toolchain-mangled) and
`__rust_no_alloc_shim_is_unstable_v2`, and allocator-shim static accesses
still emit GOTPCREL data relocations. `-Z` flags are not stable
(`RUSTC_BOOTSTRAP=1` would be a hack, not a supported configuration).

Status: **not proven impossible, but no stable and clean configuration was
found within the time box.** The ZeroFS-style bitcode path remains the only
known complete way to run the full `alloc`-based engine in the kernel.

## alloc-dependent sites in tmpdskfs-engine

| module | field | element size | replacement |
|---|---|---:|---|
| extent | `ExtentMap::extents: Vec<Extent>` | 24 B | **done**: `ExtentStore` (`ChunkedVec` in the kernel) |
| namespace | `nodes: Vec<Node>` | ~56 B | **done**: `NodeStore` (`Pool<Node>` in the kernel) |
| namespace | `free_nodes: Vec<Ino>` | 8 B | **done**: owned by the node store |
| namespace | `names: Vec<u8>` | 1 B | **done**: `NameArena` over `ByteStorage` |
| namespace | `free_names: Vec<NameRange>` | 8 B | **done**: arena metadata |
| namespace | `children: Vec<Child>` per dir | 12 B | **done**: one `ChunkedVec<Child>` carved by a buddy allocator |
| log | encode output `Vec<u8>` | 1 B | caller-provided buffer (remaining) |

## Typed pools instead of a general allocator

Principles:

- No generic `malloc` reimplementation: one slab per element type, fixed
  element size, no size classes and no arbitrary alignment.
- The kernel supplies whole chunks; Rust manages slots and free lists.
- No fixed-capacity or huge preallocation to hide limits: capacity grows by
  asking the kernel for one chunk at a time, and failure is returned.
- Every slot access is a typed index (`u32` handle), not a pointer.

Sketch:

```rust
pub enum Slot<T> {
    Free { next: u32 }, // u32::MAX terminates
    Used(T),
}

pub trait ChunkSource {
    fn chunk<T>(&mut self) -> Option<&'static mut [Slot<T>]>;
}

pub struct Pool<T, const MAX_CHUNKS: usize> {
    chunks: [Option<&'static mut [Slot<T>]>; MAX_CHUNKS],
    n_chunks: usize,
    free_head: u32,
    used: usize,
}
```

- The engine stays `#![forbid(unsafe_code)]`: `Pool` only holds safe
  references. Turning a kernel pointer into `&'static mut [Slot<T>]` lives in
  the kernel shim crate (unsafe, documented preconditions).
- `try_alloc` first uses a free slot, otherwise asks the source for a chunk;
  a failed chunk request returns `Error::NoMem` with state unchanged.
- `MAX_CHUNKS` bounds only the chunk table; the data capacity is
  `n_chunks * slots_per_chunk`, not a hidden fixed limit.
- Kernel allocations for user-triggered objects use `GFP_KERNEL_ACCOUNT` so
  they are charged to the job's memory cgroup.
- L2 locality: slots are densely packed per type, handles are `u32`, and
  directory entries stay inline `(name_off, name_len, ino)` records so a
  lookup touches one cache line per candidate instead of chasing pointers.

## Next step

The pool-backed namespace is connected to the VFS in `vfs_probe` (the C side
only maps inodes and dentries onto namespace calls). Remaining work:

- In-place construction: the chunk tables are inline arrays, so the
  namespace value must fit the kernel stack (16 KiB on x86_64). The probe
  uses small caps and returns `NoMem` beyond them; larger kernel-side
  namespaces need in-place initialization.
- Generation numbers: a reused ino can collide with a still-cached VFS inode.
  The bridge needs `i_generation` before this is production-safe.
- The log encoder is the remaining alloc-dependent engine site.
