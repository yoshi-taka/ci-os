# 2026-12-26: raw block device mmap Oops と fsync 外コストの観測

## 報告された不具合

環境: Ubuntu 24.04、kernel `7.0.0-1021-aws`、tmpdskfs `5ebf0a5`、raw block device backing。

- 最初の `git clone`（`core.fsync=all`）が 15 分以上 D state で止まり、カーネル Oops。
- スタックは `tmpdskfs_direct_fault -> tmpdskfs_direct_page -> read_mapping_page /
  read_cache_page -> filemap_read_folio` で NULL の `read_folio` 呼び出し。
- 最小再現: 8 MiB ファイルを書き、`sync`、`drop_caches`、Python で読み取り専用 mmap。

## 原因

`tmpdskfs_be_open` は backing を `filp_open(fc->source, ...)` で開く。backing が通常ファイル
のときは `file_inode(f)->i_mapping == f->f_mapping` なので問題にならない。raw block
device では `file_inode(f)` は `/dev/loopN` の device node inode で、その `i_mapping` は
`empty_aops`（`.read_folio` なし）。`blkdev_open` が block device 本来の
`bd_inode->i_mapping` を `f->f_mapping` に設定する。したがって
`read_mapping_page(file_inode(f)->i_mapping, ...)` が block device の page cache ではなく
空の device node mapping を読み、NULL の `a_ops->read_folio` を呼んでいた。

同じ取り違えが punch 経路の `invalidate_mapping_pages(file_inode(f)->i_mapping, ...)`
（`tmpdskfs_punch_ranges` と `tmpdskfs_fallocate`）にもあり、raw block device では
punch 対象ページを誤った mapping で invalidate していた。

## 修正

`experiments/rust-freestanding/vfs_probe/vfs_probe_main.c`:

- `tmpdskfs_backing_mapping(f)` を追加し、backing page cache へのアクセスを常に
  `f->f_mapping` 経由にした（`tmpdskfs_direct_page` の `read_mapping_page` /
  `find_get_page`、punch 2 か所の `invalidate_mapping_pages`）。
- 通常ファイルでは `f->f_mapping == file_inode(f)->i_mapping` なので挙動は変わらない。

`experiments/rust-freestanding/vfs_probe/run.sh`:

- block device テストの後半で `-o overwrite`（fsync 有効）で再 mount し、8 MiB 書き込み →
  `fsync` → `sync` → `drop_caches` → 読み取り専用 mmap で全体と中間 4 KiB を比較。
  直後に dmesg の `BUG:` / `Oops` / `WARNING:` が 0 件であることも確認する。

## 検証（run `51928408951`、x86_64）

- 全 6 job 成功（`vfs-probe-x86_64`, `freestanding-x86_64`, `probe-x86_64`,
  `probe-arm64`, `freestanding-arm64`, `extent-bench-x86_64`）。
- 実行環境:
  `Linux ... 7.0.0-1018-aws #19~24.04.1-Ubuntu SMP PREEMPT Thu Nov 12 17:17:32 UTC 2026 x86_64`。
- `vfs-probe-x86_64` artifact: `progress.txt` に
  `[09:30:55] == direct: block device backing ==` があり完走、`kernel-errors.txt` は 0 行、
  `modes.csv` は `direct,6,2`。追加した「blockdev mmap after drop」チェックは成功。

## fsync を無効にしたときのコスト

ユーザー観測（別環境、CI では未再測定）:

- SQLite / fio: fsync を無効にした ext4 と tmpdskfs はほぼ同じ。
- `fsync_noop` は eatmydata と同程度の効果を FS 全体に与える。
- dpkg unpack: eatmydata の ext4 2.26 秒に対し、`fsync_noop` の tmpdskfs 3.65 秒（約 1.6 倍遅い）。
- fsync を有効にした場合: fio で ext4 の約 3 倍、SQLite で約 1.2 倍速い。

原因を切り分けた結果、dpkg は `sync_file_range(fd, 0, 0, SYNC_FILE_RANGE_WRITE)` を
多用しており、`fsync_noop` は `->fsync` しか迂回していなかったため、この経路が
writepages を直接呼んで書き戻していた（strace で 3,433 回・合計 1.24 秒、差 1.4 秒の大半）。
`sync_file_range(WRITE)` は user task の `WB_SYNC_NONE` で background 系フラグを持たない
ことから、`fsync_noop` 時はその user 起点の書き戻しと `sync(2)`（`wbc.for_sync`）を
skip し、background/kupdate の kthread 書き戻しと、read/O_DIRECT/punch の内部 coherence
flush（force）だけを残すよう修正した。詳細と検証は
`results/investigation/2026-12-26-fsync-noop-and-random-writes.md`。
