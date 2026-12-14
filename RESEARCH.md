# CI-OS Research

CI（GitHub Actions等）とCoding Agentのワークロードに特化した、高速・省メモリなファイルシステムを
ゼロベースで設計する研究プロジェクト。

## 目的

- Git checkout/clone、パッケージマネージャー、コンパイル・リンク、テスト、キャッシュ保存・復元、
  Agentのファイル探索・編集、並列Workspaceの作成・破棄を高速化する。
- 「既存FSの最適化」ではなく、対象ワークロードに必要な意味論・データ構造・アルゴリズムから再設計する。
- GitHub-hosted runner上で動くことを最終的に目指すが、配布制約を理由に理論設計を早期に放棄しない。

## 非目標

- 汎用ファイルシステム、マルチユーザー、NFS、クォータ、完全なPOSIX互換。
- DRAMを大量投入して性能を出す設計。NVMeを主記憶媒体とし、メモリ消費を最小化する。
- 実測していない性能の主張。

## 成果物

| ファイル | 内容 |
|---|---|
| `RESEARCH.md` | 本研究の目的・計画・進捗・判断ログ |
| `WORKLOADS.md` | CI/Agentワークロードの特性と計測結果 |
| `SEMANTICS.md` | 最小限のファイルシステム意味論 |
| `INVERSION.md` | 最悪設計からの逆算 |
| `DESIGN.md` | 設計候補、理論的下限、採否 |
| `PRIOR_ART.md` | 既存研究・実装の調査 |
| `FEASIBILITY.md` | GitHub Actions上での実機検証 |
| `BENCHMARKS.md` | 評価方法と実測結果 |
| `OPEN_QUESTIONS.md` | 未解決問題と次の実験 |
| `experiments/` | 検証コード・ワークロード採取器・ベンチマーク |
| `.github/workflows/` | 実行可能性の実測用workflow |

## 基本原則

1. **仮説・既知の事実・実測値を分離する。** 文書では `[H]` 仮説、`[F]` 文献等の事実、`[M]` 実測 を付す。
2. **ボトルネックを特定してから最適化する。** 先に測定器を作る。
3. **「高速化」より「不要化」。** 操作自体、フェーズ自体を消せないか先に考える。
4. **複数候補を保持する。** 早期に言語・FUSE・カーネルモジュールへ固定しない。
5. **反証を試みる。** 各設計案には「これが失敗する条件」を必ず書く。

## フェーズ計画

- [x] Phase 0: 環境把握、リポジトリ初期化、全体計画。
- [ ] Phase 1: 一次原理分析（Inversion, Workloads, Minimal semantics）。
- [ ] Phase 2: 理論設計（操作ごとの下限、複数アーキテクチャ候補）。
- [ ] Phase 3: GitHub Actions実行可能性の実機検証。
- [ ] Phase 4: Prior art調査。
- [ ] Phase 5: 評価（ext4/XFS/tmpfs等との比較、実ワークロード）。

Phase 1〜4は並行して進む。実行環境の制約が判明するまで理論設計を止めない。

## 進捗と判断ログ

- 2026-12-14: プロジェクト開始。空のリポジトリから初期化。
  - 実行ホストはmacOS/arm64。Docker/VMが無いため、Linux固有の検証はGitHub Actionsで行う。
  - `gh` は認証済みだが、リモートリポジトリとworkflow実行はユーザー承認が必要（後述）。
  - 独立した調査領域（Workloads / Prior art / Feasibility）をsubagentで並行開始。
  - 中心設計は本セッションで自分で行う。

## 次の実験

1. GitHub Actions上のprobe workflow（カーネルヘッダー、モジュールロード、FUSE、io_uring、perf、ディスク特性）。
2. ワークロード採取器: 代表的なCI手順（git checkout、npm/pnpm install、cargo build、tar展開）の
   syscall・ファイルサイズ・寿命・重複率を記録する。
3. FUSEのメタデータ操作上限の測定（設計の実装経路を決めるため）。
