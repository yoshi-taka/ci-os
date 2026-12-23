# REQUIREMENTS

最終更新: 2026-12-22
状態: 要件の再整理（新機能の設計・実装は行わない）。正式名称 **tmpdskfs（Temporary Disk File System）**（2026-12-22 改名。下の計測記録の旧名は計測当時のもの）。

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

## 2.1 FS 本体性能と補助機能の区別

評価と主張は、常に次の二つを分けて記録する。

| 区分 | 対象 | 評価に含めるもの | 評価に含めないもの |
|---|---|---|---|
| **FS 本体性能** | 通常のマウント（checkpoint / clone なし）上のファイルシステム操作そのもの | create / open / stat / read / write / unlink / rename / readdir、小〜大ファイル、ファイル数・並列度スケール、同一メモリ予算、CPU/cycles/instructions/キャッシュ・TLB、ディスク使用量・物理 I/O・書き込み増幅、npm/pnpm/cargo などの実ワークロード | Action 起動、module 配布、checkpoint 生成/転送、clone 生成、Clear/Release、post cleanup |
| **補助機能** | Workspace 管理、Instant Clone、Checkpoint/Restore、Action 化、module 配布 | 上記補助機能の時間・メモリ・回収・安全性 | FS 本体の read/write/meta 操作性能としての主張 |

- Action 化や Workspace 複製（生成・破棄・restore）の優位を、FS 本体性能の優位として
  計上したり代替したりしない。
- Phase 1 の完了条件（§11）は補助機能と導入・回収の成立条件であり、
  FS 本体の性能評価を完了させたものではない。
- 以後の比較表・commit message・文書では、どちらの区分の結果かを明示する。
  checkpoint / clone を含む測定は、含むことを明記し、FS 本体の操作性能の表に
  混ぜない。
- FS 本体の比較対象は少なくとも ext4 と tmpfs とし、通常の FS 操作を独立して測る。

## 2.2 Workspace lifecycle（中心抽象化）

Workspace を VM の launch / reset / terminate に対応する状態機械として扱う。

| 操作 | 意味 | 現行の実装 |
|---|---|---|
| Allocate | 空の Workspace を確保 | 空 backing への mount、`Ctx` とルート namespace のみ確保 |
| Restore | image から復元 | checkpoint 付き mount（chunk 参照のみ、file copy なし） |
| Clone | 共有 image から複製 | clone mount + private backing + COW |
| Clear | 論理破棄 | `put_super`。`tmpdskfs_defer_release=1` では retired list へ O(1) で移動 |
| Release | 物理回収 | release kthread が ctx 破棄、private の unlink、image ref の detach |

- Allocate / Clear / Release はファイル数に比例する処理を可能な限り持たない。
  空 Workspace は `Ctx`（5,992 B）とルート namespace chunk だけを確保し、
  データとディスクは必要になった時点で確保する。
- Clear / Release はファイル単位の削除ではなく Workspace 単位の状態破棄を
  基本とする。
- 論理破棄（Clear）と物理回収（Release）を分けて測る。測定は
  `tmpdskfs_release_pending` と `tmpdskfs_release_total_ns`（module parameter）で行う。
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

FS 本体性能の根拠は §12 と `research/fs-body.md`（checkpoint/clone なし）を使う。
下の R5 と R1/R3 の workspace/clone に関する記述は補助機能の根拠であり、
FS 本体性能の到達根拠には使わない。

| 要件 | 現行の機構 | 状態 | 根拠 |
|---|---|---|---|
| R1 | pool/chunk namespace、名前 arena、buddy ディレクトリ表、extent map、VFS ブリッジ | **一部（FS 本体）** | FS 本体: 4K create/rename/unlink/read は ext4 より速く、1k→1M のスケールも flat（create 0.11× ext4）。一方 64 KiB 以上の read/write は ext4 の 1.9–9.1×遅く、1M readdir は ext4 の 2.37×遅い（§12）。workspace 生成 43 ms は補助機能の値 |
| R2 | base/private backing file、file page cache、direct data path | **達成** | データは backing file 上に dense 配置。FS 本体の disk 使用/write amp は §12（4K 以上で 1.00–1.04×）。metadata は揮発（永続化なし） |
| R3 | 48 B node、密な inode 番号、共有 checkpoint image、`Ctx` 5,992 B、chunk 単位 COW | **一部** | FS 本体: 3.2 MB の 64B×50k files は tmpdskfs 3.2 MB（RAM 実装 tmpfs 204.8 MB、ext4 206 MB）。200 MB working set は 128M cgroup で完走（tmpfs は OOM、ext4 の 2.3×速い）。ただし 4G で peak 268 MB と tmpfs 252 MB に近く、cargo では tmpfs より 376 MB 高い。workspace 222 MiB 等は補助機能の値 |
| R4 | per-ctx lock、4 KiB data path、SIMD なし | **一部** | FS 本体: 4 KiB warm read/write は ext4 より速いが tmpfs の 1.2×/1.9×。大ファイル read/write は 2 copy・per-4K lock で遅く、16 thread の create/read/write スループット倍率は 2.5–4.9×（ext4 5.1–7.0×、tmpfs 5.0–10.3×）。CPU・帯域の専用測定と PMU cache/TLB は未達（§12） |
| R5 | Workspace lifecycle（Allocate/Restore/Clone/Clear/Release）、private backing、Clear と Release の分離 | **達成（補助機能）** | mount 3 ms、Clear 2 ms（in-kernel 3 µs）、Release 合計 100 µs。100 回・10,000 回反復で alloc p50 1.9–2.0 ms（p99 2.3 ms）、約 250 workspace/s、mount 失敗 0、max_pending 0。0/10k/100k/1M sweep は完了（§11）。FS 本体性能には計上しない |
| R6 | VFS: read/write、mmap、truncate、rename、unlink、hardlink、symlink、mode、readdir | **一部** | ripgrep の `cargo build`、npm ci、pnpm install、cargo clean/incremental/test が FS 本体評価で完走（3/3）。外部 conformance（xfstests fsx 3×20k ops、fsstress、pjdfstest）は x86_64/arm64 で supported surface 0 失敗、ext4 control と一致（2026-12-23）。`user.*`/`trusted.*` xattr、overlayfs upper、O_TMPFILE、fallocate punch を実装。immich workload（checkout/install/build/server unit test）を追加。fifo/socket/device node、O_DIRECT、2 GiB 超 offset、`security.*` xattr、go の通し確認は未対応または未測定 |
| R7 | mount ごとの namespace/data、base の read-only、COW 失敗時の旧データ保持、per-ctx lock | **達成** | 64 同時 mount で隔離・hash 不変・部分上書き・COW 失敗を確認（補助機能の clone 経路）。通常 mount の参照寿命・回収は §11 |

## 7. 評価指標の現状

§12 に FS 本体（checkpoint/clone なし）の再評価を追加した。M1/M4/M5/M6 の
FS 本体に関する値は §12 と `research/fs-body.md` を参照。

| 指標 | 状態 | 備考 |
|---|---|---|
| M1 | 一部 | 合成 tree と Cargo build は測定。複数 workload の同一条件比較は未完 |
| M2 | 達成 | 512 MiB–4 GiB。512 MiB で W=32、1 GiB で W=64 |
| M3 | 達成 | 64 mount（ctx 上限）。1 GiB で 64 workspace |
| M4 | 一部 | OSS build の user/sys と rdtsc cycles/op を記録（§12）。ハードウェア PMU が GitHub-hosted runner で非公開のため L1/L2/LLC/TLB miss・instructions/op は未測定。FS 間の分離比較は §12 |
| M5 | 一部 | cgroup peak と image を別掲。合算した総 DRAM の比較表は未作成 |
| M6 | 一部 | FS 本体の disk 使用・物理 write・write amp は §12。clone matrix は補助機能側で記録 |
| M7 | 達成 | COW 増幅 1.00×、private backing は変更バイトと同量 |
| M8 | 一部 | module build 約 8–10 s、insmod 4–11 ms、image 1.6 MB (10k)〜164 MiB (1M) |

## 8. 不要・実験として切り離す機構

以下は製品の必須要件に含まれない。コードを消すかは別途判断するが、
完成条件の評価には含めない。

| 対象 | 分類 | 理由 |
|---|---|---|
| `lazyfs`、`cache_access.py`、`cache_overlap.py`、`range_server.js`、`lazy_restore.sh`、cache-access / lazy-restore workflow | Lazy Restore 実験 | 要件で「独立した実験機能、FS 本体の完成条件に含めない」と明記 |
| `build_dir=`（directory 直読 ingest） | 実験・既定で無効 | 断続的な D state hang。tar-ingest を既定にする |
| LRU data path（`tmpdskfs_mem_blocks`、`BlockStore`、lru4/lru16） | 比較用 | direct path で R2 は満たす。LRU は代替案の測定用 |
| `kfs_trace`、STOP_AFTER/SECTIONS、DROP_CACHES、複数 build mode の同時実行 | デバッグ用 | 製品機能ではない |
| `fusefs`、`extent_bench`、`meta_layout`、`cargo-trace`、`feasibility`、`scaling` などの旧 experiment | 製品外 | 過去の探索。要件対応に寄与しない |
| clone matrix / cache lifecycle の詳細な測定行列 | 評価用 | M1–M8 の測定インフラ。製品コードではない |

## 9. 実用化までに必須の残作業

要件に紐づくものだけを残す。

1. **R3 / M5**: 共有 image（cgroup 外）を含めた総 DRAM の比較表を作る。
   build 主体で OverlayFS よりメモリを使う原因（private backing の page
   cache）を定量化し、必要なら削減する。
2. **R4 / M4**: CPU 時間とメモリ帯域を測定する。測定なしに最適化しない。
3. **R6**: git、cargo build/test、pnpm install、go build を tmpdskfs 上で通す。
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

性能の記録は §2.1 の区分（FS 本体性能 / 補助機能）を必ず明記する。
補助機能の測定値は FS 本体の性能値として引用しない。

## 11. Phase 1 完了条件と現状（GitHub-hosted Linux x86_64）

最終更新: 2026-12-20
状態: **Phase 1 完了**。全条件を満たしたため release candidate
`v0.1.0-rc1` を作成した。生データは `results/phase1/`、実行ログは各 run の
GitHub Actions artifact に残す。

| 条件 | 状態 | 根拠（実測値・CI run） | 適用限界 |
|---|---|---|---|
| 別リポジトリから Action を導入可能 | **達成** | `yoshi-taka/tmpdskfs-action-test` から `uses: yoshi-taka/tmpdskfs@instant-clone-kernel` で run `50621881475` の 11/11 ジョブ成功。prebuilt hit 8/8（`7.0.0-1020-azure` 7、`7.0.0-1018-aws` 1）、`module-source=prebuilt`。rustc と kernel headers を隠したジョブも成功（total 274.2 ms）。fallback と未対応 kernel も同 run で成功 | 自動取得は Action が `yoshi-taka/tmpdskfs` のときだけ有効。既定で対象は Linux x86_64。arm64 は未検証（parked） |
| 非対応環境で既存データを壊さず fallback | **達成** | 同 run `50621881475` で非空 mount point は `mounted=false / fallback=true / module-source=fallback`、既存ファイル維持。未対応 kernel `6.8.0-1077-azure` は asset 404 の後に安全に fallback（module 未ロード）。self-test run `50621883838`（5/5）で非空 mount point、既存 backing の SHA-256 不変、post cleanup が自分の tmpdskfs mount だけを解除し tmpfs には触れないことを確認 | fallback 時は通常の runner FS 上でジョブが続く。mount point が非空なら中身は見えない（隠さない） |
| 導入時間が性能上の利点を打ち消さない | **達成** | prebuilt 経路の実測: run `50621757003` total 500.6 ms（download 435.9 / verify 21.5 / insmod 12.2 / mount 10.2、Sigstore 検証 2.9 ms）; run `50621795535`（aws kernel）424.0 ms（362.2 / 19.4 / 12.7 / 10.2）; run `50621832065` 597.0 ms（514.2 / 27.1 / 14.2 / 14.9）。8 runner 同時 run `50621881475` は total 344.5–630.3 ms（中央値 435.2 ms、verify 14.5–30.2 ms）、全件 1 秒未満。release は run `50619528162` が azure/aws 両 kernel の `.ko` + `.sha256` + `.attestation.jsonl` を公開。prebuilt 経路は rustc/headers/make 不要で、`gh` CLI も使わず Node crypto で DSSE・Fulcio 証明書鎖・workflow SAN・`github-hosted`・Rekor SET・subject SHA-256 を検証 | download が時間の大半を占める（回線が遅い環境では 1 秒を超えうる）。module-release が未公開の kernel は source build（約 16.6 秒、run `50621883838`）か fallback。FS revision は `r1`、trusted root は同梱の固定ファイルなので Sigstore ルート更新時は更新が必要 |
| 少なくとも対象 workload で全体時間の優位を再現 | **達成** | 同一 runner・同一入力・ランダム順・5 反復の action-compare run `50621958898`（100k files）: cache restore の total p50 **3573 ms vs ext4 12229 ms（0.29×）**、restore 13 vs 3632 ms、peak 1,321,360 vs 2,984,468 KiB、image 15.3 MB vs 1.06 GB、cgroup write 4 KiB vs 2.94 GB。OSS build/test は work 15,714 vs 15,988 ms（ほぼ同等）、total 16,587 vs 17,947 ms（0.92×、前回 run `50620498075` でも 0.95×）。pnpm cold install は work 584 vs 168 ms と遅く、total は run により 0.96–1.21×で優位なし。10k cache の run `50620071847` は total 486 vs 456 ms でほぼ互角（restore 8 vs 144 ms だが setup 237 vs 10 ms）。1M files/10k workspace 生成は既存 clone-matrix（run `50506544306`、10k W=16 で 43 ms vs ext4 7.4 s） | 優位が明確なのは大量小ファイルの restore/大量 workspace 生成・破棄。10k 程度では prebuilt 導入費（約 0.2–0.4 秒）が restore 短縮を打ち消す。build 主体・pnpm install 主体は同等か不利で、page cache 削減は Backlog。結果は遅延のないオフライン入力、4 vCPU/16 GiB の GitHub-hosted runner 1 台の条件 |
| Workspace の隔離と資源回収の正当性 | **達成** | lifecycle-sweep run `50622865346`（0/10k/100k/1M × restore/scan/update、refs）。1M: checkpoint 171,871,308 B、mount 37–38 ms、scan 4.35 s、update 29 ms、umount 5 / 1542 / 4 ms、in-kernel Clear 0.31–0.94 µs、pending 1、Release 4.28 / 7.20 / 3.65 ms、wait 3–14 ms、next workspace 39–40 ms。100k は scan 1.12 s・umount 259 ms・Release 1.1–2.0 ms・next 8–9 ms、10k は scan 80 ms・Release 0.07–0.15 ms・next 5–6 ms、0 は mount 2–3 ms・Release 23–32 µs。1M scan の cgroup current 増は +約 887 MiB、Clear/Release 後は baseline へ復帰。1M 5 回・0/10k/100k 20 回の反復で max pending ≤1、最終 pending 0、private file 0、live_ctx 0、live_chunks 0、checkpoint SHA 不変、cgroup current の drift は約 1.5 MiB 以内で回収待ちは増え続けない。refs は open fd / dirty mmap + msync / open dir fd の `umount -l` 跨ぎ、B の並行操作中の A 回収と隔離、corrupt checkpoint 20 回・truncated 5 回・missing backing 20 回・invalid tar 5 回の setup 失敗 rollback、pending=1 の `rmmod` drain 221 ms、Release の unlink 失敗（immutable にした parent directory）でも Clear/Release が完了し 1 個の orphan private file が残るだけで ctx/chunk が漏れないことを確認。vfs-probe 64 clones run `50621102509` も成功 | ctx は 64 上限。意図的に Release を遅延させた 200 mount では 127 回失敗し pending は 64 で止まる（run `50597862382`、隠さず mount 失敗として現れる）。1M checkpoint 164 MiB は cgroup 外。lifecycle sweep の memory は runner service cgroup の current 基準（baseline 約 2 GB を含む）で、1M scan の inode/page cache 分は cgroup に載る。clone は direct path のみ、`build_dir=` は既定で無効。クラッシュ復旧・世代管理なし |

