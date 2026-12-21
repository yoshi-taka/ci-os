# Minimal VFS filesystem: C shim + freestanding no_std Rust data path.
KDIR ?= /lib/modules/$(shell uname -r)/build
RUSTC ?= rustc
# Evaluation-only extent-generation trace build. Default 0 keeps production
# FileData at 40 B and compiles all trace code out.
EXTENT_TRACE ?= 0
ifeq ($(EXTENT_TRACE),1)
ccflags-y += -DRUSTFS_EXTENT_TRACE
RUST_TRACE := --cfg rustfs_extent_trace
else
RUST_TRACE :=
endif
# Direct mapping is the candidate feature; EXTENT_DIRECT=0 builds the clean
# baseline data path with the same evaluation instrumentation.
EXTENT_DIRECT ?= 1
ifeq ($(EXTENT_DIRECT),1)
RUST_DIRECT := --cfg rustfs_direct_map
else
RUST_DIRECT :=
endif
# Kbuild may leave ARCH unset on a native arm64 runner; detect it for the
# Rust target so a plain `make -C ...` works on both runner architectures.
ARM64_ARCH := $(if $(filter arm64 aarch64,$(if $(ARCH),$(ARCH),$(shell uname -m))),1,)

ifeq ($(ARM64_ARCH),1)
RUST_TARGET ?= aarch64-unknown-none
# The kernel's C code is built with -mgeneral-regs-only. Using NEON in
# kernel mode without kernel_neon_begin() would clobber user FP state.
RUST_SIMD := -C target-feature=-neon
# Kernel C may keep the shadow call stack pointer in x18
# (CONFIG_SHADOW_CALL_STACK). Rust's default aarch64-unknown-none ABI treats
# x18 as scratch, so a Rust/C FFI call would corrupt the kernel's x18 and
# fault in the next C prologue/epilogue. Reserve x18 exactly as the kernel
# does. Prebuilt core is compiled without this option; the module's normal
# path only calls kernel mem* and C entry points (the core panic stub aborts),
# so allow the sysroot ABI-mismatch lint.
RUST_X18 := -Z fixed-x18 -C unsafe-allow-abi-mismatch=fixed-x18
# arm64's module loader already handles the default Rust -> C relocations
# (validated by the freestanding arm64 probe); -Z plt=yes is x86-only.
RUST_PLT :=
else
RUST_TARGET ?= x86_64-unknown-none
# Mirror arch/x86/Makefile: no SSE/AVX in ordinary kernel code.
RUST_SIMD := -C target-feature=-sse,-sse2,-sse3,-ssse3,-sse4.1,-sse4.2,-avx,-avx2
RUST_X18 :=
RUST_PLT := -Z plt=yes
endif

# -Z plt=yes makes Rust -> C calls use direct PLT32 relocations, which the
# module loader supports (the default fno-plt form emits GOTPCREL). It is a
# nightly flag reached through RUSTC_BOOTSTRAP=1 in the recipe.
# kernel_build hides the Vec-backed engine stores: this module has no alloc.
RUSTFLAGS := --edition 2021 --target $(RUST_TARGET) --cfg kernel_build \
	-C panic=abort -C opt-level=2 -C codegen-units=1 -C debug-assertions=off \
	$(RUST_SIMD) \
	$(RUST_X18) \
	$(RUST_PLT) $(RUST_TRACE) $(RUST_DIRECT) --crate-type lib --emit=obj

ifneq ($(KERNELRELEASE),)
obj-m := rustfs_probe.o
rustfs_probe-y := vfs_probe_main.o vfs_probe_rust.o rust_panic_stubs.o

quiet_cmd_rustc = RUSTC   $@
      cmd_rustc = RUSTC_BOOTSTRAP=1 $(RUSTC) $(RUSTFLAGS) -o $@ $<

targets += vfs_probe_rust.o
$(obj)/vfs_probe_rust.o: $(src)/vfs_probe_rust.rs FORCE
	$(call if_changed,rustc)

# Out-of-tree Rust modules cannot resolve core panic paths: the kernel
# links them into vmlinux but does not export them. The paths are cold by
# construction, so generate a stub per undefined core symbol; hitting one
# is a kernel BUG. Names are taken from the object, so a toolchain update
# does not break the build.
quiet_cmd_panic_stubs = GEN     $@
      cmd_panic_stubs = { \
	echo "/* generated from vfs_probe_rust.o: core panic stubs */"; \
	echo "\#include <linux/bug.h>"; \
	$(NM) $(obj)/vfs_probe_rust.o | awk '/ U _RN/ && /4core/ {print "void " $$2 "(void) { BUG(); }"}'; \
} > $@

targets += rust_panic_stubs.c
$(obj)/rust_panic_stubs.c: $(obj)/vfs_probe_rust.o FORCE
	$(call if_changed,panic_stubs)
$(obj)/rust_panic_stubs.o: $(obj)/rust_panic_stubs.c

else
all:
	$(MAKE) -C $(KDIR) M=$(CURDIR) modules

clean:
	$(MAKE) -C $(KDIR) M=$(CURDIR) clean
	rm -f vfs_probe_rust.o rust_panic_stubs.c
endif
