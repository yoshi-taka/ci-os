# tmpdskfs — CI / Coding Agent 向けの短命 Linux ファイルシステム

tmpdskfs は GitHub-hosted Linux runner（x86_64 / arm64）上の CI ジョブや
Coding Agent が使う短命 workspace 向けの、実験的なファイルシステムです。
汎用 FS を目指さず、少数のデータ経路で **disk-backed の小ファイルを密に置き、
DRAM 使用量と管理処理をできるだけ削ること**に集中しています。

現在の製品実装は `v0.1.0-rc3` 系の最小構成です。過去の研究で棄却した
fused API、chunked32、sparse index、Node/FileData 統合、sharded backing、
Core mutex 分割は製品経路に含めていません。

## 最小構成

- **OS 非依存 Core Engine** — `experiments/rust-fs/crates/tmpdskfs-engine`。
  namespace、名前アリーナ、extent map、chunked store を `no_std` /
  ベアメタル target でビルドでき、`target_os` / `target_arch` / `asm!` を
  Core に置かない。Core は Linux 固有処理を持たない。
- **OS 固有 Adapter** — `experiments/rust-freestanding/vfs_probe` の C shim。
  VFS の inode/dentry/file 操作、backing file の page cache / writeback、
  mmap fault、kernel chunk registry を担当する。Rust の freestanding
  `no_std` object を kernel module にリンクする。
- **single backing** — workspace のデータは 1 本の backing file に置く。
  checkpoint は共有 base image として読み取り専用で使い、clone の書き込みは
  同じ mount の private backing に COW で置く。base image は clone から変更しない。
- **dense packing** — 小さい extent は 8 byte 境界で連続配置し、4 KiB 以上の
  extent は backing page を直接 mmap できるよう page 境界に置く。小ファイルを
  page 単位に膨らませない。
- **sparse linear direct mapping** — clone でなく、すでに 4 KiB 以上 mapped
  なファイルの未マップ範囲への write は、page-aligned の sparse backing span
  に線形写像する。確保長は mapped 量に応じて 4 KiB から最大 16 MiB まで幾何級数で
  伸ばし、次の既存 extent で上限を切る。未書き込み部分は backing の sparse hole
  のままで、読み出しは zero、disk block は消費しない。clone、base limit 超過、
  割り当て失敗は従来の dense extent 経路へ fallback する。新しい persistent
  field や lock は増やさない。
- **inline extent** — `FileData` (40 B) に inline extent を 1 個持ち、
  2 個目以降だけ共有 extent arena に spill する。1 extent のファイルが大半なので
  arena allocation と間接参照を避ける。
- **bump allocation と一括回収** — data offset は `data_next` の単調な bump、
  extent arena / chunk store は chunk 単位でまとめて確保・回収する。ファイル単位の
  allocator free-list や GC は持たない。
- **direct mmap** — page-aligned な extent は backing page を VFS に直接
  map する。dirty/writeback folio がある間は fallback page cache の fault に
  任せ、writeback 後に直接 map する。`MAP_SHARED` の writeback と
  通常 read/write の coherence を保つ。
- **高速 Allocate/Clear** — workspace の Allocate は backing の作成と必要な
  metadata 初期化だけ、Clear は mount の破棄と chunk の一括返却で行う。
  再利用可能な chunk は registry の O(1) free list で回収する。

レイアウトは次の固定値です（trace 用の一時フィールドは持たない）。

| struct | size | 備考 |
|---|---:|---|
| `Node` | 40 B | inode metadata、名前の inline 領域を含む |
| `Child` | 16 B | directory entry。長い名前は NameArena を参照 |
| `FileData` | 40 B | inline extent 1 個を含む。`FileData <= 40 B` をコンパイル時 assert |
| `Extent` | 24 B | `foff` / `doff` / `len` |

## 最終性能評価（2026-12-22）

最新最小構成（product code `3383750` / branch commit `10fa425`）について、新しい機能や
最適化を追加せず、通常 mount の FS 本体と公開 GitHub Action を分離して最終評価しました。
全条件 5 reps の中央値・範囲・成功率、生データ、全比較表は
**[results/final-eval/README.md](results/final-eval/README.md)** にまとめています。

