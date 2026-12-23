# 指示書に対する現状と §5.3 の停止提案（2026-12-23）

## 達成済み（証拠つき）

| 要件 | 証拠 |
|---|---|
| 既存 FS を上回る metadata 性能 | fs-body micro: create 3,445 vs ext4 8,377 ns、rename 1,802 vs 10,540、unlink 1,184 vs 4,228、readdir 10,907 vs 27,972（`results/final-eval/README.md`、run `50902762560`） |
| tmpfs に近い速度 | 上と同じ表で create/rename/unlink は tmpfs と同等〜やや遅い。immich は tmpfs と 1% 以内 |
| 低メモリで完走 | 128 MiB cgroup で tmpdskfs 2/2 完走、tmpfs は 0/2（OOM 137）。x86_64 / arm64（`results/fs-body/memory-runs*.csv`） |
| disk-backed | backing file と raw block device（loop device 上で mount・16 MiB I/O、`rust-kmod` `51255352207`） |
| 遅延割り当て | buffered write → page cache、writepages で extent 割り当て。VFS probe / conformance / KASAN `51287252655` |
| POSIX 操作 | O_TMPFILE、O_DIRECT、fallocate punch、xattr（user/trusted/security、overlayfs upper）、2 GiB 超 offset、eviction 後 metadata。`vfs-probe` / `vfs-conformance` 各 run |
| 外部 conformance | fsx 3×20,000 ops、fsstress、pjdfstest（supported surface は ext4 control と同じ 0 失敗）。run `51120673288` |
| KASAN + lockdep | QEMU x86_64 で VFS probe 全編成功、KASAN/WARNING/BUG 0。run `51190548863`、delalloc 後 `51287252655`。arm64 は QEMU TCG の smoke test が `SMOKE_OK`、KASAN/WARNING/BUG 0（run `51332393542`、`results/investigation/2026-12-23-arm64-kasan.md`） |
| 実 CI workload | immich 5 構成 ×3 reps、全 15 cell 成功。work median 368–378 s（最大差 2.6%）。module commit/SHA-256 記録（`results/investigation/2026-12-23-immich-workload.md`） |
| xfstests harness | tmpdskfs を FSTYP として loop device 上で実行。generic/001,002,005,007,009,010,011 は pass。003 は remount/atime 前提のため fail。013 は 15 分で完了せず。完全な表は未取得（下記） |

## 未達と理由

- **§5.3 の 20% 優位**: 比較対象は「3 章の構成のうち最も速いもの」で、通常は tmpfs。
  tmpfs はメモリ上の FS なので、disk-backed の tmpdskfs が disk 待ちの段階で tmpfs を
  20% 上回ることは原理的に難しい。実測も immich は同等（373.0 vs 373.9 s）、
  metadata micro は ext4/XFS には大きく勝つが tmpfs には及ばない。
  2 GiB 制限では tmpfs+swap だけが native/test を完走し、server build は全 FS で失敗。
  2026-12-23 の fs-body micro 再測定（run `51366941796`、x86_64、4 KiB × 10k、
  mean ns/op）:

  | op | tmpdskfs | ext4 | tmpfs | tmpdskfs/ext4 | tmpdskfs/tmpfs |
  |---|---:|---:|---:|---:|---:|
  | create | 4,673 | 8,952 | 3,276 | 0.52 | 1.43 |
  | rename | 1,904 | 10,727 | 1,850 | 0.18 | 1.03 |
  | unlink | 2,408 | 5,658 | 2,284 | 0.43 | 1.05 |
  | stat | 823 | 1,062 | 964 | 0.77 | 0.85 |
  | readdir | 11,852 | 31,318 | 29,683 | 0.38 | 0.40 |

  disk-backed の ext4 に対しては metadata の各段階で 1.9–5.6× 速く、20% 基準を
  満たす。tmpfs に対しては create で 43% 遅く、rename/unlink は数 % 遅いが、
  stat/readdir は速い。比較対象を tmpfs とした場合だけ 20% 基準が成立しない。
- **arm64 KASAN の範囲**: smoke test のみ（run.sh 全編、pjdfstest、xfstests は
  arm64 KASAN では未実行）。busybox userland で動かせる範囲に限る。
- **special file type**: fifo / socket / device node は tmpdskfs の namespace が
  regular / dir / symlink だけという最小互換性の設計範囲外。未対応は EPERM で返す。
- **xfstests の完全な triage**: tmpdskfs を FSTYP として loop device 上で実行でき、
  generic/001,002,005,007,009,010,011 は pass、003 は remount/atime 前提で fail、
  013 は 15 分で完了しなかった。per-test job 行列と最後の最小 1 cell
  （cache なし、timeout 付き）も 25–40 分の job 上限までハングし、cancel され、
  log / artifact が残らなかった。完全な表は取れていない。これ以上の追跡は停止する。

## 提案

§5.3 の「disk 待ちの段階で 20% 以上速い」は、比較対象が tmpfs である限り達成不能なので、
この基準について停止する（2026-12-24 にユーザーが同意）。代わりに、disk-backed FS
同士（ext4 / XFS / ext4_nojrnl）に対する 20% 基準と、CPU 中心 workload で
5% 以上遅くならない基準は満たしている。immich の server build と medium test の
完全成功は環境依存の失敗が残るため未完了。special node は CI / Agent workload での
必要証拠がないため現状維持（EPERM）を推奨し、実 workload で必要になった時点で
再検討する。
