# Benchmarks: 評価方法と実測結果

**状態**: 手法とハーネスは実装済み。CI runner上での実測は**未実行**（リポジトリ未作成）。
数値を捏造しないため、結果欄は空のままにする。

## 1. 評価原則

- 1回の測定で結論を出さない。最低3回、中央値と分散を報告する。
- Cold cache と warm cache を明示的に分ける。
- 条件（runner image、kernel、cloud、CPU、disk、mount options、メモリ予算）を常に併記する。
- ベンダー主張 `[V]` と自前測定 `[M]` を混ぜない。
- マイクロベンチマークと実ワークロードの両方で評価する。片方で結論を出さない。

## 2. 比較対象

| ラベル | 構成 |
|---|---|
| ext4 | ベースライン（runner root/workspace） |
| XFS | 代替汎用FS（loop image） |
| tmpfs | メモリ上限の基準（RAM-heavy） |
| overlay+EROFS | 不変lower＋書き込みupperの構成（C5の一部） |
| FUSE prototype | 意味論とライフサイクルの検証（C2） |
| CI-OS FS | 本研究のカーネル実装（C4） |

## 3. 指標

- End-to-end CI execution time（代表的なJob）
- Throughput（MB/s, files/s）
- p50 / p95 / p99 latency（per operation）
- CPU cycles / instructions per operation（PMUが使える範囲）
- L1 / L2 / LLC cache misses、TLB misses（取得できる場合のみ）
- DRAM consumption（peak RSS、page cache、memcg）
- Disk I/O amplification、space amplification
- Workspace initialization / destruction time
- Concurrent job throughput
- syscall数（strace -c）

## 4. 条件マトリクス

- メモリ予算: 2 / 4 / 8 / 16 GB（cgroupで制限）
- ファイル数: 1 K / 10 K / 100 K / 1 M
- ファイルサイズ: 小（≤4 KB）/ 混在（heavy tail）/ 大（≥1 MB）
- 並行度: 1 / 4 / 8 / 32 / 100
- アーキテクチャ: x86-64 / arm64
- Cold / warm page cache
- ディレクトリ形状: flat / tree（fanout 256）

## 5. マイクロベンチマーク: `experiments/bench/meta_bench.c`

測る操作: create（write込み）、stat、open/close、read 4K/close、readdir（ディレクトリ全体）、
rename、unlink。

- 各操作を `clock_gettime(CLOCK_MONOTONIC)` で個別計測。
- 256バケットの対数ヒストグラムで p50/p95/p99/p99.9 を算出（メモリ一定）。
- マルチスレッドはスレッドごとに独立ディレクトリ（`--shared` で同一ディレクトリも可）。
- 出力はCSV。条件は先頭行に記録。

限界: `clock_gettime` のオーバーヘッド（~20 ns）を含む。ヒストグラムは近似。
ページキャッシュのウォームアップは明示的に行わない（cold相当から開始）。

```sh
cc -O2 -pthread -o meta_bench experiments/bench/meta_bench.c
./meta_bench -n 50000 -t 4 -d /tmp/mb --layout tree
```

## 6. 実ワークロード: `experiments/bench/workloads.sh`

| Workload | 内容 |
|---|---|
| git | 合成repo（10 K files, heavy-tail size）→ clone / status / checkout / worktree add/remove |
| npm | 固定 `package.json` の install（cold / warm） |
| pnpm | store cold / warm（hardlinkの効果） |
| cargo | fetch / build / touch rebuild / clean / cold build |
| tar | tar作成 / zstd / 展開 |
| agent | rg --files / rg -l / 読み取り / 200ファイルのedit（temp+rename） |
| clone | full copy / hardlink / reflink / 削除時間 |
| churn | 10回のWorkspace作成・破棄 |

各ステップは `/usr/bin/time -v` で wall time、max RSS、FS入出力ブロックを記録し、
`summary.csv` に追記する。ワークロード後のツリーは `analyze.py` で
サイズヒストグラム・内容重複率・inode重複率を記録する。

## 7. ワークスペース形状解析: `experiments/bench/analyze.py`

- 論理バイト、内容ユニークバイト（blake2b-128）、inodeユニークバイト（hardlink考慮）
- 重複率 = 論理 / ユニーク
- log2サイズヒストグラム、拡張子別バイト
- ハッシュ対象は既定2 GBまで（超過分は明示）

## 8. 統計と再現性

- 各条件3–5回。中央値と IQR を報告。
- runner は `ubuntu-24.04` に固定し、`workloads.yml` で `uname -r`、DMI vendor、
  `lsblk`、`df`、mount options を artifact に保存する。
- 外れ値は消さず、理由（noisy neighbor等）とともに報告する。
- 数値は `[M]`（本プロジェクトの実測）としてのみ主張する。

## 9. PMU の制約

`FEASIBILITY.md` の通り、arm64 はハードウェアイベント不可、x64 も一部のみ。
cycle/instruction/cache-miss が取れない場合は以下で代替する:

- `/usr/bin/time -v`、`strace -c`、ソフトウェアイベント（task-clock, page-faults）
- `valgrind --tool=cachegrind`（決定的・低速、モデル上の数値）
- 構造からの命令数・キャッシュミス**モデル**（実測とは明記して分ける）

## 10. 実測結果

### 10.1 Metadata microbenchmark（2026-12-14, ubuntu-24.04, AWS x64, ext4 `[M]`）

