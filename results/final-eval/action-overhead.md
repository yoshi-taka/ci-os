# GitHub Actions step 起動固定費・Node 起動・tmpdskfs Action 分解（2026-12-22）

対象は最新最小構成（product code `3383750` / product commit `10fa425`）です。
**FS 本体・Action 本体・モジュールは変更していません。** 評価ハーネス、workflow、生ログ、集計のみ追加しました。

実行 run:

- 同一 runner マトリクス: `action-overhead-eval` run **`50914473144`**（50 job、全成功）
- 分離測定: `action-overhead-isolation-eval` run **`50914881115`**（30 job、全成功）
- 前回値の再解析: `install-eval` run `50910905573` の `action-acquire-*` 10 job の raw log

生ログは `results/final-eval/action-overhead/raw/`、集計 CSV は
`results/final-eval/action-overhead/summary/` に固定しています。

## 先に結論

- **前回の x86_64「Action実行 step wall 1.5–3.4 s / 中央値 3.18 s」は tmpdskfs の処理時間ではありません。**
  Action 自身の内部時間（`total_ms`、Node 起動後）は中央値 **71.8 ms [64.5–121.6]** で、差のほぼ全量は
  最初の Action 出力が出る**前**の runner / Node プロセス起動と、同じ x86 job 内の単純な shell step
  まで遅くしていたホスト側の一時的な停止（runner contention）でした。
  前回 x86 の `action-acquire` では、Action とは無関係な `record action outputs`（`echo` のみ）が
  中央値 **562.8 ms [459.9–693.3]**、`actions/upload-artifact` が **1113.4 ms [1052.2–1530.3]** に
  なっており、arm64 の同 step は **6.0 ms** / **909.4 ms** でした。
- **同一 runner 上の比較でも、2–3 秒の停止は tmpdskfs に限らず発生しました。**
  matrix run（x86 25 job / arm64 25 job）では x86 `normal-shell` 最大 647 ms、`node-inline` 最大 3.50 s、空 JS Action 最大 2.77 s、
  `actions/checkout` 最大 5.50 s、tmpdskfs Action 最大 2.97 s が同じように観測されています。
  これは GitHub Actions runner / Node プロセスの起動固定費と runner の一時停止・混雑によるもので、
  製品側で除去できる再現性のある処理ではありません。
- **tmpdskfs 固有の処理は内部 36–83 ms（中央値 51–75 ms）に分解でき、すべて必要な処理でした。**
  内訳は verify（bundle 展開・sha256・modinfo・Sigstore attestation 検証）約 16–36 ms、
  `insmod` 約 6–10 ms、`mount` 約 6–9 ms です。余分なキャッシュ・再読込・追加データ構造はありません。
  したがって Action/FS コードの除去・修正は行わず、以下の固定費を **GitHub Actions の制約**として記録します。
- **Action 取得・起動の固定費（中央値、5 reps）**:
  - Action repository 取得: x86_64 **766.3 ms [427.7–1733.1]**、arm64 **677.7 ms [484.9–817.9]**
    （RustFS Action 単独。空 JS Action 単独は 826.6 / 757.7 ms で同程度）
  - runner の Set up job（Action 参照なし、`runner-only`）: ログ内 42.6 / 55.4 ms、
    最初の step 開始まで 136.8 / 164.3 ms
  - 最初の Node プロセス起動（cold）: 空 JS Action で x86 `group→first` 172.2 ms、arm64 31.9 ms。
    2 回目以降（warm）の空 JS Action は x86 / arm64 とも `group→first` 約 20–22 ms
  - RustFS Action 1 回目（cold、`rustfs-only`）: step wall x86 **286.7 ms [254.1–2968.5]**、
    arm64 **108.0 ms [79.9–121.7]**。warm（checkout 後）は x86 **100.0 ms** / arm64 **95.4 ms**
  - Action の post cleanup: rustfs-only で x86 **68.3 ms** / arm64 **72.1 ms**

## 測定方法（定義）