実測値の詳細と実行 ID の対応は `results/phase1/README.md` と各 CSV にある。
Phase 1 の完了条件に関する限り未達項目はない。残課題（Lazy Restore、dir-ingest の
D-state、build 主体の page cache 削減）は §9 と HANDOFF の Backlog に置く。

注記: この §11 の測定は主に Action・prebuilt 配置・checkpoint/clone・
Clear/Release という補助機能と導入経路の検証である。§2.1 の **FS 本体性能**
（checkpoint/clone なしの通常操作、read/write/meta、スケール、キャッシュ・TLB、
メモリ予算、ディスク増幅、npm/pnpm/cargo）の独立評価は §12 と
`research/fs-body.md` に記録する。§11 の優位を FS 本体性能の根拠にしない。

## 12. FS 本体性能の再評価と最適化 A/B（2026-12-20、checkpoint/clone なし）

詳細な表と考察は `research/fs-body.md`（§1–§11 baseline、§12 最適化後）、
集約 CSV は `results/fs-body/`（最適化後）と `results/fs-body/baseline/`
（baseline）。baseline run は `50624866626`（micro）、`50624633941`
（read/perf/scale/memory/workloads）、`50625074101`（disk）。最適化後は
run `50633605467`（commit `fa3ea36`）で micro / read / perf / counters /
scale / memory / disk / workloads / pnpmprobe（10 reps）/ arm64 PMU を
取得し、vfs-probe 回帰は `50633602781` で成功した。tmpdskfs は通常 writer
mount（`tmpdskfs_mem_blocks=0`、`tmpdskfs_checkpoint=` なし）。比較は ext4
（loop image, default journal）と tmpfs、各 suite は同一 runner 上で FS を
ランダム順に回し、特に記さない限り中央値。job ごとに CPU が異なるため
絶対値は run 内比較のみ有効。

| 領域 | 最適化後の結果（tmpdskfs と ext4 / tmpfs） | baseline から | 状態 |
|---|---|---|---|
| 通常操作（10k × 4K, 1t） | create 0.45× / 1.15×、read 0.65× / 1.21×、write 0.79× / 1.60×、readdir 0.41× / 0.41×、rename 0.22× / 0.98×、unlink 0.28× / 0.64×（tmpdskfs/ext4, tmpdskfs/tmpfs の mean ns 比）。stat/open warm は 1.0× | 小ファイル metadata は同水準、write の tmpfs 比 1.89→1.60、readdir 0.64→0.41 | 小ファイルは ext4 より速く tmpfs と同等〜やや劣る。readdir 改善 |
| サイズ 64B–16MiB | 64B–4K は ext4 より速い。64K–16M の create/read/write は ext4 の 0.74–1.03×、tmpfs の 0.39–0.90× | 64K 以上は ext4 の 1.85–9.11× 遅かった → 削除 | **達成**。大ファイル data path の弱点を解消 |
| ファイル数 1k→1M | 1M readdir 92 ns/entry vs ext4 256 / tmpfs 299（0.36× / 0.31×）。1M create 7.8 µs vs tmpfs 8.2、read 0.98 vs 0.96、rename 5.3 vs 5.3、unlink 3.9 vs 5.7 | 1M readdir 337 ns/e（ext4 2.37×遅い）→ 92 ns/e（ext4 の 0.36×）。metadata は flat のまま | **達成**。readdir cursor + name slice + Child.kind |
| 並列度 1→16t | T16 倍率 create 3.67×（before 2.52）、read 4.99×（4.09）、write 2.64×（4.94）、unlink 4.87×（7.43）。ext4/tmpfs は create 6.16/5.39、read 5.92/5.02、write 4.27/5.76 | create/read は改善。write/rename の scaling は単一 backing inode / per-mount mutex が残る | **一部**。read/unlink/stat は改善、write scaling は残課題 |
| メモリ予算（50k×4K=200MB, cgroup） | 128M: tmpdskfs 2/2 完走 **1.64 s**、ext4 10.27 s、tmpfs 0/2 OOM。256/512M: tmpdskfs 2.06/0.98 s vs ext4 8.84/1.83 s。1G/4G: tmpfs 0.41 s < tmpdskfs 0.44/0.45 s < ext4 1.75/1.19 s | tmpdskfs 128M 4.67→1.64 s、256M 4.08→2.06、512M 1.16→0.98、1G/4G 0.66→0.44/0.45。peak 269 MB で増加なし | 制限時の優位が拡大。余裕時は tmpfs 最速 |
| ディスク・write amp | 50k×64B: tmpdskfs 3.20 MB・write amp 1.05×、ext4 219 MB・72.6×、tmpfs 204.8 MB RAM。4K 以上は tmpdskfs 1.00–1.05×。unlink で disk は解放しない | 同等（退行なし） | 小ファイルで ext4 の block/journal 増幅を回避。metadata 揮発の効果を含む |
| 実 workload | npm 1.50 vs 1.52/1.49 s（同等）、**pnpm 0.17 vs 0.17/0.13 s（ext4 と同等、tmpfs の 1.3×）**、cargo 18.88 vs 18.79/18.68 s、peak tmpdskfs 1.29 GB vs tmpfs 0.91 GB | pnpm 0.63→0.17 s（baseline 4.2×遅い → 同等）。sendfile 3,419 error + read/write fallback → 6,838 sendfile 成功、read/write 692/54（ext4 と同数） | cargo/npm 同等、pnpm も同等に改善 |
| CPU/cache/TLB | x86 PMU **未公開**。arm64 root は `armv8_pmuv3_0` で cycles/instructions/L1D/branch を実測可、LLC/dTLB/L1i は `<not supported>`。独立 engine bench（1M）lookup 372.5 ns/op・4.74 L1 miss/op、readdir 18.6 ns/e・0.002 miss/e（Node touch 旧方式 85.7 ns/e・2.21 miss/e） | 未測定 → arm64 独立 engine で実測。Child.kind は 12 B 内で Node access を削除 | **一部達成**。L1D/instructions は実測済み、LLC/TLB miss はこの runner で unsupported |

### root cause と対応（実装・測定から）

- **大ファイル data path（解消）**: baseline は `read_iter`/`write_iter` が
  4 KiB ごとに lock、backing `kernel_read`/`kernel_write`、bounce buffer copy、
  extent lookup、stats 更新を行っていた（1 MiB で 256 回、bounce 1 MiB、
  copy 2 MiB）。範囲単位の `tmpdskfs_read_segments`/`tmpdskfs_write_prepare` と
  caller `iov_iter` を使う `vfs_iter_read`/`vfs_iter_write` に変更し、lock は
  extent snapshot/commit のみ、copy は backing ↔ user の 1 回、bounce 0 に
  した（counters: 1 MiB read/write locks 256→1、copy_events 512→1、
  copy_bytes 2 MiB→1 MiB、bounce 1 MiB→0）。warm 64 MiB read は ext4 の
  1.49×遅い → 0.73×、1 MiB write は ext4 9.1×遅い → 0.76×とした。
- **namespace（解消）**: create の 7 lock を 1 lock に統合、name の二重
  zero+write と byte 単位 `ChunkedVec` を bulk range 操作に、name hash/cmp
  再計算を削除、extent append fast path、readdir の全 slot 走査・二重 copy・
  `dctx->pos` 無視を cursor + zero-copy name slice に、Child 12 B 内の kind
  cache で readdir の Node random access を削除。kernel build の counters、
  evict histogram、C の timing グローバルも外した。1M readdir は 337→92 ns/e。
- **pnpm（解消、stress で rename bug も修正）**: pnpm は cross-fs
  `copy_file_range` が全 FS で失敗した後 `sendfile` を使う。tmpdskfs は
  splice callback がなく sendfile 3,419 回が失敗し user read/write へ
  fallback していた。data path 改善 + `.splice_read=filemap_splice_read` /
  `.splice_write=iter_file_splice_write` で sendfile 6,838 回成功、
  read/write は ext4 と同じ 692/54 回になった。さらに stress で、同一
  directory の rename が table rehash を伴うとき rehash 前の slot を再利用
  して別 entry を壊し、NameArena の free-list cycle から hung task や
  ENOENT を起こすバグを発見・修正し regression test を追加した。修正後は
  pnpmprobe 10 reps × 3 fs × clean/strace の 60 run が全て成功し、clean
  wall 0.63→0.15 s（ext4 0.155 s、tmpfs 0.11 s）になった。
- **メモリ増やさず改善**: Node/Child/Extent/FileData のサイズと backing file
  構造は変えていない（Child は 12 B assert 維持、bounce buffer と一時割当は
  削減）。cgroup 128M は 4.67→1.64 s、peak 269 MB は baseline と同等。
- **耐久性・回収の限界（未変更）**: metadata は揮発でクラッシュ復旧なし、
  unlink は backing の data bytes を解放しない。FS 本体性能の数値は
  durability を保証する比較ではない。
- **残課題**: (1) `read_folio`/`writepages`（mmap）はまだ旧 4 KiB path、
  (2) 並列 create/write/rename の scaling（単一 backing inode と per-mount
  mutex）、(3) arm64 の LLC/dTLB miss は PMU unsupported で未測定、x86 は
  PMU なし。詳細と適用限界は `research/fs-body.md` §12.10。

### 追加ラウンド（2026-12-20/21、commit `f24fded`、run `50641011374`）

baseline を `fa3ea36`（`results/fs-body/baseline-fa3ea36/`）に固定し、
FS 本体性能だけを継続。最終結果は `results/fs-body/`、詳細は
`research/fs-body.md` §13。vfs-probe 回帰は `50641008523` で成功。

| 領域 | 結果 | 状態 |
|---|---|---|
| 計測 gating / 並列監査（R4/M1/M4） | counters/lock 待ちは `tmpdskfs_stats_enable=1` の時だけ更新。par で per-mount ctx mutex の待ちは diff-dir metadata が合計 0.37–0.78 ms/1,600 ops、write は cont 1–3 回・<0.6 µs で、write の T16 劣化は単一 backing inode の host FS inode lock が原因と確認 | 計測・監査完了。lock 分割は効果が小さく見送り |
| mmap `read_folio`/`writepages`（R4/M4） | direct range path（lock 解放後 `kernel_read`/`kernel_write`、hole/tail のみ zero）。write_touch R/ext4 3.56→3.18、R/tmpfs 1.72→1.56。cold read は page fault/backing 支配で R/ext4 14.05→14.15。warm read 同等。msync は fsync/ホスト storage 支配で 30.1 ms（ext4 88.1、tmpfs 27.2） | 一部達成。write_touch 改善、cold/msync は限界を明記 |
| cache/layout（R4/M4） | 16 B inline name は lookup 164→84 ns/op だが 1M でメモリ 108.8→115.5 MB（+6.7 MB）のため不採用。12 B Child のまま `NameArena` zero-copy cmp/hash/get を採用。arm64 PMU 1M lookup 372.5→300.8 ns/op、L1D load 110→82/op、L1 miss 4.74→4.05/op、instructions 493→461/op、割当 108,802,048 B で同一 | **達成（メモリ増なし）**。L1D 改善、LLC/dTLB は未対応 |
| メモリ予算（M4/M6） | mount と backing page cache を同じ cgroup で計測。128M: tmpdskfs 1.21 s (2/2)、ext4 13.96 s、tmpfs OOM。256M 以上は tmpfs 0.58 s が最速、tmpdskfs 0.71–1.20 s、ext4 1.82–12.29 s。269 MB peak は file 200 MB（backing dirty）+ kernel/slab 66 MB + anon 2.4 MB | 測定範囲を明確化。tmpdskfs は 128M で完走 |
| ディスク（M4/M6） | allocation と physical write を分離。tmpdskfs small64 alloc 1.001× / physical write 1.047×（3.35 MB）、ext4 は 64.4× / 73.2×、tmpfs は 64× / ~0 | **達成（区別を明記）** |
| scale / micro / read（R1/R4） | 1M create 3.85 µs（ext4 0.09×、tmpfs 0.85×）、read 589 ns、rename 3.17 µs。micro create 0.43×/1.22×、read 0.75×/1.08×、rename 0.16×/0.98×、unlink 0.25×/0.63×。1M readdir 139.8 ns/e（ext4 0.65×、tmpfs 0.45×）は host の memory latency 差を含む | 維持（readdir の runner 差は明記） |
| workload / pnpm（R6/M4） | npm 1.37 s = ext4/tmpfs 同等、pnpm 0.16 vs 0.14/0.12 s、cargo 20.34 s 同等。pnpmprobe 10 reps clean 0.14 s（ext4 0.13 / tmpfs 0.10）、strace 0.98 s、60/60 rc=0、counters は baseline 同一 | 維持（host による pnpm wall 変動 0.14–0.51 s は明記） |
| tests / regression | `cargo test -p tmpdskfs-engine -p tmpdskfs-engine-kernel` 成功、vfs-probe 回帰成功、counters 1 MiB は locks 1/extents 1/backing 1/copy 1 MiB/bounce 0 | 成功 |

