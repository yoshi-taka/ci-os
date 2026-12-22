# GitHub Actions managed runners でわかったこと

GitHub が管理する runner（GitHub-hosted / managed）上で ci-os / tmpdskfs を動かすために
調べた内容の要約。self-hosted runner は対象外。

- 調査時点: 2026-12-14 の probe、以後の Action 評価は 2026-12-22 まで。
- 一次資料: `FEASIBILITY.md`、`research/scratch/feasibility.md`、`WORKLOADS.md`、
  `GITHUB_ACTIONS.md`、`REQUIREMENTS.md` §11–§13、`HANDOFF.md`。
- runner の仕様・カーネル・クラウドは変わりやすい。数値は条件付きの値として扱い、
  実行のたびに probe で取り直す。

## 0. 前提

- **1 Job = 1 VM**。Job をまたいだ page cache・メモリの共有はできない `[F]`。
- `ubuntu-latest` は 2026-11 に **Ubuntu 26.04** へ移行した。再現性のため
  **`ubuntu-24.04`（x64）/ `ubuntu-24.04-arm`（arm64）に固定**する。
- 2026-10-28 以降、Linux Job は **multi-cloud**（AWS または Azure）。同じラベルでも
  kernel・CPU・disk が異なる。probe は毎回 DMI vendor と `uname -r` を記録する。
- runner の kernel はクラウド由来で、**pin できない**（週次で変わる）。
  例: `7.0.0-1018-aws`、`7.0.0-1020-azure`。
- 標準 Linux runner は **フル VM + passwordless sudo**。`ubuntu-slim` と
  `container:` Job は非特権コンテナで、mount・module・io_uring が使えないため対象外。

## 1. 大きさと制限

| 項目 | public repo | private repo |
|---|---|---|
| Linux CPU | 4 vCPU（x64/arm64） | 2 vCPU |
| RAM | 16 GB（実測 15 GiB） | 8 GB |
| Workspace storage | 14 GB | 14 GB |
| Job 実行時間 | 6 時間 | 6 時間 |
| Cache | 10 GB / repo、未使用 7 日で削除、LRU | 同左 |
| Matrix | 256 jobs | 256 jobs |
| Artifact | 500 MB（Free）〜 2 GB（Team） | 同左 |

実 VM では OS disk が 75 GB 程度あり、ツールがそれを消費する。`/dev/shm` は 7.9 GiB
（x64/arm64 probe）。

## 2. 能力マトリクス（2026-12-14 の実測）

| 能力 | x64 `ubuntu-24.04` | arm64 `ubuntu-24.04-arm` |
|---|---|---|
| in-tree module の `modprobe` | 可（sudo） | 可（sudo） |
| 自作モジュールのビルド＋ロード | 成功（この日） | 成功（この日） |
| loop device + `mkfs` + `mount` | 可 | 可 |
| FUSE mount | 成功（libfuse 3.14） | 成功 |
| FUSE passthrough | kernel は対応、userspace 未対応 | 同左 |
| bind mount / overlayfs | 可（sudo） | 可 |
| 非特権 user namespace | **不可**（`unshare -Ur` が EPERM、AppArmor） | **不可** |
| io_uring | 成功（features `0x3ffff`） | 成功 |
| O_DIRECT | 成功（loop ext4 上でも） | 成功 |
| ハードウェア PMU | 部分的 | 主要カウンタ可 |
| nested KVM | `/dev/kvm` あり（AWS） | **なし** |

意味: 「sudo があるのでほぼ何でもできる」が、**非特権 namespace と arm64 の KVM は無い**。
`container:` 系はこの前提を満たさない。

## 3. カーネルモジュール

- in-tree module は `sudo modprobe` で可能。
- **自作モジュール**は running kernel と一致する headers が必要。headers の可用性は
  日・クラウド・カーネル版に依存し、`linux-headers-$(uname -r)` が archive に無いことが多い。
- `/boot/config-$(uname -r)` は読める。Secure Boot / lockdown の状態は非公開。
  UEFI Secure Boot が有効なら未署名モジュールは `EKEYREJECTED` になり、MOK 登録は
  対話的 reboot が必要で hosted Job では不可能。
