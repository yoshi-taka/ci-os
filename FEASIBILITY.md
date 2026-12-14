# Feasibility: GitHub Actions上での実機検証

**状態**: 文献・一次資料の調査は完了 `[F]`。probe は 2026-12-14 に1回実行済み `[M]`。
結果は `results/feasibility/`（x86_64: AWS, arm64: Azure）。2回目は libaio 版 fio で再実行中。

`experiments/feasibility/probe.sh` と `.github/workflows/feasibility.yml` が実行用。

詳細ノート: `research/scratch/feasibility.md`。

## 0. 前提（2026-12時点。変わりやすいので毎回確認する）

- `ubuntu-latest` は **Ubuntu 26.04**（2026-11に移行）。再現性のため **`ubuntu-24.04` に固定**する。
- Linux Jobは 2026-10-28 以降 **multi-cloud**（AWS または Azure）。同じラベルでも
  kernel・CPU・disk が異なる。probeは毎回 DMI vendor と `uname -r` を記録する。
- runner kernel はクラウドのカーネル（例: `7.0.0-1020-azure`, `7.0.0-1018-aws`,
  arm64は `7.0.0-1020-azure`）で、**pinできない**（週次で変わる）。
- Linuxの標準runnerは **フルVM＋passwordless sudo**。`ubuntu-slim` と `container:` Jobは
  非特権コンテナで、mount/モジュール/io_uringが使えないため対象外。

## 1. 能力マトリクス（2026-12-14 の実測 `[M]` を反映）

| 能力 | x64 `ubuntu-24.04` | arm64 `ubuntu-24.04-arm` | 判定 |
|---|---|---|---|
| in-tree module の `modprobe` | 可 | 可 | sudoで可能 |
| **自作モジュールのビルド＋ロード** | **成功** | **成功** | この日は headers が apt から取得できた。日による |
| loop device + `mkfs` + `mount` | 可 | 可 | sudoで堅牢 |
| カスタムFSのマウント | モジュール次第 | 同左 | FUSEなら可 |
| FUSE mount | 成功 | 成功 | hello FSを読み出し。libfuse 3.14 |
| FUSE passthrough | カーネルは対応、userspace未対応 | 同左 | `CONFIG_FUSE_PASSTHROUGH=y`、libfuse≥3.17.1が必要 |
| bind mount / overlayfs | 成功 | 成功 | sudo |
| 非特権 user namespace | **不可** | **不可** | `unshare -Ur`: uid_map EPERM（AppArmor） |
| io_uring | **成功** | **成功** | features=0x3ffff |
| O_DIRECT | 成功 | 成功 | loop-mounted ext4 でも成功 |
| ハードウェアPMU | 部分的 | **主要カウンタ可** | arm64は`armv8_pmuv3_0`が露出 |
| nested KVM | **`/dev/kvm` あり** | **`/dev/kvm` なし** | x64(AWS)のみ |
| 6h job / 14 GB / 4 vCPU / 16 GB | 可 | 可 | public repo。実VMは 15 GiB RAM、4 vCPU |

## 2. カーネルモジュール（最重要の不確実性）

- in-tree module のロードは可能（`sudo modprobe`）。
- **自作モジュール**は、running kernel と一致する headers が必要。runnerのkernelは
  クラウド由来で週次更新され、`linux-headers-$(uname -r)` がarchiveに無いことが多い。
  例: `linux-headers-7.0.0-1020-azure` は Ubuntu 26.10 development suite にのみ存在し、
  `noble-updates` には無い。
- Secure Boot / lockdown の状態は非公開。UEFI Secure Boot が有効なら未署名モジュールは
  `EKEYREJECTED`。MOK登録は対話的rebootが必要で、hosted Jobでは不可能。
- `/boot/config-$(uname -r)` は存在し、kernel config を読める。
- **2026-12-14 の実測 `[M]`**: x64 (`7.0.0-1018-aws`, AWS) と arm64 (`7.0.0-1020-azure`, Azure)
  の両方で、`linux-headers-$(uname -r)` が入手でき、hello.ko のビルドと `insmod`/`rmmod` に成功。
  dmesgは「module verification failed: signature and/or required key missing - tainting kernel」
  と出したが、ロード自体は成功。**この日は Secure Boot/lockdown は強制していなかった。**
- ただし headers の可用性は日・クラウド・カーネル版に依存する。保証ではない。

**結論**: モジュール経路は実証されたが、headersの可用性に依存するため、
nested VM（自前カーネル）とFUSEを併用する。モジュールを唯一の経路にしない。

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
  FUSE-over-io_uring は libfuse ≥ 3.18.0（最新安定 3.18.3）＋ `enable_uring=1` が必要。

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

