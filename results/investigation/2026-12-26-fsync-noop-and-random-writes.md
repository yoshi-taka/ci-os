# 2026-12-26: fsync_noop の sync_file_range、migrate_folio、4K ランダム書き込み

## fsync_noop と sync_file_range

- dpkg は `sync_file_range(fd, 0, 0, SYNC_FILE_RANGE_WRITE)` を 3,433 回呼び、
  `fsync_noop` の tmpdskfs では合計 1.24 秒かかっていた（eatmydata は libc で
  sync_file_range 自体を無効化するため 0 秒）。
- カーネルの `sync_file_range(WRITE)` は `->fsync` を通らず
  `filemap_flush_range` -> `filemap_writeback` -> `a_ops->writepages` を直接呼ぶ。
  dpkg の flags では `wbc.sync_mode == WB_SYNC_NONE`、`for_background` /
  `for_kupdate` / `for_sync` / `tagged_writepages` はすべて 0、呼び出し元は
  kthread ではない。
- 修正（`76b9502`、`92037ff`）: `tmpdskfs_writepages_common(..., force)` を追加し、
  `fsync_noop` 時は `for_background` / `for_kupdate` の flusher work だけを許可する。
  これにより `sync_file_range`、`sync(2)` / `syncfs`、`msync` 起点の書き戻しも
  skip し、メモリ圧力と dirty expiry のための background/kupdate は残る。
  read / O_DIRECT / punch の内部 flush は `force=true` の
  `tmpdskfs_writeback_range()` を使い、通常の `fsync_noop` の影響を受けない。
- 回帰テスト（`run.sh`）: `fsync_noop` 有効時に 4 MiB を書き、
  `sync_file_range(..., SYNC_FILE_RANGE_WRITE)` と `sync(2)` の前後で backing の
  `st_blocks` が増えないこと（< 128 blocks）を確認。

## migrate_folio

- kcompactd の WARN「address_space が migrate_folio を実装していない」に対し、
  `tmpdskfs_aops` に `.migrate_folio = filemap_migrate_folio`（CONFIG_MIGRATION）を
  追加。tmpdskfs の page-cache folio は private を持たない通常データ folio。
- 回帰テスト: writable mmap で tmpdskfs folio を作り、
  `/proc/sys/vm/compact_memory` に 1 を書いて compaction を実行。run 全体の
  dmesg チェックで WARNING/BUG/Oops 0 件を確認。

## 検証（run `51930946612`、x86_64）

- `rust-kmod` 全 6 job 成功、kernel
  `7.0.0-1020-azure #21~24.04.2-Ubuntu SMP PREEMPT ... x86_64`。
- `vfs-probe-x86_64` artifact: `progress.txt` に
  `[09:54:19] == direct: fsync no-op ==`、`[09:54:19] == direct: migrate_folio compaction ==`、
  `[09:54:20] == direct: umount ==`、`rmmod` まで完走。`kernel-errors.txt` は 0 行。
- 追加修正 `92037ff` の `rust-kmod` run `51931959017` も全 6 job 成功、
  `vfs-probe-x86_64` で `fsync no-op` / `migrate_folio compaction` が完走し
  `kernel-errors.txt` 0 行（kernel `7.0.0-1020-azure`）。

## 4K ランダム書き込み（ユーザー観測とコード上の原因）

ユーザー測定（gp3、512 MiB 新規ファイル中心）:

| 条件 | ext4 IOPS | tmpdskfs IOPS |
|---|---:|---:|
| ランダム書き込み、新規 512 MiB | 35,453 | 8,834 |
| 連続 4K 書き込み、新規 | 33,965 | 36,098 |
| 既存ファイル上書き（ランダム） | 32,792 | 33,157 |
| ランダム書き込み、新規 128 MiB | 43,924 | 46,545 |

- device へ出た書き込み: ext4 5,007 回・平均 105 KiB、tmpdskfs 22,507 回・平均 23 KiB。
  CPU 91% idle で I/O 待ち。
- コード上の原因候補を確認: `dense_alloc` は data offset を 8B/4K 境界で順次
  切り出すが、`direct_write_prepare`（`vfs_probe_rust.rs` 648–730 行）は
  既存 extent に覆われていない hole への書き込みに対し、page-aligned の
  予約 span を成長させて（最大 16 MiB）`direct_reserve` で `data_next` を
  一括で進める。初回 `map_len == 0` だけは dense_alloc を通るが、その後は
  random な file offset の hole ごとに予約が走る。
- 帰結（推論、blktrace は未取得）: random write の書き戻し順で hole 予約が
  発行され、予約 span が backing offset 空間に飛び飛びに並ぶ。ファイル順に
  隣接しない data offset のページは backing writeback で 4K〜小さな chunk に
  分かれ、device request 数が増えて gp3 IOPS 上限に当たる。連続書き込みは
  予約が前へ伸びて隣接ページが同じ span に入る。既存ファイル上書きは
  `reusable_extent` が既存 mapping を再利用するため予約が走らない。128 MiB
  で出ないのは、random の hole 距離が相対的に小さく file が早期に埋まるためと
  考えられる。
- 実 workload では連続書き込み・packages 展開が中心なので優先度は低い。
  直すなら random hole で大きな予約 span を作らない/予約を連続書き込みに
  限定する案を、この workload の A/B と blktrace で確認してから採用する。

## formal の拡張（`e10689b`、run `51929750034` 成功）

- Z3: backing mapping contract（file/block device × selector、旧経路の反例）と
  8 件の extent lemma、C adapter の source guard。
- TLA+: Extent に Punch を追加、Alloc（SharedExtents free-list allocator）を追加し、
  new の pass と old/dup の反例検出を検証。
- 詳細は `experiments/rust-fs/crates/tmpdskfs-engine/formal/README.md`。
