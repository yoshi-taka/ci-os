# Experiments

| Directory | Purpose |
|---|---|
| `feasibility/` | GitHub Actions runner capabilities (module load, FUSE, loop, io_uring, perf, disk) |
| `bench/` | Metadata microbenchmark, real CI-shaped workloads, workspace analyzer |

## Reproducibility rules

- Record the runner image, kernel, CPU count, disk type and memory with every result
  (`runner-context.txt` is uploaded with the artifacts).
- Run each workload at least 3 times; report the median, not the best.
- Separate cold-cache and warm-cache runs explicitly.
- Do not mix vendor claims with measurements: every number gets `[M]`, `[V]` or `[H]`.
- Keep raw logs. Summaries are derived files.

## bench

```sh
cc -O2 -pthread -o meta_bench meta_bench.c

# metadata operations: 4 threads x 50k files, tree layout
./meta_bench -n 50000 -t 4 -d /tmp/mb --layout tree

# real workloads (Linux recommended)
bash workloads.sh all results/

# workspace shape only
python3 analyze.py /path/to/workspace
```

`meta_bench` reports per-operation mean/p50/p95/p99/p99.9 in nanoseconds with a
coarse log-bucket histogram (256 buckets, constant memory).

`workloads.sh` records `/usr/bin/time -v` for each step into `summary.csv`, plus
per-workload workspace analysis (size histogram, content dedup ratio, inode dedup
ratio) from `analyze.py`.

### Known limitations

- The histogram is approximate (powers-of-two buckets with 4 sub-buckets).
- `clock_gettime` overhead (~20 ns) is included in per-operation timings.
- `readdir_dir` measures a whole directory traversal, not a single entry.
- Workload timings include network for npm/cargo downloads; dependency fetches
  are separated from builds where possible.
- GitHub-hosted runners are noisy neighbors; single runs are not conclusive.
