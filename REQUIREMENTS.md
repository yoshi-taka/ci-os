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

FS 本体性能の根拠は §12 と `research/fs-body.md`（checkpoint/clone なし）を使う。
下の R5 と R1/R3 の workspace/clone に関する記述は補助機能の根拠であり、
FS 本体性能の到達根拠には使わない。

| 要件 | 現行の機構 | 状態 | 根拠 |
|---|---|---|---|
| R1 | pool/chunk namespace、名前 arena、buddy ディレクトリ表、extent map、VFS ブリッジ | **一部（FS 本体）** | FS 本体: 4K create/rename/unlink/read は ext4 より速く、1k→1M のスケールも flat（create 0.11× ext4）。一方 64 KiB 以上の read/write は ext4 の 1.9–9.1×遅く、1M readdir は ext4 の 2.37×遅い（§12）。workspace 生成 43 ms は補助機能の値 |
| R2 | base/private backing file、file page cache、direct data path | **達成** | データは backing file 上に dense 配置。FS 本体の disk 使用/write amp は §12（4K 以上で 1.00–1.04×）。metadata は揮発（永続化なし） |
| R3 | 48 B node、密な inode 番号、共有 checkpoint image、`Ctx` 5,992 B、chunk 単位 COW | **一部** | FS 本体: 3.2 MB の 64B×50k files は RustFS 3.2 MB（RAM 実装 tmpfs 204.8 MB、ext4 206 MB）。200 MB working set は 128M cgroup で完走（tmpfs は OOM、ext4 の 2.3×速い）。ただし 4G で peak 268 MB と tmpfs 252 MB に近く、cargo では tmpfs より 376 MB 高い。workspace 222 MiB 等は補助機能の値 |
| R4 | per-ctx lock、4 KiB data path、SIMD なし | **一部** | FS 本体: 4 KiB warm read/write は ext4 より速いが tmpfs の 1.2×/1.9×。大ファイル read/write は 2 copy・per-4K lock で遅く、16 thread の create/read/write スループット倍率は 2.5–4.9×（ext4 5.1–7.0×、tmpfs 5.0–10.3×）。CPU・帯域の専用測定と PMU cache/TLB は未達（§12） |
| R5 | Workspace lifecycle（Allocate/Restore/Clone/Clear/Release）、private backing、Clear と Release の分離 | **達成（補助機能）** | mount 3 ms、Clear 2 ms（in-kernel 3 µs）、Release 合計 100 µs。100 回・10,000 回反復で alloc p50 1.9–2.0 ms（p99 2.3 ms）、約 250 workspace/s、mount 失敗 0、max_pending 0。0/10k/100k/1M sweep は完了（§11）。FS 本体性能には計上しない |
| R6 | VFS: read/write、mmap、truncate、rename、unlink、hardlink、symlink、mode、readdir | **一部** | ripgrep の `cargo build`、npm ci、pnpm install、cargo clean/incremental/test が FS 本体評価で完走（3/3）。pnpm は RustFS 0.63 s vs ext4 0.15 s。git/pnpm/go を含む実 CI ツール列の通し確認は未完了 |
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

性能の記録は §2.1 の区分（FS 本体性能 / 補助機能）を必ず明記する。
補助機能の測定値は FS 本体の性能値として引用しない。

## 11. Phase 1 完了条件と現状（GitHub-hosted Linux x86_64）

最終更新: 2026-12-20
状態: **Phase 1 完了**。全条件を満たしたため release candidate
`v0.1.0-rc1` を作成した。生データは `results/phase1/`、実行ログは各 run の
GitHub Actions artifact に残す。

| 条件 | 状態 | 根拠（実測値・CI run） | 適用限界 |
|---|---|---|---|
| 別リポジトリから Action を導入可能 | **達成** | `yoshi-taka/ci-os-action-test` から `uses: yoshi-taka/ci-os@instant-clone-kernel` で run `50621881475` の 11/11 ジョブ成功。prebuilt hit 8/8（`7.0.0-1020-azure` 7、`7.0.0-1018-aws` 1）、`module-source=prebuilt`。rustc と kernel headers を隠したジョブも成功（total 274.2 ms）。fallback と未対応 kernel も同 run で成功 | 自動取得は Action が `yoshi-taka/ci-os` のときだけ有効。既定で対象は Linux x86_64。arm64 は未検証（parked） |
| 非対応環境で既存データを壊さず fallback | **達成** | 同 run `50621881475` で非空 mount point は `mounted=false / fallback=true / module-source=fallback`、既存ファイル維持。未対応 kernel `6.8.0-1077-azure` は asset 404 の後に安全に fallback（module 未ロード）。self-test run `50621883838`（5/5）で非空 mount point、既存 backing の SHA-256 不変、post cleanup が自分の rustfs mount だけを解除し tmpfs には触れないことを確認 | fallback 時は通常の runner FS 上でジョブが続く。mount point が非空なら中身は見えない（隠さない） |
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

## 12. FS 本体性能の再評価（2026-12-20、checkpoint/clone なし）

詳細な表と考察は `research/fs-body.md`、集約 CSV は `results/fs-body/`。
生データは run `50624866626`（micro）、`50624633941`（read/perf/scale/memory/
workloads）、`50625074101`（disk）の artifact。RustFS は通常 writer mount
（`rustfs_mem_blocks=0`、`rustfs_checkpoint=` なし）で、module は最新 source を
local build。比較は ext4（loop image, default journal）と tmpfs。各 suite は
同一 runner 上で FS をランダム順に回し、特に記さない限り中央値。job ごとに
CPU が異なるため絶対値は run 内比較のみ有効。

