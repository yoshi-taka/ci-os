# RustFS on GitHub Actions

Status: experimental. Targets GitHub-hosted Linux runners (x86_64 and arm64).
The current simple implementation is fixed as release candidate `v0.1.0-rc2`.
The action mounts one RustFS workspace per job.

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

Inputs: `mount-point` (required), `source`, `checkpoint`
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

## Verification vs performance evaluation

Behavioral verification and timing evaluation are separate:

- Behavioral checks (`rustfs-action.yml` and the third-party
  `yoshi-taka/ci-os-action-test` workflow) assert only that the workspace
  mounted with the expected source (`prebuilt` / `build` / `fallback`), that
  `findmnt` reports `rustfs` for real mounts, that fallback preserves existing
  data, and that files can be written/read. They do not fail on timing.
- `.github/workflows/action-intro-perf.yml` measures introduction time on
  x86_64 and arm64 GitHub-hosted runners (3 shards per architecture). It
  records `download_ms`, `verify_ms`, `insmod_ms`, `mount_ms`,
  `local_intro_ms` (verify + insmod + mount) and `total_ms` as CSV artifacts.
  The target remains `< 1000 ms`; the product-controlled local introduction is
  gated at `< 1000 ms` median, while the network-inclusive total is reported
  with `total_meets_target` and a warning when GitHub release download latency
  alone exceeds the target (external network variance is not a behavior-test
  failure). Run `50801125893` measured local medians of 40.6 ms arm64 and
  68.9 ms x86_64; end-to-end total medians were 2,538.5 / 2,524.5 ms because
  release downloads took 2.3-3.2 s on that runner network, while run
  `50773977510` had measured 657.4 / 447.2 ms.
- FS body performance (`fs-body-eval.yml`) and Action workload comparison
  (`action-compare.yml`) are also performance evaluations, not behavior
  gates.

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
- All mounts use the one direct dense data path; there is no Rust-side LRU cache.
- Not a complete POSIX filesystem; unsupported operations fail with their
  usual errno. There is no crash recovery or generation management.
- Checkpoint creation uses tar ingest (`build=`); the experimental directory-ingest
  option has been removed.
- Lazy Restore is a separate experiment and is not part of this action.

## Supported kernels

Tested on the GitHub-hosted `ubuntu-24.04` x86_64 runners (Linux 7.0 Azure
and AWS kernels) and `ubuntu-24.04-arm` arm64 runners (Linux 7.0
`7.0.0-1020-azure`). The `modules` release carries an attested module
(`.ko`, `.sha256`, `.attestation.jsonl`) for each published kernel release and
architecture; x86_64 and arm64 prebuilt modules are built by the same
`module-release` workflow. Any kernel without a matching asset uses the
source-build path when headers and `rustc` are available, and falls back
otherwise.

Third-party verification (`yoshi-taka/ci-os-action-test`, run `50773977510`,
15/15 jobs success) downloads and offline-verifies the release module without
`rustc`, kernel headers, or the `gh` CLI on both architectures:
`mounted=true fallback=false module-source=prebuilt`, actual `findmnt` fstype
`rustfs`, total 447.2 ms on x86_64 and 657.4 ms on arm64 (network download
dominates: 395.9 / 602.7 ms; verify 15.5 / 15.0 ms; insmod 10.7 / 13.0 ms;
mount 10.8 / 10.9 ms). Prebuilt-hit and fallback jobs also pass on both
architectures. The repository self-test (`rustfs-action.yml`, run
`50773764777`) is 7/7 success, including explicit prebuilt-module,
non-empty-mount fallback, existing-backing preservation, and post cleanup.
`module-release` run `50773383092` published the x86_64 and arm64
`7.0.0-1020-azure` assets to the `modules` release.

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
- `.github/workflows/rustfs-action.yml`: action self-test (behavior).
- `.github/workflows/action-intro-perf.yml`: prebuilt introduction timing
  evaluation and <1 s target tracking.
- `.github/workflows/module-release.yml`: multi-kernel attested module release.
- `.github/workflows/lifecycle-sweep.yml`, `.github/workflows/action-compare.yml`:
  CI drivers for the lifecycle and comparison benchmarks.
