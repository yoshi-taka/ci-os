# Phase 1 evidence (2026-12-20)

Authority: `REQUIREMENTS.md` §11. These files are the raw CSV/text outputs
copied from the CI artifacts; logs and full artifacts remain attached to the
listed GitHub Actions runs.

## Prebuilt module and action adoption

- `yoshi-taka/ci-os-action-test` run `50621881475`: 11/11 jobs green from a
  third-party repository; 8/8 prebuilt hits across azure and aws kernels,
  no-toolchain prebuilt run (rustc and kernel headers hidden), data-preserving
  fallback, and unsupported-kernel fallback.
- Timing runs `50621757003`, `50621795535`, `50621832065`: prebuilt action
  total 424-597 ms (download 362-514 ms, verify 19-27 ms, insmod 12-14 ms,
  mount 10-15 ms).
- `module-release` run `50619528162`: kernel-matched modules, `.sha256` and
  `.attestation.jsonl` bundles for `7.0.0-1020-azure` and `7.0.0-1018-aws`.
- `rustfs-action` self-test run `50621883838`: 5/5 jobs green, including
  post-cleanup mount ownership.
- Bundled-action round 12: `module-release` `50859486212` published single
  `.bundle` assets; self-test `50859863852` (10/10) and third-party
  `50859868936` (15/15) passed with GitHub release hosts blocked and
  `module-origin=bundled`; introduction comparison run `50860305736` is under
  `action-intro-50860305736/` (bundled action total 70.9/56.6 ms median on
  x86_64/arm64, local 56.4/42.6 ms, with zero module download).

## Workspace lifecycle

- `lifecycle-sweep` run `50622865346`: 5/5 jobs green (`0`, `10000`,
  `100000`, `1000000` files × restore/scan/update + repeated cycles, plus
  reference-lifetime and rollback suite including Release unlink failure).
- Raw state/cycle CSVs and summaries are under `lifecycle-sweep-50622865346/`.
- `vfs-probe` run `50621102509`: 64 simultaneous clones and integration suite
  green.

## ext4 comparison

- `action-compare` run `50621958898` (final action, 100,000-file cache, same
  runner, randomized order, 5 repetitions): raw summary under
  `action-compare-50621958898/`.
- `action-compare` run `50620498075` (earlier prebuilt run, same 100k inputs):
  raw summary under `action-compare-50620498075/`.
- `action-compare` run `50620071847` (10,000-file cache): raw summary under
  `action-compare-50620071847-10k/`.
- Each measured RustFS cycle went through the action's actual
  `main.js`/`post.js` with `module-source=prebuilt` asserted.
