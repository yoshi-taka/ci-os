# Freestanding no_std Rust object linked into a minimal C kernel module.
# No dependency on Rust for Linux and no CONFIG_RUST requirement.
KDIR ?= /lib/modules/$(shell uname -r)/build
RUSTC ?= rustc

ifeq ($(ARCH),arm64)
RUST_TARGET ?= aarch64-unknown-none
else
RUST_TARGET ?= x86_64-unknown-none
endif

RUSTFLAGS := --edition 2021 --target $(RUST_TARGET) \
	-C panic=abort -C opt-level=2 -C codegen-units=1 \
	--crate-type lib --emit=obj

ifneq ($(KERNELRELEASE),)
obj-m := rust_freestanding.o
rust_freestanding-y := probe_main.o rust_probe.o

quiet_cmd_rustc = RUSTC   $@
      cmd_rustc = $(RUSTC) $(RUSTFLAGS) -o $@ $<

targets += rust_probe.o
$(obj)/rust_probe.o: $(src)/rust_probe.rs FORCE
	$(call if_changed,rustc)

else
all:
	$(MAKE) -C $(KDIR) M=$(CURDIR) modules

clean:
	$(MAKE) -C $(KDIR) M=$(CURDIR) clean
	rm -f rust_probe.o
endif