GitHub Actions の raw job log（runner が各行に付ける UTC タイムスタンプ）を解析しました。

- **step wall**: 対象 step の `##[group]Run ...` 行の時刻から、次 step の最初のログ行時刻まで。
  前回 install-eval の「Action実行 step wall」と同じ定義です。
- **group→first**: step の `##[group]Run ...` 行から Action の最初の出力行まで。
  Node プロセス起動、Action ラッパー、script の先頭処理を含みます。
- **internal (`total_ms`)**: Action 自身が `process.hrtime.bigint()` で計測する時間。
  Node 起動と `require(...)` の後、`startedNs` から最終ログまでです。
- **verify / insmod / mount**: Action がログに出す `verify_ms` / `insmod_ms` / `mount_ms`。
  `verify_ms` は bundle 読込・展開・一時 module 書き出し・sha256・modinfo・Sigstore 検証を含みます。
- **Action 取得**: Set up job の `Download action repository '...'` 行から次の download 行
  （最後なら `Complete job name`）までの区間。
- **runner 起動固定費**: `Set up job` の `Prepare workflow directory` / `Prepare all required actions` /
  `Getting action download info` / 各 download / `Complete job name` の各区間。

### 注意: 全 `uses:` は条件未実行でも Set up job で取得される

matrix workflow では `if:` で実行しない variant でも、job 定義に書かれた `uses:` Action は
すべて job の Set up job で事前 download されます（`runner-only` を除く matrix 全 job で
`actions/checkout@v4`、`yoshi-taka/ci-os@action-overhead`、`yoshi-taka/ci-os@instant-clone-kernel` の
3 本を取得）。このため純粋な runner 固定費は `uses:` を一切持たない別 job `runner-only` で計測し、
Action 取得単独の時間は `rustfs-only` / `empty-js-only` job で計測しました。

## 1. 同一 runner 上の step 比較（matrix run `50914473144`）

1 job 内で「checkout → 通常 shell → `node -e` → 空 JS Action (node24) → 空 composite Action → ... →
tmpdskfs Action」を同じ runner で実行しました。5 variants × 2 arch × 5 reps = 50 job。
単位はすべて ms、中央値 [最小–最大]。

### 1.1 checkout 後（warm、`remote-warm`）— 通常 CI の並び

| step | x86_64 | arm64 |
|---|---:|---:|
| 通常 shell (`echo`) | 17.4 [7.2–601.9] | 14.2 [7.4–17.7] |
| 空 JS Action (node24) | 30.9 [22.3–41.5] | 32.2 [21.9–39.7] |
| 　内訳 group→first | 19.8 [18.6–27.4] | 21.8 [16.8–24.4] |
| 　内訳 internal | 2.7 [2.4–3.3] | 3.4 [2.2–3.5] |
| 空 composite Action | 19.3 [10.4–29.6] | 18.0 [12.2–26.6] |
| 　内訳 internal（shell echo） | 1.1 [0.8–1.4] | 1.1 [0.7–1.3] |
| tmpdskfs Action (remote) | 100.0 [82.4–340.6] | 95.4 [67.0–106.8] |
| 　内訳 group→first | 50.0 [38.7–262.8] | 43.3 [33.5–47.3] |
| 　内訳 internal total | 57.5 [51.9–291.5] | 51.9 [37.7–58.3] |
| `actions/checkout@v4` | 1147.2 [801.1–3700.5] | 791.4 [511.0–906.5] |

- 空 JS Action と空 composite Action は 19–32 ms で、通常 shell（14–17 ms）に Node/composite の
  起動費が数 ms〜十数 ms 加わった程度です。
- tmpdskfs Action は warm で 95–100 ms。内訳は group→first 43–50 ms、internal 52–58 ms、
  残りが最後の出力から次 step への runner 遷移です。**internal の約半分は verify、残りが insmod/mount** で、
  Action 固有の処理は合計約 50–75 ms に収まっています。
- `local-warm`（`uses: ./` で同じ Action を実行）は RustFS step wall x86 **99.6 ms** /
  arm64 **104.6 ms** で remote-warm と差がなく、Action 取得の有無以外に差分はありません。

