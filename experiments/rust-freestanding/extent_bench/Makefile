# Extent benchmark: C reference vs freestanding no_std Rust object.
KDIR ?= /lib/modules/$(shell uname -r)/build
RUSTC ?= rustc

ifeq ($(ARCH),arm64)
RUST_TARGET ?= aarch64-unknown-none
else
RUST_TARGET ?= x86_64-unknown-none
endif

RUSTFLAGS := --edition 2021 --target $(RUST_TARGET) \
	-C panic=abort -C opt-level=2 -C codegen-units=1 -C debug-assertions=off \
	-C llvm-args=--minimum-jump-tables=1000 \
	--crate-type lib --emit=obj
# The last flag keeps LLVM from emitting switch jump tables, which objtool
# cannot parse for Rust objects.

ifneq ($(KERNELRELEASE),)
obj-m := extent_bench.o
extent_bench-y := extent_bench_main.o extent_bench_rust.o

# The Rust object has no ORC/objtool-compatible metadata; skip objtool for it.
OBJECT_FILES_NON_STANDARD_extent_bench_rust.o := y

quiet_cmd_rustc = RUSTC   $@
      cmd_rustc = $(RUSTC) $(RUSTFLAGS) -o $@ $<

targets += extent_bench_rust.o
$(obj)/extent_bench_rust.o: $(src)/extent_bench_rust.rs FORCE
	$(call if_changed,rustc)

else
all:
	$(MAKE) -C $(KDIR) M=$(CURDIR) modules

clean:
	$(MAKE) -C $(KDIR) M=$(CURDIR) clean
	rm -f extent_bench_rust.o
endif
