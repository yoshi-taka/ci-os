# Design

本ドキュメントは、CI/Coding Agent向けFSの設計候補、操作ごとの理論的下限、採否の根拠を記録する。
数値は断りがない限り `[H]`（仮説・概算）であり、実測ではない。

---

## 1. ワークロードから導かれる要件

`WORKLOADS.md`（調査中）と `INVERSION.md` から、現時点の要件を仮置きする。

| ID | 要件 | 根拠 | 状態 |
|---|---|---|---|
| R1 | メタデータ操作（open/stat/create/rename/unlink/readdir）が支配的 | 多数の小ファイル、git/npm | [H] |
| R2 | 小さなファイルが大半。データは重複が多い | node_modules、git object、ビルド成果物 | [H] |
| R3 | Workspaceの作成・複製・復元・破棄が短命Jobで大きな割合 | CIのsetup時間 | [H] |
| R4 | セットアップ後は読み取り中心。書き込みはバースト的 | checkout→install→build | [H] |
| R5 | 高い並列性（独立Job、ビルド並列、複数Agent） | CI | [H] |
| R6 | 内容は再生成可能。クラッシュ整合性は不要 | Ephemeral-first | [H] |
| R7 | メモリが希少。page cacheの重複を避けたい | 設計原則 | [H] |
| R8 | POSIXの部分集合が必要 | `SEMANTICS.md` | [F] |
| R9 | GitHub-hostedは1 Job = 1 VM。Job間のpage cache共有は不可能 | 実行モデル | [F] |
| R10 | ネットワーク経由のキャッシュ復元はディスクより遅いことがある | CIキャッシュ | [H] |
| R11 | runner disk は 14 GB、200–400 MB/s、4K random 4–10 K IOPS | WORKLOADS §1 | [V] |
| R12 | 削除はFSが空間を所有しない限り O(files)（`rm -rf` がツリーを歩く） | worktree benchmark | [V] |
| R13 | cache restore は 1:4.9 の書き込み膨張（展開＋小ファイル作成） | Depot | [V] |

R9は重要: **GH-hostedではJob間のメモリ共有ができない**。共有の効果は
「同一Job内の複数Workspace（テスト分割、Agent sandbox）」と「self-hosted/永続ワーカー」に限定される。
一方、ディスク上のCAS重複排除とキャッシュ復元の短縮は全環境で効く。
R11は「NVMeだから速い」という仮定を否定する: runnerの仮想ディスクはランダム4Kで
数千IOPSしか出ない。小ファイルのパッキング・圧縮・重複排除の価値が高い。

R9は重要: **GH-hostedではJob間のメモリ共有ができない**。共有の効果は
「同一Job内の複数Workspace（テスト分割、Agent sandbox）」と「self-hosted/永続ワーカー」に限定される。
一方、ディスク上のCAS重複排除とキャッシュ復元の短縮は全環境で効く。

---

## 2. 設計軸

| 軸 | 選択肢 |
|---|---|
| 統合レベル | ブロックFS / スタックFS / FUSE / 既存FSの組み合わせ（オーケストレーション） |
| データ格納 | ブロック＋エクステント / コンテンツアドレス（CAS）チャンク / ハイブリッド |
| メタデータ | inodeテーブル / B木 / HAMT / ハッシュテーブル＋ログ / LSM |
| 世代管理 | なし / COWツリー / ログセグメント / ワークスペース単位の参照 |
| 一貫性 | journal / COW / なし（Ephemeral） |
| キャッシュ | page cacheのみ / 独自圧縮キャッシュ / 共有lower |
| 永続性 | なし / checkpoint / 完全 |

---

## 3. 操作ごとの理論的下限

記号: `d`=パス深さ、`n`=ディレクトリエントリ数、`s`=サイズ、64B=キャッシュライン。
メモリレイテンシ ~100ns、NVMe 4K QD1 ~10–20µs、シーケンシャル ~3–7GB/s、IOPS ~0.5–1M。