環境: 4 vCPU Xeon 6975P-C、15 GiB RAM、kernel `7.0.0-1018-aws`、root ext4
(`nobarrier,data=writeback,commit=30`)。50,000 files/thread、4 KB、tree layout（fanout 256）。

| 操作 | 1 thread p50 / mean | 4 threads p50 / mean | 8 threads p50 / mean |
|---|---:|---:|---:|
| create + 4K write + close | 12.3 µs / 25.7 µs | 12.3 µs / 100.3 µs | 12.3 µs / 180.3 µs |
| stat | 0.77 / 1.86 µs | 1.5 / 2.27 µs | 0.77 / 2.16 µs |
| open + close | 1.5 / 2.8 µs | 1.5 / 3.8 µs | 1.5 / 3.0 µs |
| open + 4K read + close | 3.1 / 4.7 µs | 3.1 / 18.4 µs | 3.1 / 46.1 µs |
| rename | 12.3 / 28.2 µs | 24.6 / 41.0 µs | 24.6 / 135.2 µs |
| unlink | 6.1 / 13.1 µs | 6.1 / 25.5 µs | 98.3 / 286.1 µs |
| readdir（256 entries/dir） | 61.3 µs/dir mean | 73.4 µs/dir | 462 µs/dir |

p99（8 threads）: create 1.57 ms、rename 197 µs、unlink 393 µs。
max は create 164 ms、unlink 409 ms。

**観察**
- `stat`/`open` は 1 µs 前後でスケールするが、**create/rename/unlink/read の平均は並列度で悪化**する。
  4 threadsで create の平均は 1 thread の約4倍、8 threadsで約7倍。p50 はほぼ変わらないのに
  平均が悪化する = **裾（journal・inode確保・directory lock）が支配**している。
- これは「メタデータ操作はグローバルな直列化点を持つ」という本研究の中心仮説を支持する。
- 8 threads は 4 vCPU の過剰購読を含むため、4 threads の比較を主とする。

**限界**: ヒストグラムは対数バケットで近似。`clock_gettime` の ~20 ns を含む。
1回の実行であり、runner のノイズを含む。

### 10.2 実ワークロード（第2回、`[M]`）

ubuntu-24.04 / AWS x64 / 4 vCPU。依存を増やした npm/pnpm、`--ignore-scripts` 適用。
（第1回の小規模版は `results/workloads/` に残る。）

| Workload | Elapsed | Max RSS | FS write blocks |
|---|---:|---:|---:|
| git-clone（19 K files / 142 MB） | 0.99 s | 7 MB | 308 K |
| git-status | 0.19 s | 7 MB | 1.7 K |
| git-checkout（全ファイル再書き込み） | 0.79 s | 7 MB | 308 K |
| git-worktree add / remove | 0.62 / 0.19 s | 7 / 4 MB | 308 K / 0 |
| npm install（3,490 files / 90 MB） | 9.60 s | 414 MB | 478 K |
| npm install warm | 1.77 s | 243 MB | 177 K |
| pnpm cold（3,463 files / 77 MB） | 2.97 s | 486 MB | 573 K |
| pnpm warm（hardlink store） | 0.24 s | 122 MB | 1 K |
| cargo fetch / build / touch / clean / cold | 0.63 / 6.48 / 0.09 / 0.03 / 6.14 s | 312 MB peak | 399 K |
| tar create / zstd / extract | 0.09 / 0.21 / 0.18 s | 51 MB peak | 162–175 K |
| agent list / grep / read / edit | 0.01 / 0.09 / 0.12 / 0.04 s | 10 MB peak | 6.5 K |
| clone full / hardlink | 0.20 / 0.08 s | 2.5 MB | 175 K / 0 |
| remove full / hardlink farm | 0.09 / 0.04 s | 2 MB | 0 / 0 |
| churn（10× create+destroy 142 MB tree） | 11.41 s | 3.5 MB | 3.8 M |

**観察**
- pnpm は warm store で 0.24 s（cold の約12分の1）。hardlink store の効果が明確 `[M]`。
- hardlink clone は full copy の約2.5倍速く、削除も約2倍。reflink は ext4 のため `EOPNOTSUPP`。
- meta_bench の並列劣化は第2回でも再現（4 threads の create 平均は 1 thread の約4.1倍）。
- **同一Workspace内の内容重複は小さい**: npm 1.14×、pnpm 1.01×、cargo target 1.03×。
  重複排除の主な機会は「同じ依存を複数Workspace／キャッシュに持つ」間の共有であり、
  1回の install の中ではない。この結果は H4 を弱める（DESIGN.md §7 参照）。

**限界**: 各1回。runner のノイズ、ネットワーク時間（npm/cargo fetch）を含む。
git の合成repoは内容が一意になるよう生成しているため重複率1.00は意味がない。

### 10.3 考察

- セットアップ系の律速は「書き込んだバイト数」である（FS write blocks と elapsed の対応）。
- メタデータの並列スケールは、時間ではなく**裾**で壊れる。設計では p99 を指標に含める。
- 次回: libaio でのディスク再測定、npm/pnpm の拡充、3回反復の中央値。

## 11. 結果の解釈ルール

- 差が IQR より小さいものは「差なし」と判定する。
- ext4 との比較だけでなく、tmpfs（メモリ上限）と FUSE（実装経路）も示す。
- end-to-end の改善と、マイクロベンチの改善が食い違う場合は end-to-end を優先する。
- 性能が改善しても意味論テスト（git/npm/cargo/tar）が通らなければ不採用。
