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

### 10.4 Create-scaling decomposition（2026-12-14 第1回 `[M]`）

条件: `meta_bench -n 10000 -t {1,4} --layout tree`、private directories（各threadが別ディレクトリ）。
単位 µs（平均）。x64=AWS Xeon 6975P-C、arm64=Azure。

| FS | x64 create 1t/4t | x64 unlink 1t/4t | arm64 create 1t/4t | arm64 unlink 1t/4t |
|---|---:|---:|---:|---:|
| ext4 ordered | 6.46 / 13.64 | 4.18 / 9.56 | 9.41 / 17.43 | 6.99 / 10.63 |
| ext4 no-journal | 6.29 / 13.07 | 3.44 / 6.88 | 9.43 / 18.11 | 6.09 / 7.63 |
| ext4 data=journal | 8.97 / 37.26 | 5.30 / 13.11 | 13.87 / 133.23 | 9.05 / 13.91 |
| ext4 writeback | 6.56 / 13.70 | 4.19 / 9.62 | 9.73 / 16.92 | 7.20 / 11.08 |
| tmpfs | 2.93 / 5.38 | 1.68 / 3.28 | 5.10 / 6.25 | 3.38 / 4.33 |
| ramfs | 2.53 / 4.62 | 1.42 / 2.53 | 4.15 / 5.34 | 2.57 / 3.34 |

Cross test（40 K files 合計の wall time, ms。1 mount 4t / 同一 mount 2×2t / 別 mount 2×2t）:

| FS | x64 | arm64 |
|---|---|---|
| ext4 | 436 / 397 / 398 | 480 / 417 / 408 |
| tmpfs | 199 / 191 / 193 | 238 / 223 / 223 |

**観察**
- tmpfs/ramfs は ext4 より 2–3倍速い。ディスクではなく **VFS＋汎用inode/dentry** のコストが大きい。
- journal を外しても create はほぼ変わらない（6.46→6.29）。`data=journal` は 2–7倍遅い。
  **jbd2 のメタデータcommitは create の主因ではない**。
- 別 mount ≈ 同一 mount。**ext4 の superblock 全体の直列化は主因ではない**。
  2プロセス×2t は 1プロセス4t よりやや速い → プロセス内/VFS/CPUの競合。
- この規模（40 MB）はpage cacheに収まる。ディスクI/Oは主因ではない。
- **shared-directory の第1回結果はハーネスのバグで無効**。修正版を再実行中。

**shared vs private（ハーネス修正後、4 threads、平均 µs）**

| FS | create priv/shared | rename priv/shared | readdir priv/shared |
|---|---:|---:|---:|
| ext4 x64 | 13.8 / 14.6 | 8.4 / 16.5 | 13.0 / 38.1 |
| tmpfs x64 | 5.5 / 5.6 | 3.3 / 3.7 | 15.8 / 50.5 |
| ramfs x64 | 4.6 / 4.6 | 2.5 / 3.1 | 14.3 / 54.2 |
| ext4 arm64 | 17.1 / 14.6 | 7.5 / 13.1 | 11.9 / 42.0 |
| tmpfs arm64 | 6.4 / 6.8 | 3.9 / 5.1 | 14.0 / 51.1 |
| ramfs arm64 | 5.4 / 5.6 | 3.1 / 3.3 | 15.1 / 50.5 |

同一ディレクトリ共有の影響は**操作依存**: create はほぼ不変、rename は約2倍、
readdir は 3–4倍遅い。readdir は directory inode lock を共有するため。
（shared は256ディレクトリ、private は1024ディレクトリという違いも含む。）

### 10.5 Metadata layout comparison（2026-12-14 `[M]`）

N=1 M entries、Q=4 M lookups、load ~0.5。`cache-misses` はプロセス全体（arm64のみ取得可）。

| variant | bytes/entry | x64 ns | arm64 ns | arm64 cache-misses (M) |
|---|---:|---:|---:|---:|
| packed8 | 16 | 14.8 | 15.2 | 10.4 |
| soa | 24 | 16.5 | 17.1 | 15.9 |
| hotcold | 32 | 17.6 | 17.7 | 13.1 |
| packed16 | 32 | 17.2 | 18.8 | 11.5 |
| dirlocal | 32 | 19.7 | 21.6 | 11.3 |
| aos32 | 64 | 20.3 | 20.3 | 16.2 |
| swiss | 26 | 21.4 | 31.3 | 20.3 |
| aos64 | 128 | 31.0 | 32.2 | 23.7 |

**観察**
- エントリサイズは効く: 64 B AoS は 16 B packed の約2倍遅い。
- SoA と directory-local は競合するが、L2サイズのshardが決定的に勝つわけではない。
- SIMD group probe は**スカラー実装では**勝てない。真の SIMD（SSE/NEON）が必要。
- cache-miss 数とレイテンシの相関は弱い（SoAはmissが多いが速い）。miss数＝時間とみなさない。

### 10.6 考察

- セットアップ系の律速は「書き込んだバイト数」である（FS write blocks と elapsed の対応）。
- メタデータの並列スケールは、時間ではなく**裾**で壊れる。設計では p99 を指標に含める。
- 次回: libaio でのディスク再測定、npm/pnpm の拡充、3回反復の中央値。

### 10.7 Rust ceiling matrix（2026-12-15 `[M]`）

Rust実装（`experiments/rust-fs`）。t1、平均 µs。direct engine はユーザー空間でVFS/FUSEを通さない。
ext4/tmpfs/ramfs は同じ操作列をOSのファイルAPIで実行。FUSEはマウント修正後に別途。

| 経路 | create | stat | read | rename | unlink |
|---|---:|---:|---:|---:|---:|
| **x86_64 (AWS)** | | | | | |
| direct engine | 0.081 | 0.039 | 0.106 | 0.137 | 0.105 |
| ramfs | 4.15 | 1.57 | 2.68 | 3.81 | 1.98 |
| tmpfs | 4.75 | 1.60 | 3.03 | 4.67 | 2.30 |
| ext4 | 10.37 | 1.83 | 4.25 | 9.20 | 5.69 |
| FUSE Null FS（Level 0） | — | 15.18 | — | — | — |
| FUSE MemFs（Level 1/2） | 51.24 | 31.24 | 36.99 | 34.49 | 32.69 |
| **arm64 (Azure)** | | | | | |
| direct engine | 0.106 | 0.049 | 0.141 | 0.205 | 0.156 |
| ramfs | 2.15 | 0.81 | 1.62 | 1.82 | 0.90 |
| tmpfs | 2.50 | 0.85 | 1.85 | 2.31 | 1.09 |
| ext4 | 4.81 | 1.14 | 2.30 | 4.33 | 2.64 |
| FUSE Null FS（Level 0） | — | 12.26 | — | — | — |
| FUSE MemFs（Level 1/2） | 41.43 | 25.48 | 29.93 | 27.62 | 26.94 |

Level 0 の open+read は x64 55.3 µs / arm64 45.1 µs。
FUSEの4スレッドは x64 create 70.4 µs / arm64 46.2 µs（daemonは単一スレッド＋engineのMutex）。

**性能天井の順序（stat, x64）**: engine 0.04 µs < ramfs 1.6 < tmpfs 1.6 < ext4 1.8
< FUSE Null 15.2 < FUSE MemFs 31.2。

**観察**
- engine はカーネル経路より **24–128倍**速い。差はsyscall＋VFS＋dentry/inode＋（ext4では）disk。
- カーネル内メモリFS（tmpfs/ramfs）は**既存実装の基準値**であり、理論上限ではない:
  create 2–5 µs、stat 0.8–1.6 µs。 ext4 はその約2倍。
- **このFUSE実装（fuser 0.14、単一daemonスレッド、単一Mutex engine）**ではNull FSでも
  stat 12–15 µsでext4の8–13倍遅い。すべてのFUSE実装に関する一般結論ではない。
  FUSEはこの実装ではメタデータ本経路に向かない、が正確な範囲。
- engine の4スレッドは単一Mutexのため崩壊: create 平均 0.83 µs（1tの10倍）、p99 12.2 µs。
  「データ構造が速い」だけでは足りず、並行設計が支配的。
- **含意**: 既存実装の範囲では ext4→tmpfs が約2倍。これは理論上限ではなく、
  Bulk API・Snapshot・共有等で桁の改善が可能かは**未証明**である。操作の削除は
  引き続き検証すべき仮説であり、確定した結論ではない。
- 初回のFUSE結果はマウント失敗のままext4上を測っていたため**無効**（マウント検証を追加済み）。

### 10.8 CI時間に占めるFS/カーネル時間とAmdahl評価（2026-12-15 `[M]`/`[D]`）

`/usr/bin/time -v` の user/sys/elapsed（ubuntu-24.04, AWS x64, 4 vCPU、各1回）。

| Workload | elapsed | user | sys | CPU% | sys/elapsed |
|---|---:|---:|---:|---:|---:|
| git-clone | 0.99 s | 0.19 | 0.77 | 97% | **78%** |
| git-checkout | 0.79 s | 0.15 | 0.64 | 100% | **81%** |
| tar-extract | 0.18 s | 0.00 | 0.17 | 100% | **94%** |
| churn（copy+rm ×10） | 11.41 s | 0.56 | 10.77 | 99% | **94%** |
| pnpm install cold | 2.97 s | 2.96 | 1.27 | 142% | 43% |
| npm install | 9.60 s | 5.87 | 1.74 | 79% | 18% |
| npm install warm | 1.77 s | 1.97 | 0.90 | 162% | 51% |
| cargo build | 6.48 s | 19.03 | 2.76 | 336% | 43%（wall換算はより小） |
| cargo fetch | 0.63 s | 0.09 | 0.12 | 34% | 19% |
| zstd compress | 0.21 s | 0.37 | 0.08 | 220% | 38% |

`sys` はFS以外（プロセス生成、ネットワーク、ページフォールト）も含むため、FS関連の**上限**。

**観察**
- checkout/clone/tar/churn はカーネル支配（78–94%）。FS改善の効果が最も大きい。
- npm install はユーザーCPUとネットワークが支配的。FSの寄与は小さい。
- cargo build はマルチコアのユーザーCPU支配。FSは相対的に小さい。
- Amdahl: フェーズのFS割合 `f`、FS速度 `S` 倍で `1/((1-f)+f/S)`。
  - checkout `f=0.8`: S=2 → 1.67×、S=10 → 3.6×。
  - npm `f=0.2`: S=2 → 1.1×。
- **短命なJob（checkout＋install＋test）ほどセットアップのFS割合が高い。** 長いビルドJobでは
  ビルドCPUが支配し、FS改善のend-to-end効果は限定的。この差を明示して評価する。
- syscall単位の内訳（open/stat/read/write/getdents）と、キャッシュ復元フェーズはまだ未計測。
  次の実験で `strace -c` と実cache restoreを追加する。

### 10.9 Concurrent engine: single Mutex vs sharded（2026-12-15 `[M]`）

4 threads、100 K files/thread、平均 ns（p50、p99）。x86_64 (AWS) / arm64 (Azure)。
`engine` は単一 `Mutex<MemFs>`。`conc` は 64-shard inode表＋inode単位 `RwLock`＋
child mapの `Mutex`＋1024個単位のバッチinode確保。`conc-shared` は全スレッドが同一ディレクトリ。

| op | engine (1 Mutex) | conc (private dirs) | conc-shared |
|---|---:|---:|---:|
| create | 1480 / 1326 | **251 / 333** | 1673 / 1853 |
| write | 1858 / 1711 | **201 / 195** | 215 / 201 |
| stat | 1394 / 1365 | **73 / 69** | 67 / 62 |
| read | 1308 / 1241 | **164 / 164** | 183 / 165 |
| rename | 1655 / 1747 | **204 / 179** | 1964 / 1651 |
| unlink | 1733 / 1676 | **194 / 218** | 1721 / 2000 |

（create の p99: engine 12.0/13.4 µs → conc 0.63/0.58 µs → conc-shared 11.4/13.2 µs）

**観察**
- グローバルMutexの除去で 4-thread 平均は create 5–6倍、stat 約20倍、read/rename/unlink 6–10倍改善。
  p99 create は約20倍改善。単一ロックが主因だったことを支持する。