| 操作 | 下限の議論 | 下限（概算） | 目標 |
|---|---|---|---|
| path lookup（warm） | 名前ハッシュ1回＋バケット1ライン。不可避 | 1 cache miss ≈ 100ns | ≤150ns |
| path lookup（cold, depth d） | 各要素で最低1ライン参照 | d × miss | d × 100ns |
| create（small file） | 名前を索引に挿入＋メタデータ1レコード。データはインライン可 | 1–2 miss ≈ 150ns + 書込 | ≤300ns |
| open | lookup＋fd確保 | lookup + 100ns | ≤250ns |
| stat（hot） | ホットフィールド1ライン | 1 miss ≈ 100ns | ≤100ns |
| read 4KB（cached） | memcpy 4KB | ~200ns | ~300ns |
| read 4KB（cold） | 1 NVMe I/O。先読みで償却可能 | 10–20µs / I/O | 隣接ファイルと共有 |
| write 4KB | memcpy＋ログ追記（writebackで償却） | ~300ns | ≤500ns |
| readdir n entries | 全エントリをユーザーへコピー | O(n × name) ≈ µs | d_type付き |
| rename | 2エントリ更新＋ログ1レコード。データ移動なし | 2 miss ≈ 200ns | ≤300ns |
| unlink | tombstone 1レコード。回収は遅延 | ≈100ns | ≤150ns |
| link | 1エントリ＋参照カウント | ≈150ns | |
| workspace init | ルートポインタ設定のみ（同一mount内） | ≈1µs | ≤10µs |
| workspace clone | ルート参照のコピー | ≈50ns | ≤1µs |
| workspace destroy | 参照を落とす（GC遅延） | ≈50ns | ≤1µs |
| snapshot（coarse） | ログ位置の記録、または索引checkpoint | 50ns / O(index) | 50ns〜100ms |
| bulk import | 全バイト読取＋ユニーク分書込 | 入力量/帯域 | dedupで書込削減 |

**下限から言えること**
- メタデータ操作は「1〜2キャッシュミス」が下限。ext4のjournal＋inode確保＋dentry管理は
  これより1桁以上高い可能性がある[H]。
- データはI/O回数が本質。小ファイルを連続配置して1 I/Oで複数読むことが最大のレバー。
- Workspace操作は参照操作にすれば原理的に限りなく小さい。
- 実測されたrunner disk（4K random 3–10 K IOPS）では、1ファイル1 I/Oの設計は
  1万ファイルで数秒かかる。**パッキングとdedupは「最適化」ではなく前提条件** `[V]`。

### 3.1 実測パラメータによるコストモデル

パラメータ（`WORKLOADS.md` の `[V]`/`[M]` から）:
- シーケンシャル ~209 MB/s → 約 4.8 ns/B
- 4K random read ~9.4 K IOPS → 約 106 µs/I/O、write ~3.3 K IOPS → 約 303 µs/I/O
- syscall ~0.1–1 µs、ext4のメタデータ操作 ~1–5 µs `[H]`

モデル:
```
T_materialize ≈ N_f·c_meta + max(B_written/seq_bw, N_io/IOPS)
T_restore     ≈ C_net/network + B_expanded/seq_bw + N_f·c_create
T_status      ≈ N_f·c_stat
T_teardown    ≈ N_f·c_unlink        (FSが空間を所有しない場合)
```

代表例:

| ケース | 支配項 | 概算 | 含意 |
|---|---|---|---|
| npm: 84 K files / 1.4 GB 書込 | バイト数 | 1.4 GB × 4.8 ns = **6.7 s** | writebackが効けば帯域律速 |
| 同、1 file = 1 random write の最悪 | IOPS | 84 K / 3.3 K = **25 s** | 合体・パッキングが必須 `[H]` |
| cache restore: 1.6 GB / 84 K files | バイト数 | 7.7 s（実測 untar ~9 sと一致） | 書く量を減らす（dedup/圧縮）のが直接効く |
| git checkout: 2 GB / 95 K files | バイト数 | ~9.6 s + metadata | CASからのreflink/hardlinkでほぼ0にできる |
| `git status`: 500 K files | per-op | 500 K × 1 µs = 0.5 s（warm） | 索引とinodeのコンパクトさが効く |
| teardown: 500 K files | per-file | 数百ms–数s | FSが空間を所有すればO(1) |

