# HANDOFF: Phase 1（GitHub-hosted Linux x86_64 / arm64 Actions）

最終更新: 2026-12-22（tmpdskfs 改名）
状態: **Phase 1 完了 + 3領域研究 Round 4 完了 + tmpdskfs 改名・最終回帰 + POSIX conformance audit**。
正式名称を **tmpdskfs（Temporary Disk File System）** に統一した:
リポジトリ `yoshi-taka/tmpdskfs`、Cargo crate `tmpdskfs-engine` /
`tmpdskfs-engine-kernel`、kernel module `tmpdskfs.ko`（name `tmpdskfs`）、
mount type `tmpdskfs`、GitHub Action `tmpdskfs`、第三者テスト
`yoshi-taka/tmpdskfs-action-test`。FS 本体のアルゴリズムは clean baseline `86a0bc8`
+ sparse linear direct mapping（product code `3383750`）から変えていない。
既定ブランチ `main` は従来 workflow のみの同期で product code が旧 `4cb28eb` のままだったため、2026-12-22 に `instant-clone-kernel` を merge し、`main`（merge commit `4c2c94b`）が最新 product tree を持つように修正した（`tmpdskfs-action.yml` on `main` run `51002239632` 10/10 成功）。改名後の product branch は `instant-clone-kernel`（最新 `1930090`、2026-12-22 に `main` へ統合済み）。2026-12-22 の独立ベンチ調査で
`4cb28eb` が旧 main snapshot であること、旧 LRU の fsync 非耐久性、最新 tmpdskfs の read/fsync 同等性、
複数 extent 間の別ファイル dirty data を flush する range fsync バグを確認し、`6912195` で extent ごとの
`vfs_fsync_range` に修正した。修正後の最終検証: `vfs-probe` `51001617112`（x86_64/arm64、fsync scope
regression 含む）、`module-release` `50999318399`（新 bundle 3 種）、`tmpdskfs-action` `51001373241`
（10/10）、第三者 `tmpdskfs-action-test` `51001377973`（15/15）。`rust-engine` `50926005425` は engine crate
不変のまま成功。通常 ext4 / ext4_nojrnl / ext4_loop / tmpfs / tmpdskfs の 5 FS 公式比較は
`50999509217`、read/fsync/feature 調査は `51000629115` / `50999711141`、詳細は
`results/investigation/2026-12-22-performance-investigation.md`。README.md は FS 本体性能と Action 導入性能を
分離し、対応環境・耐久性・領域回収・statfs/未対応機能の制約を明記した。
歴史的 baseline は `v0.1.0-rc2`（製品コード `86a0bc8`）。次のセッションは `AGENTS.md`、`REQUIREMENTS.md` §11・§13
（round 10–13.8）、`research/hotpaths.md`（Round 1–4）、
`research/fs-body.md` §22、`results/hotpath/` から始める。

## 立場

- 製品は CI / Coding Agent 向けの短命 Workspace 用 Linux FS。
- 対象は GitHub-hosted Linux x86_64 / arm64 の GitHub Actions。
- 現行の簡素な実装を固定する。single backing file + clone private backing +
  direct mmap、Core Engine の OS/CPU 非依存、OS 固有処理の Adapter 閉じ込めを維持する。
- 汎用 FS への発展は目指さない。
- 残る性能改善候補は (1) L1/L2 局所性と命令数削減、(2) extent 管理の最小化、
  (3) 高並列 write の不要な直列化除去 の 3 項目に限定する。実 CI/Agent で効果が
  見込めない機構は追加しない。
- 着手禁止: CAS、SIMD、Lazy Restore の追加開発、世代管理、独自キャッシュ、
  ロックフリー化、汎用 FS 化、Agent 向け追加機構、他クラウド対応。
- GitHub Actions の動作確認と性能評価を分離する。導入時間 <1 秒目標は性能評価側で
  維持し、動作確認は時間で合否を決めない。

## 直近の green

- POSIX conformance audit（2026-12-23、`conformance/posix-suite` → main）:
  `vfs-conformance` run `51120673288`（x86_64 / arm64 成功）で xfstests fsx
  3 × 20,000 ops、fsstress default / supported set が clean、pjdfstest は
  supported surface で ext4 control と同じ 0 失敗（ok 2,916 / TODO 16 /
  not ok 125 はすべて unsupported な special file と 2 GiB 超 offset）。
  `vfs-probe` `51122490589` も成功。audit が 2 件の実バグを検出して修正:
  write_iter の i_rwsem 欠落（`fs/attr.c:436` WARNING）と
  create/mkdir/symlink/link/truncate の timestamp 更新漏れ。
  詳細は `results/investigation/2026-12-23-posix-conformance.md`。
