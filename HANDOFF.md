# HANDOFF: Phase 1（GitHub-hosted Linux x86_64 Actions）

最終更新: 2026-12-20
次のセッションはこの文書と `REQUIREMENTS.md`（特に §11）から始める。

## 立場

- 製品は CI / Coding Agent 向けの短命 Workspace 用 Linux FS。
- 最初の対象は GitHub-hosted Linux x86_64 の GitHub Actions。
- Phase 1 の完成だけを目指す。新しい研究・設計変更は始めない。
- 着手禁止: CAS、SIMD、Lazy Restore の追加開発、世代管理、独自キャッシュ、
  ロックフリー化、汎用 FS 化、Agent 向け追加機構、他クラウド対応。
- 新しい研究課題を見つけても、Phase 1 を妨げない限り backlog に書くだけ。

## ブランチと状態

- 作業ブランチ: `instant-clone-kernel`（`main` は workflow 登録用の commit を含む）。
- 権威ある文書: `REQUIREMENTS.md` §11（完了条件と現状）、`GITHUB_ACTIONS.md`。
- 直近の green:
  - vfs-probe 64 clones: `50537558010`, `50585113984`
  - rustfs-action self-test: `50613470840`（4 ジョブ）
  - module-release: `50613468607`
  - 第三者利用: `50603312078`（`yoshi-taka/ci-os-action-test`）
  - lifecycle 10,000 回: `50597862382`
  - clone matrix 1M: `50506544306`

## 実装済み

- カーネルモジュール `experiments/rust-freestanding/vfs_probe/`:
  per-mount `Ctx`、共有 checkpoint image（refcount）、private backing への COW、
  per-ctx lock、Clear（論理破棄）と Release（kthread による物理回収）の分離。
- 導入 Action: リポジトリ直下 `action.yml`（main + post cleanup）。
  - kernel/arch/headers/rustc の確認、module build/load、空 mount point への mount、
    post で unmount/rmmod。
  - 非空 mount point・非空 backing は拒否して fallback（既存データを壊さない）。
  - `prebuilt-module` + `prebuilt-sha256`、または release asset の自動取得
    （`rustfs_probe-<uname -r>-<arch>-r1.ko` + `.sha256`、vermagic と module 名を検証）。
- `module-release` workflow が kernel-matched module を `modules` release へ公開。

## 未達（Phase 1 の blocker）

1. **導入時間**: release module の自動取得が実際に hit する条件の確認と、
   取得・検証・insmod・mount の合計 1 秒未満の実測。
2. **Lifecycle 最終検証**: 0 / 10k / 100k / 1M files ×
   restore 直後 / 全走査後 / 生成・更新後の Allocate・umount 全体・
   put_super 内部・Release 完了・次 Workspace 利用可能時間・メモリ・ディスク・
   回収待ち数。open file / mmap / writeback / 並行操作の参照寿命、隔離、
   setup 途中失敗の rollback、post cleanup の mount 識別と所有権、
   回収失敗時の挙動。
3. **実 CI 比較**: 別リポジトリから Action を導入し、ext4 と同一 runner・
   同一入力・ランダム順・複数回反復で比較。対象は pnpm cold install、
   大量小ファイルの cache restore、OSS build/test。p50・ばらつき・成功率・
   peak memory・物理 I/O・ディスク・導入費用を含める。
4. **§11 の更新**: 各項目に実測値と CI run を紐付け、達成 / 未達 / 適用限界を
   明記する。全項目達成時のみ release candidate を作る。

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

1. `git switch instant-clone-kernel && git status` と直近の green を確認。
2. `REQUIREMENTS.md` §11 の未達項目から作業を選ぶ。commit message に
   要件 ID（R1–R7 / M1–M8）を書く。
3. 各作業の後、実測値と CI run を §11 に追記する。

## 主なコマンド

```sh
# VFS integration
gh workflow run vfs-probe.yml --ref instant-clone-kernel -f clones=64

# Action self-test / third-party
gh workflow run rustfs-action.yml --ref instant-clone-kernel
gh workflow run use.yml --repo yoshi-taka/ci-os-action-test

# Prebuilt module release
gh workflow run module-release.yml --ref instant-clone-kernel

# Workspace matrix
gh workflow run clone-matrix.yml --ref instant-clone-kernel \
  -f files="10000" -f clones="1 4 16" -f pcts="0 10" \
  -f patterns="concentrated random" -f methods="rustfs ext4-copy erofs-overlay"

# Engine tests
cd experiments/rust-fs && cargo test -p kfs-engine -p kfs-engine-kernel --release
```

## Backlog（Phase 1 を妨げないもの）

- Lazy Restore: SAS 再解決、pnpm/Go の実 cache、配置、四方式比較。
- dir-ingest の D state hang の原因究明。
- build 主体 workload の page cache 削減。