**含意**: セットアップは「書き込んだバイト数」に律速されやすく、共有・重複排除・圧縮の効果が大きい。
純粋なメタデータ走査はper-opコストが効く。teardownは空間所有がある場合のみO(1)。
優先順位は (1) 共有/重複排除、(2) メタデータ索引、(3) 世代ライフサイクル（永続環境）。

---

## 4. 候補アーキテクチャ

### C0: 現状（ext4 + overlayfs + tarキャッシュ）
- 利点: 互換性・実績。欠点: journal、inode確保、teardownウォーク、キャッシュ復元の全量コピー。
- 比較のベースライン。

### C1: tmpfs upper + EROFS/SquashFS lower（overlay）
- 利点: メタデータが速い、セットアップが単純。
- 欠点: **RAM消費がデータ量に比例**（Disk-firstに反する）。Job間で共有できない。

### C2: FUSE + CAS + 世代ツリー
- 利点: 実装が容易、意味論のプロトタイプに最適。FUSE passthroughでデータパスは改善可能。
- 欠点: **メタデータ操作ごとに2回のコンテキストスイッチ**（~5–20µs [H]）。ext4より遅くなる可能性が高く、
  「メタデータで勝つ」という中心仮説をFUSEでは検証できない。
- 用途: 意味論の正しさ、ライフサイクルの検証、プロトタイプ。

### C3: ブロックデバイス上の新規カーネルFS
- 利点: 理論上限に最も近い。page cache、mmap、ロック、inotify等をVFSから無償で得る。
- 欠点: 実装コストとリスクが最大。GH Actionsでの配布（モジュールロード）に依存。

### C4: 「ファイル内FS」型スタックFS（本命候補）
- カーネルモジュール。既存ext4等の上の**大きな追記専用コンテナファイル**にデータとメタデータログを置く。
-  immutable lowerは既存FSのinodeを直接公開（page cache共有）。
- 利点: ブロックアロケータ不要、mount可能、モジュールだけで完結（loop device不要）、
  metadataは完全に自前、データはpage cache経由。
- 欠点: スタックFSの複雑さ（dentry/inode二重管理）、lowerの制約。

### C5: 既存プリミティブの組み合わせ（CI-OS/0）
- overlayfs + EROFS + reflink/hardlink farm + Workspaceマネージャ。独自FSなし。
- 利点: 今日動く。実測でFS以外の改善余地を定量化できる。比較対照。
- 欠点: ext4のメタデータコストは残る。根本的な改善にはならない。

### C6: カーネル前段＋ユーザー空間バックエンド
- メタデータのホットパスはモジュール、GC・チェックポイント・ネットワーク取得はユーザー空間（io_uring）。
- 利点: 複雑さの分割。欠点: インターフェース設計が必要。

---

## 5. 提案する設計方向（暫定）: Generation-Aware CAS Overlay

C4を発展させ、次の3層で構成する。名称は暫定で **CI-OS FS**。

```
┌─────────────────────────────────────────────┐
│ VFS (dentry/inode/page cache/mmap/locks)     │
├─────────────────────────────────────────────┤
│ tmpdskfs カーネルモジュール                     │
│  - 名前空間インデックス（32Bエントリのハッシュ）│
│  - Workspace世代ルート（参照カウント）          │
│  - 追記ログ（per-CPU, group commit）            │
│  - デルタ索引（memtable → checkpoint）          │
├─────────────────────────────────────────────┤
│ コンテナファイル (ext4上, 追記専用セグメント)     │
│  + 共有CAS (内容アドレス, 読み取り専用)          │
│  + immutable lower inode（page cache共有）     │
└─────────────────────────────────────────────┘
```

