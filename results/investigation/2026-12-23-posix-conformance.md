# 外部 POSIX conformance audit（fsx / fsstress / pjdfstest）2026-12-23

目的は、tmpdskfs の supported surface を独立実装のテストで検証し、失敗を
tmpdskfs 固有のものと、文書化済みの未対応機能・runner 環境に切り分けること。
同じ runner・同じ script を ext4 control にも実行した。

## 実行

| 項目 | 値 |
|---|---|
| workflow | `vfs-conformance`（`.github/workflows/vfs-conformance.yml`） |
| runner | `ubuntu-24.04` x86_64 / `ubuntu-24.04-arm` arm64（GitHub-hosted） |
| kernel | 7.0.0-1018-aws（x86_64）/ 7.0.0-1020-azure（arm64） |
| mount | 2 GiB backing file を `mount -t tmpdskfs`。control は同 runner の 2 GiB ext4 loop |
| xfstests | `71641219a506ac62bfa231592394265ca812670e`（fsx / fsstress） |
| pjdfstest | `85a8aea9e685999ef0540392fd80535f873d7ff7` |
| raw artifact | 各 run の `conformance-x86_64` / `conformance-arm64`（TAP、fsx/fsstress log、summary） |

- 最初の実行 `51115239543`（commit `71d233f`）で fsx/fsstress は通り、
  pjdfstest が kernel WARNING と timestamp 不一致を検出した。
- `51118244057`（`94b82c2`）は write lock 修正後の再実行。
- 最終 `51120673288`（`01fd774`）は timestamp 修正後。x86_64 / arm64 とも
  job 成功、kernel BUG/WARNING なし。
- `vfs-probe` `51122490589`（同 branch、x86_64 / arm64）で run.sh の
  回帰（setuid write、timestamp 更新）を含めて成功。

## 結果（最終 run）

### fsx

`fsx -a -N 20000 -S 1..3 -l 1MiB -o 64KiB -r 4096 -w 4096 -t 4096 \
-K -F -H -z -Y -C -I -J -B -E -0`

fallocate / punch / zero range / collapse / insert / clone / dedupe / copy /
exchange は無効化し、read/write/truncate/mmap の supported path を回した。

| arch | seed 1 | seed 2 | seed 3 |
|---|---|---|---|
| x86_64 | 20,000 ops A-OK | 20,000 ops A-OK | 20,000 ops A-OK |
| arm64 | 20,000 ops A-OK | 20,000 ops A-OK | 20,000 ops A-OK |

### fsstress

| arch | default mix（1000 ops × 4） | supported set（2000 ops × 4） |
|---|---|---|
| x86_64 | 出力 0 行 | 出力 0 行 |
| arm64 | 出力 0 行 | 出力 0 行 |

default mix は未対応操作（fallocate/punch、xattr、O_DIRECT、device node）も
含む。エラー出力は 0 行だった。supported set は creat/mkdir/link/symlink/
rename/unlink/read/write/writev/truncate/stat/getdents/fsync/fdatasync/sync/
chown/readlink/rmdir/mread/mwrite のみ。

### pjdfstest

特殊 file type（fifo/block/char/socket）の type matrix は、mkfifo/mknod の
ENOENT cascade が regular/dir/symlink の結果を隠すため除外し、skip した suite は
`skipped=unsupported` として記録する。ext4 control は同じ除外で実行した。

| FS | ok | TODO | not ok |
|---|---:|---:|---:|
| tmpdskfs x86_64 / arm64 | 2,916 | 16 | 125 |
| ext4 control | 3,054 | 16 | 0 |

残る 125 件はすべて文書化済みの未対応面に対応する。

| case | 件数 | 内容 |
|---|---:|---|
| `open/06.t` | 47 | fifo の permission matrix（`mkfifo` EPERM） |
| `unlink/00.t` | 64 | fifo / block / char / socket の unlink（作成 EPERM） |
| `open/24.t` | 5 | unix socket（`bind` EPERM） |
| `open/17.t` | 3 | fifo の O_NONBLOCK（`mkfifo` EPERM） |
| `rmdir/01.t` | 3 | fifo の rmdir/ENOTDIR（`mkfifo` EPERM） |
| `open/25.t` | 3 | 2 GiB + 1 offset の pwrite/pread（`s_maxbytes` 既定 2 GiB で EFBIG） |

regular file / directory / symlink の pjdfstest は ext4 と同じ 0 失敗。
TODO 16 件は ext4 と同じく pjdfstest 自身が POSIX 解釈の差として付ける既知項目。

## 見つけて直したもの

1. `fs/attr.c:436` WARNING（x86_64 / arm64）。
   `tmpdskfs_write_iter` が i_rwsem を取らずに `file_modified()` を呼び、
   `file_remove_privs()` → `notify_change()` の
   `WARN_ON_ONCE(!inode_is_locked(inode))` に到達していた。非特権 user が
   setuid file に write すると再現する。`inode_lock` で write body 全体を囲み、
   run.sh に setuid write の回帰を追加した（commit `61c0dd2`）。
2. timestamp 更新漏れ（commit `3d95043`）。
   create / mkdir / symlink / link が親 directory の mtime/ctime を更新せず、
   link が元 inode の ctime、truncate が file の mtime/ctime を更新していなかった。
   VFS helper（`simple_link`、ext4 の truncate path）と同じ更新を追加し、
   run.sh に各操作の timestamp 回帰を追加した。

## 限界

- 対象は GitHub-hosted runner の 7.0 kernel。KASAN / lockdep 有効 kernel では
  ない（次段候補）。xfstests の汎用テスト群ではなく fsx/fsstress のみ。
- pjdfstest の特殊 file type と 2 GiB 超 offset は未対応のまま。前者は
  tmpdskfs が regular/dir/symlink だけを持つという既存の最小互換性の範囲、
  後者は `s_maxbytes` 既定値によるもので、拡張するなら別の A/B が必要。