- POSIX 追加操作（2026-12-23）: `fallocate(PUNCH_HOLE|KEEP_SIZE)` を実装
  （`vfs-probe` / `vfs-conformance` run `51131478888` / `51131479166` 成功、
  punch の extent model test も追加）と `O_TMPFILE`（同 `51136085521` /
  `51136085526` 成功）。punch 中に extent の tail を reserve せず落とす
  silent loss も修正した。続いて `user.*` / `trusted.*` xattr を実装し、
  overlayfs の upperdir として mount・copy-up・upper-only rename を確認
  （`51163425235` / `51163425202` 成功）。payload は通常の data path、
  handle は cold Meta record に置くため eviction / checkpoint / clone で残る。
  さらに `O_DIRECT`（4 KiB alignment 強制）と `s_maxbytes=MAX_LFS_FILESIZE`
  （2 GiB 既定値の解消）を追加した。
- raw block device backing（2026-12-23、`conformance/blockdev`）: loop device
  上で `mount -t tmpdskfs -o overwrite` と 16 MiB I/O を確認（`rust-kmod`
  `51255352207` / `vfs-conformance` `51255352212` 成功）。非空 device は
  `overwrite` なしで EPERM、clone は EINVAL（private COW 用の第 2 device が
  ないため）。
- immich CI workload（2026-12-23、run `51212348312`）: ext4 / tmpfs /
  tmpfs+swap / XFS / tmpdskfs を 3 reps 乱順で比較し、全 15 cell 成功。
  work median は 368.0–377.6 s（最大差 2.6%）、tmpdskfs は ext4 と同等
  （373.0 vs 373.9 s）。mount は tmpdskfs 14 ms 対 ext4 23 / XFS 29 /
  tmpfs 4 ms。native build 198 s・unit test 131 s の CPU 中心 workload の
  ため 20% 優位は出ない。詳細は
  `results/investigation/2026-12-23-immich-workload.md`。
- KASAN+lockdep（2026-12-23）: QEMU x86_64 の KASAN+lockdep kernel で VFS
  probe 全編が成功（run `51190548863`、`run.sh rc=0`、`TMPDSKFS_VFS_OK`、
  KASAN/WARNING/BUG 0 件、guest 約 158 s）。`direct_lock` を VMA 寿命の間
  保持する lockdep WARNING を検出し、counter + short mutex に置き換えた。
  UML は Rust module の PLT32 距離制限で不可
  （`results/investigation/2026-12-23-kasan-uml.md`）。詳細は
  `results/investigation/2026-12-23-kasan-qemu.md`。
- audit-links（2026-12-23、run `51111051232`）: 1M hardlinks が x86_64 /
  arm64 とも完走（link 5.0 / 2.8 µs/op、rm -rf 6.2 / 5.2 s。ext4 は
  28.4 / 16.2 µs、90.6 / 61.3 s）。pnpm の drop_caches 後 install は ext4 と同等。
  punch hole mode=1 は 100 MiB を回収。詳細は
  `results/investigation/2026-12-23-links-audit.md`。

- Research Round 4（clean baseline 最終 A/B・direct mapping 採用・locality 検証）:
  - `direct-final-eval` `50894662573`（`extent-direct-clean`、x86_64/arm64 全 job 成功）。
    arm64 build extent 35.5k→2.3k（最大 18,960→48）、moved bytes
    2.63GB→114.6KB、live metadata chunks 2.95MB→0.88MB、x86 3,956→1,791
    （最大 298→9）、moved 2.76MB→10.4KB、live chunks 940→858KB。論理
    bytes/backing apparent 不変、backing 実 allocation 0.8–1.5% 減、disk
    suite は全 pattern 同一。
  - micro は概ね ±5%、mmap write は arm -19% / x86 -22%、128/256/512MiB
    は両 arch 2/2 完走、npm/pnpm/cargo/Agent は同等〜数 %（arm cargo
    19.23→18.55s）。`vfs-probe` `50894668091` 両 arch 成功（sparse zero /
    truncate 非復活 / ENOSPC / 1GiB sparse・EFBIG / interleaved span /
    mmap coherence / COW/base 不変 / 並行 write）。
  - 残 extent map 省略は例外 table/flag の追加状態が必要で不採用。
  - `namespace-fingerprint-eval` `50895628063`（実 npm/pnpm/cargo 分布、
    10k/100k/1M、両 arch）で long-name hash fingerprint は指示・遅延・
    メモリに再現性のある改善なし（memory 同一、instr ±1% 以内）→ 棄却。
  - 完了条件に従い extent・並列 write・局所性の研究を終了。fused、chunked32、
    sparse index、Node/FileData 統合、sharded backing、Core mutex 分割は
    追加根拠がない限り再開しない。
