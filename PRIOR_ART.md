# Prior Art

調査日: 2026-12-14。詳細は `research/scratch/prior-art.md`。

## 調査方法

公式ドキュメント・一次論文を優先。性能値は出典の引用であり再測定ではない。
検証できなかった主張は **[unverified]**。

## 1. 基盤: Linux VFS と汎用FS

| システム | 設計 | 本研究への寄与 | 不十分な点 |
|---|---|---|---|
| **Linux VFS** | superblock/inode/dentry/file の抽象。dcache・inode cache・page cache を所有 | 契約としてのVFS。どのロックが直列化するかを規定 | 汎用ゆえに、ビルドフェーズ・内容同一性・Ephemeral性の概念がない |
| **ext4** | extent tree、htree、遅延確保、jbd2、inline data | ベースライン。extent/htree/inlineは最小限のメタデータ形 | 作成/削除/renameごとにjournalとinode確保。reflinkなし |
| **XFS** | allocation group、B+tree、遅延ログ、reflink | AGによるCPU分散、reflink | 小さなファイル数百万には最適化されていない |
| **tmpfs/ramfs** | page cache上にファイル | 揮発Workspaceの基準 | 容量=RAM。Disk-firstに反する |
| **F2FS** | ログ構造、NAT、hot/warm/cold、inline data/dentry | SSD向けログ構造、inlineの証拠 | GC断続、checkpoint、CAS/世代なし |
| **Btrfs** | COW B-tree、subvolume snapshot、reflink、圧縮 | snapshot-per-workspace、reflink | COW断片化、balance/削除コスト、dedupは別 |
| **bcachefs** | COW B-tree、tiering、snapshot、reflink | 高速デバイスにメタデータを置くtiering | 若い、数百万小ファイルの特性は不明 |

## 2. 読み取り専用・レイヤ

| システム | 寄与 | 限界 |
|---|---|---|
| **EROFS** | 32/64B inode、inline data、圧縮、chunk dedup、loop不要マウント | 読み取り専用 |
| **SquashFS** | 小ファイルのfragment packing、広い互換性 | 読み取り専用、メタデータ展開コスト |
| **OverlayFS** | 1つの不変lowerを多数Jobで共有、upper private | copy-up、複数層lookup、atime/shared mmap等の非POSIX、**page cache非共有**（マウント間） |

## 3. メタデータ特化の研究FS