- **A. Filesystem Performance** — `final-fs-eval` run `50902762560`（x86_64 / arm64）。
  Action / checkpoint / clone を使わない normal writer mount で ext4 / tmpfs / tmpdskfs を
  同一 runner 内で乱順比較。create/stat/open(lookup)/read/write/rename/unlink/readdir、
  64B〜64MiB I/O、1k〜1M files の劣化曲線、1/4/16 threads、mmap、allocate/populate/clear/release、
  128MiB〜4GiB memory budget、disk allocation / physical I/O、npm/pnpm/cargo/git/Agent を計測。
- **B. GitHub Actions Performance** — `final-action-eval` run `50902380331`（x86_64 / arm64、
  20 jobs）。公開 Action を実際に `uses:` で導入した通常 CI ジョブ（checkout / dependency install /
  build / test / cleanup、checkpoint・clone・Lazy Restore 不使用）と標準 ext4 ジョブを比較。
  Action 取得・実行・FS 初期化を job 全体から除外せず、工程別と job 全体の中央値・範囲・
  成功率を記録しました。
- **小規模CI・dependency install の再検証** — `install-eval` run `50910905573`（x86_64 / arm64）。
  同一 runner 上で A 通常 ext4 / B 手動 mount / C Action mount を同一 module revision・同一入力・
  同一 toolchain・同一 cache 状態で乱順 5 回比較（local offline / registry offline / registry online、
  性能 90 run + syscall 90 run、全 180 run 成功）。詳細は
  **[results/final-eval/install-eval.md](results/final-eval/install-eval.md)**。
  - 小規模CIの dependency install に再現性のある劣化はありません。install の Action/ext4 比は
    x86_64 0.958–0.986、arm64 0.994–1.028、Action/manual 比も 0.982–1.032 で差は range 内。
    前回の job-level 値 558→1154 ms / 955→1552 ms は cross-runner 雑音で再現せず、原因ではありません。
  - 導入後（checkout/install/build/test）の Action/ext4 比は x86_64 0.942–0.983、
    arm64 0.974–0.989（全 6 条件で Action ≤ ext4）。小規模CIでも ext4 同等以上です。
  - 導入固定費は分離評価（install-eval acquire job）: Action 取得 543.6 ms arm64 / 1629.6 ms x86_64
    （fresh runner 5 回中央値、range 423–2023 ms）、action script の verify/insmod/mount 合計 54.7 / 71.7 ms、
    manual との cleanup 差 約 24–30 ms。これらは post-intro 性能とは別軸です。
  - syscall 分解では offline→online の network syscall が 6–9→106–156 calls、wait が増える一方、
    file 生成数・bytes・symlink/hardlink・fsync・cache 状態・FS/mount 先は A/B/C で同一でした。
    新しいキャッシュ、世代管理、CAS、GC、追加データ構造は導入していません。
- **Action step 起動固定費・Node 起動の分解** — `action-overhead` run `50914473144`（同一 runner
  50 job）と `50914881115`（分離 30 job）。空 JS Action / 空 composite Action / 通常 shell /
  tmpdskfs Action を同一 runner で比較し、Action 取得・runner 起動・Node 起動・verify/insmod/mount
  を分離しました。詳細は **[results/final-eval/action-overhead.md](results/final-eval/action-overhead.md)**。
  - 前回 x86_64 の「Action実行 step wall 1.5–3.4 s」（中央値 3.18 s）は tmpdskfs の処理ではなく、
    最初の Action 出力までの Node/runner 起動と runner の一時停止でした。Action 自身の内部時間は
    中央値 71.8 ms [64.5–121.6] で、同じ job の `echo` のみの step も 460–693 ms かかっていました。
  - 同一 runner 比較では warm の step wall は通常 shell 14–17 ms、空 JS Action 31–32 ms、
    空 composite 18–19 ms、tmpdskfs Action 95–100 ms（うち内部 verify+insmod+mount 52–58 ms）。
    x86 cold の tmpdskfs は 287 ms（最初の Node 起動約 172 ms を含む）。2–3 秒級の外れ値は
    shell / 空 JS / checkout / tmpdskfs のすべてに散発し、tmpdskfs 固有ではありません。
  - tmpdskfs 固有の内部処理は verify（bundle 展開・hash・modinfo・Sigstore）約 16–36 ms、
    insmod 約 6–10 ms、mount 約 6–9 ms で、すべて必要な処理です。余分な処理はなく、FS/Action 本体は
    変更していません。Action 取得 0.4–1.7 s、runner/Node 起動、一時停止は GitHub Actions の制約として記録します。