- Research Round 3（extent 生成 trace・表現比較・疎線形 direct mapping 候補・並列 tail）:
  - `extent-trace` `50885879275`（baseline `86a0bc8`）→ `50888201466`（direct
    candidate、x86/arm 両方成功）。arm64 の `rg` は 18,954 extents から最大 48、
    全ファイル extent 36,401→2,253（x86 3,932→1,745、最大 298→9）。ftruncate
    先行は arm 0 件で、原因は write 順序と physical alignment/dense allocation
    の不一致（物理分断 34,824 対 論理 hole 128）と特定。
  - `extent-eval` `50885880080`: chunked32 は 100k insert 9.14µs→218ns
    (moved 59.8GB→70.1MB, instr 85,072→1,189)、overwrite 37.1µs→250ns
    (moved 240GB→87.9MB, instr 319,705→1,331)。lookup は 8–14% 低下・memory
    +48%（random build）なので exception 候補に限定。sparse index は単独棄却。
  - direct mapping candidate: Extent 24B/FileData 40B/state 追加 0、小ファイル
    dense 維持、clone/ENOSPC fallback、truncate で旧データ非復活、direct mmap
    dirty-folio coherence 修正。`vfs-probe` `50888196013` 両 arch 成功。
  - `extent-direct-eval` `50888191234`: disk 割当は全 pattern 同一、real
    workload は同等〜数 % 改善。micro 1/16MiB に最大 5% 差、並列 micro T4 write
    1.28x の分散、arm cargo peak 1 反復 1.655 vs 1.600GB があり **RC 未採用**。
  - `parallel-write-eval` `50888944709`: host same-inode T32 p95 9.6–10.6µs /
    p99 32–38µs vs diff 2.5–4.1/6–9µs で直列化は実在だが、Core lock wait は
    3,200 ops 合計 ≤6.6µs、real parallel cargo j1→j4 は tmpdskfs が ext4/tmpfs
    に 1–2% 以内、Agent 8 並列も同等。backing 分割/range reservation は棄却。
  - fused 候補は旧 API の意味論を置換できず +65〜79 行/API +4 のため **棄却**。
  - 追加 workflow: `extent-trace.yml`、`extent-direct-eval.yml`、
    `parallel-write-eval.yml`（main 登録済み）。
- Research Round 2（fused 構造比較・working set・VFS寄与・extent baseline）:
  - `ws-eval` `50880554734`（working set 8KB→107MB latency curve、L1/L2境界、
    random/sequential/local）
  - `extent-eval` `50880559978`（1..100k extent lookup/insert/overwrite/truncate、
    moved bytes/memory/arm PMU）。空 map insert と単一 extent lookup の直接経路を
    実装（`183c214` / test fix `fa89d7e`）
  - vfs-probe `50879882891`（fused 候補 code で x86_64/arm64 成功）
  - rust-engine `50880617555`（test/formal z3/TLA+/miri/fuzz/Core境界 成功）
  - cargo strace `50880945952`（metadata syscall は traced time の約 0.3–0.5%）
  - fused 候補はプロセス経路短縮・state 不変・退行なしだが、net +78 行/API +4 の
    ため RC 未採用（`research/hotpaths.md` Round 2）。次は extent 例外表現と
    並列 write の single backing inode 定量化。
- Research Round 1（hotpath-eval `50874263140` / `50874763777`）:
  - Core metadata fusion 候補: arm64 instructions/op lookup 507→414、
    stat 136→88、create 1642→1443、write-size 115→87。VFS/実 workload は
    明確な勝ち未確認のため **RC 未採用**（baseline tag `v0.1.0-rc2` 維持）。
    field 監査・PMU 表・VFS A/B は `research/hotpaths.md`。