- **追加した制約**: 通常 path では stats/lock 計測 atomic を更新しない。
  mmap は dense store のみ direct path、legacy LRU は従来経路へ fallback。
  `Child`/Node/Extent の割当サイズは増やさない。
- **残る限界**: 単一 backing inode の直列化（host FS inode lock）、mmap cold
  read の page fault/backing read、msync の backing fsync。arm64 PMU は最終
  run で LLC/dTLB も取得できた（baseline は unsupported で A/B 不可、L2 は
  未計測）、x86 は hardware PMU なし。詳細は `research/fs-body.md` §13.10。

### 追加ラウンド 2: ゼロベース再設計の検証（2026-12-21、commit `1e5d2ec`、run `50644936053`）

baseline を `f24fded`（`results/fs-body/baseline-f24fded/`）に固定。
Core Engine / VFS Adapter / Storage Backend を分離し、単一 backing file
前提を外した最小 backend、metadata の Pareto frontier、mmap のコスト分解を
測定。詳細は `research/fs-body.md` §14、vfs-probe 回帰は `50644933226`。

| 領域 | 結果 | 状態 |
|---|---|---|
| 責務分離・backend（R4/M4/M6） | Core は `DataBackend` trait のみ。C backend は single/multi(4×64KiB stripe)/cpu(4 CPU 所有 shard)/mem(xarray page)/block(評価専用 loop) を mount option で選択。engine は backend 種別を知らない。vfs-probe で multi/cpu/mem/block の I/O/mmap/rename/unlink smoke test 成功 | **達成**。通常経路は single のまま |
| 並列 write の原因分解（R4/M1） | `--pin` par T16 diff_inode_write: single 14.7 µs、multi 6.97、cpu 5.72、mem 7.44、block 6.37、ext4 4.54 µs。same_file_write: single 15.6 µs、mem 8.94 ≈ ext4 8.85 µs。ctx lock 待ちは diff-dir で ~0.2 µs/op、write で <1%。single の残差は backing inode lock/path | **原因特定**。CPU-owned shard が最も改善 |
| metadata Pareto（R3/R4/M4） | Node 48→40 B（parent/aux u32）、FileData 64→40 B（inline extent 1 個）、Child 16 B + 10 B inline name。1M（10 chars）: baseline Node48/Child12 108.8 MB・lookup 123.6 ns → 最終 107.5 MB・70.8 ns（build 281→235 ns）。メモリを増やさず lookup 1.75×。20 chars は Node40 のみ 110.8 MB/167 ns、採用案 127.5 MB/165 ns（長 name は Node40/Child12 が Pareto）。arm64 PMU 1M lookup L1 miss 4.05→1.91/op、instructions 461→422/op、readdir 17.7→12.9 ns/e | **達成**。短 name は Pareto 改善、長 name は代替点を明記 |
| mmap 分解（R4/M4） | cold 2.23 µs/page = warm 0.32（fault+page cache）+ read_folio copy/snapshot ~1.75 + backing ~0.19。write_touch 1.84 µs は backend 非依存。msync 17.0 µs/page vs mem 2.19（fsync/backing ~14.8）。multi/cpu は 4 shard fsync で 45.8/38.7 に悪化。64 MiB mmap の cgroup peak は file 系 137 MB（folio cache + backing の二重）、tmpfs 72.7 MB。二重 page cache/copy 除去は候補として整理 | 分解・原因特定。二重 cache 除去は未実装 |
| メモリ・ディスク（M4/M6） | 128M: tmpdskfs 1.31 s (2/2)、ext4 14.01 s、tmpfs OOM。50k files の kernel/slab 66.3/65.6→64.3/63.6 MB。tmpdskfs small64 は allocation 1.001× / physical write 1.043× で前回同等 | 維持・メモリ削減を確認 |
| workload / pnpm（R6/M4） | npm 0.96 s = ext4/tmpfs 同等、cargo 16.20 vs 15.72/15.84 s。pnpm はこの host で 0.53 s（前回 host 0.16 s）だったが 60/60 成功、counters は locks 32,534→32,540（+6/10 reps）のみで extents/backing/copy は完全一致 | 維持（host 依存 wall を明記） |

- **設計上の結論**: backing inode lock は複数 backing files（特に CPU 所有
  shard）で実際に分離できる。ctx mutex は主因ではない。mmap の残存コストは
  folio への copy/二重 page cache と msync の backing fsync に分かれ、前者は
  read-only 直 mapping/batch の余地、後者は同期を弱めずには消せない。
- **残る限界**: L2 専用 event と最終 arm64 runner の LLC/dTLB は
  unsupported（CPU も baseline と異なる）、長 name の inline memory、
  mmap 二重 page cache、CPU-owned の pin/ownership 要件。詳細は
  `research/fs-body.md` §14.5。

### 追加ラウンド 3: データ所有・CPU 所有分離・実 CI 分布・pnpm A/B（2026-12-21 後半、`f46afcc`）

backend run `50647102275`（3 reps）、workloads 分布 `50646538959`（2 reps）、
pnpm 同一 runner A/B `50646868889`（10 reps）、vfs-probe `50646536512`。
詳細は `research/fs-body.md` §15。

| 領域 | 結果 | 状態 |
|---|---|---|
| データの二重保持（R3/R4/M4） | 64 MiB mmap の cgroup peak: single/multi4/multi16/cpu4/block 136.9–137.8 MB（file ~131 MB）、mem 135.7 MB（file 65.5 + kernel 66.9）、**single_evict 74.9 MB**（VFS folio cache のみ）、tmpfs 72.9 MB。`cache=evict` は backing cache を flush+invalidate し単一 owner を実証。代償は mmap cold 73 µs/page・msync 130 µs/page（同期 flush）。read/write/mmap/truncate/append は vfs-probe で成功 | 単一 owner の最小構成を実証。既定は高速な二重 cache のまま。直接 backing mapping/page-cache-as-memory は候補 |
| CPU 所有 vs inode 分散（R4/M1） | diff_inode_write T16: single 7.67 µs、multi4 4.38、multi16 4.17、cpu4 4.14 µs。cpu4 の multi16 比は 0.9% で、改善は主に inode 分散。read は 3.6–4.5 µs で backend 非依存、msync は single 28.4 に対し multi16 39.8/cpu4 47.5、mem 1.54 µs/page。10k→100k の劣化は backend 固有なし。block は loop device であり物理 device の性能ではない | 原因分離を完了。CPU 排他所有の追加効果は小さい |
| metadata 実分布（R3/R4） | 名前長: npm <=10 B 48.3%/中央値11、pnpm 46.2%/11、cargo 15.7%/27。extent 数: 1 extent が npm 82.9%、pnpm 96.4%、cargo 89.0%。inline10 は npm/pnpm の約半分・cargo は短 name のみ。FileData inline1 は 83–96% をカバー。Node40+FileData40 は長 name でも -32 B/file。VFS/Node/aux の重複理由を監査 | 評価完了。長 name 用 Child12 との 2 点が Pareto、adaptive slot は次候補 |
| pnpm 同一 runner A/B（R6/M4） | old (`f24fded`) 10/10 median 0.445 s（0.39–0.60）、new (`d268bf8`) 10/10 median 0.465 s（0.38–0.52）、ext4 0.145 s。差 +4.5% は範囲内、user/sys も同等 | **実装由来ではないと確定**（host 依存） |

- **設計上の結論**: 二重保持は cache=evict で除去可能だが、転送時同期の
  コストが大きい。単一 owner を既定にするには backing page の直接 mapping
  （read-only は copy 0）か、VFS page cache 自体を memory backend にする
  構成の実装が必要。CPU 所有は inode 分散以上の効果が小さく、multi16 で
  同等の並列 write が得られる。pnpm の 0.5 s 台は host 差で、旧/new は
  同一 runner で同等だった。
- **残る限界**: cache=evict の mixed I/O 性能、物理 block device の未評価、
  adaptive inline slot、CI 全 repository の分布、arm64 L2/LLC/dTLB。詳細は
  `research/fs-body.md` §15.5。

### 追加ラウンド 4: 二重保持を避ける候補・shard 最小化・packed 比較・pnpm fsync 原因（`ccadbcc`）

backend/Workloads/pnpm run `50650710083`、layout model `50650294287`。
詳細は `research/fs-body.md` §16。

| 領域 | 結果 | 状態 |
|---|---|---|
| 単一 owner 候補（R3/R4/M4） | `cache=evict` は性能で棄却しコード削除。`backend=direct`（O_DIRECT、backing page cache なし）は mmap peak 70.4 MB（single 137.3、tmpfs 73.1）、dense 8.39 MB 維持だが regular read/write 0.9/0.6 ms/64 KiB・mmap cold 49.9 µs/page・100k create 75 µs/file で棄却。VFS cache 単一 owner/直接 backing page mapping は未実装候補 | **直接 I/O は棄却**。次は page-aligned mmap 一括 direct または直接 fault mapping |
| 実 workload mmap（R4） | npm/pnpm は read_folio/writepages 0。cargo は 645 MB mmap read + 97 MB writepages（157,508/23,763 folios）。non-mmap（npm/pnpm）と mmap（cargo）を分離 | 測定完了 |
| shard 最小化（R4/M4） | T16 diff_inode_write: single 10.3 µs、multi2 5.68、multi4 4.16、multi8 3.77、multi16 3.36 µs。msync/memory/disk は multi2–8 で同等、100k create は multi4 4.36 vs single 3.61 µs。CPU 専有は既定から外し、**multi4 が最小実用点**。loop block は物理 block device ではない | 採用候補: multi4、新規管理機構なし |
| metadata 4 layout（R3/R4） | 実 CI 分布 200k model: npm fixed16 14.46 MB/128.3 ns vs packed 6.81 MB/135.0 ns vs arena 12.01 MB/137.2 ns vs split 7.03 MB/137.4 ns。pnpm fixed16 117.8 ns/packed 6.81 MB/129.3、cargo packed 8.76 MB/160.5/fixed16 16.96 MB/159.7。L1D miss fixed16 6.5–6.7% vs packed 6.9–7.6%。packed は memory 約半分・lookup 5–9% 低下。split は利得なし | adaptive 前に **packed 単体**を次候補。arena は両軸で劣後 |
| pnpm 3× 原因（R4/R6/M4） | 同一 runner で old/new/ext4 の CPU 同等・wall 3×。原因は `tmpdskfs_fsync` が対象 file でなく backing image 全体を sync し、7.7 MB dirty を一括 flush していたこと。対象 extent range の `vfs_fsync_range` に修正。修正後 A/B: old 0.14 s、new 0.12 s、multi4 0.31→0.12 s、ext4 0.15、tmpfs 0.11、mem 0.10 s（10/10 成功）。slow host の 0.45 s は whole-image flush の増幅 | **原因特定・修正**。range fsync で解消、vfs-probe 成功 |

- **削除**: 棄却した `cache=evict` 実装と smoke test を削除。既定 backend は
  single のまま。CPU 専有 mode は既定 suite から除外（比較用のみ）。
- **残課題**: direct の batching または backing page 直接 mapping、packed
  record の engine 実装と検証、物理 block device 評価、slow host での
  range fsync 再測定、arm64 L2/LLC/dTLB。

### 追加ラウンド 5: packed metadata 実装・mmap 単一 owner 候補・multi4 実 CI 比較・最終同一 runner 評価（`ee64a38`）

実装 `4357b70`（packed）、`d5a37d3`/`176ea68`（mmap 候補・fsync テスト）、
`a581c03`/`f82c492`（比較基盤・final job）。vfs-probe `50656582846` 成功、
engine/arm64 PMU `50656755732`、backend/workloads `50656758090`、pnpm A/B
fast host `50656801240`/slow host `50657020588`、final `50661333066` 成功。
詳細は `research/fs-body.md` §17、結果は `results/fs-body/`。