- **結論の要約**: FS 本体は小ファイル metadata / readdir / 1M-file scaling / 低メモリ /
  disk allocation で優位、mmap read では不利です。小規模CIの導入後性能も ext4 同等以上で、
  Action の固定費（Action 取得・検証/load/mount・cleanup）だけを別軸で扱います。
  この結果は追加のアーキテクチャ研究や性能改善の開始理由にはせず、現構成の適用条件・
  既知の制約として扱います。

## 最新の FS 性能

同じ runner 上で順序をランダム化して 2 回計測した中央値です
（`direct-final-eval` run `50894662573`、raw data は
`results/hotpath/direct-final-*`）。runner が違う x86_64 と arm64 の絶対値を
直接比較せず、同じ表の行内で比較してください。数値は 1 op あたりの平均
ナノ秒です。

### 4 KiB / 10k files micro ops（median ns/op）

| FS | x86 create | x86 rename | x86 unlink | x86 readdir | x86 read | x86 write | arm64 create | arm64 rename | arm64 unlink | arm64 readdir | arm64 read | arm64 write |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| tmpdskfs | 3,445 | 1,802 | 1,184 | 10,907 | 769 | 830 | 5,795 | 2,888 | 2,058 | 10,543 | 1,374 | 1,379 |
| ext4 | 8,377 | 10,540 | 4,228 | 27,972 | 1,009 | 981 | 10,837 | 10,289 | 7,031 | 33,698 | 1,539 | 1,595 |
| tmpfs | 2,835 | 1,671 | 1,686 | 20,109 | 699 | 587 | 5,004 | 3,072 | 3,268 | 44,957 | 1,381 | 1,084 |

tmpdskfs は ext4 より create/rename/unlink/readdir/read/write が速く、
tmpfs と比べると metadata は同等〜やや遅く、read/write は tmpfs に劣る領域が
あります。mmap の read fault は ext4 よりは遅く tmpfs に近い一方、
`MAP_SHARED` の write_msync は ext4 より大きく速く、direct mapping 前の
baseline から x86 -22%、arm64 -19% でした（中央値 ns/page:
tmpdskfs x86 9,969 vs ext4 39,611 / tmpfs 12、arm64 19,062 vs 72,216 / 24）。

### 実 CI workload（median elapsed seconds）

`npm install` / `pnpm install` / Cargo build を tmpdskfs, ext4, tmpfs で
同じ runner に実行した中央値です（2 reps）。

| arch | FS | npm s | pnpm s | cargo s |
|---|---|---:|---:|---:|
| x86_64 | tmpdskfs | 0.880 | 0.130 | 13.830 |
| x86_64 | ext4 | 0.970 | 0.200 | 13.865 |
| x86_64 | tmpfs | 0.870 | 0.090 | 13.380 |
| arm64 | tmpdskfs | 1.240 | 0.150 | 18.550 |
| arm64 | ext4 | 1.535 | 0.455 | 19.595 |
| arm64 | tmpfs | 1.210 | 0.110 | 18.375 |

Cargo は clean build の中央値です。tmpfs が最速の項目もありますが、tmpdskfs は
ext4 と同等以上、tmpfs との差も数 % 以内に収まっています。Cargo の
clean/incremental/test 分解や詳細は `results/fs-body/README.md` を参照してください。

### Agent workload（median ms）

| arch | FS | read | edit p1 | edit p8 |
|---|---|---:|---:|---:|
| x86_64 | tmpdskfs | 13.6 | 48.7 | 34.2 |
| x86_64 | ext4 | 14.8 | 90.7 | 57.5 |
| x86_64 | tmpfs | 13.3 | 48.1 | 32.3 |
| arm64 | tmpdskfs | 22.3 | 81.3 | 45.7 |
| arm64 | ext4 | 24.3 | 184.6 | 95.6 |
| arm64 | tmpfs | 21.9 | 80.4 | 44.0 |

Agent の並列編集（p8）でも tmpdskfs は tmpfs と同等で、ext4 より速い結果です。

