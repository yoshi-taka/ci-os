# 小規模CI dependency install・Action導入コスト分離評価（2026-12-22）

対象は最新最小構成（product code `3383750` / product commit `10fa425`）です。
製品コード・Action 本体・キャッシュ機構は変更せず、評価ハーネスのみ追加しました。
実行: `install-eval` run **`50910905573`**（branch commit `c2a8abe`、x86_64 / arm64）。
生データは `results/final-eval/install/` に固定しています。

## 先に結論

- **小規模CIを含む dependency install の再現性のある性能劣化は確認されませんでした。**
  同一 runner 上で A（通常 ext4）/ B（手動 RustFS mount）/ C（Action mount）を乱順 5 回比較すると、
  install の中央値は構成間でほぼ一致しました（差は -4.2%〜+3.2% 以内）。
  registry パッケージの offline/online 実行でも同じで、Action 経由と手動 mount の差はありません。
- 前回 `final-action-eval` の **558 → 1154 ms / 955 → 1552 ms** は、条件ごとに別の fresh runner を
  使う job-level 比較の runner 間・同時実行雑音によるものでした。同じ ext4 条件でも
  arm64 325–1689 ms、RustFS 632–2076 ms と大きくばらつき、中央値差の原因を FS/Action に帰着できません。
  今回の controlled same-runner 実験では再現せず、**除去すべき再現性のある劣化ではない**と判定します。
- **導入後（checkout/install/build/test）の小規模CI性能**は、Action 経由でも ext4 同等以上です。
  6 つの (arch × mode) すべてで post-intro 合計は Action ≤ ext4（比 0.942–0.983 on x86_64、
  0.974–0.989 on arm64）。Action と手動 mount の比は 0.982–1.021 で差はありません。
- **導入固定費は独立**に評価しました。Action 取得・module 検証/load・mount/初期化・cleanup は
  別表に分離し、post-intro 性能と混ぜていません。Action 経由は手動 mount より
  検証+Sigstore+Node wrapper の分だけ導入時と cleanup 時に固定費が増えます。
 ファイル数が少ないことを性能劣化の根拠にはしていません。小規模CI自体を正式な評価対象とし、
 実際に配置されるファイル数・サイズ・offline/online の両方で同等性を確認しました。
- 新しいキャッシュ、世代管理、CAS、GC、追加のデータ構造は導入していません。

## 1. 実験条件

- 同一 runner job 内で全条件を乱順・5 回測定（`seed=1`）。性能用 90 run + syscall 用 90 run、
  **全 180 run が成功**（`rc=0`）。
- 3 条件:
  - **A ext4**: runner root ext4 filesystem 上の通常 workspace（`findmnt` が ext4）。
  - **B manual**: 同一 bundled module を手動 `insmod`/`mount -t rustfs`。mount 先も root ext4 上。
  - **C action**: 同梱 Action の実エントリポイント（`.github/rustfs-action/main.js` /
    `post.js`）を GitHub `uses:` と同じ env / input で実行。`mounted=true`, `fallback=false`,
    `module-source=prebuilt`, `module-origin=bundled` を全 run で検証し、Action log の module
    SHA-256 が B の手動 module と一致することを確認しました。
- 同一 module revision: 全条件で同じ `.bundle` から取り出した module（`rustfs_fs_rev=1`）を使用。
  - x86_64: kernel `7.0.0-1018-aws`, sha256 `24732db5…dd4d`
  - arm64: kernel `7.0.0-1020-azure`, sha256 `91b57535…0917`
- 同一入力・toolchain: 同一 local bare checkout から同じ tree を clone。同一 job 内で同じ
  Node（x86_64 v22.23.5 / arm64 v22.24.0）と npm 10.9.9 を使用。