- 同一ディレクトリでは create/rename/unlink だけが再び崩壊し、write/stat/read は速いまま。
  **競合点はディレクトリのchild map**であり、inode表でもデータでもない、と分離できる。
- 1 thread では conc が engine より約20–30%遅い（shardのRwLock・Mutexのオーバーヘッド）。
  並列性とのトレードオフとして妥当。
- 残る劣化は、同一ディレクトリのロック粒度とアロケータのキャッシュライン。
  次はディレクトリ内シャーディング／RCU的読み取りを試す。

### 10.10 Disk-backed kernel FS (kfs) vs ext4（2026-12-15 `[M]`）

`experiments/kfs`: スタック型カーネルFS。backing file（runner root ext4上の2 GB sparse image）に
追記ログを書き、メタデータはインメモリ索引（ハッシュ表＋ディレクトリ子リスト＋extentリスト）。
meta_bench 5,000 files/thread、4 KB、tree。単位 µs（平均）。x86_64 (AWS) / arm64 (Azure)。
kfs のカーネル警告なし（x86_64 の kernel-errors 1行は起動時の SRSO mitigation 警告で kfs と無関係）。

| op | kfs t1 | ext4 t1 | kfs t4 | ext4 t4 |
|---|---:|---:|---:|---:|
| create | **13.4 / 7.2** | 18.1 / 9.5 | **24.9 / 21.3** | 103.3 / 308.6 |
| stat | 2.02 / 1.08 | 2.12 / 1.05 | 2.37 / 1.14 | 2.41 / 1.12 |
| open_close | 3.17 / 1.56 | 3.40 / 1.56 | — | — |
| read_close | 5.29 / 3.41 | 6.21 / 3.37 | 6.46 / 5.28 | 7.06 / 4.24 |
| readdir（256 entries） | **11.2 / 7.7** | 16.4 / 7.8 | — | — |
| rename | **6.28 / 3.65** | 12.1 / 5.97 | — | — |
| unlink | **4.94 / 2.53** | 14.5 / 7.06 | **6.64 / 3.50** | 20.5 / 11.5 |

**メモリ**
- kfs 索引実測 `[M]`: 27,290 nodes、2,288 children、9,039 name bytes、26,000 extents
  → 約 **4.40 MB**（約161 B/node）。基本テストのみ（1,003 nodes）では 196 KB。
- ext4 の inode/dentry キャッシュは未計測。概算（inode ~600 B + dentry ~200 B/file）では
  同等規模で ~20 MB `[H]`。同一メモリ予算での比較は次の実験。

**ディスク**
- store 実測 `[M]`: **105 MB**（sparse image 2 GB の実使用、両arch）。
  20 K files × 4 KB = 80 MB のデータ＋extentヘッダ＋メタデータ。
  おおよそ 1.3× の空間増幅（ユニークデータ比）`[D]`。追記専用で断片化しない。

**観察**
- **全メタデータ操作で ext4 同等以上**: t1 で create 1.3–1.4倍、rename 1.6–1.9倍、
  unlink 2.8–2.9倍。t4 では create 4–14倍、unlink 3倍（ext4の裾が大きい。1回の測定なので過大評価しない）。
- read_close は x64 で kfs がやや速く、arm64 t4 では 1.24倍遅い。ほぼ同等。
- t4 の create は t1 の約1.9倍（24.9 vs 13.4 µs）。**まだスケールしない**。
  グローバル追記ロックとディレクトリ内線形lookupが残存ボトルネック。
- その他: mmap不可、GC/領域回収なし、backing file が ext4 上（二重層）、
  ディレクトリが大きいと lookup が O(n)。

**限界**: 各arch 1回。runner のノイズと裾が大きい。同一メモリ予算での ext4 比較は未実施。
mmap を使うツール（リンカ等）はまだ動かない。

### 10.11 End-to-end: kfs vs ext4（2026-12-15 `[M]`）

同一Job内で、kfs マウント上と runner root ext4 上に同じ操作列を実行（`E2E=1`、`test.sh`）。
単位秒。x86_64 (AWS) / arm64 (Azure)。RSS は npm 約190 MB、cargo 約92–112 MB で両者同程度。