| 領域 | 実測・変更 | 状態 |
|---|---|---|
| packed metadata（R1/R3/R4/M4） | 4 B slot + 6 B ヘッダ + 名前の可変長 record。record arena は 8 B 刻み固定クラス（8..264 B、33 クラス）の free list で O(1)、分割・合体・サイドテーブルなし。必須操作・長短名・rename-over・再帰・allocation failure・churn/再利用・fragmentation をテスト（miri 10/10 8.45 s、通常 10/10、alloc_fail 2/2）。実 engine 200k: 総メモリ npm 18.37→14.79 MB、pnpm 18.42→14.83、cargo 20.88→17.15（-18〜20%）。lookup は npm/pnpm/cargo x86 154/163/204→193/253/241 ns（+18〜55%）、readdir +27〜33%、build +7〜15%、unlink +15〜20%。rename 8.4–17.7 µs→0.26–0.38 µs、churn 85–86 µs→0.19–0.20 µs（reuses 99,995/100k、arena 増加 4 KB vs fixed +2.5 MB）。arm64 PMU: lookup L1D miss 6.5–6.8%→4.9–5.2% だが instructions +28〜31%、cycles +36〜55% | **実装・評価完了**。既定は fixed16 のまま、adaptive は保留。次は packed lookup 最適化か fixed 長名 arena の固定クラス化 |
| mmap 単一 owner 候補（R3/R4/M4/M5） | ① `mmap_direct=1`（4 KiB 以上の大ファイルだけ page-align、read-only は backing page を直接 PTE map、小ファイルは 8 B 密配置、writable は folio fallback）: peak read 140.7→**76.1 MB**、cold 2,238→**1,470 ns/page**（-34%）、warm 251→1,450（fault-around なしで 5.8×遅い）、write は 137.8 MB のまま。② batched direct（32 KiB×8 page window、dense 維持）: peak 70.4/75.5 MB、cold 49.9→22.3 µs/page、msync 34.4→14.2 µs/page だが regular read 22.1 µs/page・write 73.7 µs/file・100k create 145 µs で不採用。③ `memvfs`（VFS page cache のみ、ram_aops+generic IO）: peak 73.3/75.0 MB、cold 256 ns、msync 28 ns、create 8.6 µs/read 1.08/write 1.36 µs、非 writeback bdi 必須 | **③ memvfs は memory backend の最小単一 owner 候補（評価用、inode eviction で消える）**。①は read-only 部分実証、fault-around/writable direct/COW・truncate が未実装。②は棄却 |
| backend single vs multi4（R4/M1/M4/M5/M6） | T16 diff_inode_write 10,459→**6,053 ns**（1.73×）、same_file_write/read は同等、100k create 10,952→13,113 ns（+20%）、100k read/write/unlink は同等、peak 137.8 MB 同等、8 MiB mmap disk write 11.06→11.77 MB（+6%）。実 CI 2 reps: npm 0.90→0.88（-2%）、pnpm 0.14→0.12（-14%）、cargo 14.05→13.59（-3%）、cargo peak 1.275→1.302 GB。single の 100k create が速く、実 CI 利得は小さい | **multi4 は最小 shard の有力候補のまま、既定は single を保留**（追加反復が必要） |
| fsync range slow runner 再測定・検証（R4/R6/M4） | AMD EPYC 9V45 slow host（10/10）: old `f24fded` **0.425 s**（0.39–0.76）vs new **0.10 s**、multi4 0.09、ext4 0.13、tmpfs 0.08、mem 0.07。fast host（Xeon 6975P）: old 0.11 / new 0.09 / multi4 0.08 / ext4 0.09 / tmpfs 0.07 / mem 0.07。counters（locks/extents/backing/copy）全 cfg 同一。vfs-probe `50656582846`: 同一ファイル fsync、80 extent 混在ファイルの fsync 後 readback、COW clone 部分上書き fsync、read-only mmap 中 write+fsync 後の再 read、writable mmap/msync、全 backend smoke 成功 | **slow runner で range fsync の効果確認・fsync 検証完了** |
| final 同一 runner 評価（R1/R3/R4/R6/M4/M5/M6/M7） | `50661333066`（AMD EPYC 9V74、4 vCPU、15 GiB、old `f24fded` vs latest `ee64a38` vs ext4/tmpfs、エラー 0）: 4 KiB micro は create 9.37→**9.12 µs**、rename 4.60→**4.48**、unlink 3.63→**3.58**、readdir 20.5→**18.2 µs**、read 1.37→1.40、write 1.91→**1.85**、stat 1.76→1.81、ext4 は create 20.6/rename22.4/unlink13.3/readdir50.1 µs。100k create 7.52→7.47 µs、readdir 42.5→39.0 µs/dir（ext4 108.6）。memory 4G peak 270.7→**268.5 MB**（ext4 302、tmpfs 253）、128–512M の tight 完走は old より遅い 1 rep 値。disk は small64 alloc 1.001×/writes1.048×、small4k 1.000×/1.002×、large64m 1.000×/1.002× で old/new 同等（ext4 small64 alloc 64×）。workloads: pnpm old 0.56→**0.15 s**（ext4 0.18、tmpfs 0.11）、npm 1.14→1.21、cargo 15.79→16.32、cargo peak 1.285 GB（tmpfs 0.907）。mmap msync 34.1→30.7 µs/page、cold/warm は同程度。Core Engine 単体 x86 再測でも packed の memory/churn/rename 優位と lookup コストを再現 | **最終結果を記録**。pnpm は range fsync で明確改善、4 KiB は同等〜改善、npm/cargo・tight memory の数 % 差は 1–2 reps のため追加確認対象 |

- **削除・不採用**: `cache=evict`、`backend=direct`（batched 後も遅い）、
  `mmap_direct` は既定化せずオプション実験、`memvfs` は評価用プロトタイプ。
  追加の複雑な圧縮管理機構は入れず、packed record arena は固定クラスのみ。
- **残課題**: packed lookup の実装オーバーヘッド削減と adaptive 判断、
  `NameArena` 固定クラス化の比較、mmap_direct の writable/COW/truncate/
  fault-around、memvfs のデータ寿命、multi4 の実 CI 反復、物理 block device
  評価、arm64 L2/LLC/dTLB（L1D のみ）、tight-memory の複数反復評価。

### 追加ラウンド 6: 固定クラス NameArena・hash 分布修正・lookup 削減・mmap_direct 完了・低メモリ/最終評価（`584559b` / workflow `d8f5008`）

コード: `818f9cd`（固定クラス NameArena、word hash、lookup、Node/Child padding、
mmap_direct fault-around/writable）、`1dedc38`（ChunkedVec 定数 slots、eq、
counters 除去）、`8a112de`（writable/truncate/COW clone テスト・memory 入力）、
`2f750fa`/`846fa32`（old/new engine A/B・4-event PMU）、`3bf1cbf`（hash fmix64
avalanche と回帰テスト）、`584559b`（`ChunkedVec::get` inline hint 削除）、
`d8f5008`（standalone suite の old build/入力・final timeout 延長）。詳細は
`research/fs-body.md` §18、結果は `results/fs-body/`（前ラウンドは
`baseline-ee64a38/`）。run: vfs-probe `50668530370`、rust-engine `50668528224`、
arm64 engine A/B `50668527453`、final `50668702815`、dedicated disk
`50673709251`/mmap `50673715144`/workloads `50674286338`/backend `50673717989`。

| 領域 | 実測・変更 | 状態 |
|---|---|---|
| 固定クラス NameArena・lookup（R1/R3/R4/M4） | fixed16 長名を 8 B 刻み 32 クラス（8..256 B、ヘッダなし、free_head 32 本、O(1)、slack≤7 B/name）へ。arm64 PMU old `4875b2e` vs new `584559b`（n=100k）: fixed16 lookup 164→**127 ns**（npm、-23%）、instructions 380→**313**（-18%）、cycles 553→**427**（-23%）、packed も 263→227 ns / instructions 544→482。rename fixed16 4.2–9.7 µs→**252–260 ns**、churn 42 µs→**145 ns**（290×、旧 split free-list の断片化 +1.3 MB が消滅、free block 0–6 個/0–216 B）。fixed16 総メモリは +1.9〜3.6%（npm 100k 9.20→9.37 MB、cargo 10.44→10.83 MB）、packed は不変（7.41/8.59 MB、fixed16 比 -19〜-21%）。x86 200k でも rename/churn 1〜2 桁改善・メモリ再現 | **達成（fixed16 既定維持、packed は低メモリ候補）** |
| hash 分布バグ修正・readdir 復旧（R1/R4/M4） | chunk hash の低ビット集中で共通接頭辞短名が同一バケットへ（3,125 ディレクトリ作成 0.71→35.4 ms、52×の O(n²)）。MurmurHash3 fmix64 を追加し回帰テスト（32 名が 64 bucket 中 20+ に分散）。npm 実分布 probe は FNV 0.438→新 0.456/cap64、0.156→0.160/cap128 で同等。`ChunkedVec::get` の inline hint 削除で fixed16 readdir 20.0→17.5 ns/e（local）、arm64 でも old 16.1→new 16.5 ns/e・instructions 112→97 | **達成** |
| Miri/正当性（M4/M7） | `Node`/`Child` の `#[repr(C)]` と `_pad`、`Kind #[repr(u8)]` で checkpoint image の未初期化 padding を排除、clone test の Miri サイズを `(2,8,3)` に修正。通常テスト・Z3・TLA+・Miri・fuzz smoke が CI `50668528224` で成功（local Miri 20 test binaries も成功）。vfs-probe `50668530370` 成功 | **達成** |
| mmap_direct 単一 owner 完了（R3/R4/M5） | read-only 16-page fault-around（neighbor は uptodate のみ、cold 追加 I/O なし）+ writable direct mapping + `tmpdskfs_direct_page_mkwrite`、clone writable は folio fallback、partial/unaligned/multi-extent/hole は folio。backend（Xeon 6975P-C、2 reps）: cold read 1,588→**183.5 ns/page**（-88%）、warm 169 vs single 172（1,450 ns から回復）、peak read 140.8→**76.3 MB**、peak write 137.6→**74.7 MB**（-46%）、write_msync 11.4→**9.1 µs/page**（-20%）、write_touch 812→917 ns（+13%）、8 MiB disk write 11.33 vs single 11.36 MB。vfs-probe で writable mmap 中 engine write/fsync、truncate→再拡張、COW clone 分離・base sha256 不変・alloc failure を確認。memvfs 73.2/74.4 MB（評価用）、direct は 100k create 57 µs で棄却、multi4 T16 write 1.81×・create +20% で候補維持 | **達成（mount option 候補、既定は single/folio のまま）** |
| VFS 最終評価・低メモリ（R4/R6/M4/M5/M6/M7） | micro 4 KiB new≈old ±2%（readdir -10%）、ext4 比 create 2.4×/rename 5.2×/unlink 3.7×/readdir 3.1×。scale 1M create 8.52 µs（ext4 42.9）、readdir 97.7 ns/e（old 108.3、ext4 341.5、tmpfs 308.2）。pnpm old 0.55→**0.17 s**（ext4 0.17、tmpfs 0.11）、npm 1.15→1.16、cargo 15.57→15.53。disk old/new 同一（alloc 1.001/1.0/1.0×、writes 3.69/1.104/1.065×）、ext4 small64 alloc 64.4×。memory 128–512M 3–5 reps（54/60 完了）: new tmpdskfs 128M **5/5 1.28 s**、old 3/3 1.36 s +1 反復 15 分滞留、tmpfs 128M **5/5 OOM**、ext4 14.55 s。256M 1.20/1.24/15.22/0.62 s、512M 0.80/0.80/6.62/0.61 s、512M peak tmpdskfs 262 MB < ext4 428 MB。128/256/512 で new≈old、低メモリ退行なし | **達成（suite 間 runner 差・memory 54/60・old 128M 滞留未確定は明記）** |

- **削除・不採用**: adaptive 実装なし、NameArena の分割・合体なし、Child::TOMB
  削除、kernel-build Counters 空化、stale `engine-layouts-final-x86.csv` 削除。
  mmap_direct は既定化せず、memvfs/direct は評価用/棄却、multi4 は候補。
- **計測上の制約・失敗**: final job の memory step が 20 分 step timeout で
  打ち切られ、残存 mount が後続 disk/workloads/mmap/backend を汚染したため、
  それらは dedicated run を採用（micro/read/scale と memory 完了 54 runs は
  final host EPYC 7763、disk/mmap/workloads は EPYC 9V74、backend は
  Xeon 6975P-C、arm64 は Neoverse-N2）。workflow `d8f5008` で timeout 延長と
  standalone suite の old build/入力対応を実施。5-rep memory 再実行は長時間化で
  打ち切り。`tmpdskfs_old` 128M の滞留原因（cgroup reclaim/旧モジュール）は
  次ラウンドで単離。arm64 PMU は L2/LLC/dTLB unsupported、x86 は PMU なし、
  物理 block device は未評価。

### 追加ラウンド 7: 製品経路最小化・mmap direct 既定化・理想経路差分・低メモリ隔離・最終評価（`83b1477` + harness 隔離）

実装: `d79a318`（LRU/全 experimental backend/`build_dir`/mount option 削除、
direct mmap 既定化）、`d121a69`（clone private offset 修正）、`1207ae6`（隣接隔離・
truncate/unlink 寿命・並行 mmap テスト、per-cell timeout/cleanup）、`6463435`
（lock 統合・path counters）、`1e632a6`（release_inode/truncate 統合・insn
audit・stack dump）、`daf4ba0`（GFP_NOFS chunk alloc・lock 外 backing I/O・
`ns_lookup_iget`）、`83b1477`（stack dump 有界化・final memory_fs 入力）。
追加で memory harness の cell 別 mountpoint/image、timeout/OOM 分類、
module-stuck skip を実装。詳細は `research/fs-body.md` §19、結果は
`results/fs-body/`（前ラウンドは `baseline-584559b/`）。run: final `50710060366`、
counters `50710321570`、vfs-probe `50709737480`、memory new `50709740373`、
memory old `50710324405`/`50710063301`、mixed timeout `50709743081`。

