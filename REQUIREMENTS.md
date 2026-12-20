# REQUIREMENTS

最終更新: 2026-12-20
状態: 要件の再整理（新機能の設計・実装は行わない）

## 1. 製品の目的

CI および Coding Agent 向けに、大量のファイルを含む短命な作業環境を
少ない計算資源で高速に扱う Linux ファイルシステムを実現する。
最初の対象は GitHub Actions とする。

## 2. 必須要件

| ID | 要件 |
|---|---|
| R1 | 大量の小ファイルの高速操作 |
| R2 | ディスク主体のデータ管理 |
| R3 | DRAM 使用量の削減 |
| R4 | CPU・メモリ帯域消費の削減 |
| R5 | Workspace の高速生成・破棄 |
| R6 | 既存 CI/Agent ツールの動作 |
| R7 | 正常稼働中のデータ保全と隔離 |

## 2.1 Workspace lifecycle（中心抽象化）

Workspace を VM の launch / reset / terminate に対応する状態機械として扱う。

| 操作 | 意味 | 現行の実装 |
|---|---|---|
| Allocate | 空の Workspace を確保 | 空 backing への mount、`Ctx` とルート namespace のみ確保 |
| Restore | image から復元 | checkpoint 付き mount（chunk 参照のみ、file copy なし） |
| Clone | 共有 image から複製 | clone mount + private backing + COW |
| Clear | 論理破棄 | `put_super`。`rustfs_defer_release=1` では retired list へ O(1) で移動 |
| Release | 物理回収 | release kthread が ctx 破棄、private の unlink、image ref の detach |

- Allocate / Clear / Release はファイル数に比例する処理を可能な限り持たない。
  空 Workspace は `Ctx`（5,992 B）とルート namespace chunk だけを確保し、
  データとディスクは必要になった時点で確保する。
- Clear / Release はファイル単位の削除ではなく Workspace 単位の状態破棄を
  基本とする。
- 論理破棄（Clear）と物理回収（Release）を分けて測る。測定は
  `rustfs_release_pending` と `rustfs_release_total_ns`（module parameter）で行う。
- 世代履歴と任意時点への rollback は要求しない。
- GitHub-hosted VM の終了時に不要となる処理は省略する。

## 3. 評価指標

| ID | 指標 | 主な測定手段 |
|---|---|---|
| M1 | CI ライフサイクル全体の実行時間 | clone matrix、cache lifecycle、OSS build |
| M2 | 同一メモリ予算での完走時間・成功率 | cgroup memory limit 512 MiB–4 GiB |
| M3 | 同一ハードウェアでの Agent 同時実行数 | 同時 mount 数、1 GiB での完走 |
| M4 | CPU 時間 | `/usr/bin/time` の user+sys |
| M5 | 総 DRAM 消費 | cgroup memory.peak ＋ cgroup 外の image |
| M6 | 物理ディスク I/O | cgroup `io.stat`、`/proc/diskstats` |
| M7 | ディスク空間効率 | private backing / checkpoint サイズ |
| M8 | 実行環境への導入費用 | module build・insmod・cache 生成/転送 |

## 4. 設計原則

- 不要な処理は実装しない。
- 同じ処理を高速化する前に、その処理をなくせないか考える。
- ディスクを積極的に活用する。
- L2 キャッシュの局所性を重視する。
- 汎用 FS の機能を無条件に再現しない。
- Azure 固有の最適化を FS engine に埋め込まない。

## 5. 要求しない機能

本格的な世代管理、任意時点への rollback、分散 CAS、独自 GC の全面実装、
独自ネットワークストレージ、分散 FS、完全な POSIX 準拠、永続ストレージ
向けの高度な crash recovery。

Lazy Restore は独立した実験機能として扱い、FS 本体の完成条件には含めない。

## 6. 現行機能との対応