- Round 12（Action prebuilt bundle 同梱・単一配布物化・導入 network 削除）:
  - `module-release` `50859486212`（x86_64 azure/aws + arm64 azure の `.bundle` 公開）
  - `tmpdskfs-action` self-test `50859863852`（10/10、bundled no-release-network、
    single release bundle、post cleanup 含む）
  - 第三者 `use.yml` `50859868936`（15/15、release host 遮断 + rustc/headers なしで
    `module-origin=bundled`、全 prebuilt hit も bundled）
  - `action-intro-perf.yml` `50860305736`（bundled local median 42.6/56.4 ms、
    action total 56.6/70.9 ms、download 0、<100 ms 目標達成。Action取得込み
    median 516.3/671.6 ms vs 旧 fetch 1122.7/710.9 ms）
- Round 11（RC固定・動作確認/性能評価分離）:
  - 動作確認（第三者 `use.yml`）`50800259921`（15/15、timing 閾値なし）
  - 導入性能評価 `action-intro-perf.yml` `50801125893`（x86_64/arm64 各3 shard、
    local_intro median 68.9 / 40.6 ms、target <1000 ms を維持。release download は
    その run で 2.3–3.2 s と network 依存のため total は 2,524.5 / 2,538.5 ms）
- Round 10（arm64 cargo 残差解消・Core 境界・最終評価・RC2）:
  - 第三者 Action `use.yml` `50773977510`（`tmpdskfs-action-test`、15/15、
    x86_64 447.2 ms / arm64 657.4 ms prebuilt、rustc/headers なし）
  - Action self-test `50773764777`（7/7、arm64/x86_64 mount/use/prebuilt/post）
  - module-release `50773383092`（x86_64 + arm64 `7.0.0-1020-azure` assets）
  - vfs-probe `50771127996`（x86_64/arm64 成功、many-extents 回帰・x18・ENOSPC）
  - Core Engine `50769638594`（bare-target + OS/CPU guard、test/formal/miri/fuzz）
  - cargo diag `50769649328`（arm64 tmpdskfs 19.22 s vs ext4 19.26 / tmpfs 18.64）
  - final body x86 `50771491717`、arm64 `50772625791`（2 reps、errors 空）
- 以前の green:
  - 最終検証:
  - 第三者 prebuilt/fallback: `50621881475`（`yoshi-taka/tmpdskfs-action-test`、11/11）
  - Action self-test: `50621883838`（5/5、post cleanup 所有権含む）
  - prebuilt 導入時間: `50621757003`, `50621795535`, `50621832065`（424–597 ms）
  - module-release（azure + aws、attestation bundle）: `50619528162`
  - lifecycle sweep 0/10k/100k/1M + refs: `50622865346`（5/5）
  - action-compare 100k: `50621958898`（5 反復、ランダム順、同一 runner）
  - vfs-probe 64 clones: `50621102509`
  - 手元の結果: `results/phase1/`
- 以前の記録:
  - vfs-probe 64 clones: `50537558010`, `50585113984`
  - module-release 初回: `50613468607`
  - 第三者利用: `50603312078`（`yoshi-taka/tmpdskfs-action-test`）
  - lifecycle 10,000 回: `50597862382`
  - clone matrix 1M: `50506544306`

## ブランチと状態

- ブランチ: `main` のみ（product / workflow / docs を統合済み）。旧作業ブランチは archive tag に保存して削除。
- 権威ある文書: `REQUIREMENTS.md` §11（完了条件と実測値）、`GITHUB_ACTIONS.md`、
  `results/phase1/`。

## 実装済み

- カーネルモジュール `experiments/rust-freestanding/vfs_probe/`:
  per-mount `Ctx`、共有 checkpoint image（refcount）、private backing への COW、
  per-ctx lock、Clear（論理破棄）と Release（kthread による物理回収）の分離、
  lifecycle 計測用の module parameter（clear/release ns、live_ctx、live_chunks）。
