# Feasibility: GitHub Actions上での実機検証

**状態**: 文献・一次資料の調査は完了 `[F]`。runner上での実測は**未実行**。
理由: リモートリポジトリがまだ無く、workflowを実行できない。
`experiments/feasibility/probe.sh` と `.github/workflows/feasibility.yml` は実行可能な形で用意済み。

詳細ノート: `research/scratch/feasibility.md`。

## 0. 前提（2026-12時点。変わりやすいので毎回確認する）

- `ubuntu-latest` は **Ubuntu 26.04**（2026-11に移行）。再現性のため **`ubuntu-24.04` に固定**する。
- Linux Jobは 2026-10-28 以降 **multi-cloud**（AWS または Azure）。同じラベルでも
  kernel・CPU・disk が異なる。probeは毎回 DMI vendor と `uname -r` を記録する。
- runner kernel はクラウドのカーネル（例: `7.0.0-1020-azure`, `7.0.0-1018-aws`,
  arm64は `7.0.0-1020-azure`）で、**pinできない**（週次で変わる）。
- Linuxの標準runnerは **フルVM＋passwordless sudo**。`ubuntu-slim` と `container:` Jobは
  非特権コンテナで、mount/モジュール/io_uringが使えないため対象外。

## 1. 能力マトリクス

| 能力 | x64 `ubuntu-24.04` | arm64 `ubuntu-24.04-arm` | 判定 |
|---|---|---|---|
| in-tree module の `modprobe` | 可 | 可 | sudoで可能 |
| **自作モジュールのビルド＋ロード** | 条件付き | 条件付き | headersが保証されない。要probe |
| loop device + `mkfs` + `mount` | 可 | 可 | sudoで堅牢 |
| カスタムFSのマウント | モジュール次第 | 同左 | FUSEなら可 |
| FUSE mount | 可（root推奨） | 可 | `/dev/fuse`, `fusermount3` |
| FUSE passthrough | 条件付き | 条件付き | kernel 7.0は対応。libfuse≥3.17.1が必要（24.04は3.14） |
| bind mount / overlayfs | 可 | 可 | sudo |
| 非特権 user namespace | AppArmorで制限 | 同左 | sysctlで解除可能 |
| io_uring | 可（VM runner） | 可 | container/slimでは不可 |
| O_DIRECT | 可（ext4 workspace） | 可 | overlayfsでは不可 |
| ハードウェアPMU | 部分的 | **実質なし** | 要probe |
| nested KVM | 技術的には可（不安定） | **`/dev/kvm` なし** | 基盤にしない |
| 6h job / 14 GB / 4 vCPU / 16 GB | 可 | 可 | public repo |

## 2. カーネルモジュール（最重要の不確実性）

- in-tree module のロードは可能（`sudo modprobe`）。
- **自作モジュール**は、running kernel と一致する headers が必要。runnerのkernelは
  クラウド由来で週次更新され、`linux-headers-$(uname -r)` がarchiveに無いことが多い。
  例: `linux-headers-7.0.0-1020-azure` は Ubuntu 26.10 development suite にのみ存在し、
  `noble-updates` には無い。
- Secure Boot / lockdown の状態は非公開。UEFI Secure Boot が有効なら未署名モジュールは
  `EKEYREJECTED`。MOK登録は対話的rebootが必要で、hosted Jobでは不可能。
- `/boot/config-$(uname -r)` は存在し、kernel config を読める。
- 唯一の決定的な判定は「hello.ko をビルドして `insmod` する」こと。probeがそれを行う。

**結論**: モジュール経路を主要経路にしない。nested VMで自前カーネルを起動するのが堅牢。

## 3. Mount / loop / FUSE

- `dd` → `losetup` → `mkfs.ext4` → `mount` は sudo で動く。
  パーティション付きの場合は `/dev/loopNp1` が udev で作られないことがあり、`kpartx` が必要。
  whole-device のFSなら問題ない。
- bind mount、overlayfs、`unshare -m` は sudo/root で動く。
- FUSE は動くが、2026年に `fusermount3` の setuid helper 回帰があった。
  **daemonをsudoで動かす**のが最も確実（rootは mount(2) を直接呼べる）。
  `user_allow_other` は既定でコメントアウト。
- FUSE passthrough は kernel 7.0 で対応するが、`CONFIG_FUSE_PASSTHROUGH` と
  `CAP_SYS_ADMIN`、libfuse ≥ 3.17.1 が必要。24.04の libfuse 3.14 では不可なので、
  必要なら libfuse をソースからビルドするか ioctl を直接使う。

## 4. I/O とディスク