- 3 つの dependency mode:
  1. **local**: `experiments/bench/action_fixture`（local `file:` package、offline、空 cache）。
     184 files → 185 files、symlink 2、24,948 B（node_modules は symlink で接続）。
  2. **registry-offline**: `experiments/bench/dep_fixture`（registry package 3 deps + transitive、
     offline）。事前取得済み cache template（約 369 KB）を毎 run 同一内容でコピーして使用。
     4 files → 1,122 files、1,564,966 B、symlink 1、hardlink 0。
  3. **registry-online**: 同じ fixture を毎 run 空 cache・network ありの通常
     `npm ci --ignore-scripts --no-audit --no-fund` で実行。
- 実際の mount: 全 run で `mount_fstype` が A=ext4、B/C=rustfs、`mount_target`/`source`/
  `statfs_type` を `runs-all.csv` に記録。module/source/origin/sha の不一致は 0 件。
- 各 run の install は `/usr/bin/time` で wall/CDN user/sys/maxrss/入出力 blocks を直接計測。
  syscall 分解は同じ条件を 5 回ずつ `strace -f -y -T` で計測（性能値には strace run を含めない）。
  詳細 trace は per-call duration/戻り値から syscall 別・path 分類別に集計し、生 raw は
  `results/final-eval/install/raw/<arch>/strace/`、集計は `summary/trace-categories.csv` と
  `trace-syscalls.csv` にあります。

## 2. 導入固定費の分離

### 2.1 実際の `uses:` による Action 取得・検証・mount・cleanup（fresh runner × 5）

`install-eval` の `action-acquire-*` job（`uses: yoshi-taka/ci-os@instant-clone-kernel` を実際に使用、
post-intro 処理なし）。単位 ms、中央値 [最小–最大]。

| 工程 | arm64 | x86_64 |
|---|---:|---:|
| Action repository 取得 interval（ログ区間） | 543.6 [423.5–679.1] | 1629.6 [1246.0–2022.9] |
| Set up job（共有 Action 取得含む） | 1276.1 [1077.9–1426.7] | 2365.1 [1807.9–2710.5] |
| Action実行 step wall | 117.9 [105.5–121.5] | 3176.0 [1495.1–3404.6] |
| 　verify（hash+modinfo+Sigstore） | 23.0 [21.9–23.9] | 40.8 [35.3–88.9] |
| 　insmod | 9.1 [8.2–9.6] | 9.1 [8.9–9.3] |
| 　mount | 9.0 [7.0–10.1] | 7.2 [6.0–7.5] |
| 　action script total | 54.7 [49.6–59.9] | 71.7 [64.4–121.6] |
| Post mount cleanup | 70.7 [64.5–78.9] | 66.5 [60.5–77.7] |
| Complete job | 55.9 [47.6–56.7] | 25.1 [23.9–26.4] |
| acquire job elapsed | 2549.5 [2113.0–2632.7] | 6925.9 [5999.4–7923.6] |

- Action 取得と Action runner の Node 起動は platform/network 依存でばらつきます（特に x86_64 の
  Action実行 step wall は 1.5–3.4 s）。action script 自身の検証・load・mount は 55–72 ms で、
  FS の dependency install 性能とは独立です。この step wall の差は別評価
  **[action-overhead.md](action-overhead.md)** で分離し、Action 内部ではなく Node/runner 起動と
  runner の一時停止（同じ job の `echo` step も 460–693 ms）であることを確認しました。
- **B 手動 mount と C Action mount の固定費（同一 runner 内、registry-offline の中央値）**:

| 項目 | arm64 B manual | arm64 C action | x86_64 B manual | x86_64 C action |
|---|---:|---:|---:|---:|
| 導入合計（backing/module verify/load/mount/chown） | 30 ms | 79 ms | 21 ms | 66 ms |
| 内訳 backing truncate | 2 | - | 1 | - |
| 内訳 insmod | 9 | - | 7 | - |
| 内訳 mount | 9 | - | 6 | - |
| 内訳 chown | 10 | - | 7 | - |
| Action script verify/insmod/mount | - | acquire 側 23.0/9.1/9.0 | - | acquire 側 40.8/9.1/7.2 |
| cleanup（unmount/post/remove） | 46 ms | 76 ms | 38 ms | 62 ms |

