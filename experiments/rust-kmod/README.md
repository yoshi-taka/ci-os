# rust-kmod: Rust-for-Linux feasibility probe

Question: can a Rust kernel module be **built, loaded and unloaded** on the
GitHub Actions x86_64 / arm64 runners?

`probe.sh` records the runner kernel config (`CONFIG_RUST`, module signing,
lockdown), the toolchain versions and the headers, then attempts a minimal
module (`hello_rust.rs`, modeled on `samples/rust/rust_minimal.rs`).
`verdict.txt` reports `FEASIBLE` or `INFEASIBLE`; the logs explain why.

Known constraints:

- Ubuntu cloud kernels may ship without `CONFIG_RUST=y`, and distro
  `linux-headers` packages may not include the generated Rust bindings.
- If infeasible, the fallback is a nested VM with a self-built kernel
  (x86_64 has `/dev/kvm`; arm64 does not - see `FEASIBILITY.md`), not an
  unilateral move to FUSE.

References: Rust for Linux, ZeroFS.