| 要件 | 現行の機構 | 状態 | 根拠 |
|---|---|---|---|
| R1 | pool/chunk namespace、名前 arena、buddy ディレクトリ表、extent map、VFS ブリッジ | **達成** | 1M files の image を mount・clone で利用。10k files の workspace 生成は 43 ms。engine の 1M create/remove も測定済み |
| R2 | base/private backing file、file page cache、direct data path | **達成** | データは backing file 上。private は mount ごと |
| R3 | 48 B node、密な inode 番号、共有 checkpoint image、`Ctx` 5,992 B、chunk 単位 COW | **一部** | metadata 主体では ext4/OverlayFS より低い（512 MiB, W=16 で 222 vs 285/524 MiB）。build 主体では OverlayFS より高い（W=4 で 3.5 vs 2.3 GiB）。1M image 164 MiB は cgroup 外 |
| R4 | per-ctx lock、4 KiB data path、SIMD なし | **一部** | lock 待ちは 8.86 s → 0.19 s（OSS W=4）。CPU 時間・メモリ帯域の専用測定は未実施 |
| R5 | Workspace lifecycle（Allocate/Restore/Clone/Clear/Release）、private backing、Clear と Release の分離 | **達成（機構）／測定は一部** | mount 3 ms、Clear 2 ms（in-kernel 3 µs）、Release 合計 100 µs。100 回・10,000 回反復で alloc p50 1.9–2.0 ms（p99 2.3 ms）/ clear p50 2.0–2.1 ms（p99 2.5 ms）、約 250 workspace/s、mount 失敗 0、max_pending 0。Release を 50 ms 遅らせて 200 回 mount すると 127 回失敗し pending は 64（ctx 上限）で止まり、その後回収された。64 workspace を 1 GiB で完走。0/10k/100k/1M の sweep は未完 |
| R6 | VFS: read/write、mmap、truncate、rename、unlink、hardlink、symlink、mode、readdir | **一部** | ripgrep の `cargo build` が RustFS 上で完走。git/pnpm/go を含む実 CI ツール列の通し確認は未完了 |
| R7 | mount ごとの namespace/data、base の read-only、COW 失敗時の旧データ保持、per-ctx lock | **達成** | 64 同時 mount で隔離・hash 不変・部分上書き・COW 失敗を確認 |

## 7. 評価指標の現状

| 指標 | 状態 | 備考 |
|---|---|---|
| M1 | 一部 | 合成 tree と Cargo build は測定。複数 workload の同一条件比較は未完 |
| M2 | 達成 | 512 MiB–4 GiB。512 MiB で W=32、1 GiB で W=64 |
| M3 | 達成 | 64 mount（ctx 上限）。1 GiB で 64 workspace |
| M4 | 一部 | OSS build の user/sys は記録。FS 間の分離比較は未整理 |
| M5 | 一部 | cgroup peak と image を別掲。合算した総 DRAM の比較表は未作成 |
| M6 | 一部 | cgroup io.stat を clone matrix で記録 |
| M7 | 達成 | COW 増幅 1.00×、private backing は変更バイトと同量 |
| M8 | 一部 | module build 約 8–10 s、insmod 4–11 ms、image 1.6 MB (10k)〜164 MiB (1M) |

## 8. 不要・実験として切り離す機構

以下は製品の必須要件に含まれない。コードを消すかは別途判断するが、
完成条件の評価には含めない。

