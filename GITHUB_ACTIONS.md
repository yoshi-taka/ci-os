# RustFS on GitHub Actions

Status: experimental. Targets GitHub-hosted Linux runners (x86_64 first,
arm64 supported by the build). The action mounts one RustFS workspace per job.

## Usage

```yaml
jobs:
  build:
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@v4
      # No Rust toolchain or kernel headers are needed for the prebuilt path.
      - uses: yoshi-taka/ci-os@main
        id: ws
        with:
          mount-point: ${{ runner.temp }}/ws
          # Optional: restore a checkpoint image and clone it.
          # checkpoint: /path/to/workspace.ckpt
      - if: steps.ws.outputs.mounted == 'true'
        run: |
          cp -a my-project/. "${{ runner.temp }}/ws/"
          ( cd "${{ runner.temp }}/ws" && make )
```

Inputs: `mount-point` (required), `source`, `checkpoint`, `mem-blocks`
(default 0), `reuse-backing` (default false), `prebuilt-module`,
`prebuilt-sha256`, `fallback` (default true).
Outputs: `mounted`, `fallback`, `module-source` (`prebuilt`, `build`, or
`fallback`), `timings` (`download_ms`, `verify_ms`, `build_ms`, `insmod_ms`,
`mount_ms`, `total_ms` for the steps that ran).

## Module acquisition and verification

The action prefers a kernel-matched prebuilt module and only builds from
source when no verified module is available:

1. `prebuilt-module` + `prebuilt-sha256`: the caller pins the exact bytes.
   The hash, `vermagic` for `uname -r`, module name `rustfs_probe`, and
   embedded FS revision (`rustfs_fs_rev`) are checked. The source-build path
   (headers, `rustc`, rustup target) is not touched.
2. Automatic release fetch: when the action itself is from
   `yoshi-taka/ci-os`, it fetches
   `rustfs_probe-<uname -r>-<arch>-r<rev>.ko`, its `.sha256` and its
   `.attestation.jsonl` from the `modules` release in parallel. A matching
   `.sha256` from the same release is treated as consistency checking, not as
   authenticity: the action verifies the attestation bundle itself with Node
   crypto against the pinned Sigstore trusted root shipped in the action. It
   checks the DSSE signature, the Fulcio certificate chain, the certificate
   workflow SAN (`yoshi-taka/ci-os/.github/workflows/module-release.yml`), the
   `github-hosted` provenance environment, the Rekor signed entry timestamp,
   and the SLSA subject SHA-256 bound to the downloaded file name and bytes.
   The same `vermagic`, module name and FS revision checks apply. This path
   needs neither kernel headers, `rustc`, nor the `gh` CLI.
3. Source build: installs headers if needed, requires `rustc`, adds the
   bare-metal target, and runs `make`. This is the only path that needs the
   Rust toolchain and kernel headers.

If acquisition or verification fails, the action logs the reason and uses the
next path. If the build is unavailable or the module cannot be loaded/mounted,
it falls back as described below. `module-source=fallback` is always used for
a skipped mount so a fallback success is never reported as a prebuilt success.

`timings` measures the action's own steps in milliseconds; `total_ms` runs
from the start of the action script to the mounted workspace. `download_ms`
and `verify_ms` are present only on the release-fetch path, `build_ms` only on
the source-build path, and `insmod_ms`/`mount_ms` on any mounted path.

## What the action does

1. Checks the platform (Linux) and architecture (x86_64/arm64), validates
   the mount point, checkpoint and backing file, and resolves the module by
   the prebuilt/verified-release/source-build order above.
2. Loads the module with `insmod` and mounts the workspace with
   `mount -t rustfs`.
3. Hands the workspace root to the job user.
4. A post step (always) unmounts only the exact path if it is still a
   `rustfs` mount, then unloads the module.

It never deletes or truncates the backing file, the checkpoint, or anything
below the mount point. A non-empty mount point is refused (mounting over it
would hide the data). Backing files are created only when absent.

## Fallback