| 領域 | 実測・変更 | 状態 |
|---|---|---|
| 機構棚卸し・削除（R1） | 製品データ経路を single backing file + clone private backing の 1 本に限定。LRU BlockStore、backend trait/全 candidate backend、`build_dir`、`priv_dir`、`cache=evict`、bounce/temp alloc 実装、`backend=`/`shards=`/`mem_storage=`/`mmap_direct=` option、`Ctx.store`/`next_block`/`CtxStats`/`peak`/`kfs_trace` を製品経路から削除。Core の VFS 固有状態は ctx id/tombstone staging/free-list のみ、ownership は engine、間接 block なし。VFS inode の mode/nlink/size/aux copy は OS 互換のみ | **達成（分類・削除・再監査を §19.1 に記録）** |
| 理想経路と差分（R2） | counters `50710321570`: create locks2/alloc1、lookup locks1、read locks1/extents1/backing1/copy4096、write locks1/1/1/4096、write_new locks2/extents2/1/4096、rename locks1、unlink locks2/frees2。lookup 2→1、unlink 3→2 を統合。理想との差分は create の VFS lookup+create、write_new の lock 外 I/O 用 snapshot+commit、unlink の VFS eviction のみ。静的命令数/メモリ operand を `insn-audit.txt` に保存 | **達成（残差分の理由を明記）** |
| mmap direct 既定化・検証（R3） | `mmap_direct` option を廃止し通常ファイルは常に direct vm_ops（page-aligned dense extent は backing page 直接 map、clone shared writable/partial/unaligned/multi-extent/hole は folio fallback）。vfs-probe `50709737480` で隣接隔離・truncate/unlink 寿命・並行 write+mmap read・COW 分離/base sha256 不変/alloc failure を確認。final mmap: cold 2,095.7→**252.6 ns/page**（old 比 -88%）、warm 277.4→231.5、write_msync 36.0→**25.2 µs/page**（-30%）、write_touch 1,415→1,411。backend single peak write 75.2 MB vs ext4 145.0、tmpfs 73.4 | **達成（既定化・性能/正当性確認）** |
| 低メモリ・128M 滞留隔離（R4） | new `GFP_NOFS`+lock 外 I/O 後 128M 10/10（`50709740373`）および final 128/256/512M 各 5/5。old 128M 単独 10/10（`50710324405`）、256/512M 5/5。駆動中に old 128M の 60s timeout 1 回（`50709743081`、同時 run 負荷下）があり後続が `File exists` で汚染されたため、cell 独立 mountpoint/image、timeout 時 `wait` 廃止、stack dump 有界化、module-stuck 時は tmpdskfs cell のみ skip（rc=125）して ext4/tmpfs 継続する構成へ修正。timeout と OOM kill を分離 | **達成（new は再現せず、old は単独 10/10 だが同時負荷 timeout 原因は未確定として記録）** |
| ext4/tmpfs 比較・Core 単体差・最終評価（R5/M4〜M7） | final `50710060366`（Xeon 8573C、4 vCPU）: 4KiB create 5.29 µs（ext4 12.11、tmpfs 4.56）、rename 2.73（ext4 14.58、tmpfs 2.77）、readdir 16.8（ext4 42.0、tmpfs 48.4）。scale 1M create 3.76 µs（ext4 40.3、tmpfs 4.73）、readdir 89.4 ns/e（old 130.1、ext4 219.5、tmpfs 322.5）。memory 128M tmpdskfs 2.29 s（ext4 11.29、tmpfs OOM 5/5）、512M peak 269 MB（ext4 504、tmpfs 255）。workloads pnpm 0.18（old 0.48、ext4 0.60、tmpfs 0.14）、npm 1.33、cargo 18.76。disk small64 alloc 1.001×（ext4 64.4×）、write 1.191×（writeback 依存）。Core 単体 `ns_engine` 200k: fixed16 lookup npm 179 ns（old 209）、rename 369 ns（old 11,400）、churn 164 ns（old 127,804）、memory 18.74 MB（old 20.94）。VFS 差は syscall/dentry/inode/shim/backing copy | **達成（同一 runner、but suite 間 runner 差・PMU 制約は明記）** |

- **削除・不採用**: `atomic_open`（create 負 lookup lock 残行）は新 callback を
  避け未実装。dense data allocator は bump のみでデータ領域再利用なし（未評価）。
  single global lock のため T16 書き込みは ext4/tmpfs より遅い（single 11.5 µs
  vs ext4 3.7/tmpfs 6.9）。物理 block device は未評価（loop のみ）。
- **計測上の制約**: final は Xeon 8573C、counters は Xeon 6975P-C、old memory は
  EPYC 9V74、new memory 10-rep は Xeon 6975P-C。suite 内比較のみ有効。
  final artifact は修正前分類で tmpfs 128M の OOM kill を `timeouts.log` に
  含むが、`cells/*.time` の signal 9 と peak なしで OOM と確認。harness/
  sampler を cgroup 外に出す修正後の分類は `50712594583`（tmpfs 128M
  oom_kill=3・oom-killed 記録、tmpdskfs 128M 成功）で検証。final の memory
  peak は harness 同梱分だけ数 MB 高めの可能性（保守的）。x86 は HW PMU
  なし、arm64 は前ラウンドの L1D/cycles/instructions のみ。

### 追加ラウンド 8: 新 baseline（round 7 削減後）での並列 write 分離・bump 一括回収の実測・atomic_open・最新比較（`82c6f23` + 評価基盤）

round 7 削減後（`d6ecc94`）を新しい baseline とし、製品変更は不要処理の削減
のみに限定した: (1) VFS `atomic_open` と Core `tmpdskfs_ns_lookup_or_create_file`
の 1 lock 統合、 (2) 空 tmpdskfs inode mapping での `unmap_mapping_range` 省略、
(3) deferred-release kthread を最初の defer Clear 時に遅延生成。新 cache /
GC / shard / 機構は追加していない。詳細は `research/fs-body.md` §20、結果は
`results/fs-body/`（前ラウンドは `baseline-d6ecc94/`）。run: final
`50731095168`、counters `50730606663`、x86 vfs-probe `50734378581`、arm64
workloads `50743850455`。

| 領域 | 実測・変更 | 状態 |
|---|---|---|
| 並列 write・共有状態の分離（R1/R2/M4） | `par.csv`/`host-inode.csv` 最終（Xeon 6975P-C）: ホスト ext4 T16 pwrite は same-inode **6.84 µs** vs diff-inode **2.47 µs**。tmpdskfs diff_inode_write T16 は **6.94 µs**（T1 2.04）、locks 1/op・contended 3・Core lock 待ちは 1,600 ops 合計 **1.7 µs**。independent overwrite の共有 Core 状態は table/extent 読み取りのみで、律速は single backing inode のホスト inode lock。multi4 等の sharded backing は再導入せず single backing を維持。同一ファイル T16 は 19.9 µs（ext4 26.8、tmpfs 43.3） | **計測で分離完了**。Core global lock は非律速、shard 再導入なし |
| VFS adapter `atomic_open`（R3/R1/M4） | 負 lookup+create を `tmpdskfs_ns_lookup_or_create_file` で 1 lock に統合。Core は VFS 固有フラグを持たず `created` と metadata を返し、C が hashed negative/in-lookup を区別して `d_instantiate`/`d_splice_alias` と `O_EXCL`/open を処理。`path-ops.csv` の create は locks 2→**1**、`diff_dir_create` T16 は tmpdskfs **3.63 µs**（ext4 9.32、tmpfs 3.58）。vfs-probe に O_EXCL 既存/非 trunc/O_TRUNC テスト追加 | **達成**（x86 vfs-probe 成功） |
| 空 mapping unmap 省略・kthread 遅延（R1/R5） | direct mmap は backing page 直接 map のため tmpdskfs inode folio が空なら write 後の unmap 不要。`mapping_empty()` 時は `unmap_mapping_range` を省略（fallback folio がある場合のみ従来処理）。deferred-release kthread は通常不要なので module init では作らず最初の defer Clear で生成 | **達成**（x86 vfs-probe `50734378581` で lifecycle 含め成功） |
| 領域管理・長時間 Agent（R1/R5/M4） | データは bump + mount 破棄の一括回収を維持、個別回収/GC なし。metadata 固定クラス free-list は O(1) slot 再利用で churn に必要（round 6 の 1〜2 桁改善）として維持。`longrun-churn.csv`: tmpdskfs backing は 5,000×4 KiB create/unlink で **+20.48 MB/cycle**（live 0）、ext4 内部 used は 0.16 MB に復帰、tmpfs 0。`longrun-npm.csv`: 同一 mount の npm ci 反復で tmpdskfs **+83.3 MB/cycle**（live workspace 77.36 MB 一定）、ext4 used 89.25 MB 一定、tmpfs backing 0。問題条件は同一 mount での累積書込が backing 容量を超える場合。CI 単回寿命は破棄で回収、長時間 Agent は既存 workspace destroy/recreate（一括回収）でリセットし、個別回収は追加しない | **実測・方針確定**（8 GiB で churn 約400 cycle、npm 約96 cycle 目安） |
| 最新版比較・CPU/メモリ/disk/生成破棄（R5/M4〜M7） | final `50731095168`（Xeon 6975P-C、old `f24fded` vs `b5a405a`、errors 0）: 4KiB tmpdskfs create 3.73 µs（ext4 8.69、tmpfs 3.08）、rename 1.90（10.98/1.78）、unlink 1.64（4.83/2.15）、readdir 11.6（29.4/38.1）。scale 1M create 2.68 µs（ext4 27.8/3.19）、readdir 58.2 ns/e（143.7/335.4）。memory 3 rep: 128/256/512M 各 3/3（0.72/0.73/0.62 s）、4G 0.44 s・peak **268.3 MB**（ext4 295.7、tmpfs 253.6）。workloads 2 rep: pnpm **0.14 s**（old 0.20、ext4 0.18、tmpfs 0.10）、npm 0.91（0.96/0.88）、cargo 14.29（14.94/13.97）、CPU user は FS 差小、cargo peak 1.262 GB（ext4 1.188、tmpfs 0.902）。disk alloc small64 1.001×（ext4 64.4×）。lifecycle total **38.0 ms**（image1.0/mount1.5/populate24.0/export4.0/destroy6.0）vs ext4 86.5、tmpfs 37.5。Core 単体 x86: fixed16 lookup npm 131→110 ns、rename 8.9–17.1 µs→284 ns、churn 103 µs→123 ns、fixed16 memory +2〜4%、packed 不変（14.8–17.2 MB） | **達成**（同一 runner、詳細は §20.3） |
| x86_64/arm64 実 workload（R5/M4） | workloads job を x86_64/arm64 マトリクス化。x86 は final で tmpdskfs/old/ext4/tmpfs 24/24 成功。arm64 は `50743850455`（Neoverse-N2、ext4/tmpfs、2 rep）で 12/12 成功: npm 1.56/1.26 s、pnpm 0.48/0.11、cargo 20.20/18.52。arm64 tmpdskfs は既存のカーネル write hang（insmod/mount/mkdir/lookup/create-only/truncate/open+O_TRUNC は成功、write syscall で hung）のため blocker 記録。`-Z plt=yes` arm64 無効化・kthread 遅延化・write 経路の診断では解消せず、arm64 vfs-probe は x86 のみ維持（x86 `50734378581` 成功） | **x86 全 FS 達成 / arm64 は ext4/tmpfs 達成・tmpdskfs は既存 blocker** |

- **削除・不採用**: multi4 等 sharded backing の再導入なし、新 cache/GC/機構なし。
  並列 write は single backing inode のホスト inode lock が上限であることを明記。
- **制約**: arm64 tmpdskfs write hang は未解決（既存 blocker）; 物理 block device 未評価
  （loop のみ）; x86 HW PMU なし。final は `b5a405a`、遅延 kthread 変更
  `82c6f23` は x86 vfs-probe 成功だが lifecycle 再計測は未実施（init kthread 1 本の差）。
  （arm64 blocker は次の追加ラウンド 9 で解消）

### 追加ラウンド 9: arm64 write hang の x18/SCS ABI 修正・arm64 総合評価・ENOSPC/上限検証（製品修正 `2674698`、評価 `eff4c89`）

arm64 の write(2) hang を kprobe/ftrace と逆アセンブリで特定した。カーネル C は
`CONFIG_SHADOW_CALL_STACK` の SCS ポインタを x18 に常時保持するが、
`aarch64-unknown-none` Rust は x18 を汎用スクラッチに使っていた。Rust→C 呼び出し
/復帰で x18 が壊れて C の prologue/epilogue が fault し、EL1 例外再帰で CPU が
割り込み不能のまま固まる。vfs-probe Makefile の arm64 に `-Z fixed-x18`
（sysroot core との lint を `-C unsafe-allow-abi-mismatch=fixed-x18` で許可）を
追加し、x18 参照を 224→0 にした。x86_64 の Makefile は不変で、新しい cache/GC/
shard/データ経路機構は追加していない。詳細は `research/fs-body.md` §21。