### 1.2 cold / 最初の Action

| variant / step | x86_64 | arm64 |
|---|---:|---:|
| `remote-cold` tmpdskfs を最初の step に実行 | 283.3 [217.8–2290.5] | 81.6 [75.2–122.2] |
| 　group→first | 197.5 [156.1–2220.7] | 37.9 [37.0–55.2] |
| 　internal total | 75.7 [55.5–81.4] | 36.1 [35.8–52.7] |
| `remote-empty-first` 空 JS Action を最初の step に実行 | 211.2 [159.5–2772.2] | 64.6 [39.6–68.1] |
| 　group→first | 179.6 [136.6–2751.6] | 30.4 [21.8–31.7] |
| 　internal | 12.3 [8.0–247.0] | 3.4 [2.3–3.4] |

- x86 の cold は「Node プロセス起動 + Action 初期化」だけで中央値 **172–180 ms**（空 JS / tmpdskfs）。
  tmpdskfs はそこに内部処理 75 ms が乗るだけです。
- 同じ x86 runner でも、1 job 内の 2 回目以降の Node 起動（`node-inline-2`）は group→first
  **29.8 ms [22.3–41.7]**（uptime 15 ms）、空 JS Action 2 回目は **21.4 ms** まで下がります。
  cold の約 150 ms は runner 上の Node24 プロセス起動・ページキャッシュ・ランナーラッパー起動の固定費です。
- arm64 は cold でも空 JS が group→first 30 ms、tmpdskfs が 38 ms と速く、cold の差は x86 より小さいです。
- 両 arch とも 2–3 秒級の外れ値が特定の step に偏らず出ます（x86 `remote-cold` 1/5、
  `remote-empty-first` 2/5、`node-inline-1` の複数 job など）。これは後述の runner 一時停止です。

## 2. 分離測定（isolation run `50914881115`）

matrix では前述のとおり条件未実行の `uses:` も Set up job で取得されるため、
Action 参照を一切持たない job と単一 Action のみの job を分けて計測しました。5 reps 中央値 [最小–最大]。

| 項目 | x86_64 | arm64 |
|---|---:|---:|
| **runner-only（Action 参照なし）** | | |
| Set up job（prepare workflow） | 5.6 | 5.7 |
| Set up job（prepare actions） | 27.4 [22.5–48.4] | 37.2 [21.9–42.7] |
| Set up job 合計（complete name） | 42.6 [34.1–74.6] | 55.4 [33.2–63.8] |
| 最初の step まで | 136.8 [104.6–191.7] | 164.3 [93.3–184.0] |
| 通常 shell step wall | 18.7 [10.2–647.8] | 19.1 [8.2–104.9] |
| 最初の `node -e`（Node v22） | 212.9 [163.8–831.7] | 131.3 [91.3–1793.3] |
| 　group→first / uptime / internal | 199.0 / 129 / 10.1 | 122.0 / 69 / 8.0 |
| job ログ内 span | 566.2 [446.9–1610.5] | 397.7 [246.4–2113.5] |
| **empty-js-only（空 JS Action のみ）** | | |
| Action 取得 (Download repository) | 826.6 [805.1–1659.1] | 757.7 [713.0–1282.9] |
| Set up job 合計 | 1212.5 [1130.9–2133.9] | 1174.9 [955.0–1766.8] |
| 空 JS step wall | 191.2 [178.7–1284.8] | 50.6 [46.9–52.3] |
| 　group→first / uptime / internal | 172.2 / 114 / 10.9 | 31.9 / 15 / 3.4 |
| **rustfs-only（RustFS Action のみ）** | | |
| Action 取得 (Download repository) | 766.3 [427.7–1733.1] | 677.7 [484.9–817.9] |
| Set up job 合計 | 1266.6 [729.4–2099.7] | 1143.6 [762.4–1155.8] |
| tmpdskfs step wall | 286.7 [254.1–2968.5] | 108.0 [79.9–121.7] |
| 　group→first | 217.7 [199.8–2901.8] | 54.8 [41.2–58.5] |
| 　internal total | 74.9 [60.6–83.2] | 51.5 [40.2–58.7] |
| 　first output → last output | 38.0–48.7 | 25.1–38.1 |
| post cleanup | 68.3 [59.3–72.2] | 72.1 [58.6–80.7] |
| job ログ内 span | 1757.2 [1162.9–5811.2] | 1363.2 [1079.9–1498.2] |

