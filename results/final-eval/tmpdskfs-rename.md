# tmpdskfs 改名・署名付き prebuilt module 再生成・最終回帰（2026-12-22）

正式名称を **tmpdskfs（Temporary Disk File System）** とし、製品・評価ハーネス・リポジトリの名称を統一しました。FS 本体のアルゴリズム（product code `3383750`、clean baseline `86a0bc8` + sparse linear direct mapping）は変更していません。

## 1. 名称の整理

| 対象 | 旧 | 新 |
|---|---|---|
| GitHub リポジトリ | `yoshi-taka/ci-os` | `yoshi-taka/tmpdskfs` |
| 第三者テストリポジトリ | `yoshi-taka/ci-os-action-test` | `yoshi-taka/tmpdskfs-action-test` |
| Cargo crate (Core Engine) | `kfs-engine` / lib `kfs_engine` | `tmpdskfs-engine` / lib `tmpdskfs_engine` |
| Cargo crate (kernel bridge) | `kfs-engine-kernel` / lib `kfs_engine_kernel` | `tmpdskfs-engine-kernel` / lib `tmpdskfs_engine_kernel` |
| kernel module | `rustfs_probe.ko` / name `rustfs_probe` | `tmpdskfs.ko` / name `tmpdskfs` |
| kernel module revision | `rustfs_fs_rev` | `tmpdskfs_fs_rev` |
| mount type | `rustfs` | `tmpdskfs` |
| GitHub Action | `RustFS workspace` / `.github/rustfs-action` / `rustfs-action.yml` | `tmpdskfs` / `.github/tmpdskfs-action` / `tmpdskfs-action.yml` |
| prebuilt bundle | `rustfs_probe-<release>-<arch>-r1.bundle` | `tmpdskfs-<release>-<arch>-r1.bundle` |
| module bundle format | `rustfs-module-bundle/1` | `tmpdskfs-module-bundle/1` |

- Cargo の product crate である `tmpdskfs-engine` と `tmpdskfs-engine-kernel` はディレクトリごと改名し、`Cargo.toml`、テスト、例、formal/fuzz、kernel module の `#[path]`、`extern crate self as tmpdskfs_engine`、workflow の package 指定を更新しました。
- kernel module は C shim の識別子・module parameter・kthread 名・dmesg prefix・`MODULE_INFO(tmpdskfs_fs_rev)` まで揃えました。`tmpdskfs_exit` は Rust 側の export と C 側の module exit が衝突したため、C 側は `tmpdskfs_module_init` / `tmpdskfs_module_exit` としました（commit `b616374`）。
- Action は名前・ディレクトリ・state file・log prefix・既定 backing 先・repo 判定・bundle 形式・module 名検証を新名称に更新しました。bundle ファイル自体は旧モジュールを含むため削除し、改名後の署名付き module で再作成しています。
- `results/` 配下の既存の計測結果と raw data は、計測当時の名前をそのまま保持しています。

## 2. 署名付き prebuilt module の再生成

`module-release.yml` run **`50925424536`**（commit `b616374`、branch `tmpdskfs-rename`）が成功しました（build x86_64 ×6、build arm64 ×6、publish-all すべて success）。

- GitHub attestation を付けて `modules` release に公開し、単一 `.bundle` と互換 `.ko` / `.sha256` / `.attestation.jsonl` を再生成しました。
- 新規 bundle（リポジトリ同梱 `.github/tmpdskfs-action/modules/`）:
  - `tmpdskfs-7.0.0-1018-aws-x86_64-r1.bundle`（396 KB、module 1,098,744 B）
  - `tmpdskfs-7.0.0-1020-azure-x86_64-r1.bundle`（398 KB、module 1,097,888 B）
  - `tmpdskfs-7.0.0-1020-azure-arm64-r1.bundle`（400 KB、module 1,074,072 B）
- 3 bundle とも `format=tmpdskfs-module-bundle/1`、`name=tmpdskfs-...ko`、内部 module sha256 一致を確認しました。改名前の `rustfs_probe-*` assets は旧 ref 用として release に残っていますが、新 Action は `tmpdskfs-*` のみ参照します。

## 3. 改名後の最終回帰（x86_64 / arm64）

product branch `instant-clone-kernel` を rename commit **`7a1f84d`** に進め、main の workflow を同期（main `4cb28eb`）して実行しました。

| 検証 | run | 結果 |
|---|---:|---|
| `vfs-probe.yml`（x86_64 / arm64 の VFS 統合・ENOSPC・COW/clone・sparse・lifecycle） | `50926000484` | 2/2 job success |
| `rust-engine.yml`（engine unit/property/allocation failure、bare-target、Z3、TLA+、Miri、fuzz） | `50926005425` | 1/1 job success |
| `module-release.yml`（署名付き prebuilt module 再生成） | `50925424536` | 13/13 job success |
| `tmpdskfs-action.yml`（bundled / explicit / release bundle / fallback / post） | `50926010515` | 10/10 job success |
| 第三者 `tmpdskfs-action-test/.github/workflows/use.yml` | `50926015192` | 15/15 job success |

- ローカル（macOS）でも `cargo test -p tmpdskfs-engine -p tmpdskfs-engine-kernel -- --test-threads=1` が成功しました。
- 第三者テストは `yoshi-taka/tmpdskfs-action-test` の `use.yml` を新 Action (`uses: yoshi-taka/tmpdskfs@instant-clone-kernel`) と mount type `tmpdskfs` に更新して実行しました。release host 遮断 + rustc/headers 非表示でも x86_64/arm64 とも `module-origin=bundled`、`download_ms` なし、`findmnt` FSTYPE `tmpdskfs` を確認し、fallback / 未対応 kernel の job も成功しました。
- `tmpdskfs-action.yml` の self-test 10 job では、bundled 経路（release network 遮断）、explicit prebuilt、single release bundle fallback、非空 mount point / 既存 backing の拒否、post cleanup、同一 job 内の module load 1 回を確認しました。

## 4. README の分離と制約

- `README.md` を **FS 本体性能（Action 導入なし・通常 mount）** と **GitHub Action 導入・CI 性能（FS 本体性能と分離）** の 2 節に分け、それぞれ micro/workload/Agent/メモリ・ディスクと、Action 固定費・導入後 CI の表を掲載しました。
- 対応環境（GitHub-hosted Linux x86_64/arm64、対応 kernel、headers/rustc、64 ctx）、耐久性（crash recovery・journaling・世代管理なし、metadata は kernel `Ctx`、fsync は範囲 writeback のみ、明示 checkpoint）、領域回収（unlink/overwrite で backing を解放しない、Clear で chunk を一括回収、backing/checkpoint は呼び出し側が削除、churn 実測値）を明記しました。
