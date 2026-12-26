# I/O experiments

Baseline: `bc08e67`. [Results and limitations](../../results/investigation/2026-12-26-io-round.md).

`read.patch`, `batch.patch`, `adjacent.patch`, and `create.patch` each apply
to the baseline separately. To reproduce the independent runs, check out
`e25bda8` in a disposable worktree before running the harness. The integrated
kernel at `b4358bb` already includes read, batch and create, with an additional
fix to preserve writeback errors after partial progress.
`lazyfs` contains the demand scheduling experiment directly.

`round.yml` records the temporary runner setup. Use disposable Linux VMs:
the probes load kernel modules, trace device I/O, run sync and manipulate
mounts. The regression suite also drops caches and exercises loop devices.
Keep the runner isolated from production data. Only `build.sh` runs as
the build user; `run.sh` expects root, `RUST_BIN` pointing to rustc, the
repository root as the current directory, and a fresh checkout. The optional
`rc3/` checkout must be `v0.1.0-rc3`. The probe uses its historical module
and mount names.

Local tests from the repository root:

```sh
cargo run --offline --release --manifest-path experiments/io-round/layout/Cargo.toml
rustc --edition 2021 -O experiments/io-round/lazy/demand_bench.rs -o "$TMPDIR/demand_bench"
"$TMPDIR/demand_bench"
```

The demand test simulates latency. For actual FUSE and HTTP Range I/O,
see the `lazy` job in `round.yml`. `node experiments/io-round/summarize.mjs`
accepts paths to unpacked `io-*` artifacts or to the `measurements` subdirectory
of each `create-coherence-*` artifact. `locks` and `*-locks` are separate
instrumented passes; do not use their timing as benchmark results.