### 5.1 名前空間
- キー = `(parent_id, name_hash)` のオープンアドレッシング。エントリは 24–32B:
  `hash(8) | name_off(4) | object_id(4) | type(1) | version(4) | flags(1) | inline_len(2)`。
- メモリ階層（`research/scratch/meta-layout.md` の知見）:
  可変ホット表は 16B で cache resident、checkpoint済み不変runは 24B packed を
  2 MiBページのアリーナに置く。24 B・8 Bアラインメントは 25% でラインを跨ぐため、
  ホット側は 32Bアラインメントも検討する。α ≤ 0.7。
- `readdir` はディレクトリごとの追記アリーナを順に返す（ソート不要、d_type付き）。
- 負のエントリ（存在しない名前）も同じ表に載せ、削除をtombstoneで表現。
- 削除済みオブジェクトは名前空間から外れ、データ領域はGCまで残る。

### 5.2 オブジェクト
- 小さなファイル（≤128B [H]）はメタデータレコードに**インライン**。
- 中サイズはエクステント（コンテナ内の連続範囲）。
- 大きなファイル・共有データはCASチャンク（内容ハッシュ）。
- immutable lowerのファイルは、lower inodeをそのまま返す（コピーしない、page cache共有）。

### 5.3 ログと世代
- すべての変更は追記レコード。in-place更新なし。
- Workspace = ルートID + ログセグメント列。snapshot = セグメント境界のマーク。
- clone = ルートの参照コピー。destroy = 参照を落とす。回収は遅延GC。
- checkpoints: 索引のシリアライズ＋以降のログ再生。mountはcheckpoint＋delta再生でO(delta)。

### 5.4 並行性
- 読み取り: RCU相当のエポック＋不変レコード。
- 書き込み: per-CPUログ（ロックなし）、索引はハッシュバケット単位のspinlock。
- ファイルデータ: VFSの`i_rwsem`を踏襲し、POSIXのread/write意味論を守る。
- **VFS自体の直列化**（`research/scratch/vfs-scaling.md`）: create/unlink/rename は
  per-directory `i_rwsem` 排他、`inode_hash_lock` と `rename_lock` はグローバル。
  FS内部をどれだけ工夫しても、per-file の VFS パスを通る限りこのコストは残る。
  これが C9（Dual-Interface）で bulk 操作を VFS の外に出す動機になる。

### 5.5 メモリ
- インデックスは1エントリ32B。100万ファイルで~32MB（負荷率0.7なら45MB）。
  ホットフィールドだけを64Bラインに詰める。
- lower inodeを共有することでpage cacheの重複を排除。
- Workspace破棄で回収可能な所有構造（memcg対応）。

### 5.6 マウントモデル
- **1 superblockに複数Workspace（サブツリー）**を置き、bind mountで隔離する。
  別マウントにするとinode/page cacheが共有されない（重要）。
  根拠: OverlayFS のマウント間で page cache が共有されず、同一コンテナ3つでメモリが3倍になった実測 `[M]`。
- コンテナにはbind mountで渡す。
- runner root の ext4 は `nobarrier,data=writeback,commit=30` で耐久性が緩い `[F]`。
  Ephemeral-first の本設計とは方向が一致するが、クラッシュ整合性の実験は自前イメージで行う。

### 5.7 検証戦略（実行環境の制約を踏まえて）
- 意味論とライフサイクル: **FUSE** プロトタイプ（速く作れる、正しさのテストベッド）。
- カーネル実装の検証: **nested VM＋自前カーネル**（x64はKVMが使える場合あり、arm64はTCG）。
  モジュールロードは headers/Secure Boot に依存するため補助経路とする `[F]`。
- 性能の絶対値はrunner依存。同一Job内の相対比較と条件記録を重視する。

---

## 6. 候補比較（1–5, 5が最良）