- **Action 取得時間**: RustFS Action と空 JS Action は同じ程度（x86 766 vs 827 ms、arm64 678 vs 758 ms）。
  リポジトリ取得は runner/network 依存で、0.4–1.7 s 程度ばらつきます。tmpdskfs 固有の追加取得はありません。
- **Node 起動**: 最初の空 JS Action が既に x86 で group→first 172 ms・uptime 114 ms を使っており、
  tmpdskfs の group→first 218 ms との差は約 46 ms（require した組み込み module と script 先頭処理）です。
  arm64 では空 JS 32 ms / tmpdskfs 55 ms で差は約 23 ms。
  残りの tmpdskfs 内部処理は 40–83 ms（verify/insmod/mount）です。
- **runner 起動固定費**: Action 参照なしなら Set up job 本体は 43–55 ms（ログ内）です。
  Action を 1 本参照すると Set up job は取得を含めて 1.14–1.27 s になり、差の大部分は
  Action repository download です。最初の step までの残り約 90–110 ms は runner の step 準備です。
- **post cleanup**: RustFS Action の post は 68–72 ms です（unmount/削除等の後処理を含む）。
  空 JS Action には post がありません。
- **job ログ内 span** は Set up 開始から Complete job 末尾までです。runner 割当・queue 等のログ外時間は
  含みません（`raw/*/jobs.json` に API の startedAt/completedAt を保存）。

## 3. tmpdskfs Action の内部処理（必要な処理のみ）

Action の `total_ms` は Node 起動・`require` の後から計測されます。

| 条件 | total | verify | 　hash | 　modinfo | 　sigstore | insmod | mount |
|---|---:|---:|---:|---:|---:|---:|---:|
| x86_64 warm remote (5) | 57.5 | 26.5 | 4.3 | 2.3 | 6.5 | 9.8 | 8.0 |
| arm64 warm remote (5) | 51.9 | 22.0 | 3.9 | 2.4 | 5.1 | 8.8 | 8.7 |
| x86_64 cold rustfs-only (5) | 74.9 | 36.0 | 4.5 | 2.2 | 11.4 | 9.5 | 7.5 |
| arm64 cold rustfs-only (5) | 51.5 | 22.2 | 3.9 | 2.5 | 5.2 | 8.7 | 7.3 |

- `verify_ms` は hash + modinfo + sigstore の単純和より大きく、bundle の読込・gunzip・base64 decode・
  module/attestation 一時書き出し・sha256・modinfo・Sigstore 証明書/Rekor 検証を含みます。
  モジュールの trust anchor（hash pin、modinfo 互換性、SLSA/Sigstore attestation）を確認するために
  必要な処理で、インストール済みキャッシュや重複走査はありません。
- `insmod` / `mount` はカーネルモジュールロードと RustFS mount そのものです。
- Action 本体は plain Node で action toolkit 依存もありません（`child_process`, `crypto`, `fs`, `os`, `path`, `zlib` の
  組み込み module のみ）。追加の Node 依存解決やネットワークアクセスは bundled module パスではありません。
- **結論: tmpdskfs 固有の余分な処理は見つかりませんでした。** 内部 51–75 ms は必要な検証・ロード・mount で、
  1.5–3.4 秒の差は Node/runner 起動固定費と runner 停止です。FS 本体・Action 本体は変更しません。

## 4. 前回 x86 の step wall 1.5–3.4 s の再解析（run `50910905573`）

前回の `action-acquire-*` raw log を同じ定義で分解しました。5 reps 中央値 [最小–最大]、単位 ms。

