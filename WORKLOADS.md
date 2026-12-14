# Workloads: CI / Coding Agent ワークロード分析

調査日: 2026-12-14。詳細な一次ノートと全数値は `research/scratch/workloads.md`。
本ドキュメントは設計に効く形に要約したもの。

## 証拠ラベル

| ラベル | 意味 |
|---|---|
| `[M]` | 第三者が方法を明示して測定 |
| `[V]` | ベンダーによるベンチマーク（関心の偏りに注意） |
| `[C]` | ベンダーの主張（再現可能な生データなし） |
| `[D]` | 測定値からの派生計算 |
| `[H]` | 仮説・推定 |
| `[G]` | 公開データが見つからない |

## 1. 実行環境（GitHub-hosted, 2026-12）

| 項目 | public repo | private repo |
|---|---|---|
| Linux CPU | 4 vCPU (x64/arm64) | 2 vCPU |
| RAM | 16 GB | 8 GB |
| Storage | 14 GB SSD | 14 GB SSD |
| 1 Job | 1 VM（原則） | 同左 |

`[M]` GitHub Docs (https://docs.github.com/en/actions/reference/runners/github-hosted-runners)

ディスク性能の公開測定 `[V]` (Depot, ubuntu-22.04, fio):

| Metric | Value |
|---|---:|
| Sequential read/write 1 MiB | ~209 MB/s |
| 4 KiB read/write IOPS | ~51 K / 57 K |
| 4 KiB **random** read IOPS | ~9,370 |
| 4 KiB **random** write IOPS | ~3,290 |

https://depot.dev/blog/uncovering-disk-io-bottlenecks-github-actions-ci

**含意**: 14 GB は小さい。シーケンシャル 209 MB/s は NVMe としては低速で、
ランダム 4K は 1桁台の MB/s しか出ない。**小ファイルのランダムI/Oとメタデータが最大の敵**であり、
圧縮・重複排除・パッキングの価値が高い。DRAM 16 GB に対してディスク 14 GB という比率も、
「データをディスクに、メモリをキャッシュに」という設計方針を裏付ける。

## 2. Git

### リポジトリ形状
- Linux kernel checkout: 62.3 K files / 747 MiB (2018) `[M]`、95,299 files / 2.0 GB (2026) `[V]`。
- Chromium: 493,140 tracked files `[V]`。Windows: 3.5 M files / 270 GB `[M]`。
- 平均 12–21 KiB/file。最大 blob 13.5 MiB（平均の約400倍）→ **裾の重い分布**。

### checkout/status
- Microsoft 2017, 3.5M files `[M]`: vanilla checkout 最大3時間、`git status` ~10分。
  GVFS では checkout 30 s、status 4–5 s。
- Chromium `[V]`: `git status` 5.93 s、sparse 2% で 0.386 s。
- **`git status` は tracked file ごとに1 stat**。fsmonitor で大幅短縮。

### syscall mix（古いgit/NFSの病的トレース）`[M]`
- metadata (open/close/access/getdents/lstat/fstat) 952,805 対 data (pread/read/write) 216,153
  = **メタデータ:データ ≈ 4.4:1**（syscall数）。
- 通常のツリーウォーク: 1 open/close + 2 read/file が最小形 `[M]`。

### worktree（並列Workspace）
Zit benchmark `[V]` (30,000 files, 10 workspaces, GitHub 2-core runner):

| Strategy | Create | Destroy | Disk |
|---|---:|---:|---:|
| `git worktree` | 10.4 s | 5.5 s | 1,265.6 MB |
| CoW clone (ext4, reflinkなし) | 10.5 s | 4.9 s | — |
| CoW clone (対応FS) | 394 ms | 1,113 ms | 10 MB |

**重要な非対称性**: 作成はファイル数に比例するが clone でO(1)化できる。**削除は `rm -rf` がツリーを歩くため O(files) のまま**。
自前FSが領域を所有していれば世代破棄でO(1)にできる（本研究の主張点）。
Zitは100並列で `git worktree` の競合が82回発生したと報告 `[V]`。

## 3. パッケージマネージャー

Stack Sentinel 2026-12-05 `[M]`（1,628 packages、8 CPU、tmpfs、lifecycle scripts off）:

| Tool | CI install | Files written | Project+cache | Peak RSS |
|---|---:|---:|---:|---:|
| npm | 29.3 s | 83,831 | 1,447 MB | 1,532 MB |
| pnpm | 2.91 s | 77,812 | 1,616 MB | 2,115 MB |
| Yarn PnP | 7.54 s | **392** | 1,163 MB | 4,594 MB |
| Bun | **881 ms** | 85,922 | **1,125 MB** | **640 MB** |

https://thestacksentinel.com/lab/npm-vs-pnpm-vs-yarn-vs-bun

- **約1 GBの依存グラフ = 77–86 K files**。平均 13–23 KiB。ツールが違っても形状は同じ。
- pnpm は content-addressable store から **hardlink**（Linux）で `node_modules` を作る。
  overlayfs 上では hardlink が copy-up を誘発し、36.7 K files / 366 MB を書いた `[V]`
  (https://pnpm.io/settings/node-modules)。**hardlink の意味論と copy-up は設計上の罠**。
- npm install の実測例 `[V]`: 21,756 files / 494 MB。5 worktrees で 2.59 GB。

## 4. コンパイル・リンク

- mold による Chrome リンク `[M]` (https://github.com/rui314/mold/blob/b018baec8a602cfc5b5d2c9bbe3898d33106fd94/docs/design.md):
  30,723 object files、入力 **3.43 GB**、出力 **2 GiB**、リロケーション 62 M。
  入力と出力はともに `mmap`。`_exit` のmap解除に数百ms、既存ファイル上書きで約300ms節約。
- Cargo `target/`: dev 462 MiB → incremental+debuginfo 1,316 MiB `[M]`。
- **含意**: mmap（shared write含む）、大きな出力、多数の小さな入力が必須。

## 5. テスト・CI Job

CI Bench v0 (2026-10) `[V]`: 11 OSSプロジェクトの中央値で **23 s〜1,167 s**。
median は数分。フェーズ内訳は非公開 `[G]`。
Coding agent traces では test 実行は秒〜数十秒、grep/ls は ms `[M]`。

## 6. アーカイブ展開

- zstd 1.5.7 level 1: 圧縮 510 MB/s、展開 **1,550 MB/s** `[M]`。
- 実際の CI cache restore（Depot）`[V]`: 328 MB圧縮 → **約1.6 GB展開**（4.9倍）、
  restore全体 12 s のうち untar が約9 s。**シーケンシャル読み → ランダム小ファイル書き** が典型形。
- tar+zstd 展開は zip 展開より約2.6倍速い（65 MBのツリー）`[M]`。

## 7. CIキャッシュ

- GitHub Actions: 未使用7日で削除、既定 10 GB、LRU `[M]`。
- 1 GB restore: GitHub-hosted で **14.1 s（73 MB/s）**、100 MB で 1.96 s `[V]`。
- 4 GB restore: 33 s（GitHub 4-core）`[V]`。
- **含意**: ネットワーク＋展開＋ツリー書き込み。ツリー書き込みを消せれば（名前空間操作にできれば）大きな短縮。

## 8. Coding Agent

SyFI TraceLab `[M]` (https://tracelab.cs.washington.edu/): 743,819 tool calls。

| Category | Share |
|---|---:|
| Execute command | **73.4%** |
| File write/edit | 10.4% |
| File read/search | 9.3% |

- latency は極端な裾: 1分超の呼び出しは 3.4% だが、レイテンシの **83.6%** を占める。
- 支配的なファイル操作は **短命プロセスによる readdir/open/read/close**。
- Chromium の検索 `[V]`: ripgrep 1クエリ 2.3–8.8 s、索引構築 130 s・6.46 GiB・RSS 5.75 GiB。

## 9. メモリ

| Workload | Footprint |
|---|---|
| Public runner RAM | 16 GB |
| npm/pnpm/Yarn/Bun peak RSS | 1.5 / 2.1 / 4.6 / 0.64 GB |
| Chrome link | 3.43 GB 入力 + 2 GiB 出力 |
| Cargo target | 0.4–1.3 GB |
| Chromium search index | 6.46 GiB disk + 5.75 GiB RSS |

さらに **OverlayFS のマウント間で page cache は共有されない** `[M]`（同一nginxコンテナ3つでメモリ3倍）。
これは「同一 superblock/inode で共有する」設計の根拠になる。

## 10. 設計への含意（要件の更新）

| ID | 要件 | 根拠 |
|---|---|---|
| R1 | メタデータ操作が支配的 | 4.4:1 syscall比、pnpmのhardlink、git status |
| R2 | 小ファイル多数・重複大 | 77–86 K files/GB、平均 13–23 KiB |
| R3 | Workspace作成はcloneでO(1)化できるが削除が残る | worktree benchmark |
| R4 | 読み取り中心だがセットアップは書き込みバースト | cache restore 1:4.9 |
| R5 | 並列性は 1〜100 Workspace | agent/CI |
| R6 | クラッシュ整合性は不要 | Ephemeral |
| R7 | page cacheの重複を避ける | overlay非共有の実測 |
| R8 | POSIX部分集合（mmap, hardlink, d_type, inode安定性） | ツール依存 |
| R9 | GH-hostedは Job間でメモリ共有不可 | 1 Job 1 VM |
| R10 | ディスクは小さく遅い（ランダム4K） | 14 GB / 209 MB/s / 9.4K IOPS |
| R11 | 削除のO(files)を消すにはFSが空間を所有する必要 | worktree teardown |
| R12 | キャッシュ復元は「展開して書き込む」が主コスト | Depot |

## 11. ギャップ（次の計測）

- [G] 実CI Job全体（checkout→install→build→test→cache）のsyscallトレース。
- [G] checkout/node_modules/build dirの完全なサイズヒストグラム。
- [G] テストランナー・コンパイラのsyscallプロファイル。
- [G] cache hit率・working set分布。
- [G] arm64 runnerのディスク性能。
- [G] Workspace benchmarkの独立測定（多くはベンダー測定）。
- 本リポジトリの `experiments/bench/` で上記の一部を採取する（BENCHMARKS.md）。