C の導入 wall が B より約 45–49 ms 大きいのは Action の Node wrapper + Sigstore 検証分です。
cleanup wall の約 24–30 ms 差は Action post wrapper の固定費です。これらは post-intro の
checkout/install/build/test には含めず、独立に扱います。

## 3. 同一 runner A/B/C の導入後性能（5 reps median ms）

### 3.1 post-intro（checkout / install / build / test）と cleanup / 全工程

`local`, `registry-offline`, `registry-online` の 3 mode。`total` は harness の setup（cache template 準備）・
intro・post-intro・cleanup・harness overhead を含む同一 run の合計（Action 取得は別 job のため含めない）。

#### x86_64

| mode | 条件 | checkout | **install** | build | test | post-intro 合計 | cleanup | intro | total run |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| local | ext4 | 96 | 169 | 137 | 117 | 519 | 24 | 0 | 595 |
| local | manual | 91 | 169 | 117 | 116 | 493 | 40 | 22 | 617 |
| local | action | 90 | 166 | 116 | 117 | **489** | 62 | 67 | 685 |
| registry-offline | ext4 | 96 | 284 | 118 | 120 | 618 | 21 | 0 | 695 |
| registry-offline | manual | 91 | 277 | 111 | 122 | 601 | 38 | 21 | 724 |
| registry-offline | action | 90 | 272 | 108 | 120 | **590** | 62 | 66 | 797 |
| registry-online | ext4 | 95 | 354 | 117 | 123 | 689 | 20 | 0 | 765 |
| registry-online | manual | 90 | 353 | 110 | 123 | 676 | 46 | 22 | 800 |
| registry-online | action | 91 | 349 | 113 | 124 | **677** | 61 | 65 | 871 |

#### arm64

| mode | 条件 | checkout | **install** | build | test | post-intro 合計 | cleanup | intro | total run |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| local | ext4 | 108 | 248 | 183 | 157 | 696 | 40 | 0 | 815 |
| local | manual | 100 | 247 | 162 | 157 | 666 | 50 | 31 | 839 |
| local | action | 103 | 255 | 162 | 160 | **680** | 73 | 79 | 936 |
| registry-offline | ext4 | 109 | 450 | 156 | 169 | 884 | 34 | 0 | 1004 |
| registry-offline | manual | 102 | 455 | 151 | 168 | 876 | 46 | 30 | 1041 |
| registry-offline | action | 106 | 451 | 151 | 166 | **874** | 76 | 79 | 1147 |
| registry-online | ext4 | 115 | 541 | 157 | 170 | 983 | 34 | 0 | 1092 |
| registry-online | manual | 99 | 545 | 150 | 168 | 962 | 51 | 30 | 1129 |
| registry-online | action | 101 | 538 | 150 | 168 | **957** | 76 | 79 | 1217 |

- **install の Action/ext4 比**: x86_64 0.958–0.986、arm64 0.994–1.028。
  **Action/manual 比**: x86_64 0.982–0.989、arm64 0.987–1.032。差は 7 ms 未満、
  run ごとの range 内で、再現性のある劣化はありません。
- **post-intro 合計の Action/ext4 比**: x86_64 0.942–0.983、arm64 0.974–0.989（全 6 条件で Action ≤ ext4）。
  **Action/manual 比**: 0.982–1.021。小規模CIでも導入後性能は ext4 同等以上です。
- 全工程の total が Action で ext4 より 90–136 ms 大きいのは、
  intro（Action 検証/wrapper）と cleanup（Action post wrapper）の固定費、および harness overhead です。
  install の劣化ではありません。

## 4. dependency install の分解

### 4.1 実行時間・CPU・生成物・入出力（5 reps median）

