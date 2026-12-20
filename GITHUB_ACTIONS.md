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
      - uses: dtolnay/rust-toolchain@stable
        with:
          targets: x86_64-unknown-none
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
(default 0), `fallback` (default true).
Outputs: `mounted`, `fallback`.

## What the action does

1. Checks the platform (Linux), architecture (x86_64/arm64), kernel headers
   for `uname -r`, and `rustc`.
2. Builds `rustfs_probe.ko` from this repository (`make -j`).
3. Loads it with `insmod` and mounts the workspace with `mount -t rustfs`.
4. Hands the workspace root to the job user.
5. A post step (always) unmounts the workspace and unloads the module.

It never deletes or truncates the backing file, the checkpoint, or anything
below the mount point. A non-empty mount point is refused (mounting over it
would hide the data). Backing files are created only when absent.

## Fallback

On an unsupported environment (wrong arch, missing headers, no rustc, module
load rejected by lockdown, mount failure), the action logs a warning and sets
`mounted=false`, `fallback=true` instead of failing, when `fallback: true`.
The job then runs on the ordinary filesystem. With `fallback: false` the
action fails instead.

## Constraints

- One RustFS workspace per job (the post step tracks one mount).
- `sudo` is required; GitHub-hosted runners provide it without a password.
- Kernel headers must be installable for the running kernel.
- Clone mounts are direct-path only (`mem-blocks: 0`).
- Not a complete POSIX filesystem; unsupported operations fail with their
  usual errno. There is no crash recovery or generation management.
- The directory-ingest mount option is experimental and disabled by default
  (it has shown intermittent D-state hangs); tar ingest is the stable path.
- Lazy Restore is a separate experiment and is not part of this action.

## Supported kernels

Tested on the GitHub-hosted `ubuntu-24.04` x86_64 runner (Linux 7.0 Azure
kernel). Any kernel with matching headers and module loading enabled should
work; the action falls back if it does not.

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

Build-heavy workloads are the weak case: at W=4 with ripgrep, RustFS peaked at
3.5 GiB versus 2.3 GiB for OverlayFS because the private backing's page cache
is charged to the job. The shared image itself is outside the cgroup
(57 KiB for ripgrep, 164 MiB at 1M files).

## Reproducing

- `experiments/rust-freestanding/vfs_probe/run.sh`: VFS integration suite.
- `experiments/bench/clone_matrix.sh`: workspace generation matrix.
- `.github/workflows/rustfs-action.yml`: action self-test.