| 項目 | x86_64 | arm64 |
|---|---:|---:|
| Set up job | 2304.0 [1745.1–2647.2] | 1159.9 [980.0–1316.3] |
| Action 取得（ci-os repository） | 1629.6 [1246.0–2022.9] | 543.6 [423.5–679.1] |
| Action実行 step wall | **3176.0 [1495.1–3404.6]** | 117.9 [105.5–121.5] |
| 　group→first（Node 起動 + 前処理） | **3116.8 [1434.0–3341.2]** | 56.8 [54.9–61.4] |
| 　Action 自身の internal total | **71.8 [64.5–121.6]** | 54.8 [49.7–60.0] |
| 同じ job の `record action outputs`（echo と `uname -r` 等） | 562.8 [459.9–693.3] | 6.0 [5.3–6.1] |
| 同じ job の `upload-artifact` step 全体 | 1113.4 [1052.2–1530.3] | 909.4 [756.2–1015.6] |

- x86 の内訳は `group→first 3117 ms + internal 72 ms + 残余` で、差は Action 開始前の
  Node プロセス起動・runner step 実行待ちにほぼ全量があります。同じ job の `echo` だけの step も
  0.46–0.69 秒、`upload-artifact` も 1.05–1.53 秒かかっており、x86 runner 全体が一時的に遅い状態でした。
- arm64 は同じ run でも通常時（group→first 57 ms、internal 55 ms）で、ファイルシステム/Action の
  アーキテクチャ差ではなく runner の状態差です。
- 新しい matrix run では同じ 2–3 秒級の停止が空 JS Action・通常 shell・`node -e`・checkout・tmpdskfs の
  すべてに散発しており、特定的な原因は runner 側の一時停止/混雑です。再現性のある tmpdskfs 固有の
  劣化ではないと判定します。

## 5. 記録する制約（GitHub Actions 固定費）

以下は製品/FS/Action のコードでは除去できない、GitHub-hosted runner のプラットフォーム固定費です。

1. **Action repository 取得**: 約 0.4–1.7 秒（中央値 0.68–0.83 秒）。bundled module を含む Action
   アーカイブの network download/展開で、runner やネットワーク状態で変動します。
2. **runner / job 起動**: Set up job は Action なしで 43–55 ms（ログ内）、最初の step 開始まで
   137–164 ms。Action 参照があると download を含めて 1.1–2.3 秒。job queue/runner allocation は
   ログ外で別途かかります。
3. **Node / 各 step の起動**: 通常 shell 10–25 ms、空 composite 15–25 ms、空 JS Action warm 20–50 ms。
   最初の Node24 Action は cold で x86 約 170–200 ms、arm64 約 30 ms。warm は 20–50 ms。
   さらに x86/arm64 とも runner 一時停止による 0.6–3.5 秒の確率的な外れ値が出ます。
4. **`actions/checkout@v4`**: 0.5–1.5 秒（ネットワーク・git fetch 依存）。本評価の固定費表では別枠。
5. **tmpdskfs Action の内部処理**: verify/insmod/mount 合計 36–83 ms（Node 起動後）。
   これは tmpdskfs 固有の必要処理で、固定費として分離して記録します。

## 再現

- workflow: `.github/workflows/action-overhead-eval.yml`、`.github/workflows/action-overhead-isolation.yml`
- 空 Action: `experiments/bench/empty_js_action/`、`experiments/bench/empty_composite_action/`
- 集計: `python3 experiments/bench/action_overhead_summary.py`
  （raw log と jobs.json から `results/final-eval/action-overhead/summary/` の CSV を生成）
- 実行: `gh workflow run action-overhead-eval.yml --ref action-overhead` /
  `gh workflow run action-overhead-isolation.yml --ref action-overhead`
  （workflow 登録のため main に同じ workflow ファイルを配置。`uses:` は
  `yoshi-taka/ci-os@instant-clone-kernel` と空 JS 用 `yoshi-taka/ci-os/experiments/bench/empty_js_action@action-overhead`）
