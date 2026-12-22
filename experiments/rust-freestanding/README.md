# rust-freestanding

A `no_std` Rust object linked into a minimal C kernel module, with no
dependency on Rust for Linux and no `CONFIG_RUST` requirement. The C side is
only the connection layer: module registration, VFS inode/dentry glue, and
the backing-file callbacks. The namespace, extent maps and block store are
Rust (`tmpdskfs-engine`), including a growable hash for directory entries.

Stages covered by `probe.sh`:

1. Rust object compile (`rustc --target *-unknown-none`)
2. Kbuild link and modpost
3. `insmod`
4. Rust function execution in kernel context (checked in `probe_init`)
5. `rmmod`
6. Heap-free fallible allocation (`rust_try_push` returns false when full)
7. VFS callback (`/dev/rust_freestanding` read served by `rust_read`)

Kernel-allocator-backed fallible allocation is not covered here; it belongs to
the ZeroFS-style path where the kernel's Rust support is compiled in.

## Verified constraints

- `.note.GNU-stack` is not emitted for `*-none` targets; `global_asm!` adds it.
- Rust lowers `memcpy` to `call *memcpy@GOTPCREL(%rip)` on x86_64, and the
  module loader rejects `R_X86_64_GOTPCREL` (relocation 9). Avoid libcalls
  (the probe uses a volatile copy loop) or the module will not load.
- Relocations after that are PC-relative (`R_X86_64_PC32`,
  `R_AARCH64_ADR_PREL_PG_HI21`, `R_AARCH64_LDST64_ABS_LO12_NC`, ...), which the
  module loaders support.
- Panic strategy is `abort` with a loop handler; no FP/SIMD is used (the arm64
  kernel forbids it). x86_64 returns are naked under `MITIGATION_RETHUNK`,
  which objtool warns about.