| 候補 | メタデータ | データ | ライフサイクル | メモリ | 互換性 | 実装リスク(5=低) | GH配布 | 総合 |
|---|---|---|---|---|---|---|---|---|
| C0 現状 | 3 | 3 | 2 | 3 | 5 | 5 | 5 | 3.7 |
| C1 tmpfs+EROFS | 5 | 4 | 4 | 1 | 4 | 4 | 4 | 3.7 |
| C2 FUSE | 1 | 3 | 5 | 4 | 3 | 3 | 4 | 3.3 |
| C3 block FS | 5 | 5 | 5 | 4 | 3 | 1 | 2 | 3.6 |
| C4 file-in-file | 4 | 4 | 5 | 4 | 4 | 3 | 3 | 3.9 |
| C5 composition | 3 | 4 | 4 | 4 | 5 | 5 | 5 | 4.3 |
| C6 hybrid | 5 | 4 | 5 | 4 | 3 | 2 | 2 | 3.6 |

暫定結論:
1. **C5を測定基盤・ベースラインとして先に作る**（今日動く、比較対照になる）。
2. **C2で意味論とライフサイクルを検証**（速く作れる、正しさのテストベッド）。
3. **C4を本命、C3を長期上限**として設計を続ける。
4. モジュールロードは 2026-12-14 の実測で両arch成功したが、headers可用性に依存する。
   失敗時は C2/C5 に縮退し、nested VMで自前カーネルを起動する。

これは「早期に一つへ固定しない」という方針に沿った段階案であり、最終決定ではない。

---

## 7. 反証条件とリスク

| 仮説 | 反証条件 | 対応 |
|---|---|---|
| H1: メタデータが支配的 | 実測でFS時間の大半がデータI/O | データパスへ重心移動 |
| H2: FUSEでは遅すぎる | FUSEのopen/statがext4の2倍以内 | C2を本命に昇格 |
| H3: モジュールがロードできる | 2026-12-14は両archで成功。headersは日により無い | nested VMを併用、モジュールを唯一の経路にしない |
| H4: 重複排除が効く | 同一Workspace内の重複は 1.01–1.14× と小さい `[M]` | 圧縮・パッキング、Workspace間共有に限定 |
| H5: page cache共有が効く | 1 Job 1 Workspaceで共有相手がいない | self-hosted/agent時のみ |
| H6: 世代参照でteardownが消える | GH-hostedではVMごと破棄され意味がない | 効果を「job内snapshot/rollback」に限定 |
| H7: 追記ログで書込みが減る | writebackが既に十分合体している | 他軸へ |
| H8: FUSE passthroughが使える | kernelは`CONFIG_FUSE_PASSTHROUGH=y`、libfuse 3.14では不可 | libfuse 3.17.1をビルド |
| H9: PMUでキャッシュミスを測れる | arm64は取得可、x64は部分的（2026-12-14実測） | ソフトウェアイベント/cachegrind/モデル |

特にH6は重要: **GH-hostedの単発Jobではteardown最適化の効果は小さい**。
世代管理の価値は「同一Job内のsnapshot/rollback」「Agent sandbox」「self-hosted」にある。

---

## 8. 段階的計画

1. **測定**（BENCHMARKS.md）: `probe` で実行環境を記録し、C0の実ワークロードを分解して
   フェーズ別時間とsyscallを取る。Q1/Q2に答える。
2. **C5**: overlay+EROFS+reflink/hardlink+Workspaceマネージャを作り、改善率を測る。
   新しいFSなしでどこまで行けるかを知る（Q15）。
3. **C2**: CAS＋世代＋最小POSIXをFUSEで実装。意味論テスト（git/npm/cargo/tar）を通し、
   メタデータ上限を測る（Q3）。
4. **Phase 3**: GH Actionsで probe を実行し、モジュール・FUSE・PMU・KVMを確定する（Q4）。
5. **C4**: カーネルモジュールまたはnested VM内の自前カーネルで最小版
   （lookup/create/read/write/rename/unlink/readdir + 世代）を実装。
6. **評価**: ext4/XFS/tmpfs/C5/C2/C4を同一ワークロードで比較する。

---

## 9. 一次原理に戻る: 各操作の不可避と不要