- 2026-12-14 は x64（AWS）・arm64（Azure）の両方で headers が取れ、`hello.ko` の
  ビルドと `insmod`/`rmmod` に成功した。dmesg は taint を出したがロードは成功し、
  **その日は Secure Boot/lockdown を強制していなかった**。保証ではない。

**結論**: モジュール経路は実証済みだが headers 可用性に依存する。唯一の経路にせず、
nested VM（自前カーネル）と FUSE を併用する。

## 4. ディスクと I/O

- ディスクは仮想ディスク。公開測定 `[V]` と自前 fio `[M]` の範囲:

| 項目 | 値 |
|---|---|
| 128K sequential read/write | 概ね 200–550 / 200–280 MiB/s |
| 4K random read | 16–22 K IOPS（64–84 MiB/s） |
| 4K random write | 10–38 K IOPS（39–149 MiB/s） |
| レイテンシ | 数百 µs |

ローカル NVMe より 1–2 桁遅い。幅は fio の ioengine（psync/libaio）、クラウド、
実行時刻のノイズによる。

- root ext4 は耐久性を意図的に緩めた mount option:
  `nobarrier,data=writeback,journal_async_commit,commit=30`。**クラッシュ整合性の実験に
  使わない**。自前イメージ/VM をマウントして行う。
- O_DIRECT は workspace の ext4 で動作（512/4096 B アラインメント必須）。
- io_uring は標準 VM runner で動作。`container:` / `ubuntu-slim` では不可。
- AWS と Azure で差がありうる。数値は各 Job で測る。

**含意**: 小ファイルのランダム I/O とメタデータが最大の敵。DRAM 16 GB に対して
disk 14 GB なので、「データは disk、メモリはキャッシュ」という設計方針と整合する。

## 5. PMU / perf

- `perf_event_paranoid = 4` だが、sudo の `perf stat` は動く。
- **arm64（Azure）**: `armv8_pmuv3_0` が露出し、cycles / instructions /
  cache-references / cache-misses / L1-dcache / LLC / dTLB がすべて非ゼロ。
  先行調査の「arm64 は PMU なし」はこの回は当たらなかった。
- **x64（AWS, Xeon 6975P-C）**: cycles / instructions / L1-dcache / dTLB は取れるが、
  cache-references / cache-misses は 0、LLC-load-misses は `<not supported>`。
- ソフトウェアイベント（task-clock、page-faults 等）は両方で動く。

**含意**: キャッシュミス計測は arm64 で期待できる場合がある。毎回 probe で確認し、
取れない場合は valgrind/cachegrind やモデルで代替する。**推測した PMU 値を報告しない**。

## 6. 仮想化（nested KVM）

- x64: `/dev/kvm` が存在（AWS。Azure は動作例あり、AWS は不安定）。
- arm64: `/dev/kvm` なし（Azure）。
- 公式には「技術的には可能だが非サポート・実験的」。

自前カーネルを QEMU で起動する研究には有用（x64）。arm64 は TCG で遅い。
性能評価は VM 内で完結させ、絶対値ではなく相対比較にする。

## 7. FUSE・mount・namespace

- `dd` → `losetup` → `mkfs.ext4` → `mount` は sudo で動く。パーティション付きは
  `/dev/loopNp1` が udev で作られないことがあり `kpartx` が必要。whole-device なら問題ない。
- bind mount、overlayfs、`unshare -m` は sudo/root で動く。
- FUSE は動くが、2026 年に `fusermount3` の setuid helper 回帰があった。
  **daemon を sudo で動かす**のが最も確実（root は `mount(2)` を直接呼べる）。
  `user_allow_other` は既定でコメントアウト。
- FUSE passthrough は kernel 7.0 で対応するが、`CONFIG_FUSE_PASSTHROUGH`、
  `CAP_SYS_ADMIN`、libfuse ≥ 3.17.1 が必要（24.04 は 3.14）。FUSE-over-io_uring は
  libfuse ≥ 3.18 と `enable_uring=1`。