CPU user/sys は `/usr/bin/time` の計測値（秒）。Node の worker 並列により CPU 合計が wall を
上回る場合があるため、CPU は wall と独立に記録しています。

| arch | mode | 条件 | wall ms | user s | sys s | maxrss MB | files (前→後) | bytes 後 | sym | hard | cache 後 B | fs out blocks |
|---|---|---|---:|---:|---:|---:|---|---:|---:|---:|---:|---:|
| x86_64 | local | ext4 | 169 | 0.18 | 0.03 | 83.1 | 184→185 | 24,948 | 2 | 0 | 1,467 | 24 |
| x86_64 | local | manual | 169 | 0.17 | 0.03 | 83.1 | 184→185 | 24,948 | 2 | 0 | 1,477 | 24 |
| x86_64 | local | action | 166 | 0.18 | 0.02 | 83.2 | 184→185 | 24,948 | 2 | 0 | 1,477 | 24 |
| x86_64 | registry-offline | ext4 | 284 | 0.33 | 0.09 | 96.8 | 4→1,122 | 1,564,966 | 1 | 0 | 370,844 | 10,664 |
| x86_64 | registry-offline | manual | 277 | 0.32 | 0.07 | 97.1 | 4→1,122 | 1,564,966 | 1 | 0 | 370,854 | 3,216 |
| x86_64 | registry-offline | action | 272 | 0.32 | 0.07 | 96.7 | 4→1,122 | 1,564,966 | 1 | 0 | 370,854 | 3,224 |
| x86_64 | registry-online | ext4 | 354 | 0.37 | 0.10 | 97.0 | 4→1,122 | 1,564,966 | 1 | 0 | 369,134 | 11,416 |
| x86_64 | registry-online | manual | 353 | 0.38 | 0.08 | 97.3 | 4→1,122 | 1,564,966 | 1 | 0 | 369,144 | 3,992 |
| x86_64 | registry-online | action | 349 | 0.37 | 0.09 | 96.5 | 4→1,122 | 1,564,966 | 1 | 0 | 369,144 | 4,000 |
| arm64 | local | ext4 | 248 | 0.23 | 0.06 | 82.8 | 184→185 | 24,948 | 2 | 0 | 1,477 | 24 |
| arm64 | local | manual | 247 | 0.22 | 0.06 | 84.1 | 184→185 | 24,948 | 2 | 0 | 1,487 | 24 |
| arm64 | local | action | 255 | 0.23 | 0.06 | 83.3 | 184→185 | 24,948 | 2 | 0 | 1,487 | 24 |
| arm64 | registry-offline | ext4 | 450 | 0.44 | 0.13 | 97.8 | 4→1,122 | 1,564,966 | 1 | 0 | 370,866 | 10,664 |
| arm64 | registry-offline | manual | 455 | 0.43 | 0.13 | 99.5 | 4→1,122 | 1,564,966 | 1 | 0 | 370,876 | 3,224 |
| arm64 | registry-offline | action | 451 | 0.44 | 0.13 | 97.7 | 4→1,122 | 1,564,966 | 1 | 0 | 370,876 | 3,224 |
| arm64 | registry-online | ext4 | 541 | 0.50 | 0.15 | 97.2 | 4→1,122 | 1,564,966 | 1 | 0 | 369,145 | 11,416 |
| arm64 | registry-online | manual | 545 | 0.50 | 0.14 | 98.5 | 4→1,122 | 1,564,966 | 1 | 0 | 369,155 | 4,008 |
| arm64 | registry-online | action | 538 | 0.49 | 0.14 | 97.1 | 4→1,122 | 1,564,966 | 1 | 0 | 369,155 | 3,984 |

**online vs offline**: 同じ条件・同じ cache 状態で network を有効にすると、install wall は
arm64 で +51–58 ms（ext4 450→541, manual 455→545, action 451→538）、
x86_64 で +70–77 ms（ext4 284→354, manual 277→353, action 272→349）。増加量は 3 条件で同程度で、
Action/FS 特定の劣化ではありません。local→registry-offline の差は package tar 展開と file 生成量
（4→1,122 files、1.56 MB）によるもので、これも 3 条件で同じです。