| 領域 | 実測・変更 | 状態 |
|---|---|---|
| arm64 write hang（R6/R7/M7） | kprobe で write_prepare の `kfs_stat_extent` 後に停止、プロセス R・NMI/IPI 無応答を確認。arm64 C disasm は `paciasp; str x30,[x18],#8` / `ldr x30,[x18,#-8]!; autiasp`、Rust disasm は `write_prepare` の `mov w18,w25` 等で x18 を使用。`-Z fixed-x18` で Rust オブジェクトの x18/w18 が 0 になり、arm64 write が成功。x86_64/arm64 vfs-probe `50754978324`・ENOSPC 追加後 `50756322705` が両方 success、arm64 x18 静的ガードを CI に追加 | **原因特定・解消** |
| ABI/逆アセンブリ/スタック/atomic 比較（R4/R7） | x86 SysV（6 reg + 3 stack）と arm AAPCS64（8 reg + `count` を `[sp]`）で FFI 引数一致、arm の 9 番目 stack 引数も一致。x86 Rust `write_prepare` local 168 B + save 48 B、arm 240 B（C direct 1,232 B）で 16 KiB stack に余裕。Rust hot path に atomic/TSC/NEON なし、ポインタ/8 B 配列の整列と 16 B SP 整列に問題なし。唯一の不一致は x18/SCS だった | **比較・文書化完了** |
| arm64 通常操作・read・メモリ・ディスク（R1/R2/R3/R4/M4–M7） | run `50755319812`（Neoverse-N2、4 vCPU、2 reps、ext4/tmpfs/tmpdskfs、artifact errors 空）: 4 KiB tmpdskfs create 5.86 µs（ext4 10.96、tmpfs 4.93）、rename 2.86（10.32/3.08）、unlink 2.07（7.05/3.10）、readdir 10.9（33.8/47.7）、read 1.44（1.56/1.23）、write 1.45（1.65/1.07）、stat 1.02（1.05/1.04）。large cold read 34.5/1.8/69.4 ms、warm 1.07/1.74/0.64 ms。memory 5 limits 2/2（tmpfs 128M OOM 2/2）: tmpdskfs 128/256/512M/1G/4G 3.01/2.48/0.96/0.68/0.52 s、4G peak 268.5 MB（ext4 0.90 s/298.8 MB、tmpfs 0.33 s/253.3 MB）、CPU user/sys 0.12/1.35–1.79 s（ext4 0.11–0.15/2.37–3.40、tmpfs 0.11–0.12/0.95–0.98）。disk tmpdskfs small64 alloc 1.001×/write 1.046×、small4k/large64m alloc 1.000×/write 1.003×/1.002×（ext4 small64 64.4×/76.5×）。lifecycle total 129.5 ms（ext4 170.0、tmpfs 65.0）。arm64 micro cycles は x86 TSC 依存で 0 | **達成（runner 内比較）** |
| arm64 実 CI workload（R6/M4/M5） | `50755319812` 2 reps、18/18 成功: tmpdskfs npm 1.29 s（ext4 1.60、tmpfs 1.27）、pnpm 0.16（0.50/0.11）、cargo 25.17（20.38/18.97）；user/sys は npm 1.33/0.52（1.29/0.56、1.32/0.48）、pnpm 0.07/0.23（0.05/0.22、0.06/0.15）、cargo 37.02/14.81（36.89/7.51、37.08/7.42）。cargo peak 1.707 GB（ext4 1.480、tmpfs 1.227）。tmpdskfs は pnpm 0.32×/npm 0.81× ext4、cargo は 1.23×遅く sys 2×/peak +15%（x86 final の cargo は ext4 と同等だったため arm64 残差として記録） | **完走・残差記録** |
| ディスク上限・ENOSPC・長期 Agent 再生成（R2/R5/M7） | 上限は内部 quota ではなくホスト FS 空き容量/クォータ/VM ディスク（harness の `truncate -s` は cap ではない）と明記。vfs-probe `50756322705` で x86/arm64 両方、4 MiB tmpfs ホストで通常 writer を満杯にし、partial/ENOSPC の受理バイト数と fill 内容一致、commit 済み keep の SHA 不変、full 時 append が ENOSPC で失敗して不変、backing size ≤ ホスト上限、unmount + backing 削除で回収し新 mount の 1 MiB 書込み成功を確認。bump + 一括回収を維持し GC/unlink 回収なし。長期 Agent は「一意データを外部保存、ソース/lockfile/外部キャッシュから再生成可能、partial は破棄、open fd/mmap なし、再生成後検証」を満たす場合のみ destroy/recreate で reset（`research/fs-body.md` §21.4） | **検証・条件明文化** |

- **削除・不採用**: 診断用 `arm64-diag.yml` / `diag_*.{py,sh}` は削除。x18 修正以外の
  新規機構・cache・GC・shard なし。ENOSPC 用の内部容量管理は追加しない。
- **制約**: arm64 cargo の tmpdskfs sys/peak 残差は未解消、arm64 micro に cycles なし
  （x86 bench の rdtsc 依存）、物理 block device 未評価、x86 HW PMU なし。x86_64 の
  既存 final `50731095168` は Makefile 不変のため有効、arm64 は同一 runner 内比較のみ。

### 追加ラウンド 10: arm64 cargo 残差解消・Core OS/CPU 非依存境界・最終 x86_64/arm64 評価・RC `v0.1.0-rc2`（2026-12-21）

詳細は `research/fs-body.md` §22、生データは `results/fs-body/`。製品コードは
`8bfb76f`（FileExtents bulk shift）、`86a0bc8`（many-extents 回帰テスト）、
Core 境界ガードは `fe09a37`。新しい cache/GC/shard/世代管理/データ機構は
追加していない。

| 領域 | 実測・変更 | 状態 |
|---|---|---|
| arm64 cargo 残差の原因・修正（R1/R4/M4/M7） | strace `-e trace=write,lseek -yy` で linker の `out/rg` に 25,401 writes / 35,394 lseek を確認。per-file sorted extent 配列 `FileExtents` の `insert/remove` が 1 slot ずつ `get_in/set_in` するため out-of-order sparse write が O(n·m) だった。`SharedExtents::shift_right/shift_left` を 4 KiB chunk 単位の `ptr::copy`（kernel `memmove`）にし、境界 carry と inline fast path を維持。汎用 `ChunkedVec` 変更 `8672be7` は製品経路で未使用のため `af30839` で revert。cargo diag `50769649328`（Neoverse-N2、3 reps）: tmpdskfs total 19.22 s = ext4 19.26 s / tmpfs 18.64 s、sys 8.16 vs 7.43、`out/rg` write 1.205→0.571 s、quintiles 19/31/44/63/80→17/20/22/25/29 µs。vfs-probe `50771127996` は many-extents 回帰（800 out-of-order extents + 200-extent overwrite、x18/ENOSPC 含む）で x86_64/arm64 両方 success | **原因特定・解消** |
| 最終 x86_64/arm64 body（R1/R2/R3/R4/M4–M7） | x86 `50771491717`（86a0bc8、EPYC 9V45 4 vCPU、2 reps）・arm64 `50772625791`（86a0bc8、Neoverse-V3 4 vCPU、2 reps）、errors 空。4 KiB tmpdskfs create/rename/unlink/readdir/read/write: x86 8,495/4,411/3,344/17,835/1,034/1,351 ns（ext4 19,805/23,011/12,511/49,873/1,729/1,935）、arm64 4,206/2,205/1,591/8,795/964/966 ns（ext4 8,096/7,766/5,496/30,825/1,210/1,215）。cargo: x86 tmpdskfs 14.43 s（ext4 15.38、tmpfs 13.80）、user/sys 31.59/6.88（29.86/6.29）、peak 1.252 GB（1.186/0.909）；arm64 tmpdskfs 12.03 s（ext4 12.77、tmpfs 11.59）、user/sys 22.54/4.73（22.35/4.45）、peak 1.725 GB（1.732/1.400）。npm/pnpm tmpdskfs は x86 0.94/0.15、arm64 0.72/0.11 s。4G memory tmpdskfs x86 0.56 s/peak 267.9 MB（ext4 1.50/295.8、tmpfs 0.46/252.1）、arm64 0.41/269.9（0.70/296.4、0.27/254.6）、全 budget 完走。disk small64 alloc×/write× tmpdskfs 1.001/1.051（x86）・1.001/1.044（arm64） vs ext4 64.4/72.6。lifecycle total tmpdskfs 115 ms（x86、ext4 198、tmpfs 82.5）/69 ms（arm64、ext4 116、tmpfs 43） | **達成（同一 runner 内比較）** |
| Core OS/CPU 独立性（R7/M8） | `rust-engine` workflow に bare-target `cargo check`（x86_64/aarch64-unknown-none）と Core 2 crate の OS/CPU 固有記述 grep ガードを追加（fe09a37）。run `50769638594` は test/formal z3/tla+/miri/fuzz と新 guard を含め success。Linux VFS/FFI/panic asm は Adapter、x18/SIMD/PLT/Kbuild 設定は Makefile に限定 | **達成** |
| 配布・第三者 Action（R5/M8） | 更新 module-release `50773383092` success: `modules` release に x86_64 `7.0.0-1020-azure` と arm64 `7.0.0-1020-azure` の `.ko`/`.sha256`/`.attestation.jsonl` を公開（既存 aws x86_64 assets も維持）。`tmpdskfs-action` self-test `50773764777` 7/7 success（mount/use x86_64・arm64、prebuilt明示、fallback、backing、post）。第三者 repo `yoshi-taka/tmpdskfs-action-test` run `50773977510` 15/15 success: x86_64/arm64 で rustc/headers を隠した prebuilt 自動取得（mounted=true fallback=false module-source=prebuilt、`findmnt` tmpdskfs）、arm64 total 657.4 ms / x86_64 447.2 ms、prebuilt hit 10/10、fallback/unsupported も安全。初回 run `50773769517` は arm64 no-toolchain の実装は成功（mounted/prebuilt/tmpdskfs、total 1,135.1 ms）だが外部 test の `<1000 ms` 固定閾値に network download 1,077.5 ms が当たり失敗したため、test 側を `<10000 ms` に修正して再実行全成功 | **達成（RC2 公開可）** |

- **削除・不採用**: arm64 性能調査用の汎用 ChunkedVec bulk 変更は revert 済み。
  新 cache/GC/shard/世代管理なし。ファイルデータは single backing + clone private
  backing + direct mmap のまま。
- **RC**: 上記 condition に critical issue なし。最新版を release candidate
  `v0.1.0-rc2` として公開する（`v0.1.0-rc1` は履歴として保持）。
- **残制約**: 物理 block device 未評価（loop のみ）、x86 HW PMU なし、arm64
  micro `cycles_per_op=0`（bench の x86 TSC 依存）、arch 間は runner が異なるため
  絶対値比較しない。download は回線依存のため prebuilt 導入時間は 1 秒を超えうる。

### 追加ラウンド 11: RC 固定・残性能候補の限定・GitHub Actions 動作確認と性能評価の分離（2026-12-21）

**固定**: 現在の簡素な実装（`v0.1.0-rc2`、製品コード `86a0bc8` / 文書 `11d791f`）を
release candidate として固定する。single backing file + clone private backing +
direct mmap、Core Engine の OS/CPU 非依存、Linux/arch 固有処理の Adapter/Makefile
閉じ込めを維持し、汎用 FS への発展は目指さない。新しい cache / GC / shard /
世代管理その他の機構は、実 CI / Agent で効果が見込めると確認できるまで追加しない。

**残る性能上の改善候補（この 3 項目に限定）**:

1. L1/L2 局所性と命令数の削減
2. extent 管理の最小化
3. 高並列 write の不要な直列化の除去

上記以外の性能改善や、実 CI / Agent で効果が見込めない機構は追加しない。
各候補を試す場合も、実 workload（cargo/npm/pnpm・VFS body）の同一 runner 比較と
Core 境界チェックを通過させる。

**GitHub Actions の動作確認と性能評価の分離**:

- 動作確認: `tmpdskfs-action.yml`（self-test）と第三者
  `yoshi-taka/tmpdskfs-action-test/.github/workflows/use.yml` は、mount / fallback /
  `module-source=prebuilt` / `findmnt` fstype `tmpdskfs` / データ読み書きだけを検証し、
  時間の閾値で合否を決めない。第三者 repo の再実行 `50800259921` は 15/15 success
  （x86_64/arm64、rustc・headers なし prebuilt、fallback/unsupported を含む）。
  以前の `<10000 ms` チェックは動作確認から削除した。
- 導入性能評価: 新規 `.github/workflows/action-intro-perf.yml`（run
  `50801125893`、x86_64/arm64 各 3 shard）が download / verify / insmod / mount /
  local_intro / total を CSV artifact に記録する。`target_ms=1000` を維持し、
  製品が制御する `local_intro_ms = verify + insmod + mount` の中央値は arm64
  40.6 ms（35.8–41.2）、x86_64 68.9 ms（36.6–194.0）で <1 s を満たす。
  end-to-end total（download 込み）の中央値は arm64 2,538.5 ms（download 中央値
  2,487.6）、x86_64 2,524.5 ms（同 2,474.5）で、この run では GitHub release
  redirect/download が 2.3–3.2 s かかり目標未達だった。workflow は total の
  `meets_target` と download 依存の警告を記録し、外部回線で動作確認を落とさない。
  参考: 同日の第三者 run `50773977510` は x86_64 total 447.2 ms / arm64 657.4 ms
  で <1 s、初回 `50773769517` の arm64 は 1,135.1 ms（download 1,077.5 ms）だった。
- FS 本体評価（`fs-body-eval.yml`）と Action workload 比較（`action-compare.yml`）は
  引き続き性能評価側に分離し、動作確認 workflow と混在させない。

- **状態**: 実装は固定済み。動作確認・性能評価の分離と残候補の限定を文書化し、
  `action-intro-perf.yml` は登録・実行可能な状態。製品コードの追加変更はない。

### 追加ラウンド 12: 導入の追加ネットワーク削減（Action同梱・単一bundle・全導入時間比較）（2026-12-21）

**実装**（ファイルシステム本体の実装は変えない）:

- Action リポジトリ（`.github/tmpdskfs-action/modules/`）に prebuilt module を同梱。
  対応 3 kernel/arch（x86_64 `7.0.0-1020-azure` / `7.0.0-1018-aws`、arm64
  `7.0.0-1020-azure`）を、module bytes + sha256 + `.attestation.jsonl` を 1 ファイルに
  まとめた gzip JSON `.bundle`（各 393–400 KB、計 1.2 MB）として保持する。
- `main.js` は explicit prebuilt → 同梱 bundle → release の単一 `.bundle` asset →
  旧 3 asset → source build の順。同梱 bundle は展開後に sha256、`modinfo`
  (`vermagic`/名前/`tmpdskfs_fs_rev`)、Sigstore attestation のオフライン検証
  （DSSE、Fulcio 鎖、workflow SAN、`github-hosted`、Rekor SET、subject digest）を
  省略しない。`module-origin` output（`bundled`/`release`/`explicit`/`build`/`none`）を
  追加し、同梱経路では `download_ms` を出さず追加ネットワーク通信を行わない。
