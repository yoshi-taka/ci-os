# Locks: 何を守り、何が意味論で、何が実装の産物か

2026-12-15。klogのすべてのロックを、保護対象・不変条件・競合・意味論上の必要性・
共有状態の排除可能性・キャッシュライン・排他的所有権の観点で分類する。

## 1. ロック一覧

| # | ロック | 保護対象 | 不変条件 | 競合する操作 | 意味論上必要か | 共有状態の排除可能性 |
|---|---|---|---|---|---|---|
| L1 | `wbuf_lock` (mutex) | write buffer、used、off、tail | ログは単一の連続したバイト列。flush は完成した前置きだけを書く | 全write、fsync、unmount、read（未flush範囲） | **No**。必要なのは最終ログの順序だけ | **Yes**。per-CPU segment＋順序付きcommit、または slot ring |
| L2 | `node->lock` (per-inode mutex) | children、extents、size、mode、nlink | 名前空間ツリーとextent mapの整合性。同一ファイルへの操作は原子的 | 同一inodeへのread/write/create/unlink/rename/truncate | **Yes**（POSIXの同一ファイル原子性）。ただし別inodeは独立 | 部分的。inodeの所有権で分離済み。read側はrwlock/RCU可 |
| L3 | `nodes_lock` (spinlock) | inodeハッシュ表 | ハッシュの一貫性 | 全create/lookup/iget | 実装の都合（索引） | **Yes**。per-bucket lock、RCU、またはinode番号からの直接索引 |
| L4 | `log_lock` (mutex) | tail（mode 0/2のみ） | オフセットの単調増加 | 全write（directモード） | **No**（順序だけ） | **Yes**。`atomic64_fetch_add` で置換可能 |
| L5 | VFS directory `i_rwsem` | dentry/名前空間 | POSIXのディレクトリ操作原子性 | 同一ディレクトリへのcreate/unlink/rename | **Yes**（VFSの契約） | FS側では排除不可。per-directoryなので分割済み。同一dirの競合は残る |
| L6 | VFS `inode_hash_lock`, `rename_lock`, `s_vfs_rename_mutex` | VFS全体 | inode/dentryの一貫性、renameの順序 | 全inode生成、cross-dir rename | **Yes**（VFS） | FS側では排除不可。VFSを迂回するbulk経路のみ |
| L7 | backing file の ext4 `i_rwsem` / journal / folio lock | backing file のinode | ext4の一貫性 | **kfsの全flushが同一backing inodeに集中** | backingのため必要 | **Yes**。backing fileをper-CPU/per-shardに分割すれば別inodeになる |
| L8 | page cache folio lock (backing) | backingのページ | ページの一貫性 | flushとreadの同一ページ | 必要 | 分割はL7に依存 |

## 2. なぜ L1 は「不要な」競合か

kfs のwrite bufferが守っているのは「最終的なログが1本の連続列であること」だけである。
ファイルの中身や名前空間の正しさは L2 とインメモリ索引が守っている。
つまり **書き込みの意味論は L1 を必要としない**。必要なのは:

1. 各レコードが途中で混ざらないこと（unit の原子性）。
2. 同一inodeへのレコードが論理順にreplayされること。
3. 異なるinode間は任意順でよい（可換）。
4. 未flushデータのread-after-write可視性。

1–3 は「排他的所有権＋per-file sequence」で満たせる。4 は未flush範囲を
所有segmentから読むか、read時にflushするかで満たせる。
したがって L1 は**意味論由来ではなく実装由来**で、共有可変状態を消す対象になる。

## 3. 設計優先順位の適用

1. **共有可変状態の排除**: write bufferの共有バイト列 → per-CPU segment。
   L3の単一ハッシュ → shard/RCU。L7の単一backing inode → 複数backing file。