**2026-12-14 の実測 `[M]`:**
- `perf_event_paranoid = 4`。sudo で `perf stat` は動く。
- **arm64 (Azure, 7.0.0-1020-azure)**: `/sys/bus/event_source/devices/armv8_pmuv3_0` が露出し、
  `sudo perf stat -e cycles,instructions,cache-references,cache-misses,L1-dcache-load-misses,LLC-load-misses,dTLB-load-misses`
  で全カウンタが非ゼロ（例: cache-misses 5,449、LLC-load-misses 431、dTLB 1,509）。
  **先行調査の「arm64はPMUなし」は、この実行では当たらなかった。**
- **x64 (AWS, 7.0.0-1018-aws, Xeon 6975P-C)**: cycles/instructions/L1-dcache/dTLB は取れるが、
  cache-references と cache-misses は 0、LLC-load-misses は `<not supported>`。
- ソフトウェアイベント（task-clock, page-faults 等）は両方で動く。

**含意**: キャッシュミス計測は arm64 で期待できる場合がある。x64は制約付き。
どちらも毎回probeで確認し、取れない場合は valgrind/cachegrind やモデルで代替する。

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

## 12. 実測サマリ（2026-12-14 第1回）

条件: `ubuntu-24.04` (x64) と `ubuntu-24.04-arm` (arm64)、public repo、各1回。
x64 は **AWS** (`systemd-detect-virt=amazon`, Xeon 6975P-C, kernel `7.0.0-1018-aws`)、
arm64 は **Azure** (`microsoft`, kernel `7.0.0-1020-azure`)。

### 実行環境
- 4 vCPU、RAM 15 GiB、`/dev/shm` 7.9 GiB、NVMe 150 GB。
- root ext4 は両方とも `relatime,discard,journal_async_commit,nobarrier,commit=30,data=writeback`。
- `io_uring_disabled=0`、`perf_event_paranoid=4`。

### ディスク（fio, 4K random / 128K sequential, 5 s）`[M]`

2回の範囲（1回目 psync、2回目 libaio。ioengineとハードで条件が異なる）。

| 項目 | x64 (AWS, 2回) | arm64 (Azure, 2回) |
|---|---:|---:|
| 4K random read | 19.7–21.6 K IOPS / 77–84 MiB/s | 16.3–19.2 K IOPS / 64–75 MiB/s |
| 4K random write | 12.0–38.1 K IOPS / 47–149 MiB/s | 10.1–12.6 K IOPS / 39–49 MiB/s |
| 128K seq read | 393–543 MiB/s | 339–376 MiB/s |
| 128K seq write | 254–257 MiB/s | 196–278 MiB/s |

**順序の結論**: 4K random は概ね 10–40 K IOPS、シーケンシャルは 200–550 MB/s。
ローカルNVMeより1–2桁遅く、レイテンシは数百µs。数値の幅は fio の ioengine、
クラウド、実行時刻のノイズによる。条件付きの値として扱う。

### 機能
- **モジュール**: 両方で hello.ko のビルド・`insmod`・`rmmod` に成功（未署名、taintのみ）。
- **FUSE**: 両方で hello FS をマウントし読み出し成功。`CONFIG_FUSE_PASSTHROUGH=y`,
  `CONFIG_FUSE_IO_URING=y`。libfuse は 3.14.0。
- **loop/ext4/O_DIRECT**: `losetup` → `mkfs.ext4` → `mount` → O_DIRECT `dd` → `umount` すべて成功。
- **bind mount / overlayfs**: sudo で成功。
- **非特権 user namespace**: `unshare -Ur` は uid_map で EPERM（AppArmor制限）。
- **io_uring**: 両方で `io_uring_setup` 成功（features 0x3ffff）。
- **PMU**: arm64 は `armv8_pmuv3_0` で LLC/dTLB を含め取得可。x64 は L1/dTLB のみ、
  cache-references/misses は 0、LLC は not supported。
- **KVM**: x64 (AWS) は `/dev/kvm` あり。arm64 (Azure) は無し。

## 13. 未検証（第2回で更新）

- [x] 未署名自作モジュールがロードできるか → 2026-12-14 は両方成功。ただし日による。
- [x] runner の headers が入手できるか → この日は入手できた。保証ではない。
- [x] cache/TLB PMU → arm64 は取得可、x64 は部分的。
- [x] arm64 の cloud vendor → この回は Azure。
- [ ] Secure Boot の恒久的な状態（この回は強制なし）。
- [ ] `CONFIG_FUSE_PASSTHROUGH` を使う userspace（libfuse 3.17.1 のビルド）。
- [ ] AWS と Azure のディスク差（同一 fio 条件での比較）。
- [ ] arm64 のページサイズとキャッシュラインサイズ（次回probeで記録）。