- **非特権 user namespace は使えない**（`unshare -Ur` が uid_map で EPERM）。
- **Docker/container action は不可**（sudo・mount・`/dev/fuse` がない）。
  配布は **composite action（`runs.using: composite`）＋ reusable workflow
  （`workflow_call`）**。runner label を固定し、third-party action は SHA で pin する。

## 8. arm64 の違い

- public 4 vCPU / private 2 vCPU、16/8 GB。
- PMU は取れるが KVM はない。
- 観測した arm64 runner は Azure kernel のみ。クラウドは probe で記録する。
- パッケージ可用性が x64 より遅れうる（headers、fuse、fio、qemu）。
- ページサイズ・キャッシュラインサイズを毎回記録する。

## 9. ネットワーク・cache・固定費

- GitHub Actions cache: 10 GB/repo、未使用 7 日で削除、LRU。
- cache restore の実測 `[V]`: 1 GB で 14.1 s（約 73 MB/s）、100 MB で 1.96 s、
  4 GB で 33 s（4-core）。
- 実 CI cache restore は「圧縮アーカイブをシーケンシャルに読み、ランダムな小ファイル
  として展開書き込み」が典型形。zstd 展開は約 1,550 MB/s なので、**untar とツリー
  書き込みが支配的**。ツリー書き込みを消せれば（名前空間操作にできれば）大きく縮む。
- Action 起動の固定費（同一 runner で分離測定）:
  - Action リポジトリ取得 約 0.4–1.7 s（中央値 0.68–0.83 s）
  - Node24 action の初回起動 約 0.17–0.20 s（x64）/ 0.03 s（arm64）
  - runner の stall が任意の step に 0.6–3.5 s 加わりうる
  - tmpdskfs Action 自身の verify+insmod+mount は 36–83 ms（中央値 51–75 ms）

**含意**: 導入時間の目標（<1 秒）は runner 固定費とネットワークに左右される。
Action 内部の処理だけを測る指標と、Action 取得込みの total を分けて報告する。

## 10. 設計への含意

- **ephemeral**: クラッシュ整合性・ジャーナリングは不要。
- **メタデータ支配**: syscall mix は metadata:data ≈ 4.4:1。`git status` は file ごとに 1 stat。
- **小ファイル多数**: 依存グラフ 1 GB で 77–86 K files、平均 13–23 KiB。裾が重い。
- **削除が残る**: workspace 作成は clone で O(1) 化できるが、削除は `rm -rf` が
  ツリーを歩く。FS が空間を所有していれば世代破棄で O(1) にできる。
- **page cache は共有されない**: Job 間・OverlayFS の mount 間で共有されない。
  同一 superblock/inode で共有する設計の根拠。
- **1 Job 1 Workspace**: Action は 1 job 1 mount。長期 Agent は destroy/recreate でリセット。
- **disk が小さく遅い**: パッキング・圧縮・重複排除の価値が高い。

## 11. 未確認・次回 probe で見る

- [ ] Secure Boot / lockdown の恒久的な状態（2026-12-14 は強制なし）。
- [ ] FUSE passthrough を使う userspace（libfuse 3.17.1 のビルド）。
- [ ] AWS と Azure の disk 差（同一 fio 条件）。
- [ ] arm64 のページサイズ・キャッシュラインサイズ・disk 性能。
- [ ] 実 CI Job 全体（checkout → install → build → test → cache）の syscall trace。
- [ ] cache hit 率と working set 分布。
- [ ] runner image の更新（Ubuntu 26.04 移行、kernel 週次更新）への追従。

## 12. 再現方法

`experiments/feasibility/probe.sh` が環境・kernel・headers・lockdown・loop/ext4・
O_DIRECT・fio・FUSE・namespace・io_uring・perf/PMU・KVM・cgroup を 1 つのログに記録する。
`.github/workflows/feasibility.yml` が `ubuntu-24.04` と `ubuntu-24.04-arm` の matrix で
probe を実行し、ログを artifact に残す（`workflow_dispatch` と該当パスの push で起動）。
結果は `results/feasibility/`（x86_64: AWS、arm64: Azure）。
