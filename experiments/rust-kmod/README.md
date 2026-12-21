# rust-kmod: Rust kernel module feasibility

Three independent paths are probed. `CONFIG_RUST` alone decides none of them.

## 1. Rust for Linux (normal external module) - `probe.sh`

Requires `CONFIG_RUST=y`, prebuilt kernel Rust metadata
(`rust/libkernel.rmeta`), the exact rustc used for that metadata, bindgen and
Clang/libclang. The runner cloud kernels do not enable `CONFIG_RUST`, so this
path is infeasible there today. The probe records that and keeps going; it does
not use it to rule out the other paths.

## 2. ZeroFS-style self-contained module - prerequisites in `probe.sh`

ZeroFS (`kernel/README.md`) also supports kernels with `CONFIG_RUST=n`: it
compiles the exact kernel tree's Rust support and the module together as LLVM
bitcode, internalizes the Rust implementation, eliminates unreachable support
code, and passes the resulting object through the target kernel's ordinary
module and modpost machinery. The finished module imports only exported C
kernel symbols and does not require Rust support in the running kernel.

Requirements: a configured headers tree with a complete `Module.symvers`, the
separately packaged matching kernel source, a kernel-compatible Rust compiler
with standard-library sources, Python 3, bindgen and matching Clang/LLVM
tools. The self-contained path is x86_64 only and rejects targets using GCC
plugins, KASAN/KCSAN/KMSAN/GCOV, LTO or CFI. A Rust-aware `pahole` is needed
when the target emits BTF.

`probe.sh` reports which of these the runner provides. A full reproduction
needs the matching kernel source tree, which the runner does not ship by
default.

## 3. Freestanding no_std Rust - `experiments/rust-freestanding/`

No dependency on Rust for Linux: a no_std Rust object is linked with a minimal
C module. Stages: Rust compile, Kbuild link and modpost, `insmod`, Rust
function execution in kernel context, `rmmod`, heap-free fallible allocation,
and a VFS read callback. Unresolved symbols, relocations, ABI, panic,
floating-point/SIMD, stack protection, the x86 red zone and arm64 constraints
are what the probe checks.

References: Rust for Linux, ZeroFS.

## Known arm64 runner issue

`extent-bench` and `vfs-probe` arm64 jobs are parked. Round-8 diagnostics on
the arm64 Azure runner narrowed vfs-probe to the regular-file write path:
`insmod`, `mount`, `mkdir`/`rmdir`, lookup, create-only (`touch`),
`truncate`, and open+`O_TRUNC` succeed, while a write(2) syscall wedges the
runner. The kernel log cannot be captured once the CPU is stuck. Disabling
`-Z plt=yes` on arm64 and making the deferred-release kthread lazy did not
resolve it; x86_64 passes the full path and the Rust code compiles for
`aarch64-unknown-none`. The freestanding probe loads and unloads on arm64.