- io_uring: 標準VM runnerでは動作。`container:` Jobや `ubuntu-slim` では不可。
- O_DIRECT: workspace の ext4 では動作。アラインメント（512/4096B）必須。
- ディスクは仮想ディスク。公開測定の範囲 `[V]`:
  - シーケンシャル 200–400 MB/s
  - 4K ランダム read 7–10 K IOPS、write 3–8 K IOPS
  - レイテンシは数百µs
- **root ext4 は意図的に耐久性を緩めたオプション**:
  `nobarrier,data=writeback,journal_async_commit,commit=30`。クラッシュ整合性の実験には使わず、
  自前のイメージ/VMをマウントする。
- multi-cloud のため AWS/Azure で差がありうる。数値は各Jobで測る。

## 5. PMU / perf

- `perf_event_paranoid` は既定 4。sudoで下げられるが、PMU自体が無い場合がある。
- x64: 一部イベントのみ。arm64: ハードウェアイベントはサンプルが取れない。
- ソフトウェアイベント（task-clock, page-faults, context-switches）は動く。
- **cache miss / TLB miss の直接測定は保証されない**。代替:
  `valgrind --tool=cachegrind`（決定的だが非常に遅い）、BPF tracepoint、命令数モデル。

## 6. Nested KVM

- x64: 2026-12時点で `/dev/kvm` が存在し、Azureでは動作例、AWSでは不安定。
- arm64: `/dev/kvm` なし。
- 公式には「技術的には可能だが非サポート・実験的」。

**使い方**: 自前カーネルをQEMUで起動する研究には有用（x64）。arm64はTCGで遅い。
性能評価はnested VM内で完結させ、絶対値ではなく相対比較にする。

## 7. 制限

| 制限 | 値 |
|---|---|
| Job実行時間 | 6時間 |
| Workspace storage | 14 GB（文書値。実VMのOS diskは75GBでツールが消費） |
| CPU/RAM | public 4 vCPU/16 GB、private 2 vCPU/8 GB |
| Artifact | 500 MB (Free)〜2 GB (Team) |
| Cache | 10 GB/repo |
| Matrix | 256 jobs |

## 8. arm64 の違い

- 4 vCPU public / 2 private、16/8 GB。
- PMU なし、KVM なし。
- arm64 manifest は Azure kernel のみ → おそらくAzure専用（probeでDMIを記録）。
- パッケージ可用性が x64 より遅れうる（headers、fuse、fio、qemu）。
- ページサイズ・キャッシュラインサイズを記録する。

## 9. 配布形態

- **Composite action** (`action.yml`, `runs.using: composite`) ＋ **reusable workflow**
  (`workflow_call`) が適切。Docker/container action は不可（sudo・mount・/dev/fuse がない）。
- runner label を固定し、third-party action は SHA で pin する。
- 結果は JSON/JSONL と `$GITHUB_STEP_SUMMARY` に出す。`--check` モードで回帰テストにもする。

## 10. 本研究への含意

1. **カスタムFSの主要検証経路は nested VM＋自前カーネル**（x64）。モジュールロードは補助。
2. **FUSEはプロトタイプの主経路**。メタデータ上限を測る。
3. **loop-mounted ext4/XFS** はブロック層の比較に使える。
4. **性能の絶対値はrunner依存**。同一Job内の相対比較と、条件を記録した再現性を重視する。
5. **arm64はPMU/KVMなし**。機能テストと時間計測のみ。
6. **ディスクは遅い（4K random ~3–10K IOPS）**。小ファイルのパッキング、圧縮、重複排除の価値が高い。

## 11. Probe計画

`experiments/feasibility/probe.sh` が以下を1つのログに記録する:

- 環境: OS、kernel、cloud/DMI、CPU、memory、disk、mount options、page size、GitHub env。
- kernel: config、headers、lockdown、Secure Boot、`modprobe`、hello.koのビルド/`insmod`。
- block: loop device、ext4作成、mount、O_DIRECT、fio 4種。
- FUSE: `/dev/fuse`、libfuse、hello FSのマウント/読み出し、passthrough config。
- namespace: bind mount、overlayfs、`unshare -Ur`、`unshare -m`。
- io_uring（生syscall）、perf（user/root、PMU device一覧）、KVM、limits/cgroup。

`.github/workflows/feasibility.yml` は `ubuntu-24.04` と `ubuntu-24.04-arm` のマトリクスで
probeを実行し、ログをartifactに保存する（`workflow_dispatch` と該当パスのpushで起動）。

## 12. 未検証（probeで決まる）

- [ ] Secure Boot / lockdown の実状態。
- [ ] running kernel の headers がその日に入手できるか。
- [ ] 未署名自作モジュールがロードできるか。
- [ ] `CONFIG_FUSE_PASSTHROUGH` の有無と libfuse 3.17 ビルドの要否。
- [ ] cache/TLB PMUカウンタの有無（x64/arm64）。
- [ ] AWS と Azure のディスク差。
- [ ] arm64 の cloud vendor とページサイズ。