| 領域 | 結果（RustFS と ext4 / tmpfs） | 状態 |
|---|---|---|
| 通常操作（10k × 4K, 1t） | create 0.44× / 1.19×、read 0.61× / 1.20×、write 0.72× / 1.89×、rename 0.20× / 0.95×、unlink 0.29× / 0.69×（RustFS/ext4, RustFS/tmpfs の mean ns 比）。stat/open warm は 1.0× | 小ファイル metadata は ext4 より速い。tmpfs には create/read/write で劣る |
| サイズ 64B–16MiB | 64B-4K は ext4 より速いが、64K 以上で大ファイル read は 3.0–4.7× ext4、1.9–2.3× tmpfs、write は最大 9.1× ext4 / 3.3× tmpfs | **一部**。大ファイル data path が弱点 |
| ファイル数 1k→1M | create 1.16×劣化（ext4 3.89×）、rename 1.65×（3.49×）、unlink 1.90×（4.21×）、read 1.03×。1M readdir は RustFS 337 ns/entry vs ext4 142 ns（2.37×遅い） | metadata は flat だが readdir と extent/name 処理に課題 |
| 並列度 1→16t | create/read/write の T16 倍率は RustFS 2.5/4.1/4.9×、ext4 6.7/7.0/5.1×、tmpfs 5.0/9.2/10.3×。per-ctx mutex と per-4K lock で直列化 | **一部**。並列 write/read の伸びが悪い |
| メモリ予算（50k×4K=200MB, cgroup） | 128M: RustFS 2/2 完走 4.67 s、ext4 2/2 10.53 s、tmpfs 0/2 OOM。256/512M: RustFS 4.08/1.16 s vs ext4 11.89/6.21 s。1G/4G: tmpfs 0.38 s < RustFS 0.66 s < ext4 1.04–1.94 s | 制限時は RustFS が ext4 より速い。余裕時は tmpfs が最速。RustFS peak 268 MB（tmpfs 252 MB） |
| ディスク・write amp | 50k×64B: RustFS 3.20 MB・write amp 1.04×、ext4 206 MB・72.6×、tmpfs 204.8 MB RAM。4K 以上は RustFS 1.00–1.04×。RustFS は unlink で disk を解放しない（data は残る） | 小ファイルで ext4 の block/journal 増幅を避けられる。metadata 揮発の効果を含む |
| 実 workload | npm 1.29 vs 1.32/1.28 s、pnpm 0.63 vs 0.15/0.11 s（install 相が遅い）、cargo 19.33 vs 19.12/19.00 s（clean/incr/test ほぼ同等、peak RustFS 1.29 GB vs tmpfs 0.92 GB） | cargo 主体は同等〜わずか不利、pnpm は不利 |
| CPU/cache/TLB | PMU 非公開のため L1/L2/LLC/TLB miss と instructions/op は **未測定**。rdtsc cycles/op と software events は取得: 例 4K read 3,324 cycles RustFS vs 2,569 tmpfs vs 5,227 ext4 | **未達（測定基盤）**。PMU のある環境が必要 |

### root cause（実装と測定から）

- **read が ext4 に負ける条件**: 大ファイル warm read。`read_iter` が 4 KiB ごとに
  backing file の `kernel_read()`（copy 1）→ `copy_to_iter()`（copy 2）を行い、
  さらに per-ctx mutex、extent の先頭からの lookup、stats 更新を通るため、
  1 MiB で 256 回の固定費が乗る。ext4/tmpfs は page cache から 1 copy のみ。
  cold 大ファイルは disk 律速で ext4 と同等、cold 小ファイルは RustFS が
  dense backing の readahead で ext4 より速い。
- **tmpfs との差**: tmpfs は backing file を持たず page cache そのもの。
  RustFS は direct path でも backing file の page cache を経るため、
  1 copy 増・別 VFS read/write・extent map・per-4K lock が残る。
  small warm read は syscall 固定費が支配的で差は 1.1–1.2×、write は 1.8–1.9×、
  大ファイルは 1.9–3.3×。
- **不要な処理**: create の 7 回の lock/unlock（create+mode+aux+FileData+
  iget 内 stat/open/aux）、name の二重 write と byte 単位 `ChunkedVec`、
  入力名の再 hash、remove の二重 find、per-4K lock/stats、append の全 extent
  線形 scan、readdir の全 slot 走査・二重 copy・`dctx->pos` 無視、
  evict の histogram 計測。詳細と行番号は `research/fs-body.md` §10。
- **L2**: 48 B Node / 12 B Child / 24 B Extent / 64 B FileData で、small file の
  hot path は 1 cache line に収まる。一方 lookup は table/Node/Name の 3 本の
  離れた stream、100k で Node 4.8 MB が L2 2 MiB を超える。`ChunkedVec` の
  要素アクセスは runtime 除算を通り、`read_folio` は memset+copy の 2 pass、
  `kmalloc(4104)` は 8 KiB slab 丸めの可能性。PMU がないため miss 率は
  未確定であり、構造と作業量からの評価に留める。
- **メモリを増やさずに高速化する余地**: 4K ごとの lock/Guard を syscall 単位に
  まとめる、stats/計測を外す、`ChunkedVec`/name を slice 単位にする、
  create の多重 lock と二重 find を統合、readdir cursor と name 1 copy、
  extent append fast path/cursor、per-ctx lock の cacheline 分離。
  いずれも Node/Child/Extent/FileData のサイズや backing file 構造を変えず、
  追加 DRAM なしで実装可能。実装と A/B 検証は未実施（次の作業候補）。
- **性能上限の扱い**: 現状の性能は「既存実装の性能」であり、FS のあるべき
  上限ではない。1 copy 化や page cache 直結はアーキテクチャ変更になるため
  Phase 1 の範囲と分けて判断する。
