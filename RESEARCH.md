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
| `research/github-actions-managed.md` | GitHub Actions managed runner でわかったことの要約 |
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
- [x] Phase 1（一次パス）: Inversion, Workloads, Minimal semantics を文書化。
- [ ] Phase 2: 理論設計（操作ごとの下限、複数アーキテクチャ候補）を継続中。
- [~] Phase 3: GitHub Actions実行可能性の調査完了。実機probeはリモートリポジトリ作成後に実行。
- [x] Phase 4（一次パス）: Prior art調査。
- [ ] Phase 5: 評価（ext4/XFS/tmpfs等との比較、実ワークロード）。

Phase 1〜4は並行して進む。実行環境の制約が判明するまで理論設計を止めない。

## 進捗と判断ログ

- 2026-12-14: プロジェクト開始。空のリポジトリから初期化。
  - 実行ホストはmacOS/arm64。Docker/VMが無いため、Linux固有の検証はGitHub Actionsで行う。
  - `gh` は認証済みだが、リモートリポジトリとworkflow実行はユーザー承認が必要。
  - 独立した調査領域（Workloads / Prior art / Feasibility）をsubagentで並行開始。
  - 中心設計は本セッションで自分で行う。
- 2026-12-14: 3調査が完了し、`WORKLOADS.md` / `PRIOR_ART.md` / `FEASIBILITY.md` に統合。
  - 重要な発見: runner disk は 14 GB・200–400 MB/s・4K random 4–10 K IOPS。小ファイルI/Oが最大の制約。
  - `ubuntu-latest` は26.04、Linux Jobはmulti-cloud。再現性のため `ubuntu-24.04` に固定する。
  - 自作モジュールは headers/Secure Boot のため不安定。主要検証経路は FUSE＋nested VM。
  - FUSE passthroughは 24.04 の libfuse 3.14 では使えない（3.17.1以上が必要）。
  - arm64 は PMU・KVM が無い。
  - OverlayFS のマウント間で page cache が共有されない実測があり、1 superblock＋bind mount の方針を補強。
- 2026-12-14: 測定器を実装（`experiments/bench/`, `experiments/feasibility/`）し、初期コミット。
  - まだCI runner上の実測は無い。文書には `[M]` を付けない。
- 2026-12-14: 公開リポジトリ `yoshi-taka/tmpdskfs` を作成し、probe と workload を実行 `[M]`。
  - 自作カーネルモジュールは x64 (AWS) と arm64 (Azure) の両方でビルド・ロードに成功。
    headers はその日は入手可能だった（保証ではない）。
  - FUSE は動作。`CONFIG_FUSE_PASSTHROUGH=y` だが libfuse 3.14 のため userspace は未対応。
  - io_uring 動作。非特権 user namespace は不可。x64 は `/dev/kvm` あり、arm64 は無し。
  - PMU は arm64 で LLC/dTLB まで取得可、x64 は部分的。
  - meta_bench: create/rename/unlink の平均は並列度で悪化（4 threads で create は約4倍）。
    メタデータのスケールは裾で壊れる、という中心仮説を支持。
  - 第2回: npm/pnpm を拡充し、summary の経過時間バグを修正。pnpm warm は cold の約12分の1。
    同一Workspace内の内容重複は 1.01–1.14× と小さく、dedup の機会はWorkspace間共有にある。
- 2026-12-15: カーネルFSを実装・実測 `[M]`。
  - メタデータは ext4 と同等〜6倍高速（unlink 2–6倍、rename 1–2倍、create は t4 で約2倍）。
  - 索引メモリは 4.2 MB / 26.3 K nodes（約160 B/node）。
  - カーネルAPIのドリフトを実測で解決: `i_state` accessor、timestamp accessor、`mkdir` の戻り値、
    `mnt_idmap` の const、`copy_to_iter` の戻り値規約（7.0は処理バイト数）。
  - read 経路の数値は上記バグを含むため再測定中。mmap は未実装。
- 2026-12-15: 次段階の7ストリームを `NEXT_PHASE.md` に定義し、実験を開始。
  - create-scaling 分解: ext4のjournal仮説は棄却寄り。VFS＋汎用inode/dentryが大きな割合。
    cross-mount ≈ same-mount で superblock 直列化は主因でない `[M]`。
  - metadata layout: 16 B packed が最速、64 B AoS は約2倍遅い。PMU miss数と時間は一致しない `[M]`。
  - 新候補 C7 Packed Namespace / C8 Directory-Sharded Log / C9 Dual-Interface を追加。
- 2026-12-15: 言語方針と優先順位を再構成。
  - 新規実装は Rust に限定し、GitHub Actions 上でビルド・実行する。Cは新規に書かない。
  - 性能上限（Null FS → Level 2、Direct engine / FUSE / kernel代理）を先に測り、
    支配的コストを特定してから設計へ戻る。Disk-backed は後段。
  - Rust engine のローカル実測 `[M]`（macOS M1、CI環境ではない）:
    create 89 ns, write 142 ns, stat 24 ns, read 106 ns, rename 180 ns, unlink 118 ns。
    runner上の ext4 経路（create 6–13 µs）とは約50–100倍の差がある。
- 2026-12-15: 結論の修正。
  - ramfs/tmpfs は既存実装の基準値であり理論上限ではない。
  - 「桁の改善はBulk/Snapshot/共有からのみ」は未証明。仮説として扱う。
  - RustカーネルFSはZeroFSが実装している（exact headers + CONFIG_RUST等が必要）。Rustは必須でなく、Cも許容。
  - FUSEの数値は fuser 0.14・単一daemonスレッド・単一Mutex engine に限定した結論。

## 次の実験

1. GitHub Actions上の `feasibility.yml`（headers、モジュール、FUSE、io_uring、perf、ディスク）。
2. `workloads.yml` でメタデータ・マイクロベンチと実ワークロードを採取。
3. FUSEのメタデータ操作上限の測定（設計の実装経路を決めるため）。
4. C5（overlay+EROFS+reflink+workspace manager）のプロトタイプ。