## メモリ・ディスク効率

### Sparse direct mapping 前後の extent / metadata 削減

ripgrep の clean Cargo build / test を trace した 2 回の中央値です
（baseline `86a0bc8` → direct mapping、clean A/B run `50894662573`）。

| 指標 | arm64 base → direct | x86_64 base → direct |
|---|---:|---:|
| total extents (build / test) | 35,528 → 2,263 / 25,621 → 654 | 3,956 → 1,791 / 1,274 → 457 |
| max extents/file (build / test) | 18,960 → 48 / 10,676 → 55 | 298 → 9 / 246 → 9 |
| extent inserts (build / test) | 48,408 → 2,490 / 34,706 → 726 | 33,584 → 2,116 / 22,426 → 564 |
| extent removes (build / test) | 12,652 → 5 / 9,012 → 1 | 29,399 → 93 / 21,078 → 34 |
| extent map moved bytes | 2.63 GB → 114.6 KB | 2.76 MB → 10.4 KB |
| live metadata chunk bytes | 2.95 MB → 0.88 MB | 940 KB → 858 KB |
| logical bytes (build) | 459.42 MB → 459.43 MB | 464.71 MB → 464.73 MB |
| backing apparent bytes | 4 GiB → 4 GiB | 4 GiB → 4 GiB |
| backing allocated bytes (build) | 506.4 MB → 499.6 MB | 509.5 MB → 505.6 MB |

direct mapping は extent の生成・削除・コピー仕事を大きく削り、metadata の
live chunk memory も減らしました。論理サイズと backing の見かけサイズは変えず、
実際の backing allocation は 0.8–1.5% 減っています。trace build の wall time は
runner 雑音が大きく、real workload の wall time は上の実 CI 表を基準にします。

### ディスク割当と物理書き込み（2 reps median）

論理サイズと backing file の実割当・実書き込みは別物です。tmpdskfs は sparse
backing と dense packing により、小ファイルでも論理サイズに近い割当に保ちます。

| pattern | 論理 bytes | tmpdskfs x86 allocation / write | tmpdskfs arm64 allocation / write | ext4 allocation（参考） |
|---|---:|---:|---:|---:|
| small64 (50k × 64 B) | 3,200,000 | 3,203,072 B / 1.04× | 3,203,072 B / 1.04× | ~64.4× logical |
| small4k (20k × 4 KiB) | 81,920,000 | 81,920,000 B / 1.00× | 81,920,000 B / 1.00× | ~1.01× logical |
| large64m (1 × 64 MiB) | 67,108,864 | 67,108,864 B / 1.00× | 67,108,864 B / 1.00× | ~1.00× logical |

（`direct-final-disk-*.csv`。tmpfs は backing file を持たず、メモリ側で保持します。
small64 の ext4 は 64.4× の割当で、tmpdskfs の 1.001× と大きく異なります。）

### メモリ制限と lifecycle

- 128 / 256 / 512 MiB の cgroup 制限で、tmpdskfs は **x86_64 / arm64 とも
  2/2 完走**（OOM なし、`direct-final-memory-*.csv`）。
- 4 GiB 制限を含む FS-body 計測では、tmpdskfs の peak は x86 267.9 MB /
  arm64 269.9 MB で、ext4（295.8 / 296.4 MB）より低く、tmpfs
  （252.1 / 254.6 MB）よりわずかに高い程度でした（`results/fs-body/README.md`）。
- 初期化〜破棄の lifecycle 合計は x86 115.0 ms / arm64 69.0 ms で、
  ext4 の 198.0 / 116.0 ms より短い結果です（2 reps median）。
- 物理 disk の上限は host filesystem の空き容量・quota です。容量不足時は
  書き込みが ENOSPC または部分書き込みを返し、コミット済みデータを壊しません。

## 検証と prebuilt module