| suite | kfs x64 | ext4 x64 | kfs arm64 | ext4 arm64 |
|---|---:|---:|---:|---:|
| git clone (file://) | 0.05 | 0.06 | 0.06 | 0.05 |
| git status | 0.00 | 0.00 | 0.00 | 0.00 |
| tar extract | 0.00 | 0.00 | 0.00 | 0.00 |
| npm install | 1.56 | 0.66 | 5.11 | 0.66 |
| cargo new | 0.22 | 0.02 | 3.51 | 0.02 |
| cargo build | 0.54 | 0.10 | 5.11 | 0.18 |
| agent grep/read/edit | ~0.00 | ~0.00 | ~0.00 | ~0.00 |

**観察**
- symlink/hardlink 実装後、**全ツールが kfs 上で成功**（npm の `.bin` リンクを含む）。
- git clone は ext4 と同等。以前の 10–15倍差は `fsync` の実フラッシュが主因だったと示唆される
  （no-op fsync で解消）。cargo new も x64 で 4.51→0.22 s に短縮。
- **残る差は書き込み系**: npm は x64 2.4倍 / arm64 7.7倍、cargo build は x64 5.4倍 /
  arm64 28倍、cargo new は arm64 175倍。arm64 の Azure ディスクが遅く、
  レコードごとの同期 `kernel_write` とグローバル追記ロックが効いている `[H]`。
- mmap 実装後も cargo/rustc は動作。意味論エラーは無い。
- したがって現在の最大ボトルネックは名前空間でもVFSでもなく、**backing fileへの書き込み経路**
  （バッチ予約・per-shard segment・遅延書き込み）。P1 の優先順位と一致する。

**限界**: 各1回、依存なしの小さなcargoプロジェクト、ネットワーク時間を含む。cgroupメモリ予算は未実施。

### 10.12 Write-path ablation（2026-12-15 `[M]`）

`experiments/kfs/ablate.sh`: fresh 2 GB image per config、`log_mode`/`buf_kb` はモジュールパラメータ。
アプリ時間と unmount（flush）時間を分離。単位秒（x86_64 / arm64）。maxrss は約187 MB (npm)、92–112 MB (cargo)。

| config | meta t4 | npm | cargo-new | cargo-build | unmount ms |
|---|---:|---:|---:|---:|---:|
| direct (mode 0) | 0.15 / 0.22 | 2.45 / 2.38 | 0.02 / 0.02 | 11.63 / 0.69 | 8 / 11 |
| buf 64 KiB | 0.13 / 0.15 | **0.49 / 0.64** | 0.01 / 0.02 | **0.07 / 0.19** | 7 / 10 |
| buf 256 KiB | 0.13 / 0.14 | 0.48 / 0.64 | 0.01 / 0.02 | 0.07 / 0.18 | 8 / 10 |
| buf 1 MiB | 0.13 / 0.13 | 0.49 / 0.65 | 0.01 / 0.02 | 0.07 / 0.18 | 8 / 11 |
| buf 4 MiB | 0.12 / 0.13 | 0.48 / 0.64 | 0.01 / 0.02 | 0.07 / 0.18 | 9 / 10 |

**計測値（1 run 全体の累積、x86_64）**

| config | kernel_write calls | kernel_write time | buffer wait | buffer hold |
|---|---:|---:|---:|---:|
| 64 KiB | 1,876 | 39.8 ms | 103.9 ms | 50.0 ms |
| 256 KiB | 436 | 31.1 ms | 92.6 ms | 41.4 ms |
| 1 MiB | 109 | 28.7 ms | 92.5 ms | 39.4 ms |
| 4 MiB | 27 | 28.7 ms | 92.0 ms | 37.5 ms |

arm64 も同様（64 KiB: kw 42.4 ms、wait 105.9 ms。4 MiB: kw 23.9 ms、wait 68.9 ms）。

**観察**
- バッファリングで書き込み系が大きく改善: npm は x64 5.0倍 / arm64 3.7倍、cargo build は arm64 3.8倍。
  x64 direct の cargo 11.63 s は他条件（arm64 0.69 s）と大きく乖離する**外れ値**であり、
  166倍という数字は再現まで主張しない。
- **unmount の flush は 7–11 ms** で、秒単位の改善を先送りしただけではない。
- 64 KiB 以上ではアプリ時間がほぼ同じ。kernel_write 回数は 1,876→27 と70倍減るが、
  kernel_write 時間は約29 msで頭打ち。**残るのは per-call コストではなく、
  単一 write-buffer ロックの待ち（~92 ms）と backing FS の処理**。
- したがって次の最適化は per-shard segment / ロック分割であり、バッファを4 MiBに増やすことではない。
  メモリ効率からも 64 KiB を既定とする。
- read-after-write は未flush範囲をバッファから読むことで維持。fsync はバッファをflushして
  エラーを返す（物理フラッシュはしない）。
- log無効（mode 2）の上限実験は実装済みだが未実行。

**追記: atomic-direct（mode 4）と交絡の修正（2026-12-15 `[M]`）**

offset確保を `atomic64_fetch_add` に置き換え、バッファなしで直接書く構成を追加した。

| config | meta t4 (x64/arm64) | npm | cargo-build | atomics |
|---|---:|---:|---:|---:|
| atomic-direct | 0.26 / 0.20 | 0.64 / 0.64 | 0.11 / 0.19 | 86 K / 87 K |
| buf-64K | 0.22 / 0.15 | 0.63 / 0.67 | 0.11 / 0.18 | 0 |

- **mutexをatomicに置き換えても end-to-end は変わらない**（同等）。計測されたロック待ち
  ~110 ms は実行時間に転写されない。したがって「write-buffer ロックが最大の e2e コスト」
  という前回の含意は**棄却**する。
- **重要な交絡**: 各構成は固定順で実行され、npm/cargo のキャッシュが構成間で共有される。
  最初の構成（direct）だけが冷たい。したがって direct の遅さ（と「バッファで5倍改善」）は
  キャッシュ温熱の効果を含む。fresh image を使う meta-t4 だけが同一run内で公平:
  **buf 0.22 < atomic 0.26 < direct 0.30**（x64）、0.15 < 0.20 < 0.22（arm64）。
- 次回の必須条件: 構成順のランダム化/交互化、測定前のウォームアップ、各構成のキャッシュ分離、
  複数回の中央値。これなしの e2e 改善率は主張しない。



### 10.13 同一メモリ予算での ext4 vs kfs（2026-12-15 `[M]`）

cgroup v2 `memory.max` = 128M / 256M / 512M / 1G、`memory.swap.max=0`。
meta_bench `-t 4 -s 4096`（100 K files）または `-s 64`（1 M files）。単位秒。
100 K は 4 threads × 25,000 files、1 M は 4 × 250,000。

| case | limit | ext4 x64 | kfs x64 | ext4 arm64 | kfs arm64 |
|---|---|---:|---:|---:|---:|
| 100 K | 128 M | 6.24 | **3.64** | 22.47 | **6.28** |
| 100 K | 256 M | 4.26 | **1.21** | 23.26 | **3.67** |
| 100 K | 512 M | 2.59 | **0.84** | 14.39 | **1.00** |
| 100 K | 1 G | **1.20** | 2.87 | 1.49 | **0.97** |
| 1 M | 512 M | 129.72 | **109.75** | 287.18 | **150.27** |
| 1 M | 1 G | **OOM (SIGKILL, 29.9 s)** | **41.51** | 212.72 | **68.37** |

**観察**
- 完了した比較ではおおむね kfs が速いが、**全条件ではない**: 倍率は 0.42–14.39倍。
  x64 100 K / 1 GiB では **ext4 が 2.4倍速い**（kfs 2.87 s vs ext4 1.20 s）。
  arm64 100 K / 512 MiB は単発で 14.39倍（14.39 s / 1.00 s）だったが、
  順序ランダム化・2回反復では 3.65倍で、**14.39倍は再現しなかった**（§10.14）。
  ただし各条件1回であり、x64 1 GiB（2.87 s）が 512 MiB（0.84 s）より遅い等、
  同一構成内のばらつきが大きい。**倍率は再現まで暫定**。
- 1 M nodes / 1 GiB で x64 の ext4 は OOM kill。kfs は 41.5 s で完走。arm64 でも kfs が 3.1倍速い。
- ピークメモリはほぼ全runで上限に張り付く（両者ともpage cacheが予算を埋める）。
  したがって「メモリ効率」はピーク値ではなく、**同一予算での完走時間とOOM境界**で評価する。
- kfs-100K-1G x64（2.87 s）は 512 M（0.84 s）より遅い外れ値。再現が必要。
- 索引の内訳 `[M]`（22,291 nodes）: **node 120 B + extent 40 B + child/name 約3 B ≒ 163 B/node**
  （node_bytes 2.67 MB、extent_bytes 0.91 MB、child 40 KB、name 16 KB）。
  1 M nodes なら kfs 固有で約163 MB。それでも ext4 に勝つのは、VFS inode/dentry が
  両者に共通で支配的だから `[H]`。128 M 予算 × 1 M nodes は未検証（OOM の可能性）。
- kfs は 4 GiB image に backing するため、page cache は ext4 と同じ仮想ディスク上。

**計上の注意（未検証を含む）**
- `memory.max` は cgroup に課金された page cache、anon、slab（CONFIG_MEMCG）、kernel stack を制限する。
  kfs の索引確保は**確保したプロセスの memcg** に課金される。write buffer は mount 時に
  確保されるため per-run cgroup の外（64 KiB、小さいが厳密には非等価）。
  mount 時の root inode/dentry も外。benchmark 中に作られる inode/dentry/slab は内側。
- writeback worker はカーネルスレッドで cgroup 外だが、書き戻すページの課金は dirty にした
  cgroup に残る。worker の stack/IO context は外側。
- したがって「実質的な予算の等価性」は近似であり、`memory.stat` と cgroup 外メモリを
  記録して検証する必要がある（次回: 順序ランダム化＋複数回＋stat取得）。





### 10.14 メモリ予算比較の反復（順序ランダム化、2回）`[M]`

固定seedで実行順をランダム化し、各条件2回。平均秒（n=2）。meta_bench 4 threads。

| case | limit | ext4 x64 | kfs x64 | ext4 arm64 | kfs arm64 |
|---|---|---:|---:|---:|---:|
| 100 K | 128 M | 13.86 | 4.04 | 14.72 | **無効** |
| 100 K | 256 M | 13.07 | 2.94 | 12.95 | 4.31 |
| 100 K | 512 M | 6.37 | 5.41 | 7.12 | 1.95 |
| 100 K | 1 G | 2.62 | 2.38 | 3.10 | 1.06 |
| 1 M | 1 G | 173.68 | 54.82 | 187.08 | 68.27 |

有効な条件の倍率: x64 3.4 / 4.4 / 1.2 / 1.1 / 3.2、arm64 3.0 / 3.6 / 2.9 / 2.7。

- **14.39倍は再現しなかった**（arm64 512 M: 7.12 / 1.95 = 3.65倍）。10.13 の極端値は単発の外れ値。
- x64 1 G の kfs 敗北（10.13: 2.87 vs 1.20）も再現せず（2.38 vs 2.62）。差はノイズ範囲。
- **arm64 kfs 100 K / 128 M は2回とも無効**: r1 は create が ENOENT（ファイル未作成のまま計時）、
  r2 は OOM SIGKILL。この条件の kfs 平均は報告しない。ハーネス原因を調査する。
- ext4 1 M / 1 G の OOM（10.13, x64）は今回2回とも完走（154.5 s / 192.9 s、oom_kill=0）。
  **OOM は境界的で非決定的**。
- `memory.stat`（x64 100 K / 128 M、1サンプル）: file **55.3 MB (kfs) vs 4.2 MB (ext4)**、
  slab 22.4 vs 21.6 MB、kernel 22.8 vs 22.2 MB、anon 0.2 MB。
  kfs は unlink 後も backing file の page cache が課金され続ける。slab（VFS inode/dentry）は
  両者共通で約22 MB。kfs の索引は課金対象ではあるが支配的ではない。
- `memory.max` は索引・slab・backing cache を実際に課金している（stat に現れる）。
  write buffer は mount 時確保のため cgroup 外（64 KiB）。writeback worker 自体は cgroup 外だが、
  dirty にしたページの課金は cgroup 内に残る。
- cgroup 外: `MemTotal 16.4 GB / MemAvailable 15.2 GB`。root cgroup の `memory.current` は
  runner では取得できなかった。両FSは同じ外側条件で走るが、mount 時確保分だけ厳密には非等価。

**限界**: n=2。arm64 128 M の kfs は無効。peak は上限に飽和。倍率はまだ暫定。

### 10.15 ランダム化・反復後のアブレーション `[M]`

ウォームアップ後に構成順をランダム化し、各2回。平均秒。npm/cargo の外部キャッシュは全構成で温かい。

| config | meta t4 x64 | meta t4 arm64 | npm x64/arm64 | cargo x64/arm64 |
|---|---:|---:|---:|---:|
| direct | 0.31 | 0.21 | 0.79 / 0.69 | 0.13 / 0.20 |
| atomic-direct | 0.32 | 0.21 | 0.80 / 0.68 | 0.13 / 0.20 |
| buf 64 KiB | 0.27 | 0.18 | 0.79 / 0.68 | 0.13 / 0.21 |
| buf 256 KiB | 0.26 | 0.15 | 0.79 / 0.67 | 0.13 / 0.20 |
| buf 1 MiB | 0.26 | 0.15 | 0.80 / 0.67 | 0.13 / 0.20 |
| buf 4 MiB | 0.25 | 0.14 | 0.79 / 0.68 | 0.13 / 0.20 |
| no-meta-log | 0.26 | 0.15 | 0.79 / 0.67 | 0.13 / 0.20 |

**観察**
- 差が出るのは meta-t4 だけ: direct 0.31 → buf 0.25–0.27（x64、13–20%改善）、
  arm64 0.21 → 0.14–0.18（14–33%）。
- **メタデータログを止めても buf-64K とほぼ同じ**（x64 0.26 vs 0.27、arm64 0.15 vs 0.18）。
  ログ処理の寄与は小さく、最大ボトルネックではない。
- npm/cargo は全構成でノイズ範囲。**write-buffer の改善は end-to-end に現れない**。
- したがって per-CPU segment / backing file 分割は、現時点の e2e 証拠では正当化されない。
  64 KiB バッファを維持し、次の最適化は別の測定されたコストから選ぶ。

### 10.16 メモリ制約下の反復比較（3回、2026-12-15）`[M]`

100 K files は 128/256/512 MiB を3回、1 GiB を2回。1 M files は 1 GiB を2回。
平均秒。順序ランダム化。

| case | limit | ext4 x64 | kfs x64 | ext4 arm64 | kfs arm64 |
|---|---|---:|---:|---:|---:|
| 100 K | 128 M | 19.41 | 2.72* | 13.12 | 2.46* |
| 100 K | 256 M | 18.36 | 4.71* | 10.24 | 2.98* |
| 100 K | 512 M | 17.71 | 3.15 | 5.95 | 2.86 |
| 100 K | 1 G | 8.39 | 3.08 | 5.26 | 2.44 |
| 1 M | 1 G | 271.47 | 70.32 | 164.03 | 67.13 |

`*` は無効runを含む: kfs 128 M は1回 OOM SIGKILL。複数runで **kfs の mount が消え、再マウントも失敗**し、
その run は ENOENT のまま高速に終了した（`mount-events.txt`）。したがって kfs 側の平均は
**下限**であり、正確な倍率は未確定。OOM と mount 消失は未解決の正当性・堅牢性問題。

### 10.17 性能差の原因（512 MiB, r1）`[M]`

| 指標 | kfs x64 | ext4 x64 | kfs arm64 | ext4 arm64 |
|---|---:|---:|---:|---:|
| elapsed | 4.92 s | 23.39 s | 4.77 s | 9.19 s |
| disk read | **0** | 792 MiB | **0** | 800 MiB |
| disk write | 1.60 GiB | 2.23 GiB | 1.63 GiB | 1.14 GiB |
| workingset refault (file) | **0** | 97,991 | **0** | 100,000 |
| PSI memory stall | 0 | 36.5 ms | 0 | 32.1 ms |
| pgmajfault | 0 | 1 | 0 | 0 |

**機構**: メモリ上限下で ext4 は inode/dentry/データの作業集合を回収され、約10万ページを
再フォールトし、約800 MiB を再読込する（PSI stall を伴う）。kfs は索引が小さく
（163 B/node）常駐し、追記専用 backing file のページも保持されるため、**再フォールトも再読込も0**。
優位性は write-buffer ロックではなく、**メタデータ作業集合の小ささとシーケンシャル書き込み**から来る。
代償は書き込み量（append-only、回収なし）と backing cache の保持。

**限界**: 各1サンプル。ext4 x64 512 M の 23.39 s は3回平均 17.71 s より大きい外れ値。

### 10.18 1 GiB制約下の実CIと、無効run除外後のメモリ比較 `[M]`

root記録のsuperblock上書きバグ修正後の結果。実CIは同一runner内・1 GiB cgroupで kfs と ext4 を実行。

| workload | kfs x64 | ext4 x64 | kfs arm64 | ext4 arm64 |
|---|---:|---:|---:|---:|
| npm install | 1.17 | 0.44 | 5.59 | 0.69 |
| cache extract | 0.15 | 0.15 | 0.05 | 0.06 |
| churn（5 K create+delete） | **0.03** | 1.24 | **0.02** | 0.85 |
| cargo new | 0.30 | 0.02 | 1.59 | 0.02 |
| cargo build | 0.55 | 0.08 | 5.17 | 0.17 |
| git clone | 0.04 | 0.04 | 0.04 | 0.04 |
| agent parallel/grep/read/edit | ~0 | ~0 | ~0 | ~0 |

メモリ比較（OOM/シグナル終了を除外した平均秒。n = 有効run数）:

| case | limit | ext4 x64 | kfs x64 | ext4 arm64 | kfs arm64 |
|---|---|---:|---:|---:|---:|
| 100 K | 128 M | 6.73 | **1.50** (n=2) | 13.07 | **3.36** (n=1) |
| 100 K | 256 M | 5.80 | **3.53** | 11.44 | **4.07** |
| 100 K | 512 M | 3.60 | **1.06** | 6.12 | **2.92** |
| 100 K | 1 G | **1.70** | 2.71 | 5.82 | **2.36** |
| 1 M | 1 G | 112.79 | **35.52** | 165.28 | **48.56** |

**観察**
- 10条件中9で kfs が速い。x64 100 K / 1 G だけ ext4 が 1.6倍速く、これは前回と逆で
  ばらつきが大きい。1 GiB 条件は結論しない。
- 128 M では kfs が OOM で殺される（x64 1/3、arm64 2/3）。OOM は許容範囲だが成功率は低い。
  今回の無効runは OOM で、以前の「mount消失」は再発の有無をまだ確定できていない。
- 実CIでは churn・cache・git は勝ち、npm/cargo は負ける。cargo new の秒単位の遅れは
  I/O 量だけでは説明できない。次は syscall 分解（fsync、flock、パス探索）が必要。
- 機構（§10.17）: ext4 は約10万ページの refault と約800 MiB の再読込、kfs は 0。
  これは 512 MiB 条件の1サンプルで、複数回の再現確認がまだ必要。

### 10.19 cargo new の追跡（2026-12-15 `[M]`）

同一runner内で kfs と ext4 に `cargo new --vcs none`、`git init`、4 KiB write+fsync を実行し、
`strace -c -w` と詳細トレースを取得。

| 項目 | kfs x64 | ext4 x64 | kfs arm64 | ext4 arm64 |
|---|---:|---:|---:|---:|
| cargo new（通常実行） | 0.02 s | 0.02 s | 0.02 s | 0.02 s |
| git init（通常実行） | 0.00 s | 0.00 s | 0.00 s | 0.00 s |
| fsync 1回 | **30 µs** | 669 µs | **66 µs** | 15,711 µs |

- **cargo new の 80倍回帰は再現しなかった。** 通常実行では両者 0.02 s。
  以前の 1.59–3.51 s は、superblock上書きバグの時期・コールドキャッシュ・単発ノイズのいずれかで、
  現在の kfs には cargo new 固有の欠陥を示す証拠はない。
- strace 下では kfs の `poll`/`ppoll` が 2.31 s / 1.62 s と大きいが、通常実行時間は同じ。
  strace のオーバーヘッドによる待ち時間の誇張であり、FS操作のコストとは解釈しない。
- openat/statx の回数は両者ほぼ同じ（150/111 vs 150/116）。FS由来のエラー・リトライは無い。
  `flock(LOCK_SH)` は成功。
- **fsync の差は耐久性の差**: kfs はバッファをbackingのpage cacheへflushするだけで、
  物理ディスクへの同期書き込みを保証しない。ext4 の fsync は durable。
  「同等の意味論」での比較には、この差を明記するか永続プロファイルを用意する必要がある。
- churn の 41倍優位について: kfs は unlink で名前空間とメモリ参照を外すだけで、
  空間回収を遅延する。ext4 は同期回収する。**同じ物理仕事ではない**ため、
  41倍は「先送りコスト」を含む。公平な比較には回収（GC）コストを測定区間に含めるべき。



### 10.20 ライフサイクルと領域回収の整理（2026-12-15）`[M]`/`[H]`

1 GiB cgroup 下のフルCIスイート（meta_bench＋e2e）実測:
- peak memory: x64 599 MB / arm64 613 MB（上限1 GiB、OOM なし）
- store: x64 155 MB / arm64 159 MB
- 成功率: 両archで完走。意味論テスト・再マウント・superblock magic は通過。

**単発CI Jobのライフサイクル（§10.18 の e2e フェーズ合計、秒）**
| FS | x64 | arm64 |
|---|---:|---:|
| kfs | 2.24 | 12.46 |
| ext4 | 1.97 | 1.83 |

kfs は churn・cache・git で勝ち、npm/cargo で負ける。arm64 の差は npm 5.59 s と cargo 6.76 s が原因。

**領域回収の排除**
- 単発 Job: 個々の unlink で物理回収する必要はない。store 全体を Job 終了時に破棄すれば GC 自体が不要。
  kfs は既に回収を遅延し、image の削除で全領域を返す。したがって単発では「GC を排除」できる。
- churn: kfs は追記のみで、5 K create+delete 後も store は増えたまま（155 MB はスイート全体）。
  ext4 は同期的に回収する。churn の 41倍は先送り分を含むため、公平には GC コストを区間に含める。
- 長時間 Agent: store が無制限に増えるため、回収（GC）が必要。単発 Job と意味論が異なる。
  実測の増加量: フルスイートで約155 MB。反復churnでの増加率は要測定。

**128 MiB の OOM**
- 内訳（x64, §10.14）: file 55.3 MB（回収可能）、slab 22.4 MB、kernel 22.8 MB、anon 0.2 MB。
  大半は回収可能な page cache で、leak ではなく「回収がバーストに追いつかない」状態と解釈できる `[H]`。
- Job失敗（OOM kill）と FS 整合性破壊は別。整合性テストは通っており、名前空間破損は観測していない。
- mount 消失: 厳密な `findmnt -no FSTYPE` 判定では再現していない。以前のイベントは OOM か測定基盤に由来する
  可能性が高いが、確定はしていない。FS 破損の証拠は無い。

**耐久性**
- kfs の fsync は backing の page cache まで（30–66 µs）。ext4 は durable（0.67–15.7 ms）。
  内部実装の比較には同等耐久性のプロファイルが必要。実CIへの導入効果としては ephemeral 比較も有用。



### 10.21 Page-cache data path（2026-12-15 `[M]`）

2回反復の平均秒（`use_pagecache=1` は `generic_file_read_iter/write_iter` を使い、
`read_folio`/`write_begin`/`write_end`/`writepages` 経由で kfs の page cache に載せる）。

| config | meta x64/arm64 | npm x64/arm64 | cargo-build x64/arm64 |
|---|---:|---:|---:|
| buf-64K（従来） | 0.21 / 0.16 | 0.62 / 0.68 | 0.11 / 0.19 |
| **pcache-64K** | **0.19 / 0.12** | **0.19 / 0.23** | **0.01 / 0.01** |

- npm は 3.0–3.3倍、cargo build は 11–19倍改善。同じrunner上の ext4
  （npm 0.44/0.69、cargo 0.08/0.17）を上回る。
- 機構 `[H]`: 同一ページの再読みがpage cacheでヒットする、writebackがバッチ化される、
  mmap と read/write が一貫する。二重page cacheによるメモリ増は要測定。
- **採用条件**: フル意味論テストを `use_pagecache=1` で通過すること。
- **検証結果（棄却）** `[M]`: フルスイートでは git clone/status、npm install、cache extract が失敗した。
  npm は package.json を NUL バイトとして読んだ（`EJSONPARSE ... "\u0000"`）、cargo も
  `key with no value` で失敗。カーネル oops は無いが、**書き込んだデータが読めていない**。
  したがって上の短時間は失敗した操作の時間であり、**速度改善として採用しない**。
  `use_pagecache` の既定は off のまま。原因（dirty folio と extent の可視性）は未解決。

### 10.22 OOM直前のメモリ時系列（2026-12-15 `[M]`）

100 ms サンプル、MiB。**重複計上に注意**: この環境では `kernel` が `slab` を包含するため、
両者を足さない。`file` は page cache（回収可能）、`dirty` は書き戻し待ち。

| run | max current | max file | max slab | max kernel | max dirty | max writeback | direct reclaim pages |
|---|---:|---:|---:|---:|---:|---:|---:|
| x64 ext4 128M | 128.0 | 91.6 | 119.8 | 120.4 | 78.7 | 0.1 | 395,948 |
| x64 kfs 128M | 128.0 | 109.2 | 81.3 | 81.9 | 78.4 | 14.3 | 560,449 |
| x64 kfs 256M | 256.0 | 195.4 | 85.2 | 85.9 | 150.4 | 16.0 | 163,591 |
| arm64 ext4 128M | 128.0 | 91.8 | 118.3 | 119.1 | 88.5 | 0.2 | 356,802 |
| arm64 kfs 128M | 128.0 | 119.7 | 81.0 | 81.7 | 91.9 | 102.6 | 552,952 |
| arm64 kfs 256M | 256.0 | 196.8 | 85.1 | 85.7 | 152.1 | 152.6 | 181,585 |

**観察**
- 128 MiB では両FSとも上限に張り付く。共通の引き金は **dirty page の蓄積**（79–92 MiB）で、
  これに slab と file cache が加わる。kfs は file cache（backing）が大きく、
  ext4 は slab（inode/dentry）が大きい。
- **ext4 も OOM する**（今回 x64 128M r2）。OOM は kfs 固有ではない。
- 終了後は両者とも dirty=0 まで書き戻され、kfs は file cache を残す（x64 48.9 MiB）。
- 成功率改善の候補は (a) dirty throttling の制御、(b) slab削減（VFS共通分が支配的）、
  (c) kfs の保持する backing cache の回収。kfs 索引の縮小は slab の一部にしか効かない。
- 単発サンプルのため、OOM した run の直前数サンプルでの再現確認が必要。



- **修正後の再検証（2026-12-15）** `[M]`: folio のゼロ埋めと uptodate 化により、`use_pagecache=1` で git/npm/cache/churn/cargo がすべて成功し、カーネルエラーも無し。ただし性能は採用条件を満たさない: x64 では npm 6.61 s（64K経路の別run 1.17 s）、cargo build 10.50 s（0.55 s）。arm64 では npm 4.83 s、cargo 4.13 s（同 5.59 / 5.17 s）。**正しくなったが遅いため棄却**。既定は off のまま。

### 10.23 Lifecycle: mount / export / destroy（2026-12-15 `[M]`）

`experiments/kfs/lifecycle.sh`（CI の lifecycle job、MEM_LIMIT=1G、5回平均、単位 ms）。
2 GiB イメージ、5000 個の小ファイル（100 ディレクトリ）＋ 8 MiB blob を populate し、
全ツリーの `tar -cf /dev/null` を export とみなす。ext4 は同一イメージサイズを loop mount。
kfs は `buf_kb=64` 既定。

| phase | x86 kfs | x86 ext4 | arm kfs | arm ext4 |
|---|---:|---:|---:|---:|
| mount | 2.4 | 4.4 | 3.4 | 7.8 |
| populate | 61.2 | 84.0 | 102.8 | 135.8 |
| export | 7.8 | 9.4 | 9.8 | 11.4 |
| destroy (umount+rm) | 25.6 | 58.0 | **699.0** | 194.4 |
| total | **97.0** | 155.8 | 815.0 | **349.4** |

**観察**
- x86_64 は全フェーズで kfs が速い（total 1.6 倍）。
- arm64 は mount/populate/export で速いが、destroy（unmount 時の flush）が 3.6 倍遅く、
  total では負ける。§10.19 の「arm64 の Azure ディスクが遅い」と整合する。
- 1 runner・1 run の 5 反復。差の有意性は今後の反復で確認する。

### 10.24 同一カーネル内での C vs Rust extent engine（2026-12-16 `[M]`）

`experiments/rust-freestanding/extent_bench`: 同一アルゴリズム（foff 順の extent 配列、split/trim、隣接マージ）、固定容量 4096、20,000 ops（insert/truncate/lookup）、x86_64 runner kernel 7.0.0-1020-azure 系、`ktime_get_ns`、各 run 2ラウンド（単位 ns）。

| run | C r0 | C r1 | Rust r0 | Rust r1 |
|---|---:|---:|---:|---:|
| 1 | 560,866 | 413,060 | 494,732 | 483,891 |
| 2 | 575,767 | 437,016 | 501,591 | 417,408 |
| 3 | 384,602 | 371,262 | 416,349 | 389,298 |
| 中央値（6 sample） | **425,038** | | **450,650** | |

全 run で hash `29b2020c6ce9835a`、extents=10、errors=0、**MATCH**。

**観察**
- 中央値は C 425 µs、Rust 451 µs（Rust が約 6% 遅い）。
- run 間のばらつきが ±25% 程度あり、差はノイズより小さい。**差なし**と判定する。
- arm64 はモジュールの insmod が hang するため未計測（RCU stall、タスクは R 状態のまま NMI 不応答）。同じコードは userspace の arm64 では完走し、x86_64 カーネル内でも一致する。原因は未特定で、CI では arm64 を保留中。

### 10.25 3者ライフサイクル比較: ext4 / C kfs / Rust tmpdskfs（x86_64、2026-12-17 `[M]`）

`lifecycle.sh` に `TMPDSKFS_KO`（vfs_probe の tmpdskfs、C shim + freestanding Rust データパス）を渡して同一ワークロードを実行。5000 小ファイル＋8 MiB blob（100 ディレクトリ）、`cp -a`、tar export、5 反復、`MEM_LIMIT=1G`、単位 ms の平均。

| fs | mount | populate | export | destroy | total |
|---|---:|---:|---:|---:|---:|
| ext4 | 4.8 | 79.2 | 7.8 | 55.6 | 147.4 |
| kfs (C) | 2.2 | 56.4 | 7.2 | 26.0 | 91.8 |
| tmpdskfs (Rust) | 2.2 | 37.6 | 3.2 | 4.6 | 47.6 |

**注意**: tmpdskfs はこの段階では log・永続化・crash 耐性を持たない最小実装で、データはカーネル内の Rust pool にのみ存在する。この比較は VFS／データパスの上限値であり、kfs/ext4 と同じ耐久性意味論ではない。

- tmpdskfs の destroy は backing image の flush が無いため最小（4.6 ms）。
- kfs の rep1 destroy は 92 ms（初回効果）。rep2 以降は 8–11 ms。
- ライフサイクル全体では tmpdskfs < kfs < ext4。

### 10.26 データキャッシュ経路の比較（x86_64、2026-12-17 `[M]`）

`experiments/rust-freestanding/vfs_probe/run.sh`: 1 MiB ファイルを VFS 経由で write → `cmp` read。単位 ms（1 run）。

| mode | write | read | 構成 |
|---|---:|---:|---|
| direct | 5 | 5 | Rust 側キャッシュなし。backing file の kernel page cache のみ |
| lru4 | 5 | 3 | `BlockStore` 4 ブロック（≈16 KiB 常駐） |
| lru16 | 4 | 3 | 16 ブロック（≈64 KiB 常駐） |

- 最小構成（direct）は独自キャッシュ・独自メモリ管理なしで動作する。
- lru4 の統計: reloads=520、evictions=516、writeback=260、written≈1.06 MB、read≈2.11 MB。
- この 1 run では LRU の read が 5→3 ms、write は同等。差は小さく、**1 run では LRU の必要性も page cache の優劣も結論できない**。反復が必要。

### 10.27 スケーリング（x86_64、2026-12-17 `[M]`）

`experiments/kfs/scale.sh`（100 dirs、64 B/file、`MEM_LIMIT=1G`、1 run、単位 ms）。
peak は当初 cgroup `memory.peak` の前後差で記録したが単調値のため意味がなく、
`memory.current` のサンプリング方式に変更した（10k の peak 列は旧方式の参考値）。

**n = 10,000**

| fs | create | read | remove | peak ΔKiB（旧方式） |
|---|---:|---:|---:|---:|
| tmpfs | 95 | 57 | 69 | 5,536 |
| ext4 | 203 | 69 | 133 | 45,024 |
| kfs | 101 | 62 | 51 | 4,392 |

**n = 100,000**（`memory.current` サンプリング、0.02 s 間隔）

| fs | create | read | remove | peak ΔKiB |
|---|---:|---:|---:|---:|
| tmpfs | 888 | 488 | 701 | 68,824 |
| ext4 | 4,913 | 1,197 | 2,096 | 9,412 |
| kfs | 4,249 | 563 | 473 | 20,516 |

先行 run（peak サンプリング前）の時間は tmpfs 1,090/585/792、ext4 3,758/826/2,257、kfs 3,166/632/553 で、
run 間のばらつきは 20–30% 程度。

**観察**
- 10k でも 100k でも kfs の read/remove は tmpfs 並み。remove は最速（100k で 473 ms、ext4 の 1/4）。
- create は kfs と ext4 がほぼ同等（4.2 s vs 4.9 s）、tmpfs が速い。
- peak メモリは tmpfs が最大（shmem は cgroup に全額課金）。ext4 の page cache はこの cgroup には
  ほとんど現れず、kfs は中間。同一予算での比較は cgroup 課金の性質も含めて解釈する。
- 1M / 10M は `workflow_dispatch` の `scale_n` で実行する。

### 10.28 create の非線形劣化の分離（x86_64、2026-12-17 `[M]`）

`scale.sh` の `DIRS` 固定と `DENSITY`（1 ディレクトリあたりのファイル数）固定を 3 反復で比較。
絶対値は run 間の runner 差が大きい（同じ 10k/dirs=100 でも run により 3 倍違う）ため、
**同一 run 内の比**だけを読む。単位 ms、1 ファイルあたりの create コスト。

| 条件 | fs | n=10k | n=100k | per-file 比 |
|---|---|---:|---:|---:|
| dirs=100 固定 | kfs | 38 | 1,738 | **4.4×** |
| dirs=100 固定 | ext4 | 83 | 1,471 | 1.8× |
| dirs=100 固定 | tmpfs | 35 | 339 | 1.0× |
| 100 files/dir 固定 | kfs | 120 | 1,182 | **1.0×** |
| 100 files/dir 固定 | ext4 | 269 | 3,027 | 1.1× |
| 100 files/dir 固定 | tmpfs | 114 | 1,103 | 1.0× |

**結論**
- kfs の劣化は総ファイル数ではなく **1 ディレクトリあたりのファイル数**に依存する
  （dirs 固定で 4.4×、密度固定で横ばい）。原因は子エントリの線形リスト操作で、
  計算量はおおよそ O(n²/dirs)。
- ext4 も dirs 固定で 1.8× だが密度固定では横ばい。kfs ほど急ではない。
- tmpfs はどちらも横ばい（ハッシュベース）。
- 設計への反映: namespace の children はソート配列（挿入 O(n)）ではなく
  ハッシュ表（期待 O(1)）にする。読み出し順は POSIX 上任意なのでソートを捨てられる。

**n = 1,000,000**（density 100、dirs=10,000、`MEM_LIMIT=2G`、1 run）

| fs | create | read | remove | peak ΔKiB | cached_kb | slab_kb |
|---|---:|---:|---:|---:|---:|---:|
| ext4 | 54,029 | 18,313 | 23,132 | 8,636 | 576,176 | 293,080 |
| kfs | 5,913 | 2,759 | 2,560 | 1,148 | 258,516 | 405,344 |

- tmpfs は 1M で 1 GiB・4 GiB とも OOM kill（64 B ファイルでも 4 KiB ページ単位で課金）。
- 密度固定では kfs は 1M までほぼ線形（5.9 µs/file）。ext4 は 54 µs/file で 100k 時より悪化。
- kfs は slab が大きく（405 MB）、ext4 は page cache が大きい（576 MB）。合計は ext4 869 MB、kfs 664 MB。
  peak Δ（cgroup）は課金差のため優劣の根拠にしない。
- 10M は未計測（画像サイズと実行時間の制約）。

**n = 10,000,000**（kfs のみ、density 100、dirs=100,000、`MEM_LIMIT=8G`、IMG 16 GiB、1 run）

| fs | create | read | remove | peak ΔKiB | cached_kb | slab_kb |
|---|---:|---:|---:|---:|---:|---:|
| kfs | 328,338 | 937,674 | 75,581 | 31,488 | 1,786,000 | 4,080,328 |

- 1 ファイルあたり: create 32.8 µs（1M では 5.9）、read 93.8 µs（同 2.8）、remove 7.6 µs。
- slab は 4.08 GB（10M ノードで約 400 B/file）。
- 密度固定のまま create が 5.5×、read が 34× 悪化した。総ノード数に依存する構造が疑わしい
  （kfs の inode ハッシュは `KFS_HASH_BITS=12` の固定 4096 バケットで、`kfs_node_find` は
  `hash_for_each_possible` によりバケット鎖を線形走査する。10M ノードでは平均約 2400
  エントリ/バケット）。**コード経路は確認済みだが、計測値への寄与の正確な配分は未プロファイル**。
  growable hash を使う Rust エンジン設計の根拠になる。
- ext4 は未計測（時間のため）。

### 10.29 create 非線形劣化の変数分離（kfs カウンタ、x86_64、2026-12-18 `[M]`）

`scale.sh` に kfs のカウンタ・スナップショット（`stats_dump` 読み出し＋フェーズごとの dmesg 保存）を追加し、
専用の `scale.yml` を `N_LIST="10000 100000" REPS=3 FS_LIST=kfs MEM_LIMIT=1G` で 2 回 dispatch した。
1 回目は `DIRS=100` 固定、2 回目は `DENSITY=100`（1 ディレクトリ 100 ファイル）固定。
カウンタは mount ごとに単調で、create / read / remove の各フェーズ後に取得した。以下は rep1 の create 終了時。

| 条件 | n | files/dir | node_find | node_probe | child_find | child_scan | scan/file | alloc node/child/extent | kw_calls | kw_bytes |
|---|---:|---:|---:|---:|---:|---:|---:|---|---:|---:|
| dirs=100 | 10k | 100 | 10,101 | 10,101 | 20,200 | 999,900 | 100 | 10,100 / 10,100 / 10,000 | 29 | 1.9 MB |
| dirs=100 | 100k | 1000 | 100,101 | 100,101 | 200,200 | 99,909,900 | 999 | 100,100 / 100,100 / 100,000 | 293 | 19.2 MB |
| density=100 | 10k | 100 | 10,101 | 10,101 | 20,200 | 999,900 | 100 | 10,100 / 10,100 / 10,000 | 29 | 1.9 MB |
| density=100 | 100k | 100 | 101,001 | 101,001 | 202,000 | 10,899,000 | 109 | 101,000 / 101,000 / 100,000 | 294 | 19.2 MB |

create 時間（3 rep、CSV）: dirs=100 は 10k 57–59 ms / 100k 2,085–2,136 ms。
density=100 は 10k 98–100 ms / 100k 1,029–1,062 ms（別 run のため絶対値は比較しない）。

**結論（変数の分離）**
- **1 ディレクトリあたりのファイル数**が唯一の非線形要因。`child_scan/file` は files/dir に比例し
  （100 → 100、1000 → 999）、密度固定なら 100 前後で横ばい。create の子エントリ線形リスト走査が
  そのまま O(n²/dirs) になる。§10.28 の結論をカウンタで直接確認した。
- **総ファイル数**だけでは劣化しない（密度固定で per-file 一定）。
- **名前空間の探索回数**は node_find = 1/file、node_probe = 1/find。create 中は新規 inode が
  ハッシュ鎖の先頭にあり、親 inode は inode cache から取るため、固定 4096 バケットの inode ハッシュは
  create には寄与しない。ただし icache miss 時は鎖を歩くので、10M read の 34× 悪化の候補としては残る
  （寄与の配分は 10M で要プロファイル）。
- **メモリ確保回数**は node/child/extent 各 1/file で完全に線形。
- **backing file への書き込み回数**も線形: kw_bytes は約 190 B/file、kw_calls はバッファ 64 KiB あたり 1 回。
- remove も同じ子リスト走査を行う（100k/dirs=100 で child_scan はさらに 100M）。

### 10.30 Rust namespace engine のスケーリング（ユーザ空間、macOS aarch64、2026-12-18 `[M]`）

`cargo test --release -p tmpdskfs-engine --test namespace_scale -- --ignored` と
`... -p tmpdskfs-engine-kernel --test namespace_scale_kernel ...`。1M ファイル、create のみ、各 run の後に
全エントリ数とサンプル lookup を検証。単位 µs/file。

| ストレージ | dirs=100 | dirs=10,000 | dirs=100,000 |
|---|---:|---:|---:|
| `VecTables`（dir ごとに別 `Vec`） | 0.214 | 0.828 | 2.584 |
| chunk arena（`KernelNamespace`、連続 `ChunkedVec` + buddy） | 0.300 | 0.305 | **0.165** |

- `lookup/file` は全条件で 1.00、`probe/file` は 1.5–2.0 で横ばい。アルゴリズムは O(1)/op。
- `VecTables` の劣化はテーブル探索ではなく、10 万個の小さなヒープ確保が散在することによる
  局所性・TLB のコスト。連続アリーナに置くと 10 万 dirs で 15 倍改善する。これが「単純な移植」に
  しない根拠で、L2 局所性の目標に直接対応する。
- 参考（`VecTables`）: 10M ファイルで dirs=100 は 0.383、dirs=100,000 では 7.655 µs/file。
  後者はスロット再利用時のメモリ配置が散らばるためで、同じ 10M でも dir 数で 20 倍差。
- macOS の絶対値は Linux runner と比較しない。同一 run 内の比と、dirs 間の傾向だけを読む。
- `slots/file` は load factor 0.75 以下で 1.6–2.6。ノードは Pool、名前は NameArena で、
  10M ファイル時のノード数上限はコンパイル時チャンク数で明示的に制限される（超過は NoMem）。

### 10.31 VFS namespace integration（x86_64、2026-12-18 `[M]`）

`vfs_probe` の名前空間を Rust の pool-backed namespace engine に置き換えた。C は VFS inode/dentry と
engine 呼び出しの橋渡しだけを持つ。専用 `vfs-probe.yml` の x86_64 run（kernel 7.0.0-1020-azure）が成功。

- mount / create / mkdir / 入れ子 write / read / readdir / unlink / rmdir / umount / rmmod が通る。
- `drop_caches` で dentry と inode を捨てた後も `cat` が同じ内容を返す。名前と inode の正は
  Rust namespace で、dcache ではない。file data handle は node の aux に保持し、icache miss 後に
  同じ handle へ再結合する。
- 1 MiB write / read（1 run、ms）: direct 7/4、lru4 6/4、lru16 7/4。§10.26 と同程度で、
  名前空間を挟んだことによる退行は見えない（1 run であり性能の結論ではない）。
- メモリ制約: chunk 表は inline 配列なので namespace 値のサイズがそのまま kernel stack
  （x86_64 は 16 KiB）に載る。probe は 16/16/8 chunks に抑えており、容量超過は NoMem として
  明示的に返る。より大きくするには in-place 構築が必要。
- 既知の制限: pool が ino を再利用したとき、古い VFS inode がまだ icache にあると衝突しうる。
  実運用には generation（`i_generation`）が必要。

### 10.32 Rust namespace の操作別スケーリングとメモリ増幅（ユーザ空間、macOS aarch64、2026-12-18 `[M]`）

`namespace_scale`（Vec ストア）と `namespace_scale_kernel`（chunk ストア）で 1M ファイルを作り、
create → 全 lookup → 半数 rename → 全 unlink → churn の順に各フェーズを測定した。
dirs=100 / 10k / 100k（密度は 10,000 / 100 / 10 files/dir）。単位 µs/op。

| 操作 | Vec 100 | Vec 10k | Vec 100k | chunk 100 | chunk 10k | chunk 100k |
|---|---:|---:|---:|---:|---:|---:|
| create | 0.268 | 0.893 | 2.588 | 0.371 | 0.382 | 0.211 |
| lookup | 0.256 | 0.186 | 0.090 | 0.232 | 0.206 | 0.119 |
| rename | 0.548 | 0.359 | **17.861** | 0.953 | 0.541 | 0.545 |
| unlink | 0.203 | 0.216 | 0.121 | 0.328 | 0.325 | 0.234 |
| churn | 0.181 | 0.267 | 2.942 | 0.306 | 0.420 | 0.326 |

- chunk ストアは dir 数が増えても全操作で per-op が横ばい。Vec ストアは 100k dirs で
  create 12×、rename 33×、churn 9× 遅い。原因は探索ではなく、dir ごとの小さなヒープ確保が
  散在すること（probe 数は両者で同じ）。
- probe は 1–7/op、最大 probe は 192。FNV-1a の低ビットのクラスタによるもので、平均は小さい。
- rehash: create 1M で Vec/chunk とも moves/op 0.6–1.9（償却 O(1)）。rename 時の同サイズ
  tombstone 掃除は 100k dirs で 178k 回だが、1 回が小さいため per-op は横ばい。
- buddy の arena/live（実際に割り当てた slots に対するアリーナ全体）は 1.13–1.63。
  テーブルを解放すると buddy が再利用するため、Vec ストアのように高水位を保持しない。
- unlink 後の `slots/entry` が大きいのは空になったテーブルを縮小しないため。
  job 終了時の破棄は sb/namespace ごとで、`destroy` は O(1) に近い（全体解放）。
- ino 再利用 vs 単調増加: 2,000 回の create/free churn で、再利用は 2 chunks、単調増加は
  32 chunks。再利用は churn 中のメモリを live 数に保つ。VFS は evict 中の inode を
  `I_FREEING` で待つため、free を evict_inode に限定すれば ino 再利用は安全。
  generation が必要なのは ino をマウント外へ出す場合（NFS export など）。
- **注意**: これはユーザ空間 engine の測定であり、FS 全体の性能ではない。VFS・データパス・
  カーネルメモリ管理を含む比較は §10.31 と今後の実 CI で行う。

### 10.33 1M ファイルでのカウンタ（kfs、x86_64 CI、2026-12-18 `[M]`）

1M ファイル、dirs=10,000（100 files/dir）、MEM_LIMIT=2G、IMG 8 GiB、1 run。create / read / remove 後のスナップショット。

| phase | node_find | node_probe | child_scan | scan/file | kw_bytes |
|---|---:|---:|---:|---:|---:|
| create | 1,010,001 | 1,010,001 | 198,990,000 | 199 | 192.6 MB |
| read | 変化なし | | | | |
| remove | 1,010,001 | 1,010,001 | 199,990,000 (+100M) | | 264.6 MB |

- create/read/remove を通じて node_probe = node_find（鎖の先頭で一致）。この run では inode cache が
  1M inode を保持できたため、固定ハッシュの鎖走査は read に現れない。10M read の 34× は icache が
  保持しきれない場合の iget miss と整合するが、10M での直接計測はまだない。
- child_scan は 1M でも約 2 億（create）＋1 億（remove）。密度 100 のまま files/dir に比例し、
  §10.29 の「唯一の非線形要因」は 1M でも変わらない。
- kw_bytes は 192 B/file で線形。

### 10.34 3者スケーリング再測（x86_64 CI、2026-12-18 `[M]`）

`scale.yml`、n=10k/100k、dirs=100、REPS=2、MEM_LIMIT=1G。単位 ms（2 run の値）。

| fs | n | create | read | remove |
|---|---:|---:|---:|---:|
| tmpfs | 10k | 96 / 99 | 59 / 59 | 73 / 72 |
| ext4 | 10k | 204 / 208 | 69 / 70 | 139 / 140 |
| kfs | 10k | 104 / 105 | 64 / 65 | 55 / 54 |
| tmpfs | 100k | 950 / 950 | 584 / 575 | 724 / 727 |
| ext4 | 100k | 3704 / 3012 | 1274 / 854 | 2104 / 1999 |
| kfs | 100k | 3273 / 4838 | 624 / 607 | 517 / 517 |

- create は tmpfs が最速。kfs と ext4 は同じ帯で、runner 差・run 差が大きい。
- read/remove は kfs が最速（100k remove は ext4 の約 1/4）。
- **Rust FS はこの比較にまだ入っていない**: vfs_probe のデータパスは 1 ファイルあたり 1 chunk を
  確保し、`MAX_FILES` と C の chunk registry で上限に当たる。100k ファイルの比較には
  extent の共有アリーナ（と chunk registry の拡張）が必要。§10.31 の制約を参照。

### 10.35 4者比較: ext4 / tmpfs / C kfs / Rust FS（x86_64 CI、2026-12-18 `[M]`）

`scale.yml`（n=10k/100k、dirs=100、REPS=2、MEM_LIMIT=1G、IMG 4 GiB）と、同じ dispatch の
lifecycle job（5,000 小ファイル＋8 MiB blob、N=5000、REPS=3、MEM_LIMIT=1G）。Rust FS は
vfs_probe（名前空間は Rust、データは backing file）。単位 ms。

| fs | n | create | read | remove |
|---|---:|---:|---:|---:|
| tmpfs | 10k | 114 / 113 | 62 / 61 | 82 / 83 |
| ext4 | 10k | 264 / 264 | 73 / 85 | 162 / 163 |
| kfs | 10k | 139 / 120 | 69 / 70 | 62 / 62 |
| tmpdskfs | 10k | 138 / 141 | 80 / 82 | 82 / 84 |
| tmpfs | 100k | 1090 / 1111 | 560 / 591 | 788 / 829 |
| ext4 | 100k | 3736 / 3955 | 768 / 764 | 2231 / 2231 |
| kfs | 100k | 3953 / 3618 | 651 / 647 | 576 / 578 |
| tmpdskfs | 100k | **1406 / 1408** | 787 / 781 | 831 / 831 |

lifecycle（3 rep 平均、ms）:

| fs | mount | populate | export | destroy | total |
|---|---:|---:|---:|---:|---:|
| ext4 | 9.3 | 227.7 | 14.3 | 217.0 | 468.3 |
| tmpfs | 4.0 | 163.7 | 13.7 | 24.3 | 205.7 |
| tmpdskfs | 3.7 | 184.3 | 13.3 | 138.3 | 339.7 |
| kfs | 3.3 | 152.3 | 13.7 | 736.0 | 905.3 |

**読み方**
- Rust FS の create は 100k で ext4 / C kfs の約 1/2.6–1/2.8、tmpfs の 1.3 倍。remove は tmpfs 並みで
  ext4 の約 1/2.7。ただし tmpdskfs は journal・fsync を持たない probe なので、これは上限値であり
  ext4 と同じ耐久性の比較ではない。
- lifecycle は tmpfs < tmpdskfs < ext4 < kfs の順（この run）。kfs の destroy 736 ms は
  §10.23 の x86 25.6 ms と大きく違う。backing の書き戻しと runner 差が疑わしく、1 run の値で
  順位を断定しない。
- メモリ: 4 者とも 1 GiB 予算で完走した（同一予算での成功率は同等）。cgroup 課金は異なり、
  tmpdskfs の backing page cache は cgroup ではなく global Cached に現れる（cached_kb 約 397 MB）。
  したがってメモリ使用量の優劣は主張しない。
- scale_files は create/read/remove のみで、rename・churn・並行性は含まない（§10.32 で engine 単体を測定）。

### 10.36 Rust FS 1M（実カーネル）と remove 経路の修正（x86_64 CI、2026-12-18 `[M]`）

1M ファイル、dirs=10,000、MEM_LIMIT=4G、IMG 8 GiB、1 run、`scale_files`。Rust FS は vfs_probe。

| 版 | create | read | remove |
|---|---:|---:|---:|
| 初回（tombstone 版） | 9,277 | 3,613 | **158,282** |
| backward-shift ＋ name arena 修正後 | 5,598 | 2,056 | **1,447** |

C ブリッジの内訳（修正前、remove）: `ns_unlink` 134.3 s、truncate 0.05 s、drop_file 0.05 s、
ns_close 0.02 s、VFS unlink 0。修正後は `ns_unlink` 0.25 s、truncate 0.06 s、drop 0.08 s、
close 0.02 s。

**原因と修正**
- name arena の free が唯一の全走査フリーリストを毎回舐めていた。create では mkdir と
  ファイル作成が交互に起きるため、dir 名がファイル名の穴を分断し、1M unlink で O(n²)。
  userspace の scale テストは dir を先に全部作るので再現しなかった（割り当て順序の差）。
- 修正: power-of-two のサイズクラス別フリーリスト（alloc 時に分割）。alloc/free とも O(1)。
  モデル proptest が「9 バイトのブロックを 10 バイト要求に再利用」するバグを検出し、
  長さ検査を追加した。
- 追加で linear probing の削除を tombstone から backward-shift（Knuth の algorithm R）に
  変え、削除が続いても probe 列が伸びないようにした。

**分布（実測、dmesg）**
- 100k scale（64 B ファイル）: 99,999 eviction すべて 1 extent、サイズはすべて <4K。
- lifecycle（5,000 小ファイル＋8 MiB blob、3 rep = 15,000 eviction）: 1 extent 14,997、
  2 extents 3（8 MiB blob）。サイズは <4K 14,997、<16M 3。
- 逐次書き込みは隣接 extent がマージされるため、1 MiB/8 MiB のファイルでも 1–2 extent。
  **inline 2 で通常のワークロードは足り、共有 arena が必要なのは断片化した更新パターンだけ**。
  空ファイルはデータ管理領域を持たない（`FileExtents` は len=0 の inline）。

**注意**: runner の速度差が大きく（同じ 100k create が 1,449 ms と 668 ms）、絶対値は run 間で
比較しない。1M の remove 修正前後は同一条件・同一 runner ではないが、カウンタの内訳が
134 s → 0.25 s と直接示している。

### 10.37 小ファイルのディスク使用量（x86_64 CI、2026-12-18 `[M]`）

`scale.sh` に `du` ベースの disk 列を追加。100k ファイル × 64 B（論理 6.55 MB）、create 直後。

| fs | 割当 KB | B/file | 空間増幅 |
|---|---:|---:|---:|
| tmpfs | 400,000 | 4,096 | 61× |
| ext4 | 386,048–421,300 | 3.95–4.31 KB | 59–64× |
| tmpdskfs | 396,632 | 4,059 | 61× |
| kfs (C) | 18,736 | 187 | 2.8× |

- Rust FS は ext4 / tmpfs と同じ 4 KiB ブロック割り当て。C kfs だけがログへ密に書くため 2.8×。
- 小ファイル payload を密に詰めれば 61× を下げる余地は大きい。ただしこれは実ワークロードでの
  必要が確認されるまで実装しない（方針どおり、まず測定のみ）。

### 10.38 実ワークロード: git（x86_64 CI、2026-12-18 `[M]`）

`fs_workloads.sh` で `workloads.sh git` を各 FS 上（`CI_OS_WORK` をマウント内）で実行。
合成リポジトリ 10k ファイル。MEM_LIMIT=1G、1 run。単位秒（elapsed）。

| fs | clone | status | checkout | worktree | worktree-remove |
|---|---:|---:|---:|---:|---:|
| ext4 | 0.98 | 0.28 | 4.04 | 0.99 | 0.23 |
| tmpfs | 0.68 | 0.34 | 0.54 | 0.44 | 0.11 |
| kfs (C) | 0.73 | 0.56 | 0.53 | 0.45 | 0.08 |
| tmpdskfs | 1.24 | 0.68 | 0.81 | 0.73 | 0.08 |

- Rust FS は git を全ステップ完走（exit 0）。このために rename、呼び出しごとの直列化、
  読み取り専用 page cache（mmap）を追加した。
- clone は tmpdskfs が最も遅く、status も遅い。checkout は ext4 の 4.04 s に対して 0.81 s だが、
  1 run で runner 差・writeback の影響も大きく、順位は断定しない。
- これは journal / fsync を持たない probe の上限値で、ext4 と同じ耐久性の比較ではない。
- C kfs は回帰確認用として同じ表に残した。

### 10.39 可変長 payload 配置（Rust FS、x86_64 CI、2026-12-18 `[M]`）

direct データパスを byte 粒度にした: 書き込み範囲をそのまま 8-byte 整列で backing file に
追記し、4 KiB ブロック単位の前提を撤廃（cached/LRU 経路は比較用にブロック単位のまま）。
書き込みは VFS 呼び出しごとに 4 KiB バッファで集約し、backing write は 1 回。

100k ファイル × 64 B、create 直後の割当:

| fs | KB | 増幅 |
|---|---:|---:|
| **tmpdskfs** | **6,252** | **1.0×** |
| kfs (C) | 18,736 | 2.8× |
| ext4 | 403,968 | 61× |
| tmpfs | 400,000 | 61× |

- データパスのカウンタ（100k ファイル）: `write_calls=100,000 write_bytes=6,400,000`、
  `read_calls=100,000 read_bytes=6,400,000`、`alloc_bytes=6,400,000`、extent 数 99,999。
  書き込み・読み出し増幅とも 1.0、割当の無駄なし。C 版の 2.8× を下回る。
- コピー回数: write は user→kbuf と kbuf→page cache の 2 回、read はその逆の 2 回。
- メモリ（100k、create 後）: cached 6 MB、slab 31 MB、SReclaimable 15.8 MB。
  cgroup peak は sampling のため 0 と出るので、メモリは slab/cached で読む。
- 空ファイルはデータ管理領域なし、1 extent のファイルは inline。全ファイル 1 extent なので
  共有 arena は未使用（断片化した更新パターン用の保険）。
- 注意: journal のない probe の数値で、耐久性の比較ではない。

### 10.40 実 OSS リポジトリの CI: ripgrep（x86_64 CI、2026-12-18 `[M]`）

`fs_workloads.sh` + `workloads.sh git-oss`。https://github.com/BurntSushi/ripgrep を depth 1 で
cloneし、status / checkout / `cargo build` / `cargo test --no-run` を各 FS 上で実行。
MEM_LIMIT=1G、IMG 2 GiB、1 run。単位秒。

| fs | clone | status | checkout | build | test --no-run |
|---|---:|---:|---:|---:|---:|
| ext4 | 0.49 | 0.01 | 0.02 | 13.86 | 6.67 |
| tmpfs | 0.41 | 0.01 | 0.02 | 12.01 | 6.42 |
| kfs (C) | 0.42 | 0.01 | 0.02 | **exit 101** (2.19) | **exit 101** (2.93) |
| tmpdskfs | 0.43 | 0.01 | 0.00 | **30 分で未完了** | 未実行 |

**tmpdskfs の原因（dmesg）**: `rust-lld` が出力ファイルを MAP_SHARED の書き込み可能 mmap で開き、
write fault が `filemap_page_mkwrite` → `folio_mark_dirty` → `mapping->a_ops->dirty_folio`（NULL）
を呼んで RIP 0 の oops を繰り返す。読み取り専用 mmap は動くが、linker のような writable mmap には
page cache の書き込み経路（dirty_folio と writepages）が要る。tmpdskfs の build が終わらないのは
このためで、FS の I/O 速度の問題ではない。

- C kfs の cargo 失敗は別件（回帰確認用で、C 版は凍結）。
- これは journal のない probe の測定で、耐久性の比較ではない。
- 証拠 artifact: run 50210002549 の `fs-workloads`（dmesg-runner.txt に rust-lld の oops）。

### 10.41 Writable MAP_SHARED mmap（Rust FS、x86_64 CI、2026-12-18 `[M]`）

`vfs-probe.yml` x86_64、run 50222287087（direct / lru4 / lru16 の 3 modes すべて成功）。

**原因と修正**
- §10.40 の rust-lld oops: write fault が `folio_mark_dirty` → `a_ops->dirty_folio`（NULL）を呼ぶ。
  a_ops に `dirty_folio = filemap_dirty_folio` と `writepages`（dirty folio を `tmpdskfs_write` で
  データパスへ書き戻す）を追加した。
- `write_begin` / `write_end` は不要。buffered write は `tmpdskfs_write_iter` を通り
  `generic_perform_write` を使わず、mmap fault が呼ぶのは `read_folio` / `dirty_folio` /
  `writepages` だけである（実装前に呼び出し経路を確認）。
- dirty folio を作っても kernel が `writepages` を呼ばなかった。原因は nodev superblock の
  bdi が `noop_backing_dev_info` で `BDI_CAP_WRITEBACK` を持たず、`mapping_can_writeback()` が
  false だったこと。`super_setup_bdi()` を `fill_super` で呼んで修正した。
  （function_graph で `filemap_write_and_wait_range` → `filemap_writeback` が
  `do_writepages` を呼ばないことを確認して特定した。）
- `ftruncate` は VFS の i_size と page cache だけ更新し、Rust extent map と namespace size を
  置き去りにしていた。`setattr` を実装して extent map を truncate し namespace size を更新する
  （linker は出力を mmap する前に ftruncate する）。

**検証（run.sh の assertion、3 modes 共通）**
- MAP_SHARED write → msync なしの `read()` が新データを返す。
- MAP_SHARED write → `msync` → `read()`。
- `write()` → mmap read（逆方向）。
- ftruncate で拡張 → hole はゼロ、tail page への mmap write → `read()`。
- `drop_caches` 後もファイル内容が一致（namespace の size が正しい）。
- write 後の page cache 無効化: invalidated=2、busy=0。

**注意**
- journal のない probe。mmap の書き戻しは folio 単位（4 KiB）なので、小さな mmap write でも
  4 KiB をデータパスに書く。1 MiB の cp/cmp は direct 9/1 ms、lru4 9/2 ms、lru16 9/2 ms
  （1 run で、性能の結論ではない）。

### 10.42 実 OSS CI 再実行: ripgrep（Rust FS、x86_64 CI、2026-12-18 `[M]`）

run 50222987836 の `fs-workloads` artifact。`FS_LIST=tmpdskfs MODE=git-oss`、MEM_LIMIT=1G、
IMG 4 GiB、1 run。runner は 7.0.0-1018-aws。§10.40 で 30 分未完了だった同じ workload。

| step | elapsed | exit |
|---|---:|---:|
| clone | 0.52 s | 0 |
| status | 0.01 s | 0 |
| checkout | 0.01 s | 0 |
| cargo build | **12.81 s** | 0 |
| cargo test --no-run | **4.85 s** | 0 |

- build の未完了は 2 つの別々の原因だった: writable mmap（§10.41）と、create 時に VFS の
  mode を無視して全 regular file を 0644 にしていたこと。後者で cargo が直前に作った
  build script の exec が EACCES（exit 101）になっていた。mode は namespace の node に
  保存するようにした（u16、既存の padding に収まり node は 48 bytes のまま）。
  drop_caches 後に chmod 済み script を再 exec する回帰テストも vfs-probe に追加し、
  run 50248176873 が 3 modes すべて成功。
- 参考（§10.40、別 run）: ext4 13.86 / 6.67 s、tmpfs 12.01 / 6.42 s。
  runner が違うため順位は断定しない。
- データパス（mount 全体、dmesg）: write_calls=219,356、write_bytes=880,357,473、
  alloc_bytes=880,365,624（書き込み増幅 **1.0**）、read_calls=309,338、
  read_bytes=1,192,237,098、extents=25,523（3,756 files、spilled 362）。
  write 後の page cache 無効化は busy=0。
- journal のない probe の値で、耐久性の比較ではない。

### 10.43 4 FS × 4 メモリ上限 × 5 反復の ripgrep CI 行列（x86_64 CI、2026-12-18 `[M]`）

`fs-matrix.yml` + `experiments/bench/fs_matrix.sh`。ripgrep 3e85c6c（同一 commit）、
rustc/cargo 1.100.1、5 反復、cell ごとに `memrun.sh` の cgroup 上限、実行順は seed で
ランダム化。各 cell は mount → clone（ローカル参照 repo から同一 bytes）→ clean build →
1 ファイル変更後の incremental build → `cargo test --no-run` → sync/umount（export）→
rmmod/イメージ削除（destroy）。1 メモリ上限につき 1 job なので、上限内の 4 FS は同一
runner、上限間は runner が異なる（絶対値を横断比較しない）。

成功数と、成功した cell だけの中央値（秒）:

| mem | fs | 成功 | clean | incremental | test | cell total |
|---|---|---:|---:|---:|---:|---:|
| 512M | ext4 | 1/5 | 12.61 | 2.44 | 6.92 | 22.2 |
| 512M | tmpfs | 0/5 | - | - | - | 10.6 |
| 512M | tmpdskfs | 1/5 | 12.84 | 2.85 | 8.16 | 25.8 |
| 512M | kfs | 0/5 | - | - | - | 6.0 |
| 1G | ext4 | 5/5 | 8.55 | 0.46 | 4.64 | 13.9 |
| 1G | tmpfs | 5/5 | 8.33 | 0.46 | 4.55 | 13.5 |
| 1G | tmpdskfs | 5/5 | 8.50 | 0.49 | 4.64 | 13.9 |
| 1G | kfs | 0/5 | - | - | - | 4.4 |
| 2G | ext4 | 5/5 | 12.33 | 0.73 | 6.44 | 20.0 |
| 2G | tmpfs | 5/5 | 12.24 | 0.66 | 6.42 | 19.6 |
| 2G | tmpdskfs | 5/5 | 12.41 | 0.73 | 6.48 | 20.5 |
| 2G | kfs | 0/5 | - | - | - | 6.1 |
| 4G | ext4 | 5/5 | 7.83 | 0.47 | 4.12 | 14.3 |
| 4G | tmpfs | 5/5 | 7.79 | 0.49 | 4.01 | 12.7 |
| 4G | tmpdskfs | 5/5 | 7.98 | 0.51 | 4.24 | 15.0 |
| 4G | kfs | 0/5 | - | - | - | 4.8 |

run: 512M 50309001686、1G 50309011998、2G 50309022351、4G 50309032203。
strace プロファイル（1G、1 反復）は 50308997453 で、時間の表には入れない。

**プロファイルで分かったこと（修正前 → 修正後）**
- 最初の行列では Rust FS は clean/test で 6–12%、incremental で約 3 倍遅かった。
- incremental build を strace すると、Rust FS は read 16,919 / write 15,757 回で、
  ext4 の 1,429 / 1,009 回の約 12 倍。execve はどちらも 21 回でコンパイル対象は同じ。
- 内訳: `copy_file_range` と `sendfile` が 743 回ずつ失敗し、cargo が hard link できない
  artifact を userspace コピーにフォールバックしていた。ext4/tmpfs は hard link が成功する。
  Rust FS の namespace には `link()` が既にあり、VFS に接続していなかっただけだった。
- 副次的に `st_blksize` が 1 だった（nodev superblock の `s_blocksize_bits = 0`）。
  PAGE_SIZE にしたが、単独では syscall 数が変わらなかった（read 16,919 のまま）ので、
  計測された差の原因ではない。
- 修正後の strace: read 1,429 / write 1,010、copy_file_range・sendfile は 0。

**資源（1G–4G、5 rep 中央値）**
- CPU user 時間は 4 FS で同一（1G 32.8 s、2G 45.5–46.0 s、4G 28.1 s）。system 時間は
  Rust FS がわずかに多い（1G 4.9 vs ext4 4.5 s、2G 9.3 vs 8.7 s、4G 7.0 vs 6.3 s）。
- 物理書き込み: Rust FS 1.35–1.39M sectors、ext4 1.19–1.35M。データパスのカウンタは
  write_bytes ≈ alloc_bytes（増幅 1.000）で、差は追記型配置と folio 単位の mmap 書き戻し。
- PSI io (some): Rust FS 72 / 159 / 1,676 ms、ext4 197 / 217 / 2,012 ms（1G/2G/4G）。
  PSI cpu は同程度、PSI memory は小さい。
- 512M: すべての FS がほぼ失敗する（ext4 1/5、tmpdskfs 1/5、tmpfs 0/5 で OOM 5–8 回、
  kfs 0/5 は cargo 101）。前回の tmpdskfs 4/5 は再現せず、この上限は不安定。成功 cell の
  cgroup peak は上限に張り付くので、メモリの優劣の根拠にしない。
- kfs は全上限で 0/5（C 版は凍結、別件）。

**判断**
- 1G 以上では Rust FS と ext4/tmpfs の差は 5 rep のばらつきと同程度で、確認された性能差は
  ない（4G incremental の約 40 ms だけ IQR を超えるが、2G では向きが逆）。
- 見かけの大きな負けは FS のデータパスではなく、`st_blksize` という VFS メタデータと、
  未実装の hard link が原因だった。
- 方針どおり、ロックフリー化・独自キャッシュ・追加のデータ構造には着手しない。

### 10.44 FS 依存の実 workload: pnpm と agent（x86_64 CI、2026-12-18 `[M]`）

`scale.yml` + `fs_workloads.sh`、FS_LIST="ext4 tmpdskfs"、MEM_LIMIT=1G、IMG 4 GiB。
単位秒、`time -v` の elapsed。pnpm は 4 run（初回 50325162816 ＋ 反復
50330781173 / 50330792912 / 50330805271）、agent は 1 run（50318832623）。

| workload | ext4 | tmpdskfs | 備考 |
|---|---:|---:|---|
| pnpm install cold | 1.78（4 run 中央値） | **0.35** | 各 run の比は 3.8–7.9 倍 |
| pnpm install warm | 0.10 | 0.10 | node_modules 削除後、差なし |
| agent list | 0.00 | 0.00 | |
| agent grep | 0.02 (exit 1) | 0.02 (exit 1) | 一致なしの exit 1 で FS 失敗ではない |
| agent read 5000 files | 0.05 | 0.06 | |
| agent edit 200 files | 0.02 | 0.02 | |

- pnpm cold の各 run: ext4 1.54 / 1.66 / 1.89 / 2.09、tmpdskfs 0.24 / 0.33 / 0.37 / 0.41。
  比は run ごとの runner が違うため中央値で 5.1 倍。方向は再現し、大きさは 4–8 倍で振れる。
- pnpm の書き込み（File system outputs）は全 run で ext4 301,776 blocks、
  Rust FS 49,944 blocks（一定）。ツリーは 1,192 files / 29 dirs / 25 MB。
- 最初の pnpm 実行（run 50318821327）は symlink 未対応の EPERM で exit 1 だった。
  symlink を VFS に接続した後の値。
- agent は同等。pnpm cold の差は small file の密配置（書き込み量 1/6）と journal なしが
  候補だが、機構の分離はまだしていない。

### 10.45 P1 checkpoint の実カーネル利用と cache restore 比較（x86_64 CI、2026-12-19 `[M]`）

**checkpoint の検証**: `vfs-probe` run 50464993069（最終コード; 初回は 50461464677）が成功。`tmpdskfs_checkpoint=<path>` で
mount 時に image を復元し、umount 時に書き出す。3 回 mount して、
`d/e/f` の内容、symlink、mode 0640、hard link の nlink が復元され、
復元後の追記・unlink・新規作成が次の mount でも見えることを確認した。
mmap、writable mmap、truncate、並行 create/write/unlink の回帰も同じ run で通っている。

- 復元する state: namespace の全 store（nodes / tables / names）、node free list、
  buddy の free head と total、name arena の free head、FILES、file free list、
  共有 extent arena（free head / bump / live）、`NEXT_BLOCK`、`DATA_NEXT`。
- **隠れた O(n) はない**: allocator は free head 等のスカラだけを復元し、全ファイルを
  走査しない。mount のコストは image の読み込み O(image bytes) と chunk ポインタ設定
  O(chunks)（node は 85 files/chunk）。最初のアクセスに移す処理はない
  （first_access は ext4 と同値）。
- image は vmalloc で確保し、復元後の store が直接参照する。rmmod 時に namespace を
  捨てた後に解放する。復元に失敗した mount は image を解放して失敗する。
- COW 失敗時は元の chunk を書き換えず、その変更だけを失敗させる（image のデータは
  保全される）。境界は magic/version、総長、section の tag/順序/範囲、store の
  slots/len/alignment/容量、arena の free head ≤ total、bump ≤ mem.len で検証する。
- 制限: probe は 1 module = 1 namespace なので、同時 mount 間の隔離ではなく
  逐次 mount 間の復元を検証している。

**cache restore 比較**: `cache-restore.yml` + `experiments/bench/cache_restore.sh`。
10,000 files / 約 130 MB のツリー、MEM_LIMIT=4G、各 method を cgroup 上限つきで実行。
3 run（50461994356、50462217876、50462223010）の中央値、単位 ms。

| method | image bytes | backing | mount | restore | first access | scan | update | umount | peak MB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| ext4 + tar | 125.7M | - | 5 | 324 | 2 | 207 | 16 | 3,831 | 578 |
| ext4 + zstd tar | 0.46M | - | 7 | 394 | 2 | 210 | 16 | 829 | 296 |
| EROFS | 120.5M | - | 452 | - | 2 | 381 | - | 628 | 391 |
| EROFS + OverlayFS | 120.5M | - | 4 | - | 2 | 446 | 63 | 7 | 158 |
| **Rust FS + checkpoint** | **1.62M** | 119.6M | **2** | - | 2 | 239 | **11** | **37** | **138** |

- end-to-end（mount＋restore＋scan＋update＋umount）: Rust FS 289 ms、ext4+tar 4,383 ms、
  ext4+zstd 1,456 ms、EROFS 1,461 ms、EROFS+OverlayFS 519 ms。
- Rust FS の mount は image 1.62 MB を読むだけで、10,000 files の構築をしない。
  image 生成（tar 展開＋sync＋umount＋checkpoint 書き出し）は 775 ms で 1 回だけ。
  tar / zstd / mkfs.erofs の生成時間はこの run では測っていない（測定区間外）。
- 公平性の注意: Rust FS の restore は準備済み backing（119.6 MB）を再利用する。
  cache からデータも転送するなら image は checkpoint＋backing ≒ 121 MB で、
  ext4+tar 125.7 MB・EROFS 120.5 MB と同程度。zstd の 0.46 MB はテストデータが
  極端に圧縮しやすいためで、一般化しない。優位性の主張は「転送量」ではなく
  「per-file の展開・作成を省略できること」にある。
- 1 回目と 2 回目以降で runner が異なる（scan の絶対値が約 2 倍違う）。同一 run 内の
  相対比較だけを読む。OverlayFS は 3 run 中 1 run が mount 失敗で、中央値は 2 run。

### 10.46 共有 image からの clone（Rust namespace engine、ユーザ空間、macOS aarch64、2026-12-19 `[M]`）

`crates/tmpdskfs-engine-kernel/tests/clone.rs`。100k files（200 dirs × 500）、namespace image
8.34 MB を 1 つ作り、同じ image を複数の Namespace が直接参照する。

| 項目 | 結果 |
|---|---:|
| 64 clones の生成 | 5 ms |
| clone あたりの追加 chunk | 7 chunks（28 KiB、index のみ） |
| image を全コピーした場合 | 64 × 8.34 MB = 534 MB |

- 隔離: clone0 で create、clone1 で unlink、clone2 で rename。base と他の clone は影響を
  受けず、image の digest も不変（COW）。
- 変更率と COW chunk: 0% 0、1%（1000 files）12 chunks、10% 118、100% 1,179
  （node 全体のコピー相当）。変更量に比例し、image サイズには比例しない。
- 範囲: namespace のみ。ファイルデータの extent COW と、実カーネルの複数 mount 間隔離は
  未実装（現 probe は 1 module = 1 namespace）。性能の結論ではなく engine の性質。

### 10.47 SIMD 監査と scalar / SWAR / auto-vec / explicit SIMD の比較（2026-12-19 `[M]`）

**監査**
- vfs_probe の Rust は Makefile から直接 rustc を呼ぶ。flags は opt-level=2、
  codegen-units=1、debug-assertions=off、panic=abort、`-Z plt=yes` で、
  target-cpu/target-feature の指定はなかった（今回の修正まで）。
- Linux カーネル本体は x86_64 で `-mno-sse -mno-mmx -mno-sse2 -mno-3dnow -mno-avx
  -mno-sse4a`、Rust にも `-Ctarget-feature=-sse,...,-avx2` を渡す。arm64 の C は
  `-mgeneral-regs-only`（mainline の arch Makefile）。
- 生成コード（x86_64-unknown-none、14,622 命令）: xmm/ymm/zmm を使う命令は **0**。
  自動ベクトル化は起きていない。
- 生成コード（aarch64-unknown-none、15,278 命令）: NEON 命令 **90**。すべて
  movi/stp/str/ldr の q レジスタで、構造体のゼロ初期化とコピー。データループの
  ベクトル化ではない。`-C target-feature=-neon` で 0 になることを確認し、Makefile に
  両 arch のフラグを追加した（arm64 で kernel_neon_begin/end なしの NEON はユーザの
  FP state を壊す）。
- AVX2/AVX-512: カーネルは AVX/AVX2 を無効にしてビルドし、AVX-512 は
  kernel_fpu_begin でも状態管理されないためカーネルコードでは使えない。
  arm64 は NEON を kernel_neon_begin/end の内側でのみ、SVE は使えない。
- SIMD の開始・終了コスト: x86 は kernel_fpu_begin/end（XSAVE/XRSTOR、AVX 有効時は
  数百 cycle 程度）、arm64 は kernel_neon_begin/end（FPSIMD の save/restore、
  数十〜百 cycle 程度）`[F]`。1 操作単位ではこれが支配的になる。

**実験**（userspace、macOS aarch64、`experiments/bench/simd_audit.rs`、7 回の中央値、GB/s）

| kernel | variant | L2 256 KiB | streaming 64 MiB |
|---|---|---:|---:|
| bitmap scan | scalar | 25.8 | 42.2 |
| | SWAR | 25.9 | 48.9 |
| | auto-vec | 25.6 | 51.5 |
| | explicit NEON | 10.3 | 25.0 |
| bulk hash | scalar | 0.34 | 0.76 |
| | SWAR | 11.9 | 23.3 |
| | auto-vec | **16.0** | **27.2** |
| | explicit NEON | 8.0 | 14.3 |
| checkpoint sum | scalar | 0.75 | 1.52 |
| | SWAR | **40.1** | 56.3 |
| | auto-vec | 31.8 | **57.6** |
| | explicit NEON | 12.0 | 25.0 |

1 操作単位: extent search 35.6 Mops/s（scalar）vs 35.3（branchless）、hash probe
1163.9 Mops/s（scalar）vs 1203.5（SWAR、+3% はノイズ内）。

**結論**
- bulk 処理は auto-vectorization が最良か同等。素朴な explicit NEON は auto と
  SWAR に負けた。SWAR は直列ハッシュ・チェックサムで特に有効。
- 1 操作単位（extent search、hash probe）は dependent load/branch が支配的で、
  SIMD の余地がない。カーネルでは begin/end コストも加わるため、なおさらである。
- よって新しい SIMD 機構は採用しない。メモリ依存カーネルの数値は run 間の振れが
  大きい（同一 variant で 2 倍近く）ので、同一 run 内の比較だけを読む。

## 11. 結果の解釈ルール

- 差が IQR より小さいものは「差なし」と判定する。
- ext4 との比較だけでなく、tmpfs（メモリ上限）と FUSE（実装経路）も示す。
- end-to-end の改善と、マイクロベンチの改善が食い違う場合は end-to-end を優先する。
- 性能が改善しても意味論テスト（git/npm/cargo/tar）が通らなければ不採用。
