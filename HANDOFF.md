# HANDOFF: Phase 1（GitHub-hosted Linux x86_64 / arm64 Actions）

最終更新: 2026-12-21
状態: **Phase 1 完了 + FS 本体 round 10 完了**。現行の簡素な実装を
release candidate `v0.1.0-rc2` として固定。次のセッションはこの文書と
`REQUIREMENTS.md`（§11、round 10–11）、`results/phase1/README.md`、
`research/fs-body.md` §22 から始める。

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

- Research Round 2（fused 構造比較・working set・VFS寄与・extent baseline）:
  - `ws-eval` `50880554734`（working set 8KB→107MB latency curve、L1/L2境界、
    random/sequential/local）
  - `extent-eval` `50880559978`（1..100k extent lookup/insert/overwrite/truncate、
    moved bytes/memory/arm PMU）。空 map insert と単一 extent lookup の直接経路を
    実装（`183c214` / test fix `fa89d7e`）
  - vfs-probe `50879882891`（fused 候補 code で x86_64/arm64 成功）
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
  - `rustfs-action` self-test `50859863852`（10/10、bundled no-release-network、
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
  - 第三者 Action `use.yml` `50773977510`（`ci-os-action-test`、15/15、
    x86_64 447.2 ms / arm64 657.4 ms prebuilt、rustc/headers なし）
  - Action self-test `50773764777`（7/7、arm64/x86_64 mount/use/prebuilt/post）
  - module-release `50773383092`（x86_64 + arm64 `7.0.0-1020-azure` assets）
  - vfs-probe `50771127996`（x86_64/arm64 成功、many-extents 回帰・x18・ENOSPC）
  - Core Engine `50769638594`（bare-target + OS/CPU guard、test/formal/miri/fuzz）
  - cargo diag `50769649328`（arm64 RustFS 19.22 s vs ext4 19.26 / tmpfs 18.64）
  - final body x86 `50771491717`、arm64 `50772625791`（2 reps、errors 空）
- 以前の green:
  - 最終検証:
  - 第三者 prebuilt/fallback: `50621881475`（`yoshi-taka/ci-os-action-test`、11/11）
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
  - 第三者利用: `50603312078`（`yoshi-taka/ci-os-action-test`）
  - lifecycle 10,000 回: `50597862382`
  - clone matrix 1M: `50506544306`

## ブランチと状態

- 作業ブランチ: `instant-clone-kernel`（`main` は workflow 登録用の commit を含む）。
- 権威ある文書: `REQUIREMENTS.md` §11（完了条件と実測値）、`GITHUB_ACTIONS.md`、
  `results/phase1/`。

## 実装済み

- カーネルモジュール `experiments/rust-freestanding/vfs_probe/`:
  per-mount `Ctx`、共有 checkpoint image（refcount）、private backing への COW、
  per-ctx lock、Clear（論理破棄）と Release（kthread による物理回収）の分離、
  lifecycle 計測用の module parameter（clear/release ns、live_ctx、live_chunks）。
- 導入 Action: リポジトリ直下 `action.yml`（main + post cleanup）。
  - 対応 kernel の prebuilt を `.github/rustfs-action/modules/*.bundle` に同梱し、
    module bytes + sha256 + attestation を単一 `.bundle` にまとめて保持。同梱経路は
    追加 network なしで検証（sha256 / modinfo / Sigstore attestation）後 insmod/mount。
  - 同梱にない kernel は `modules` release の単一 `.bundle` asset を 1 通信で取得。
    旧 3 asset は互換 fallback。prebuilt 経路は rustc / kernel headers / gh CLI 不要。
  - `module-source`（prebuilt / build / fallback）、`module-origin`（bundled /
    release / explicit / build / none）、`timings` を出力。
  - 非空 mount point・非空 backing は拒否して fallback（既存データを壊さない）。
  - post cleanup は `/proc/self/mountinfo` で自分の rustfs mount だけを解除。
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
  per-ctx mutex で伸びが悪い。128M cgroup では tmpfs は OOM し RustFS は
  ext4 より速く完走する。pnpm は RustFS 0.63s vs ext4 0.15s、cargo はほぼ同等。
- 次の性能作業候補: stats/計測の除去、per-syscall lock/Guard 集約、
  ChunkedVec/name の slice 化、create の多重 lock/二重 find 統合、
  readdir cursor と 1 copy、extent append fast path、PMU 計測（ベアメタル等）。

## 既知の制約と罠

- `workflow_dispatch` は workflow file が default branch にないと実行できない。
  新しい workflow は先に `main` へ登録する。
- `build_dir=`（directory 直読 ingest）は断続的に D state hang を起こす。
  既定では使わない。安定しているのは tar ingest。
- clone mount は direct path のみ（`rustfs_mem_blocks=0`）。
- 1M files の共有 image は 164 MiB で cgroup 外。メモリ評価に必ず加える。
- build 主体 workload では private backing の page cache により
  OverlayFS より peak が高い。metadata 主体では逆。
- ctx は 64 個。deferred release を繰り返すと 64 で頭打ちになり、
  以降は mount 失敗として現れる（隠さない）。
- runner の kernel release は実行ごとに変わりうる。prebuilt が合わなければ
  build に fallback するのが正しい挙動。
- 1 run の差はノイズ。順序ランダム・複数回反復を必須とする。
- 誤って入れた一括置換に注意。`rustfs_handle()` を自分自身への再帰に
  書き換えた事例があった。

## 次のセッションの手順

1. `git switch instant-clone-kernel && git status` と `REQUIREMENTS.md` §11、
   `results/phase1/README.md` を確認。
2. Phase 1 は完了済み。新しいアーキテクチャ（CAS、SIMD、Lazy Restore 追加開発、
   世代管理、独自キャッシュ等）には、明示的な指示なしに着手しない。
3. 追加作業を行う場合は要件 ID（R1–R7 / M1–M8）を commit message に書き、
   実測値と CI run を §11 に追記する。

## 主なコマンド

```sh
# VFS integration
gh workflow run vfs-probe.yml --ref instant-clone-kernel -f clones=64

# Action self-test (behavior) / third-party (behavior)
gh workflow run rustfs-action.yml --ref instant-clone-kernel
gh workflow run use.yml --repo yoshi-taka/ci-os-action-test

# Prebuilt introduction performance (<1 s target; separate from behavior)
gh workflow run action-intro-perf.yml --ref instant-clone-kernel

# Prebuilt module release
gh workflow run module-release.yml --ref instant-clone-kernel

# Lifecycle / action comparison
gh workflow run lifecycle-sweep.yml --ref instant-clone-kernel
gh workflow run action-compare.yml --ref instant-clone-kernel \
  -f reps=5 -f n_files=100000

# FS body evaluation (checkpoint/clone excluded)
gh workflow run fs-body-eval.yml --ref instant-clone-kernel
gh workflow run fs-body-eval.yml --ref instant-clone-kernel -f suites=micro

# Workspace matrix
gh workflow run clone-matrix.yml --ref instant-clone-kernel \
  -f files="10000" -f clones="1 4 16" -f pcts="0 10" \
  -f patterns="concentrated random" -f methods="rustfs ext4-copy erofs-overlay"

# Engine tests
cd experiments/rust-fs && cargo test -p kfs-engine -p kfs-engine-kernel --release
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