- Core Engine の単体・property・allocation failure・formal (Z3/TLA+)・Miri・
  fuzz と x86_64 / aarch64 bare-target の OS/CPU 非依存チェックは
  `.github/workflows/rust-engine.yml`、Linux kernel module の
  write/read/mmap/truncate/ENOSPC/COW/clone/並行性/sparse 回帰は
  `.github/workflows/vfs-probe.yml` で x86_64 / arm64 を検証します。
  最終実装（product code `3383750`）の回帰は `vfs-probe` run `50897961400`
  （x86_64 / arm64 成功）と `rust-engine` run `50897967595`（成功）で確認済みです。
  sparse 回帰には、zero hole、truncate 後の旧データ非復活、1 GiB offset、
  EFBIG/overflow 拒否、interleaved direct span の非重複、dirty mmap coherence
  を含みます。
- kernel-matched prebuilt module は `.github/workflows/module-release.yml` が
  x86_64 / arm64 でビルドし、SHA-256 と Sigstore attestation を付けて
  `modules` release に公開します。最新実装は `module-release` run `50897972602`
  で再生成し、3 kernel/arch 分の `.bundle` をリポジトリ内の
  `.github/tmpdskfs-action/modules/` にも反映しています。workspace Action は
  attestation をオフライン検証してから、対応 kernel の bundled module を優先し、
  なければ release から取得し、それもなければソースビルドに fallback します。
  詳細は `GITHUB_ACTIONS.md` を参照してください。

## 既知の制約

- **対象環境は GitHub-hosted Linux runner（x86_64 / arm64）のみ**。Windows /
  macOS adapter は持たず、汎用 POSIX FS の完全互換を目指しません。
- **kernel module が必要**。ソースビルド経路は一致する kernel headers と
  Rust bare-metal target を要求します。prebuilt module は kernel release,
  module vermagic, `tmpdskfs_fs_rev` が一致する場合だけ使えます。一致しない環境や
  module load が禁止された環境では Action が fallback します。
- **single backing の直列化**。同じ backing inode への高並列 pwrite は host
  filesystem の inode lock により tail latency が伸びます（T32 の micro では
  ext4/tmpfs より遅い）。ただし実 Cargo build と Agent 編集（p8）では
  ext4/tmpfs と同等〜数 % 以内で、real workload の bottleneck にはなっていません。
  sharded backing や range reservation は追加状態と管理コストに見合う効果がなく
  不採用です。
- **短命 workspace 前提**。GC、CAS、Lazy Restore、世代管理、独自キャッシュは
  持ちません。長く生きる Agent workspace は、irreplaceable なデータを外部に
  保存し、source/lockfile/cache から再生成できる単位でリセットしてください。
- **sparse と clone の境界**。direct mapping は clone では使わず、base image を
  変更しません。clone の書き込みは private backing に COW されます。書き込みは
  1 GiB 超の sparse offset や 1 TiB 相当の truncate を許さず、EFBIG/overflow を
  明示的に拒否します。未書き込み部分は zero で、truncate で削除した範囲を
  regrow しても旧データは復活しません。
- **mmap read は ext4 より遅い**。direct mmap は writable writeback と
  coherence を優先しており、cold/warm read fault は ext4 より遅い領域があります。
- **PMU の制約**。GitHub-hosted x86 runner では hardware PMU が取れず、arm64 でも
  L2/LLC/TLB の完全な PMU は得られません。性能表は同一 runner 内の比較とし、
  異なる arch/runner の絶対値を比較しません。x86 の `cycles_per_op` は TSC 基準、
  arm64 は未計測です。
- 数値は runner の雑音を含むため、小さい差は再現性を確認して判断します。
  最新の生データは `results/hotpath/` と `results/fs-body/`、設計判断と棄却理由は
  `research/hotpaths.md`、`research/fs-body.md`、`REQUIREMENTS.md` にあります。

## リポジトリ構成

| path | 内容 |
|---|---|
| `experiments/rust-fs/crates/tmpdskfs-engine/` | OS 非依存 Core Engine |
| `experiments/rust-fs/crates/tmpdskfs-engine-kernel/` | kernel 向け Core の bridge / chunk store |
| `experiments/rust-freestanding/vfs_probe/` | OS 固有 C Adapter + Rust module 本体 |
| `experiments/bench/` | micro / workload / disk / memory 計測 |
| `results/` | 計測の raw data と要約 |
| `research/` | 設計、調査、採用・棄却の記録 |
| `.github/workflows/` | 回帰試験・A/B 評価・prebuilt module release |
| `GITHUB_ACTIONS.md` | Action の使い方と prebuilt module 検証 |