- 導入 Action: リポジトリ直下 `action.yml`（main + post cleanup）。
  - 対応 kernel の prebuilt を `.github/tmpdskfs-action/modules/*.bundle` に同梱し、
    module bytes + sha256 + attestation を単一 `.bundle` にまとめて保持。同梱経路は
    追加 network なしで検証（sha256 / modinfo / Sigstore attestation）後 insmod/mount。
  - 同梱にない kernel は `modules` release の単一 `.bundle` asset を 1 通信で取得。
    旧 3 asset は互換 fallback。prebuilt 経路は rustc / kernel headers / gh CLI 不要。
  - `module-source`（prebuilt / build / fallback）、`module-origin`（bundled /
    release / explicit / build / none）、`timings` を出力。
  - 非空 mount point・非空 backing は拒否して fallback（既存データを壊さない）。
  - post cleanup は `/proc/self/mountinfo` で自分の tmpdskfs mount だけを解除。
  - `prebuilt-module` + `prebuilt-sha256` の明示指定にも対応。
- `module-release` workflow が複数 runner kernel 向けの単一 `.bundle`（module +
  sha256 + attestation）と互換用 `.ko`/`.sha256`/`.attestation.jsonl` を `modules`
  release へ公開。

## 完了した検証

1. **導入時間**: prebuilt 自動取得 8/8 hit（azure/aws）、rustc/headers を隠しても成功。
   total 424–597 ms（8 runner 中央値 435 ms）、verify 14–30 ms。
   fallback と未対応 kernel も安全に確認。Round 12 で Action 同梱 bundle に移行し、
   release network 遮断下で bundled mount（module-origin=bundled、download_ms なし）、
   同一 job 内追加操作でも load 1 回、module制御 local 42.6/56.4 ms・action total
   56.6/70.9 ms を確認（`REQUIREMENTS.md` round 12）。
2. **Lifecycle 最終検証**: 0/10k/100k/1M × restore/scan/update、反復 20/5 回、
   1M の Clear / Release / 次 workspace 利用可能時間、open fd / dirty mmap +
   writeback / dir fd / 並行操作 / setup 失敗 rollback / Release unlink 失敗 /
   pending 中の rmmod drain、post cleanup 所有権まで確認。
3. **実 CI 比較**: 同一 runner・同一入力・ランダム順・5 反復。
   100k cache restore は total 3573 vs ext4 12229 ms（0.29×）、peak memory
   1.29 vs 2.91 GiB。OSS build/test は同等〜やや優位、pnpm cold install は
   install 相が遅く優位なし。詳細と run ID は `REQUIREMENTS.md` §11。
4. **§11 の更新と RC**: 全条件に実測値と CI run を紐付け、`v0.1.0-rc1` を作成。

## FS 本体性能の再評価（2026-12-20）

Phase 1 完了後、checkpoint/clone/Action を含めない通常 mount の FS 本体を
ext4/tmpfs と再評価した。詳細は `research/fs-body.md`、集約は
`results/fs-body/`、`REQUIREMENTS.md` §12。

- run: micro `50624866626`、read/perf/scale/memory/workloads `50624633941`、
  disk `50625074101`。PMU は GitHub-hosted runner で非公開（HW counters 不可）。
- 小ファイル metadata は ext4 より速く 1M まで flat だが、大ファイル
  read/write は 2 copy・per-4K lock・backing file 経由で遅い。tmpfs との差も
  同じ経路（read 1.1–2.3×、write 1.8–3.3×）。
- 1M readdir は ext4 の 2.37×遅い。16 thread の create/read/write は
  per-ctx mutex で伸びが悪い。128M cgroup では tmpfs は OOM し tmpdskfs は
  ext4 より速く完走する。pnpm は tmpdskfs 0.63s vs ext4 0.15s、cargo はほぼ同等。
- 次の性能作業候補: stats/計測の除去、per-syscall lock/Guard 集約、
  ChunkedVec/name の slice 化、create の多重 lock/二重 find 統合、
  readdir cursor と 1 copy、extent append fast path、PMU 計測（ベアメタル等）。

## 既知の制約と罠

- `workflow_dispatch` は workflow file が default branch にないと実行できない。
  新しい workflow は先に `main` へ登録する。
- `build_dir=`（directory 直読 ingest）は断続的に D state hang を起こす。
  既定では使わない。安定しているのは tar ingest。
- clone mount は direct path のみ（`tmpdskfs_mem_blocks=0`）。
- 1M files の共有 image は 164 MiB で cgroup 外。メモリ評価に必ず加える。
- build 主体 workload では private backing の page cache により
  OverlayFS より peak が高い。metadata 主体では逆。
- ctx は 64 個。deferred release を繰り返すと 64 で頭打ちになり、
  以降は mount 失敗として現れる（隠さない）。
- runner の kernel release は実行ごとに変わりうる。prebuilt が合わなければ
  build に fallback するのが正しい挙動。
