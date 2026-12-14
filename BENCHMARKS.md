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

（未実行。workflow実行後にここへ追記する。）

| Date | Runner | FS | Workload | Metric | Value | Label |
|---|---|---|---|---|---|---|
| — | — | — | — | — | — | — |

## 11. 結果の解釈ルール

- 差が IQR より小さいものは「差なし」と判定する。
- ext4 との比較だけでなく、tmpfs（メモリ上限）と FUSE（実装経路）も示す。
- end-to-end の改善と、マイクロベンチの改善が食い違う場合は end-to-end を優先する。
- 性能が改善しても意味論テスト（git/npm/cargo/tar）が通らなければ不採用。