VFS/inode/dentry/block/page/ディレクトリを**データ構造として**前提にしない。
ただし**インターフェースとして**既存ツールが必要とする形は守る（SEMANTICS.md）。

| 操作 | 不可避 | 不要（削れる） | 本研究の形 |
|---|---|---|---|
| lookup | 名前のバイト列を読み、比較し、対象の同一性を得る | inode番号の間接参照、各要素のdentry参照カウント、毎回の権限walk | ハッシュ＋1キャッシュライン＋名前比較。親IDは正規化キー |
| create | 名前の可視化を原子的に行い、同一性と初期メタデータを作る | グローバルinode表からの確保、ブロック確保、journal、時刻更新、orphanリスト | 追記レコード＋ハッシュ挿入＋バージョン増加 |
| open | パスを解決し、fdとアクセスモードを得る | inode参照カウントのグローバル更新、dentryの再walk、権限の再計算 | fdはVFSが持つ。FSは解決済みオブジェクトを返す |
| stat | 型・モード・サイズ・バージョンを読む | 実時刻の取得、ブロック数、uid/gidの引数、inodeロック | ホットフィールドは同一ライン。バージョンは論理値 |
| read | データをユーザーへ渡す | 二重キャッシュ、ページ単位のメタデータ、共有ロック付きinode | page cache 1コピー。範囲ロック |
| write | ユーザーから受け取り、空間を確保し、いつか書き戻す | journal、書き込みごとのブロック確保、無関係なinodeロック | 追記ログ＋writeback。範囲ロック |
| unlink | 名前を外し、open中なら実体を残す | 同期回収、inode解放、journal | tombstone＋参照。回収は遅延 |
| rename | 2つの束縛を原子的に変え、型制約を守る | データ移動、fsync、グローバルrename lock | 2ハッシュ更新＋順序付け。可能ならper-directory順序 |
| readdir | 名前と型を列挙する | 各エントリのstat、ソート、走査全体の排他ロック | 追記アリーナを順に返す。d_type付き |

**抽象化の再評価**
- **inode** は「同一性」の一表現にすぎない。同一性は内容ハッシュ＋世代、またはWorkspaceローカルIDで表せる。
  hardlink と open fd の同一性のために、間接IDは依然として必要（SEMANTICS.md）。
- **dentry** は意味論ではなくキャッシュ。否定エントリを含めてキャッシュする。
- **ディレクトリ** は「子の集合」であり、特別なファイルである必然性はない。ハッシュ索引でも範囲でもよい。
- **block/page** は物理の都合。論理レイアウト（CASチャンク、エクステント）と分離する。
- **VFS** は互換境界。設計の前提ではなく、迂回可能なコストとして扱う（C9 Dual-Interface）。

**不可避の下限（1キャッシュミス ≈ 100 ns）**
- 名前1回のlookup: 1 miss＋ハッシュ。
- create/unlink/rename: 1–2 miss＋1 store。
- stat hot: 1 miss。
- read/write: memcpy＋I/O（cold時）。
これ以上の削減は「操作を消す」（共有・世代・キャッシュ）ことでしか起きない。

---

## 10. 未決定事項

- [ ] インライン閾値（16/64/128/256B）の最適点。
- [ ] チャンクサイズとハッシュ（xxh3-128 vs BLAKE3）のトレードオフ。
- [ ] 圧縮をpage cache前に行うか（メモリ効率 vs VFS統合）。
- [ ] インデックスの永続化形式（checkpointのみか、incrementalか）。
- [ ] snapshotの粒度（coarse checkpoint vs segment-level COW）。
- [ ] FUSE passthroughの可否とメタデータ上限（Phase 3で実測）。
- [ ] モジュール署名の要否（Phase 3で実測）。
- [ ] ext4上のコンテナファイルか、loop block deviceか。
- [ ] ハードリンクをCASでどう表現するか（同一object_idで表現可能）。
- [ ] st_inoの安定性とpage cache共有の両立方法。