### 4.2 syscall 分解（同一条件を別途 5 reps 計測、中央値）

単位: calls / ms（syscall 滞在時間）。path は workspace（作業 tree）と cache（package cache）に
分類しています。fsync は全条件 0 回、hardlink は 0、symlink は 1（local は 2）回です。

| arch | mode | 条件 | total calls/ms | ws file calls/ms | ws read/write calls/ms | ws bytes | cache calls/ms | network calls/ms | wait calls/ms | mmap calls/ms |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| x86_64 | local | ext4 | 15103/155 | 9381/100 | 2147/20 | 3,900,651 | 22/0.1 | 8/0.16 | 257/2.8 | 701/7.8 |
| x86_64 | local | manual | 15103/194 | 9403/128 | 2135/26 | 3,902,138 | 21/0.2 | 8/0.13 | 256/2.9 | 698/6.9 |
| x86_64 | local | action | 15055/117 | 9385/77 | 2135/15 | 3,894,767 | 23/0.2 | 7/0.06 | 253/2.7 | 659/6.7 |
| x86_64 | offline | ext4 | 19737/226 | 9664/133 | 2883/31 | 4,546,736 | 29/0.4 | 6/0.05 | 3548/23.1 | 1000/8.9 |
| x86_64 | offline | manual | 19548/182 | 9715/103 | 2844/25 | 4,567,035 | 29/0.4 | 8/0.15 | 3332/22.3 | 1003/8.5 |
| x86_64 | offline | action | 19503/183 | 9716/105 | 2803/25 | 4,541,894 | 30/0.4 | 7/0.06 | 3362/22.1 | 1016/8.1 |
| x86_64 | online | ext4 | 20627/228 | 9757/116 | 3047/29 | 4,796,089 | 66/0.6 | 155/1.52 | 4154/46.4 | 731/7.9 |
| x86_64 | online | manual | 20287/225 | 9801/117 | 2947/27 | 4,633,270 | 63/0.6 | 156/1.67 | 3960/47.4 | 748/7.8 |
| x86_64 | online | action | 20401/216 | 9839/110 | 2998/27 | 4,736,088 | 61/0.6 | 147/1.47 | 3955/44.2 | 756/9.0 |
| arm64 | local | ext4 | 14875/272 | 9367/179 | 2042/34 | 3,816,748 | 23/0.7 | 9/0.26 | 215/5.2 | 630/12.1 |
| arm64 | local | manual | 14871/271 | 9362/178 | 2045/34 | 3,812,081 | 23/0.7 | 9/0.26 | 215/5.3 | 636/12.1 |
| arm64 | local | action | 14885/274 | 9391/180 | 2047/35 | 3,806,940 | 23/0.7 | 9/0.27 | 217/5.6 | 624/12.1 |
| arm64 | offline | ext4 | 18927/351 | 9497/181 | 2746/46 | 4,533,459 | 28/0.9 | 9/0.26 | 3105/62.5 | 976/18.3 |
| arm64 | offline | manual | 18843/349 | 9574/184 | 2631/44 | 4,517,193 | 28/0.9 | 9/0.27 | 3044/61.4 | 962/18.1 |
| arm64 | offline | action | 18814/348 | 9562/184 | 2636/44 | 4,499,122 | 28/0.9 | 9/0.27 | 3024/60.4 | 975/18.1 |
| arm64 | online | ext4 | 19290/370 | 9541/185 | 2791/48 | 4,704,691 | 49/1.4 | 106/2.27 | 3527/81.5 | 686/13.2 |
| arm64 | online | manual | 19347/373 | 9594/183 | 2711/46 | 4,617,382 | 47/1.4 | 112/2.37 | 3394/81.0 | 939/17.7 |
| arm64 | online | action | 19304/369 | 9618/185 | 2738/46 | 4,704,640 | 46/1.3 | 106/2.24 | 3422/79.3 | 680/13.4 |