| システム | 寄与 | 限界 |
|---|---|---|
| **BetrFS** | Bε-treeにメタデータとデータを格納。full-path index。nimble clones (FAST'20) | 研究FS、初期は削除/rename/逐次書込が遅い、CASなし |
| **TABLEFS** | LSM (LevelDB) をメタデータ索引に。50–1000%改善を報告 | readdir/大ファイルが苦手、二重キャッシュ、compaction競合 |
| **IndexFS** | bulk insertion、compound ops、stateless caching | 分散HPC向け、ネットワークホップ、CASなし |
| **CFFS** | 多数の小ファイルを1つの複合inodeへ | ファイル同一性（hardlink, 権限, truncate）と衝突 |
| **ScaleFS** | per-core operation log、可換操作は非競合 | メタデータのみ、回収/checkpointが複雑 |
| **SplitFS** | データはユーザー空間、メタデータはカーネル（ext4） | PM向け、ext4メタデータが残る |

## 4. 内容アドレス・クローン

| システム | 寄与 | 限界 |
|---|---|---|
| **ABFS / CASFS (Google, 2026)** | Git SHAでアドレスされるCASをカーネルFSとして提示、lazy load、build "tapping"、2相ビルドキャッシュ、Workspace間でCAS共有 | **最も近い先行研究**。Gitのオブジェクトモデルに結合、CASサーバー+キャッシュデーモン必須、read-faultにネットワーク、独立した性能評価なし [unverified] |
| **VFS for Git / Scalar** | 巨大repoのon-demand投影の実証 | 仮想化はsparse checkoutに敗れて放棄。**互換性の教訓** |
| **APFS clonefile** | ファイル/ディレクトリのCOW clone | 同一volumeのみ、グローバルCASなし、inodeは別 |
| **ReFS block cloning** | extent共有のclone | Windows限定、per-file、CASなし |

## 5. ユーザー空間・Lazy image

| システム | 寄与 | 限界 |
|---|---|---|
| **FUSE** | CI固有意味論の最速プロトタイプ。制御プレーン | context switch。FAST'17は最大83%劣化を測定。mmap/daemon crashの罠 |
| **FUSE passthrough** (Linux 6.9) | namespaceはFUSE、データはカーネルがbacking fileへ | メタデータはFUSEコストのまま |
| **eStargz / Nydus / SOCI** | メタデータ先行のlazy pull、チャンク検証、prefetch、EROFSへの移行 | 読み取り専用イメージ。書き込みWorkspaceなし |

## 6. ストレージエンジン

| システム | 寄与 | 限界 |
|---|---|---|
| **LSM (RocksDB/LevelDB)** | 書き込み最適化索引。TABLEFSの基盤 | compaction増幅、tail latency、名前空間なし |
| **WiredTiger** | COW checkpoint、圧縮、hazard pointer | ランダム書込は書き込み最適化でない |
| **Bw-tree** | latch-free delta record、mapping table | SIGMOD'18は単純なB+treeに自動的に勝たないと評価。GC/メモリ |

## 7. ワークロード・CI の隣接研究

- **A Five-Year Study of File-System Metadata** (FAST'07): 大半のファイルは4 KB以下、ディレクトリは小さい。
- **Riker** (ATC'22): buildの依存面はファイルシステムそのもの（内容＋メタデータ＋「存在しないこと」）。トレース overhead 中央値8.8%。
- **Kotinos** (TSE'22): 宣言されないビルド依存の推論でCIを加速。14,364 CIレコードで87.9%が加速、74%が2倍以上。
- **GH Actions resource study** (ICSE'24): 平均的な有料repoで年$504、リソースの91.2%がtest/build、cache採用は32.9%。

## 8. 横断的な教訓

1. **メタデータがワークロード**。成功した系は専用の索引（Bε-tree、LSM、bulk-insert B-tree）か、inode集約を持つ。
2. **CASは重複排除・キャッシュ・隔離を与えるが、書き込み可能なPOSIXビューは別に必要**。難所は検証、参照カウント/GC、安定inode。
3. **Lazy materializationはメタデータ先行＋prefetch必須**。ビルド中のper-file faultは致命的。
4. **POSIX/ツール互換性が採用の関門**。OverlayFSの非POSIX、VFS for Gitの撤退、mmap/hardlink/d_type/inode安定性。
5. **書き込み最適化はコストを移すだけ**。compaction、GC、read増幅を計測せよ。
6. **コピー粒度が中心的なトレードオフ**。extent、whole-file、複合inode、abundant-write。CIではsubtree単位が適切かもしれない。

## 9. 本研究の位置づけ

先行研究により、次の部品は**既知**である:
- CAS＋lazy materialization＋ビルドキャッシュ（ABFS/CASFS、Nydus、eStargz）。
- メタデータ専用索引（BetrFS、TABLEFS、IndexFS）。
- COW clone/snapshot（Btrfs、APFS、ReFS）。
- per-coreログ（ScaleFS）。

ABFS/CASFSが最も近い。それに対する本研究の差分候補:
1. **Git非依存**のチャンクCASとデルタログ。
2. **書き込みパスの設計**: 小さなハッシュ索引＋per-workspace追記ログ＋checkpoint（ABFSはtap/cache中心）。
3. **Workspace世代のO(1)ライフサイクル**（作成・snapshot・rollback・破棄）。
4. **CI/Agent固有のワークロード計測と意味論の最小化**（SEMANTICS.md）。
5. **サーバーを必須にしない**単一マシン構成。

ただし「CAS＋lazy＋共有」自体は新規性ではない。どこまでが既知で、何が本研究の貢献かを継続して区別する。