- `module-release.yml` は `experiments/bench/module_bundle.py` で単一 `.bundle` を
  生成して `modules` release に公開する。旧 action ref 用に legacy 3 asset も残す。
  run `50859486212` が x86_64 azure/aws・arm64 azure の `.bundle` を公開した。
- 検証: `tmpdskfs-action.yml` self-test `50859863852` 10/10 成功。bundled job は
  Action取得後に GitHub release host を `/etc/hosts` で遮断し、`module-origin=bundled`、
  `download_ms` なし、`mounted=true`/`fallback=false`/`tmpdskfs` mount、同一 job 内の
  追加ファイル操作後も module load 回数 1・`/proc/modules` 1 件のまま（再ロードなし）
  を確認。single release bundle job は同梱を隠した状態で `.bundle` 1 asset のみ
  （download 349.5 ms / verify 29.3 / insmod 10.9 / mount 10.8 / total 416.4 ms）を
  使い、legacy fallback なしで成功。第三者 `tmpdskfs-action-test` run `50859868936` は
  15/15 成功（release host 遮断 + rustc/headers なしで `module-origin=bundled`、
  全 prebuilt hit job も bundled、fallback/unsupported も成功）。

**全導入時間の比較**（run `50860305736`、x86_64/arm64 各 3 shards、同一 runner 内）:

| variant | arch | action取得 median (range) ms | module download median ms | module制御 local median ms | action total median ms | 取得+action median ms |
|---|---|---:|---:|---:|---:|---:|
| bundled | x86_64 | 584.8 (489.5–1175.1) | **0** | **56.4** | **70.9** | 671.6 |
| bundled | arm64 | 457.8 (413.3–565.7) | **0** | **42.6** | **56.6** | 516.3 |
| fetch (旧 ref) | x86_64 | 339.7 (317.6–2005.3) | 338.4 | 45.5 | 393.3 | 710.9 |
| fetch (旧 ref) | arm64 | 611.4 (466.9–652.8) | 414.5 | 37.1 | 469.9 | 1122.7 |

- `action total` は action script 開始から mount 完了まで。bundled は download 0、
  module 制御の追加導入コスト（bundle 展開・sha256・modinfo・attestation 検証・
  insmod・mount）中央値 **42.6 ms arm64 / 56.4 ms x86_64**、action total 中央値
  **56.6 / 70.9 ms** で **100 ms 未満目標を満たす**。旧 fetch は download 中央値
  338–415 ms、action total 393–470 ms だった。
- Action取得時間は GitHub runner log の `Download action repository 'yoshi-taka/tmpdskfs@…'`
  から次イベントまでの時間として算出。GitHub の archive 取得は回線・runner で
  大きく揺れ（旧 ref の x86_64 は 317–2005 ms）、Action archive も同梱 bundle 追加で
  gzip 0.83→2.04 MB に増えるため、取得込み合計は 516–672 ms（中央値）で
  プラットフォーム依存。Action取得自体は 100 ms 未満ではないが、action が制御する
  追加導入コストは <100 ms かつ追加 network はゼロ。全導入時間は旧 fetch と比べ
  arm64 で約 0.5–1.1 s 短縮、x86_64 は回線ノイズ込みで同等〜短縮（中央値 710.9→671.6 ms）。
- 旧来の <1 s target は action-controlled total で維持し、`action-intro-perf.yml` は
  bundled の `local_median < 100 ms` と `total_median < 1000 ms` を検査する。
  ネットワーク通信の最適化ではなく、実行時 module 取得通信そのものを削除した。

## 13. CI / Coding Agent 専用 FS 研究開発方針（2026-12-22 固定）

**目的**: CI / Coding Agent 専用の最小・高速・低メモリな disk-backed filesystem を
開発する。汎用 FS との機能競争は行わず、不要な仕事をしないことで既存 FS を上回る。
現在の release candidate（`v0.1.0-rc2`、製品コード `86a0bc8`）を baseline とし、
以下の 3 項目だけを研究・改善対象とする。既存実装の最適化自体を目的とせず、
既存構造を持たない方式も比較対象とする。

1. L1/L2 局所性と命令数の削減
2. extent 管理の最小化
3. 並列 write の不要な直列化の排除

### 13.1 L1/L2 局所性と命令数

- 実際の hot path を Core Engine 単体と VFS 経由で分離し、lookup / create /
  stat / read / write / rename / unlink / readdir の各操作を計測する。
- 取得可能な範囲で cycles/op、instructions/op、L1D miss/op、L2 miss/op、
  LLC/TLB miss/op、メモリ参照回数、dependent load 深さ、cache line 跨ぎアクセス、
  branch/branch miss、確保回数、実参照 metadata bytes を報告する。PMU が使えない
  環境では推測値を報告しない。キャッシュミス率だけでなく操作あたり miss 数と
  実行時間を重視する。
- Node / Child / FileData / NameArena / Extent の全 field を、全操作で必要 /
  特定操作のみ / 安価に導出可能 / VFS 互換性のみ / checkpoint のみ / 重複・不要
  に分類する。Node と FileData の分離参照、Child→Node 間接参照、Node と VFS
  inode の重複、handle/index/offset の重複、未使用 padding、名前管理の間接参照、
  空ディレクトリ・空ファイルの状態量を監査する。圧縮前に情報自体の削除を考える。
- fixed16 を基準に、必要性のある候補だけを最小実験する: AoS / SoA / hot-cold
  分離、lookup に必要な情報の連続配置、ディレクトリ単位局所配置、短名 inline +
  長名 arena、packed record、cache-line 単位 group probe、dense ID 直接参照。
  実ファイル名分布（npm/pnpm/cargo）、10k/100k/1M/10M entries、少数巨大 dir、
  多数小 dir、sequential/random/Zipf、create/delete/rename churn で評価し、
  L1/L2 に収まる条件と境界、ファイル数増加の性能劣化曲線を測る。struct size
  削減だけを成果にせず、メモリ参照・命令数・実行時間で判断する。
- SIMD は手段であり目的ではない。group probe、短 filename 比較、hash/fingerprint
  一括比較、extent 範囲探索について scalar 最小実装と比較する。kernel SIMD 制約を
  避けるための不要な処理・状態保存を増やさず、Core Engine の移植性を維持する。

### 13.2 Extent 管理の最小化

- 空ファイル、単一連続領域、sequential append、少数非連続、sparse file、
  大量 out-of-order write、truncate / overwrite、clone COW を区別し、
  実 workload の大半の file（1 extent）に汎用 extent map の管理コストを
  負わせない。extent 探索の高速化より先に、allocation policy の分断、append 配置、
  上書き split、sparse write、COW 分割、merge されない連続範囲など extent が
  増える理由を調べ、不要な extent を生成しない。事前割当による空間増幅や不要な
  disk I/O は避ける。
- 単一 extent の read/write が範囲検証と address 計算だけで成立する経路を追求し、
  extent lookup、pointer chasing、arena 参照、split/merge 判定、確保、全体走査、
  配列シフトを削減する。
- arm64 linker の約 25,400 extent 事例を必須評価対象とする。現行連続配列 + bulk
  shift と、小さな独立 chunk 管理、sparse index、分断時だけ使う追加表現などを
  1 / 2 / 8 / 100 / 1k / 25k / 100k extent の lookup / insert / overwrite /
  truncate で時間・命令数・移動 bytes・メモリ量比較する。B-tree、複雑な range
  tree、汎用 extent allocator を最初から導入しない。通常 file を高速に保つ例外
  経路とし、複雑 file の対応コストを全 file に課さない。

### 13.3 並列 write の不要な直列化排除

- 独立 file write の主要律速が Core mutex ではなく single backing inode の host
  FS lock であるという既存実測を前提に、Core mutex の細粒度化・lock-free 化を
  無条件に繰り返さない。Core Engine 内共有状態、allocation/extent commit、VFS
  Adapter 制約、backing inode 競合、host page cache/writeback、物理 disk 帯域・
  IOPS を分離する。
- 同一 file 以外の write で順序保証が本当に必要な状態（disk 領域割当、file size、
  extent、namespace、backing I/O）を特定し、物理データ write と metadata commit を
  分離できるか検討する。排他的所有、事前予約、不変情報、独立範囲アクセスで共有
  可変状態を減らす。同一 file の原子性、partial write、ENOSPC、allocation failure、
  COW 正当性は維持する。
- single backing を変更不能な前提としない。独立範囲並行 write、複数 write 結合、
  range reservation、host FS 呼び出し削減、最小限の backing 分割、下層 FS を
  経由しない経路（利用可能環境のみ）を必要に応じ最小実験する。以前の
  multi4/multi16/CPU専有方式を理由なく製品へ復活させず、実 CI/Agent で十分な
  改善がある場合のみ採用し、管理機構・メモリ・fsync 回数・空間増幅も評価する。
  GitHub-hosted runner に専用物理 block device があると仮定しない。
- 1/2/4/8/16/32 threads で同一 file、異なる file・同一 dir、異なる dir、
  sequential write、random overwrite、append、metadata と write の混在を測定し、
  throughput、p50/p95/p99 latency、CPU 時間、lock wait、cache miss、disk I/O、
  メモリ、scaling 効率を評価する。microbenchmark 改善だけで採用せず、実并行
  build、package install、複数 Agent のファイル更新でも確認する。

### 13.4 共通設計原則・採用条件・報告

- 最適化優先順位: (1) 処理を削除 (2) 状態を削除 (3) 共有状態をなくす
  (4) 間接参照をなくす (5) 個別処理を一括化 (6) メモリ配置改善
  (7) 残存処理を SIMD 等で高速化。
- ロック、inode、extent、hash table、allocator を当然必要と扱わない。
  Core Engine は OS/CPU 非依存、Linux 固有処理は VFS Adapter に隔離する。
  維持する性質: disk-backed、小ファイル密配置、低 DRAM、bump allocation と一括回収、
  可能な限り単一データ owner、高速 Allocate/Clear、最小限の互換性、x86_64/arm64 の
  動作と正当性。
- 変更は独立に A/B 評価し、現在の RC / 改善後 tmpdskfs / ext4 / tmpfs を同一 runner
  内ランダム順・反復で比較する。実 CI の npm/pnpm/cargo に加え Agent の探索・編集・
  生成・削除を評価する。重要な変更は複数独立 runner で再現性を確認する。
- 性能改善のために小ファイル disk 効率、低メモリ完走率、通常 I/O、データ整合性、
  初期化・破棄、総メモリ使用量を退行させない。複雑性を増やす変更は実 workload で
  明確な価値がなければ棄却し、有効な機構だけを現行実装に統合する。
- 各ラウンドで削除した処理・state/field・メモリ参照・命令・lock/同期・
  copy/allocation、メモリ量と disk 消費の変化、実 workload 改善幅、棄却設計と理由を
  報告する。改善候補の列挙や文書作成だけで終了せず、有望候補は実装・検証・比較まで
  実施する。
- スコープ外: GitHub Action の追加最適化、Workspace 管理機能追加、CAS、Lazy
  Restore、GC、世代・履歴管理、独自キャッシュ追加、Windows/macOS Adapter 実装、
  汎用 FS 化。本 3 領域と設計原則は `AGENTS.md` にも永続化する。

### 13.5 研究 Round 1（2026-12-22）: Core metadata hot-path fusion

実装候補は `69b0507` + `3c483c5`（研究ブランチ上。RC tag `v0.1.0-rc2` は
変更せず baseline のまま）。詳細・field 監査・全表は
`research/hotpaths.md`、raw は `results/hotpath/`。

- **削除した処理**: `tmpdskfs_ns_lookup_iget` / `tmpdskfs_ns_iget` /
  `tmpdskfs_ns_lookup_or_create_file` の `lookup/stat/aux/open` 多重 Node 参照を
  Core の fusion API `lookup_open` / `open_stat` / `lookup_or_create` に統合。
  `create` miss の重複 `find_with_hash` と重複 table probe を削除。
  `tmpdskfs_write_commit` の `stat`+`set_size` を `set_size_if_larger` の
  1 Node access に削減。既存 file の O_CREAT open では name validation を
  miss 後に移し name scan を削除（一度目は lookup 前に置いて逆効果だったため
  棄却・修正）。削除した field/state/lock/copy/allocation は 0（`Stat` 返却
  copy に aux を追加したが Node 40 B・memory 12,435,456 B/100k は不変）。
- **Core Engine 実測**（`hotpath-eval.yml` run `50874263140` / `50874763777`、
  arm64 PMU は setup 差分、x86 PMU なし・推測なし）: name_len=10 で
  lookup instructions/op 507→414、cycles/op 325→314、L1D loads 121→110、
  stat/iget instructions 136→88、cycles 148→47、ns/op 46.6→14.7、
  create cycle instructions 1642→1443、cycles 328→286、ns/op 102.9→90.0、
  write size instructions 115→87、cycles 55→47、ns/op 17.4→15.0。
  2 回目 runner でも instructions 削減は再現。L1D miss/op はほぼ不変
  （2.74→2.67 等）、L2/LLC/TLB/dependent-load/cache-line-straddle は runner で
  取得できず未計測として明記。
- **VFS/実 workload**: micro 全 op の old/new 比は 2 run・2 arch で概ね ±3–5%、
  cargo は x86 0.988/0.991、arm64 0.971/0.992 と小幅改善だが npm/pnpm は
  ノイズ混在。VFS/実 workload で明確な勝ちが未確認のため **RC へは未採用**。
  次ラウンドで extent 最小化（単一 extent 経路・1/2/8/100/1k/25k/100k
  ベンチ）と並列 write 分離、VFS 再現性確認を実施する。

### 13.6 研究 Round 2（2026-12-22）: 構造比較・working set・VFS寄与・extent baseline

詳細表は `research/hotpaths.md`、raw は `results/hotpath/`。