2. **排他的所有権**: 各CPUが自segmentを所有。各inodeが自メタデータを所有。flusherはsegment単位。
3. **不変データ**: flush済みsegmentは不変。checkpoint済み索引は不変。
4. **事前割り当て**: CPUごとにsegmentを確保し、書き込みごとの確保をなくす。
5. **競合しない操作**: 別inode・別ディレクトリの操作は可換。allocatorもCPUローカル範囲。
6. **ロックフリー**: offsetはatomic reservation、commitはsequence。slot ringは完成flagで順序付ける。
7. **細粒度ロック**: 最後の手段。シャーディングを無条件に採用しない。

## 4. The Scalable Commutativity Rule と ScaleFS

- SCC（Clements et al., SOSP'13）: 操作が可換なら、実装はその可換性を妨げる競合を
  生むべきでない。インターフェースの可換性がスケーラビリティの上限を決める。
- ScaleFS（SOSP'17）: メモリ上のinode/dentryをper-core operation logで更新し、
  可換な操作は競合せず、非可換な操作（rename等）だけ順序付ける。disk imageへcheckpoint。
  80コアで ext4 の ~13倍に対し ~40倍、Commuter の競合なし 99.2%（`research/scratch/vfs-scaling.md`）。
- kfsへの示唆: ログ全体の順序を保証する必要はなく、**同一inodeの順序と、最終的な可視性**だけを
  保証すればよい。per-CPU log＋per-inode sequence＋replay時の並べ替えが原則的な形。
- ただし kfs のログは durable representation であり、ScaleFS のように「メモリ上を後でcheckpoint」
  するのとは違う。未flushデータの可視性を明示的に扱う必要がある。

## 5. 最小実験（今回）

全ロックを一度に変えない。まず L1/L4 を対象に、**排他的所有権を伴わない最も単純な排除**を測る:

| 構成 | 内容 | 総バッファ |
|---|---|---|
| mutex-64K | 現行（単一バッファ＋mutex） | 64 KiB |
| atomic-direct | offsetを `atomic64_fetch_add` で確保し、バッファなしで直接write | 0 |
| double-32K×2 | 不採用。I/Oをロック外に出せるが共有状態は残る | 64 KiB |

（double buffering は共有可変状態を消さないため、per-CPU segment を優先する。）

予測 `[H]`: atomic-direct はロック待ちが0になるが、unitごとの `kernel_write` が増えるため
end-to-endは mutex-64K より悪い。それでも「ロックをatomicに置き換えただけでは不十分」を
定量的に示せる。double buffering はロック保持時間を減らすが共有状態は残る。

**R（2026-12-15 `[M]`、BENCHMARKS §10.12）**
- atomic-direct は buf-64K と e2e で同等（npm 0.64 vs 0.63、cargo 0.11 vs 0.11、x64）。
  **mutex除去は e2e を改善しない**。ロック待ち ~110 ms は実行時間に現れない。
- 公平な fresh-image 比較（meta-t4）: buf 0.22 < atomic 0.26 < direct 0.30 µs平均。
  バッファの利得は 15–27%。
- **交絡**: 構成順が固定で npm/cargo キャッシュを共有するため、e2e の構成間差は
  「キャッシュ温熱」と「実装」が混ざる。次は順序ランダム化＋ウォームアップ＋複数回が必要。
- 結論: L1 の排除は可能（atomic）だが、それだけでは目的を達成しない。
  次は共有状態そのものを消す per-CPU segment（per-inode sequence と可視性を保つ）と、
  backing file 分割による L7 の除去。


計測: e2e時間（meta、npm、cargo）、unmount/flush時間、ロック待ち・保持、`kernel_write` 回数、
atomic操作回数、PMUが取れる場合は共有キャッシュラインへの書き込み。

## 6. 今後の順序

1. atomic-direct の測定（今回）。
2. **per-CPU segment**（排他的所有権＋per-inode sequence＋replay並べ替え）。
   共有可変状態そのものを消す。double buffering は共有状態が残るため採用しない。
3. backing file の分割（L7の除去）。
4. 各段で同一メモリ予算・同一容量の比較。
