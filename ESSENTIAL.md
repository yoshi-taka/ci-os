# Essential vs incidental: kfs のデータ構造と処理

2026-12-15。`LOCKS.md` の手法をロック以外に適用する。
各項目: **存在理由 / 意味論上必要か / 実装が生んだものか / 除去・縮小案 / 検証法**。

## 1. メモリ構造

### kfs_node（実測 120 B/node）

| field | bytes | 理由 | 必要か | 除去・縮小 |
|---|---:|---|---|---|
| `hlist_node hash` | 16 | グローバル索引への所属 | 実装都合 | replay中だけ必要。VFS inodeの`i_private`だけにすれば runtime は不要 |
| `sbi` | 8 | カウンタ・backingへの参照 | 実装都合 | 引数で渡せる。または inode から `i_sb` |
| `ino` | 8 | 同一性 | 必要 | VFS `i_ino` と重複。32-bit に縮小可能 |
| `mode` | 2(+pad) | 型・権限 | 必要 | VFS `i_mode` と重複。replay時のみ必要 |
| `size` | 8 | ファイル長 | 必要 | VFS `i_size` と重複。32-bit 可 |
| `nlink` | 4 | hardlink数 | 必要 | VFS `i_nlink` と重複 |
| `mutex lock` | 32 | 同時アクセス | 実装都合 | runtime は VFS inode lock で代替可。replayは単一スレッド |
| `children list` | 16 | 子の列挙 | 必要 | 先頭ポインタ＋次ポインタ、または配列 |
| `extents list` | 16 | データ位置 | 必要 | `Vec`/配列にすれば list_head を削れる |

- **重複**: VFS inode（mode/size/nlink/ino）と node が同じ情報を持つ。runtime は inode を正とし、
  node は children/extents だけを持つ形が原理的。replay は inode を作らずにメタデータを読むので、
  replay専用の小さな表現（mode/ino/nlink）を別に持てばよい。
- 概算: mutex 32 + hash/sbi 24 + list 16 を削ると 120 → 約48 B/node まで縮む `[H]`。
- ただし現時点の実測では索引は cgroup 課金の支配項ではない（slab 約22 MB に対し
  kfs固有 3.6 MB）。**ボトルネックになるまで再設計しない**（方針どおり）。

### kfs_extent（実測 40 B/extent）

`list_head 16 + foff 8 + doff 8 + len 8`。
- list_head が最大。配列（16 B: foff 32-bit, len 32-bit, doff 40-bit 等）にすれば 40→16 B。
- 1ファイル1 extentが多いので、1 Mファイルで 40 MB → 16 MB。
- 検証: 同じワークロードで `extent_bytes` と ns/op を比較。

### kfs_child（32 B + name）

`list 16 + char *name 8 + ino 8`。name は dentry と重複。
- name をアリーナにインライン化、ino は VFS dentry から取れる。
- 大ディレクトリでは線形探索が O(n)。小ディレクトリは線形が速い可能性があるため、
  サイズ閾値でハッシュに切り替える（無条件にハッシュ化しない）。

## 2. 処理

| 処理 | 存在理由 | 意味論上必要か | 現状のコスト | 案 |
|---|---|---|---|---|
| 全操作のmetadataログ | 再マウント・永続化 | **runtimeには不要**。再マウント/成果物にのみ必要 | mode 1 で書込みの一部 | `no_meta_log` で除去した場合との差を測る |
| 書き込みごとのWRITEレコード | 再マウント後のデータ位置 | close時の1 extentに集約できる | extent数≒write数 | close/flush時に連続extentをマージして1 record |
| `kfs_log` の kmalloc | 可変長レコード | 不要 | metadata opごとに確保 | 名前≤240Bはstack buffer（≤512B） |
| `kfs_append_write` の bounce buffer | user↔backing のコピー | 不要 | kmalloc + 2コピー | `vfs_iter_read/write`（export済み）で1コピー・確保なし |
| 二重page cache | mmap/readのため | mmapには必要 | kfs folio + backing folio | buffered I/O だけなら vfs_iter で kfs cache を迂回。mmap時のみ二重 |
| backing filesystem | 割当・page cache・journal | 実装依存 | L7ロック、二重cache | backing on tmpfs との差で定量化。raw block化は大工事 |
| per-op inode/dentry確保 | VFS | インターフェース上必要 | slab 約22 MB | VFS側なので kfs では消せない |
| unlink後のnode保持 | 単純さ | 不要（耐用期間内） | 空間 | GC/メモリ回収は後段 |

## 3. 優先順位（測定に基づく）

1. **評価基盤**（順序ランダム化・反復・cold/warm・同一予算・flush込み）← 最優先
2. `no_meta_log` ablation（ログ処理の寄与）
3. `vfs_iter_read/write` による bounce buffer 除去（コピー2→1、kmalloc削減）
4. `kfs_log` の stack buffer
5. close時の extent マージ（extent数とログ量の削減）
6. ディレクトリ閾値によるハッシュ切り替え
7. node/extent の縮小（ボトルネックになった場合のみ）

各項目は end-to-end とメモリで採否を決める。マイクロベンチの改善だけでは採用しない。