- **fused 実装の構造比較**: baseline `86a0bc8` に対し Core+Adapter は
  +137/-59 行（net +78、テスト +32）、公開 Core メソッド +4、stored field /
  state / lock 追加 0（Node 40B・Child 16B・FileData 40B・Extent 24B 不変）。
  VFS の Core 呼び出し経路は lookup 4→1、iget 3→1、existing create/open 4→2、
  create miss probe 3→2、write size 2→1 に短縮。namespace tests + vfs-probe
  `50879882891`（x86_64/arm64）成功。プロセス経路は簡素化・退行なしだが、
  総コード/API が増えており「構造が簡素化された」とは言い切れないため **RC 未採用**。
- **working set**: `ws-eval` `50880554734`。arm64 は mem 57KB (n=512) まで
  random lookup ~42–43ns、115KB 50ns、0.86–3.4MB 54–93ns、6.8MB 108ns、
  13.6MB 129ns、27MB 225ns、107MB 331ns。L1 境界付近は平坦、L1→L2 で徐々に
  上昇し、L2 超過後 (64k→128k→256k entries) に急増。sequential/local は 1M で
  170/186ns と random 331ns より小さい。L2/LLC miss 数は PMU 非対応のため
  推測しない。
- **VFS寄与**: Core stat 46.6→14.7ns の 31.9ns 削減は VFS stat ~1,036ns に対し
  上限 3.1%（warm cache ではさらに小）。lookup/create/write も Core 削減分は
  VFS syscall/backing の 1% 前後以下で、VFS の ±3–5% ノイズに埋もれる。
  cargo strace `50880945952`（tmpdskfs clean/inc/test）では clean build の
  openat 13,952 calls/0.18%、statx 11,678/0.11%、fstat 10,110/0.12%、
  newfstatat 4,770/0.04%、unlinkat 1,499/0.02%、mkdirat 602/0.01%、
  getdents64 834/0.01%、renameat 91/<0.01% で、metadata 合計は traced time の
  約 0.3–0.5%。read/lseek/write が支配的で、Core metadata 深掘りの VFS wall
  上限は小さい。
- **extent**: `extent.rs` に空 map 直接 insert（探索/merge なし）と単一 extent
  lookup 直接経路（store get 1 回）を実装、境界 test 追加。`extent-eval`
  `50880559978` の arm64 で lookup 1.9ns(1)→67ns(25k)→128ns(100k)、
  random insert 25k 3.49µs/100k 14.76µs（moved 3.75/59.8GB）、overwrite
  25k 13.2µs/100k 56.4µs（moved 60/240GB）、truncate 1.8–17.8ns。sorted array +
  bulk shift の O(n) は残り、次に 0/1-extent を複雑化しない例外表現を比較する。
  また overwrite 時の `try_reserve(1)` が全容量 map で Vec 容量を倍化する観測あり。
- **並列 write**: 既存 `par.csv`/`host-inode.csv` では Core lock wait は 1600 ops
  合計 1.7µs、T16 diff-inode write 6.94µs（host diff 2.47 / same 6.84）、
  same-file T16 19.9µs。backing inode 直列化が律速で、32 threads・p95/p99・
  実並列 build の頻度は未計測。Core mutex 再最適化はせず、single backing
  inode 制約の実測と最小分割/予約の要否だけを次に評価する。

### 13.7 研究 Round 3（2026-12-22）: extent 生成理由・例外表現・直接疎マッピング・並列 tail

詳細表・全生データは `research/hotpaths.md` Round 3 と `results/hotpath/`。
baseline RC `v0.1.0-rc2`（製品コード `86a0bc8`）は変更していない。

- **実リンカの extent 生成（評価専用 trace: `extent-trace.yml` `50888201466`、
  ベースライン `50885879275`）**: ripgrep pinned `3e85c6c` の clean cargo build /
  test --no-run を tmpdskfs 上で計測。arm64 は write 51,028 回・400.7MB、ftruncate
  先行ファイル 0、総 extent 36,401・最大 18,954（`rg` 52.1MB）。上書き bytes は
  1,120 のみ、物理分断 34,824 対 論理 hole 128 で、99.6% は「論理順でない
  write 順序 + ページ-aligned dense allocation」による merge 不能だった（offset
  分類 append 7,356 / 既存範囲内 rewrite 42,123 / offset0 1,666 / gap 216）。
  x86_64 は write 5,408 回・284.2MB、ftruncate 先行 15 ファイル（120.9MB）と
  複数 write 出力があり、総 extent 3,932・最大 298・物理分断 2,450 対 論理 30。
  ftruncate だけを見る direct map は原因に合わないため棄却。
- **extent 表現比較（`extent-variants.rs`、`extent-eval` `50885880080`）**:
  1/2/8/100/1k/25k/100k で現行 sorted array、sparse index、独立 chunk
  (16/32/64) を同一意味論・8,000 random differential check 付きで比較。arm64
  100k で chunked32 は insert 9.14µs→218ns（moved 59.8GB→70.1MB、instructions
  85,072→1,189、cycles 29,266→754）、overwrite 37.1µs→250ns（moved 240GB→
  87.9MB、instructions 319,705→1,331）、truncate 20.1→7.2ns・memory
  2.40→1.25MB。代償は lookup 8–14% 低下（100k 87.2→94.7ns）と random-build
  memory +48%（3.54 vs 2.40MB）、userspace allocation 4,484 vs 1。1/2/8 では
  424–1,576B と大きく、通常ファイルには不向き。sparse index は lookup 14–18%
  改善だが overwrite 3–7% 低下・memory +1–2%・余分な状態のため単独候補は棄却。
  chunked32 は例外候補として保持したが、直接疎マッピングで実リンカの最大
  extent が 48/9 に下がったため production へは未採用（ベンチ・check は保持）。
- **疎線形 direct mapping 候補（`b48d55d`、`d36c415`、`394b5b9`）**:
  非 clone で既に 4KiB 以上 mapped のファイルの未カバー range を、ページ整列した
  sparse backing span に `base + (foff - start)` で直接対応付ける。予約は
  4KiB から最大 16MiB の幾何級数、次の既存 extent で上限、未書き込み hole は
  backing hole（実ブロック 0）。小ファイルは dense packing のまま、clone /
  base limit / 確保失敗は旧 extent 経路へ fallback、truncate は extent を切り詰め
  旧データを復活させない。Extent 24B・FileData 40B・field/state/lock 追加なし。
  x86 で露見した direct mmap の dirty folio coherence 不整合を修正し回帰 test
  追加。trace では arm64 build/test の extent 36,401→2,253 / 31,076→658、最大
  18,954→48、物理分断 34,824→781、x86 3,932→1,745 / 1,335→455、最大 298→9。
  最終 `vfs-probe` `50888196013` は両 arch 成功（pre-sized sparse / mmap coherence /
  ENOSPC / COW / truncate / bulk reclaim 含む）。A/B `extent-direct-eval`
  `50888191234`（同 runner・乱順 2 reps・baseline/ext4/tmpfs 比較）では disk
  割当は全 pattern 同一（small64 3,203,072B、small4k 81,920,000B、large64m
  67,108,864B）、real workload は npm/pnpm/cargo が概ね同等〜数 % 改善（arm
  cargo 18.79 vs 19.16s、x86 13.56 vs 13.59s、npm 1.245 vs 1.270 / 0.870 vs
  0.895s、pnpm 同等）。一方 micro 1MiB/16MiB create/write に最大 5% の差、並列
  micro write に両 arch T4 1.28x の説明不能な分散、arm cargo peak 1 反復
  1.655 vs 1.600GB があり、**RC へは未採用**。fused 候補（core +79 行/API +4、
  旧 API は FUSE/tests の異なる意味論のため削除不能、実 workload 勝ちなし）は
  **棄却**。direct 候補を採用するには fused を含まない clean baseline 抽出と
  再反復が必要。
- **並列 write（`parallel-write-eval` `50888944709`）**: host single inode の
  pwrite は T16/T32 mean 9.0–11.3µs・p95 9.6–10.6µs・p99 32–38µs、diff inode は
  mean 2.5–3.6µs・p95 2.5–4.1µs・p99 6–9µs で直列化は実在。しかし tmpdskfs の
  diff_inode_write T32 は 11.0–12.4µs（ext4 3.2–4.0、tmpfs 3.7–7.6）、Core lock
  wait は 3,200 ops 合計 ≤6.6µs と無視でき、p95/p99 の差は backing inode 側。
  実 parallel cargo は j1→j4 で arm 27.3→9.65s / x86 25.0→11.6s（ext4/tmpfs と
  1–2% 差）、Agent 1→8 は arm 0.081→0.041s / x86 0.157→0.074s（ext4/tmpfs と
  同等）。real workload で single backing が wall を支配していないため、backing
  分割・range reservation は **管理状態/fsync/空間増幅に見合う根拠なしとして棄却**。
  Core mutex は再最適化しない。
- **Lookup 局所性**: Child-only `lookup` は既に Node を避ける。local arm64
  `ns_ws ino` vs `lookup_open` は 1M random 69.0 vs 131.7ns で Node 参照は大きいが、
  stat/open には必須で hard link 共有・FileData 分離理由があり、Node+FileData
  統合は全 node に 40B 追加・重複状態・lifecycle 問題を生む。L2/LLC/TLB miss は
  PMU 非対応で推測しないため、配置変更は **未採用（保留）**。VFS metadata 寄与上限
  (~3.1% stat / traced 0.3–0.5%) のため VFS 深掘りもしない。
- **追加 workflow**: `extent-trace.yml`、`extent-direct-eval.yml`、
  `parallel-write-eval.yml` を登録し、`extent-eval.yml` を表現比較版へ更新。
  実行: `gh workflow run extent-trace.yml --ref instant-clone-kernel` 等。

### 13.8 研究 Round 4（2026-12-22）: clean baseline 最終 A/B と sparse linear direct mapping 採用

`extent-direct-clean` は製品 baseline `86a0bc8` から fused 等を含まず
sparse linear direct mapping だけを抽出したブランチ。`vfs-probe`
`50894668091`（x86_64/arm64）、`direct-final-eval` `50894662573` が成功。
詳細・raw は `research/hotpaths.md` Round 4 と `results/hotpath/direct-final-*`。

- **trace A/B（同 runner 乱順 2 reps、ripgrep `3e85c6c`）**: arm64 build の
  extent 35.5k→2.3k（最大 18,960→48）、extent inserts 48.4k→2.5k、removes
  12.7k→5、moved bytes 2.63GB→114.6KB、live metadata chunks 2.95MB→0.88MB
  (-70%)。x86 build 3,956→1,791（最大 298→9）、moved 2.76MB→10.4KB、
  live chunks 940→858KB。論理 bytes と backing apparent size は不変、
  backing 実 allocation は 0.8–1.5% 減、disk suite の small64/small4k/
  large64m は同一（3,203,072 / 81,920,000 / 67,108,864 B）。物理 write 量は
  制御 disk suite で同等、trace の diskstats は runner I/O 雑音を含む。
- **性能・正当性**: micro ops は概ね ±5% 以内（x86 open/read_path が
  +3–5% の最大差）、mmap write は arm -19% / x86 -22%、read fault は混合。
  128/256/512MiB 制限は両 arch 2/2 完走（OOM なし、計測は変動あり）。
  npm/pnpm/cargo/Agent は同等〜数 %（arm cargo 19.23→18.55s、x86 cargo
  13.79→13.83s、Agent p8 arm 44→46ms / x86 33→34ms、ext4/tmpfs 比較でも
  同等）。sparse zero / truncate 非復活 / partial write・ENOSPC / 1GiB
  sparse と EFBIG/offset overflow / interleaved multi-file span / mmap
  coherence / clone COW・base 不変 / 並行 write の回帰 test が両 arch 成功。
  **sparse linear direct mapping を採用し、`v0.1.0-rc3` とする。**
- **残 extent と局所性**: direct 後の 86–87% ファイルは 1 extent、map 省略は
  例外 table/flag の追加状態が必要なため不採用。Child 未使用 4B の hash
  fingerprint による NameArena 参照削減は `namespace-fingerprint-eval`
  `50895628063`（実 npm/pnpm/cargo 分布、10k/100k/1M、両 arch）で
  指示・遅延・メモリに再現性のある改善なし（memory 同一、instr ±1% 以内）
  のため棄却。Node/FileData 統合・directory-local Node 重複も状態増のため
  不採用。chunked32/sparse index/fused/sharded backing/Core mutex 分割は
  引き続き棄却。以上で extent・並列 write・局所性の研究は完了とし、
  効果のない機構を追加しない。

### 13.9 最小構成の確定（2026-12-22）

- 製品経路の最小構成を確定した: OS 非依存 Core Engine（tmpdskfs-engine）、
  OS 固有 C Adapter（vfs_probe）、single backing、dense packing、
  sparse linear direct mapping、inline extent、bump allocation と一括回収、
  direct mmap、高速 Allocate/Clear。Node 40 B / Child 16 B /
  FileData 40 B / Extent 24 B を維持する。
- 評価専用の `tmpdskfs_extent_trace` / `EXTENT_TRACE` / `EXTENT_DIRECT`
  切替を製品 module と Makefile から除去し、direct mapping を通常経路にした。
  fused Core API（`lookup_open` / `lookup_or_create` / `open_stat` /
  `set_size_if_larger` / `Stat.aux`）、chunked32/sparse index/fused 等の
  実験 example、Round 1/2 の未採用 Core 変更を最終 branch に残さない。
- 最終製品コード `3383750` に対し、`vfs-probe` `50897961400`
  （x86_64/arm64）と `rust-engine` `50897967595` が成功。`module-release`
  `50897972602` で x86_64/arm64 の prebuilt module と attestation、
  3 kernel/arch の `.bundle` を再生成し、`.github/tmpdskfs-action/modules/` に
  反映した。`tmpdskfs-action` `50899619405` は bundled module のオフライン
  attestation 検証を含め成功。最終 branch HEAD の `vfs-probe` `50899653365` も
  両 arch 成功。
- `README.md` に最新 FS 性能表、実 CI/Agent 性能、extent・メモリ・ディスク
  効率、単一 backing・sparse・mmap・低メモリの既知の制約を記載した。
