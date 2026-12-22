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

## arm64 write-hang fix (x18 / shadow call stack)

The freestanding vfs-probe now passes on arm64 as well as x86_64. Round-8
arm64 write(2) wedged the runner after `insmod`/`mount`/create/truncate worked.
kprobe/ftrace and disassembly showed the cause: kernel C keeps the shadow call
stack pointer in x18 (`CONFIG_SHADOW_CALL_STACK`; `str x30,[x18],#8` /
`ldr x30,[x18,#-8]!`), while Rust's default `aarch64-unknown-none` target uses
x18 as a general scratch register. The first Rust→C return after Rust touched
x18 corrupted the SCS and faulted in the C prologue/epilogue, leaving the CPU
in a nested exception loop with interrupts masked.

`experiments/rust-freestanding/vfs_probe/Makefile` now reserves x18 on arm64
with `-Z fixed-x18` (plus `-C unsafe-allow-abi-mismatch=fixed-x18` for the
prebuilt core sysroot; the module's non-panic path only calls kernel `mem*`
and C entry points, and the core panic stub is an abort path). The compiled
arm64 Rust object has zero x18/w18 references; x86_64 flags are unchanged.
`-Z plt=yes` remains disabled on arm64 and the deferred-release kthread remains
lazy on both architectures. Details and the ABI/stack/atomic comparison are in
`research/fs-body.md` §21.