On an unsupported environment (wrong arch, missing headers, no rustc for the
source-build path, no matching verified prebuilt, module load rejected by
lockdown, mount failure), the action logs a warning and sets
`mounted=false`, `fallback=true`, `module-source=fallback` instead of failing,
when `fallback: true`. The job then runs on the ordinary filesystem. With
`fallback: false` the action fails instead. An unsupported kernel without a
matching release asset and without `rustc`/headers falls back without loading
anything.

## Constraints

- One RustFS workspace per job (the post step tracks one mount).
- `sudo` is required; GitHub-hosted runners provide it without a password.
- Kernel headers and `rustc` are needed only when the source-build path runs.
- Clone mounts are direct-path only (`mem-blocks: 0`).
- Not a complete POSIX filesystem; unsupported operations fail with their
  usual errno. There is no crash recovery or generation management.
- The directory-ingest mount option is experimental and disabled by default
  (it has shown intermittent D-state hangs); tar ingest is the stable path.
- Lazy Restore is a separate experiment and is not part of this action.

## Supported kernels

Tested on the GitHub-hosted `ubuntu-24.04` x86_64 runners (Linux 7.0 Azure
and AWS kernels). The `modules` release carries an attested module for each
published kernel release; any kernel without a matching asset uses the
source-build path when headers and `rustc` are available, and falls back
otherwise.

## Benchmarks

From `results/instant-clone/` and `research/instant-states.md` (GitHub-hosted
runner, 4 vCPU, 16 GiB):

- Workspace generation (10k files): 43 ms RustFS vs 7.4 s ext4 full copy vs
  46 ms EROFS+OverlayFS. 64 workspaces mount in 177 ms.
- Peak memory (10k files, W=16): 226 MiB RustFS, 355 MiB OverlayFS,
  1284 MiB ext4 copy. 64 workspaces complete under a 1 GiB cgroup.
- Extra disk (10k files, W=16): 28 MiB RustFS, 60 MiB OverlayFS, 648 MiB
  ext4 copy.
- Checkpoint image: 1.6 MB at 10k files, 14.6 MiB at 100k, 164 MiB at 1M.
- Module build ~8-10 s, `insmod` 4-11 ms, mount 2-3 ms.
- Prebuilt release acquisition (download + Node Sigstore verification + insmod +
  mount): 0.42-0.60 s in single-run timing and 0.34-0.63 s across 8 runners
  (runs `50621757003`, `50621795535`, `50621832065`, `50621881475`); no rustc,
  kernel headers, or `gh` CLI required.
- 100k-file cache restore through the action (same runner, random order, 5
  repeats, run `50621958898`): total p50 3.57 s RustFS vs 12.23 s ext4 (0.29x),
  peak memory 1.29 GiB vs 2.91 GiB, image 15.3 MB vs 1.06 GB. OSS build/test
  is near parity/slightly faster overall; pnpm cold install is slower in its
  install phase (0.58 s vs 0.17 s) and shows no consistent total advantage.

Build-heavy workloads are the weak case: at W=4 with ripgrep, RustFS peaked at
3.5 GiB versus 2.3 GiB for OverlayFS because the private backing's page cache
is charged to the job. The shared image itself is outside the cgroup
(57 KiB for ripgrep, 164 MiB at 1M files).

## Reproducing

- `experiments/rust-freestanding/vfs_probe/run.sh`: VFS integration suite.
- `experiments/bench/clone_matrix.sh`: workspace generation matrix.
- `experiments/bench/action_compare.sh`: one-runner ext4 comparison through the
  action's prebuilt path (pnpm cold install, cache restore, OSS build/test).
- `experiments/bench/lifecycle_sweep.sh` + `lifecycle_refs.sh`: 0/10k/100k/1M
  lifecycle sweep and reference-lifetime tests.
- `.github/workflows/rustfs-action.yml`: action self-test.
- `.github/workflows/module-release.yml`: multi-kernel attested module release.
- `.github/workflows/lifecycle-sweep.yml`, `.github/workflows/action-compare.yml`:
  CI drivers for the lifecycle and comparison benchmarks.