- 1 run の差はノイズ。順序ランダム・複数回反復を必須とする。
- 誤って入れた一括置換に注意。`tmpdskfs_handle()` を自分自身への再帰に
  書き換えた事例があった。

## 次のセッションへの指令（2026-12-22 最終）

1. **最初に読む**: `AGENTS.md` → `REQUIREMENTS.md` §13（§13.5–13.8）→
   `research/hotpaths.md` Round 1–4 → `results/hotpath/`。
   作業ブランチは `extent-direct-clean`（採用 RC `v0.1.0-rc3`）。clean baseline
   `86a0bc8` と比較した最終 A/B は `direct-final-eval` `50894662573`。
2. **完了状態**: sparse linear direct mapping を採用。残 extent 管理・並列
   write・namespace 局所性は実 workload を支配しない／状態増に見合わないと
   判断し、研究終了。効果のない機構を追加しない。
3. **維持する不変条件**: Node 40B / Child 16B / FileData 40B / Extent 24B、
   disk-backed、dense small-file、低 DRAM、bump allocation + bulk reclaim、
   単一 data owner、Core OS/CPU 独立、direct mmap、sparse hole zero、
   truncate 非復活、COW/base 不変、ENOSPC/partial write、x86_64/arm64 正当性。
4. **再開条件（例外）**: 実 CI/Agent で multi-extent ファイルの管理や single
   backing inode p95 tail が wall を支配する証拠が出た場合のみ、chunked32 例外
   表現または最小 backing 分割/range reservation を再検討する。fused API、
   Node/FileData 統合、sharded backing、Core mutex 分割は棄却済みのため
   新規根拠なしに再開しない。研究対象外（Action 追加最適化、Workspace 管理、
   CAS、Lazy Restore、GC、世代管理、独自キャッシュ、Windows/macOS Adapter、
   汎用 FS 化）は引き続き着手禁止。

## 主なコマンド

```sh
# VFS integration
gh workflow run vfs-probe.yml --ref main -f clones=64

# Action self-test (behavior) / third-party (behavior)
gh workflow run tmpdskfs-action.yml --ref main
gh workflow run use.yml --repo yoshi-taka/tmpdskfs-action-test

# Prebuilt introduction performance (<1 s target; separate from behavior)
gh workflow run action-intro-perf.yml --ref main

# Prebuilt module release
gh workflow run module-release.yml --ref main

# Lifecycle / action comparison
gh workflow run lifecycle-sweep.yml --ref main
gh workflow run action-compare.yml --ref main \
  -f reps=5 -f n_files=100000

# FS body evaluation (checkpoint/clone excluded)
gh workflow run fs-body-eval.yml --ref main
gh workflow run fs-body-eval.yml --ref main -f suites=micro

# Workspace matrix
gh workflow run clone-matrix.yml --ref main \
  -f files="10000" -f clones="1 4 16" -f pcts="0 10" \
  -f patterns="concentrated random" -f methods="tmpdskfs ext4-copy erofs-overlay"

# Engine tests
cd experiments/rust-fs && cargo test -p tmpdskfs-engine -p tmpdskfs-engine-kernel --release

# Research Round 1/2/3 harnesses
gh workflow run hotpath-eval.yml --ref main
gh workflow run ws-eval.yml --ref main
gh workflow run extent-eval.yml --ref main
gh workflow run extent-trace.yml --ref main
gh workflow run extent-direct-eval.yml --ref main
gh workflow run parallel-write-eval.yml --ref main
gh workflow run direct-final-eval.yml --ref main
gh workflow run namespace-fingerprint-eval.yml --ref main
```

## Backlog（現行 RC は固定。追加するのは実 CI/Agent で効果が見込めるものだけ）

- 性能改善候補（この 3 項目に限定）:
  - L1/L2 局所性と命令数の削減
  - extent 管理の最小化
  - 高並列 write の不要な直列化の除去
- 上記以外の性能改善・新機構は追加しない。実 CI/Agent で効果が見込めない機構は
  追加しない。
- 現行 RC の対象外・凍結（着手禁止）: Lazy Restore の追加開発、dir-ingest の
  D state 調査、build 主体 workload の page cache 削減、汎用 FS 化。
- PMU のある環境での L1/L2/LLC/TLB miss・instructions/op の測定は、上記 3 候補の
  判断材料としてのみ行う。