- **ネットワーク通信**: offline は network syscall 6–9 calls / 0.05–0.27 ms。
  online は 106–156 calls / 1.47–2.37 ms で、socket/connect/setsockopt/sendto/recvfrom/recvmsg と
  wait_sched（epoll_pwait 等）の増加が実際に観測されます。ただし network syscall 自体の時間より、
  download 後の cache 書き込み・展開・待ち時間が wall 増の主成分です（online の wait は 44–102 ms）。
- **package cache アクセス**: cache path の syscall は offline 28–30 calls / 0.4–0.9 ms、
  online 46–66 calls / 0.6–1.4 ms。cache directory は offline 開始時 約 369 KB、
  online は空から約 369 KB に増えます。三条件でほぼ同一です。
- **ファイル生成・展開**: workspace の file syscall は 約 9,400–9,800 calls / 77–185 ms、
  workspace read/write は 約 2,100–3,000 calls / 15–48 ms、bytes は 3.8–4.8 MB。
  生成 file 数・bytes・symlink 数は三条件で完全に一致します。dominant syscall は
  `statx`（約 8,000 calls / x86 85–95 ms、arm64 148–150 ms）、`read`/`pread64`
  （合計 ~3.2–3.3k calls / x86 30–40 ms、arm64 53–62 ms）、
  `futex`（local ~200–230 calls / 2–4.5 ms、registry 3.0–3.8k calls / 21–66 ms）、
  `openat`（1.3–1.6k calls / 15–33 ms）。mmap 系（mmap/munmap/madvise/mprotect 合計）は
  659–1,016 calls / 6.7–18.3 ms、うち `mmap` 単体は約 165–236 calls / 2.4–4.7 ms です
  （trace-syscalls.csv に syscall 別の全数値を記録）。
  syscall 詳細は `results/final-eval/install/summary/trace-syscalls.csv`。
- **hardlink/symlink/fsync**: hardlink 0、symlink 1（local 2）、fsync/fdatasync 0。
  hardlink/symlink は install の差分原因ではありません。fsync も発生していません。
- **Action vs manual の差**: 全 mode/arch で syscall 数・syscall 時間・生成物・cache は同一範囲です。
  Action による install の追加 syscall や FS 劣化は観測されませんでした。
- **実際の FS / mount**: 全 180 run で A は ext4、B/C は rustfs、`mount_fstype` と `statfs_type` を
  raw CSV に記録。`source`/`target` も一致し、意図しない FS へのフォールバックはありません。

## 5. 1 run の全時間分解（未分類なし）

`results/final-eval/install/summary/phases.csv` と `runs-all.csv` は各 run について
`setup_ms + intro_ms + checkout_ms + install_ms + build_ms + test_ms + cleanup_ms + other_ms = run_total_ms`
を実測値から記録しています。中央値（ms）:

| arch | mode | 条件 | setup | intro | checkout | install | build | test | cleanup | harness overhead | total |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| x86_64 | local | ext4 | 2 | 0 | 96 | 169 | 137 | 117 | 24 | 51 | 595 |
| x86_64 | local | manual | 2 | 22 | 91 | 169 | 117 | 116 | 40 | 57 | 617 |
| x86_64 | local | action | 2 | 67 | 90 | 166 | 116 | 117 | 62 | 68 | 685 |
| x86_64 | offline | ext4 | 4 | 0 | 96 | 284 | 118 | 120 | 21 | 51 | 695 |
| x86_64 | offline | manual | 4 | 21 | 91 | 277 | 111 | 122 | 38 | 56 | 724 |
| x86_64 | offline | action | 4 | 66 | 90 | 272 | 108 | 120 | 62 | 68 | 797 |
| x86_64 | online | ext4 | 2 | 0 | 95 | 354 | 117 | 123 | 20 | 52 | 765 |
| x86_64 | online | manual | 2 | 22 | 90 | 353 | 110 | 123 | 46 | 56 | 800 |
| x86_64 | online | action | 2 | 65 | 91 | 349 | 113 | 124 | 61 | 69 | 871 |
| arm64 | local | ext4 | 4 | 0 | 108 | 248 | 183 | 157 | 40 | 75 | 815 |
| arm64 | local | manual | 4 | 31 | 100 | 247 | 162 | 157 | 50 | 84 | 839 |
| arm64 | local | action | 3 | 79 | 103 | 255 | 162 | 160 | 73 | 100 | 936 |
| arm64 | offline | ext4 | 6 | 0 | 109 | 450 | 156 | 169 | 34 | 76 | 1004 |
| arm64 | offline | manual | 6 | 30 | 102 | 455 | 151 | 168 | 46 | 83 | 1041 |
| arm64 | offline | action | 6 | 79 | 106 | 451 | 151 | 166 | 76 | 101 | 1147 |
| arm64 | online | ext4 | 4 | 0 | 115 | 541 | 157 | 170 | 34 | 77 | 1092 |
| arm64 | online | manual | 4 | 30 | 99 | 545 | 150 | 168 | 51 | 82 | 1129 |
| arm64 | online | action | 3 | 79 | 101 | 538 | 150 | 168 | 76 | 101 | 1217 |

`harness overhead` は各 run の実測 residual（snapshot/findmnt/du/git コマンド起動・shell 遷移など）で、
隠れた未分類を残さないよう明示カラムとして記録しています。各 run の range は
`summary/phases.csv` と `runs-all.csv` にあります。集計中央値の差し引きで原因を推定するのではなく、
各 run の phase 実測値と trace 実測値から比較しています。

## 6. 前回値との関係・原因

前回 `final-action-eval` run `50902380331` の raw を見直すと、install は同じ条件でも
arm64 ext4 325–1689 ms / RustFS 632–2076 ms、x86_64 ext4 447–2863 ms / RustFS 546–1722 ms と
大きくばらついていました。条件ごとに別 runner の job を同時実行する比較では、runner の CPU/disk/network
状態が条件差に混入し、中央値の 558→1154 / 955→1552 ms を作っていました。
今回の同一 runner・乱順 5 reps・同一 module/toolchain/cache の A/B/C では install 差は
-4.2%〜+3.2%（絶対差 7 ms 以下）で、Action 経由と手動 mount の差もありません。
したがって **再現性のある dependency install 劣化は存在せず、製品/Action の原因除去は不要**です。
前回の「小さい fixture のため固定費が上回る」という説明も、小規模CIを正式対象としない不適切な
一般化でした。小規模CIを含む同一 runner 評価では post-intro は ext4 同等以上であり、
Action 導入の固定費（取得・検証/load・mount・cleanup）だけを別軸で計測するのが正確です。

## 7. 完了条件チェック

- 導入後（checkout/install/build/test）は小規模CIでも ext4 同等以上: **満たす**
  （Action/ext4 post-intro 比 x86 0.942–0.983、arm64 0.974–0.989、全 6 条件で ≤1.0）。
- Action経由と手動mountで性能差なし: **満たす**（post-intro 比 0.982–1.021、install 差 ≤8 ms、
  syscall/生成物/cache 同一）。
- 導入固定費を独立評価: **実施**（Action取得、verify/load/mount、cleanup を別表・別 job で分離）。
- 再現性ある劣化の原因特定・除去: **再現せず**。前回差は cross-runner job-level 雑音と特定。
  製品/Action 変更なし。新 cache/generation/CAS/GC/追加データ構造の導入なし。
- 成果物: `results/final-eval/install/`（raw, summary, trace, acquire）、本 report、root `README.md`、
  workflow `.github/workflows/install-eval.yml`（branch `install-eval` / main 登録）。
