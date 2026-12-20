# FS body evaluation results (2026-12-20)

Scope: normal writer mounts (no checkpoint / clone), ext4 vs tmpfs vs RustFS.
See `research/fs-body.md` and `REQUIREMENTS.md` §12.

## Runs

- micro: `50624866626` (after raising fd limit; 3 reps)
- read, perf, scale, memory, workloads: `50624633941`
- disk: `50625074101` (after flushing setup writes before measurement; 3 reps)
- PMU probe is also in `perf-probe.txt` from the perf job of `50624633941`.

## Files

- `micro-*.csv`: operation means, size sweep, concurrency scaling
- `read.csv`: cold/warm, preopen vs path
- `perf-*.csv`, `perf-probe.txt`: rdtsc cycles/op and software perf events
  (hardware PMU unavailable on GitHub-hosted runners)
- `scale.csv`: 1k / 10k / 100k / 1M files
- `memory-runs.csv`, `memory-ops.csv`: cgroup memory budget completion/time
- `disk.csv`: usage, disk writes, write amplification
- `workloads*.csv`: npm / pnpm / cargo steps

Regenerate summaries from downloaded artifacts:

```sh
python3 experiments/bench/fs_body_summary.py <artifact-root> results/fs-body
```
