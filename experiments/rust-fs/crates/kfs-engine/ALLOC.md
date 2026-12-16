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

## alloc-dependent sites in kfs-engine

| module | field | element size | replacement |
|---|---|---:|---|
| extent | `ExtentMap::extents: Vec<Extent>` | 24 B | `Pool<Extent>` |
| namespace | `nodes: Vec<Node>` | ~64 B | `Pool<Node>` |
| namespace | `free_nodes: Vec<Ino>` | 8 B | intrusive free list in the node slot |
| namespace | `names: Vec<u8>` | 1 B | byte arena (already custom) |
| namespace | `free_names: Vec<NameRange>` | 8 B | arena metadata (already custom) |
| namespace | `children: Vec<Child>` per dir | 16 B | `Pool<Child>` per directory or one global child pool |
| log | encode output `Vec<u8>` | 1 B | caller-provided buffer |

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

Minimal kernel module reaching VFS `create` / `read` / `write` / `unlink`
with the pool-backed engine, then compare with the C reference on
correctness, time, allocations and memory.