| 対象 | 分類 | 理由 |
|---|---|---|
| `lazyfs`、`cache_access.py`、`cache_overlap.py`、`range_server.js`、`lazy_restore.sh`、cache-access / lazy-restore workflow | Lazy Restore 実験 | 要件で「独立した実験機能、FS 本体の完成条件に含めない」と明記 |
| `build_dir=`（directory 直読 ingest） | 実験・既定で無効 | 断続的な D state hang。tar-ingest を既定にする |
| LRU data path（`rustfs_mem_blocks`、`BlockStore`、lru4/lru16） | 比較用 | direct path で R2 は満たす。LRU は代替案の測定用 |
| `kfs_trace`、STOP_AFTER/SECTIONS、DROP_CACHES、複数 build mode の同時実行 | デバッグ用 | 製品機能ではない |
| `fusefs`、`extent_bench`、`meta_layout`、`cargo-trace`、`feasibility`、`scaling` などの旧 experiment | 製品外 | 過去の探索。要件対応に寄与しない |
| clone matrix / cache lifecycle の詳細な測定行列 | 評価用 | M1–M8 の測定インフラ。製品コードではない |

## 9. 実用化までに必須の残作業

要件に紐づくものだけを残す。

1. **R3 / M5**: 共有 image（cgroup 外）を含めた総 DRAM の比較表を作る。
   build 主体で OverlayFS よりメモリを使う原因（private backing の page
   cache）を定量化し、必要なら削減する。
2. **R4 / M4**: CPU 時間とメモリ帯域を測定する。測定なしに最適化しない。
3. **R6**: git、cargo build/test、pnpm install、go build を RustFS 上で通す。
   失敗する操作を列挙し、POSIX 完全準拠ではない範囲を明記する。
4. **R7 / R5**: 同時 mount・unmount、I/O エラー、COW 失敗、ctx 上限の
   回帰試験を継続する。Workspace lifecycle は 0 / 10k / 100k / 1M files で
   Allocate・Clear・Release・物理回収・反復時の資源増加・次 Workspace が
   使えるまでの時間を測り、遅延回収を繰り返した際の参照寿命とデータ漏洩も
   確認する。
5. **R1**: 1M files を VFS 経由で操作する試験（ingest だけでなく）。
6. **M8**: 対応カーネル範囲、module の build/install 手順、cache 生成・
   転送・mount の費用を文書化する。ルートの `action.yml` と
   `GITHUB_ACTIONS.md` で導入手順・fallback・制約を公開済み。
7. **整理**: §8 の実験コードを本体から分離する（削除または experiment
   ディレクトリへ）。

Lazy Restore の残作業（SAS 再解決、pnpm/Go、配置、四方式比較）は
R1–R7 の必須要件ではないため、この一覧から外す。

## 10. 作業の記録ルール

以降のすべての変更は、どの要件（R1–R7）または評価指標（M1–M8）に
対応するかを commit message と説明に明記する。要件に対応しない作業は
行わない。

## 11. Phase 1 完了条件と現状（GitHub-hosted Linux x86_64）

| 条件 | 状態 | 根拠・残り |
|---|---|---|
| 別リポジトリから Action を導入可能 | **達成** | `yoshi-taka/ci-os-action-test` から `uses: yoshi-taka/ci-os@instant-clone-kernel` で mount・利用・fallback が成功 |
| 非対応環境で既存データを壊さず fallback | **達成** | 非空 mount point と非空 backing の self-test。backing は SHA-256 一致、既存ファイルは無傷。backing 再利用は `reuse-backing: true` か明示 checkpoint のみ |
| 導入時間が性能上の利点を打ち消さない | **一部** | module build 8–10 s。prebuilt module 経路（SHA-256 pin、vermagic、module 名の検証）を実装。1 秒未満の目標は実測で判断中 |
| 少なくとも対象 workload で全体時間の優位を再現 | **未達** | workspace 生成・破棄では優位（10k W=16: 43 ms vs ext4 7.4 s）。build 主体の OSS workflow では同等で、導入費用を含めると劣る |
| Workspace の隔離と資源回収の正当性 | **一部** | 64 mount 隔離、COW 失敗、Clear/Release 分離、10,000 回反復（p50 1.9 ms、pending 0、上限 64）は確認。0/10k/100k/1M の sweep、open file/mmap/writeback の参照寿命は未実施 |

Phase 1 は未完了。次のセッションでもこの表の方針を維持する。
