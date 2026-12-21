# Lazy restore: access reality, feasibility, and the CAS decision

日付: 2026-12-20
関連: `research/instant-states.md`（Instant Restore/Clone 本体）

## 1. 実測（Phase 1）

方法: `experiments/bench/cache_access.sh` で実際のパッケージキャッシュを作り、
そのキャッシュを使う build を `strace -f -y` で追跡した。
`experiments/bench/cache_access.py` が fd→path を復元し、read/pread の戻り値から
ファイル別のユニークアクセス範囲を求める。CI は GitHub `ubuntu-24.04`。

| cache | 全体 | files | access files | access bytes | 未使用 byte | 別 job との重複 |
|---|---|---|---|---|---|---|
| Cargo（ripgrep build） | 66.9 MB | 3139 | 496 (15.8%) | 14.5 MB (21.7%) | 78.3% | build vs test: path 79.4% |
| pnpm store（2 project） | 26.1 MB | 1745 | 5 / 3 | 0.42 / 0.27 MB (1.6%) | 98.4 / 99.0% | 内容 99.97% |
| Go module cache（2 module） | 4.0 / 5.7 MB | 499 / 620 | 148 / 133 | 1.53 / 1.50 MB (26–38%) | 62 / 74% | path 13.8% |

初回アクセスの時間分布（trace を 10 分割した各区間で、初めて読まれた
ファイル数とバイト数）:

- Cargo: 9.1 s の build 全体に分散。最初の 10% で 157 files / 4.8 MB。
- pnpm: 241 ms のうち 155–241 ms に 5 files / 0.44 MB が集中。残りは未読。
- Go: 16.7 s の最初の 10% に 139 files / 1.5 MB。残りはほぼ終盤。

読み込みの重複（read_bytes / accessed_bytes）は Cargo 1.00、Go 1.02、
pnpm は index.db の再読で約 7 倍。ユニーク範囲で見れば 1 回の restore で
必要なのはキャッシュの 2–38% だけである。

## 2. Lazy restore の実現可能性（Phase 2）

### 既存の部品

- GitHub cache service は `$ACTIONS_CACHE_URL` と
  `$ACTIONS_RUNTIME_TOKEN` で参照し、復元 URL（Azure Blob の SAS 付き
  `signed_download_url`）を返す。`fast-cache-action` の実装
  (`src/cache/v2.ts`, `src/cache/ranges.ts`) がすでに Azure Blob に対する
  HTTP Range の並列取得と、独立 zstd frame の framed archive を扱う。
- Azure Blob は `Range` ヘッダに 206 Partial Content を返す。GitHub の
  cache entry は不変で、同じ SAS URL から何度でも範囲取得できる。
- 本 FS の checkpoint は namespace と extent map だけを持ち、payload は
  backing file にある。extent map が「どのファイルが backing のどこか」を
  すでに索引にしている。

### 方式の候補

1. **FUSE backing（userspace のみ）**: tmpdskfs の mount source を、1 つの
   backing file を提供する FUSE daemon にする。daemon が HTTP Range、
   chunk index、prefetch、ローカル chunk cache、整合性検査を持つ。
   カーネル FS は無変更。欠点は 4 KiB read ごとの FUSE 往復。
2. **カーネル demand インターフェース**: FS の read が未取得 range で
   wait queue に入り、misc device 経由で userspace fetcher に要求を出す。
   fetcher が HTTP Range で取得して backing に書き、完了を通知する。
   FUSE 往復はないが、blocking、timeout、error、同時取得の設計が必要。

第一段は (1) で機構を実証し、遅延が問題なら (2) へ移すのが妥当。

### 正しさの要件

- 未取得範囲をゼロや短い read として返さない。取得失敗は `-EIO` を
  read まで伝播させる（timeout も同じ）。
- chunk は SHA-256 を検証してから公開する。manifest にない chunk は error。
- chunk ごとに missing/fetching/ready/failed の状態機械を持ち、同一 chunk の
  取得は 1 回にまとめる。待ち手は condvar で待ち、failed は全員に error。
- ローカル再利用は内容アドレスの chunk file。load 時にも hash を検証する。
- prefetch は有界（例: 前後 1–4 chunk）とし、外れた分は破棄できる。

### 索引

checkpoint の extent map（file offset → backing offset）から、1 MiB などの
chunk がどの file に必要かを逆引きできる。chunk の並びは backing のオフセット
順に保ち、アクセス局所性（Go のように起動直後に集中、Cargo のように分散）に
合わせて prefetch 幅を変える。

## 3. CAS の必要性（Phase 3）

- Lazy restore だけで「読まれないデータを転送しない」効果は得られる
  （pnpm 98%、Cargo 78%、Go 62–74% の byte が未使用）。
- CAS が追加で効くのは別 job 間の重複。実測では Cargo 79%、pnpm 99.97%、
  Go 14%。ただし lazy restore 後のアクセス集合はすでに小さいので、
  CAS の上積みはその集合の重複分に限られる。
- 分散 CAS と GC はこの測定では正当化されない。**lazy restore のみ**を
  まず採用候補とし、CAS は cross-job の再利用が支配的だと再測定できた場合に
  再検討する。「両方」は今は採らない。

## 4. FUSE backing の試作結果（2026-12-20）

`experiments/rust-fs/crates/lazyfs` は 1 ファイルの read-only backing を FUSE で
提供する。1 MiB chunk、SHA-256 manifest、ローカル chunk cache、HTTP Range は
curl で取得する（HTTPS の Azure Blob も同じ経路）。欠けた chunk は取得・検証が
終わるまで read を返さず、失敗は EIO になる。

10k files、payload 41.1 MiB、先頭 10% のファイルを読む workload:

| mode | 転送 | request | fetch 合計 | workload | 検証 |
|---|---|---|---|---|---|
| full | payload は既にローカル | - | - | 24 ms | 1000 files 一致 |
| lazy | 14.0 MiB（34%） | 14 | 79 ms | 139 ms | 1000 files 一致 |

転送は 66% 減った。lazy は FUSE の 1 request ずつ処理と curl 起動のため
workload は遅い（139 ms vs 24 ms）が、ネットワークが遠い実 cache では
転送削減が効く。prefetch 0、単一 FUSE thread の結果。

### 実 Azure Blob（2026-12-20）

`.github/actions/lazy-blob` が cache service に framed payload を直接登録し、
`ACTIONS_RESULTS_URL` の Twirp API から `signed_download_url` を得る。
実 Azure Blob に対し、8 並列の 4 KiB Range がすべて 206 を返し、SAS の
有効期限は解決から 10 分だった。lazyfs は ureq の持続接続で取得する
（最初の chunk 426 ms、以降は約 90–130 ms で接続再利用が見える）。

10k files、payload 43.1 MB、先頭 10% を読む workload の chunk size 比較:

| chunk | 取得 chunk | 転送量 | 転送率 | fetch 合計 | lazy wall | full wall |
|---|---|---|---|---|---|---|
| 64 KiB | 93 | 6.09 MB | 14% | 4855 ms | 4936 ms | 14 ms |
| 256 KiB | 32 | 8.39 MB | 19% | 4429 ms | 4468 ms | 12 ms |
| 1 MiB | 14 | 14.68 MB | 34% | 1611 ms | 1653 ms | 24 ms |
| 4 MiB | 8 | 33.55 MB | 78% | 1297 ms | 1330 ms | 12 ms |
| 16 MiB | 3 | 43.14 MB | 100% | 2235 ms | 2277 ms | 24 ms |
| 1 MiB + prefetch 2 | 25 | 25.31 MB | 59% | 4189 ms | 4227 ms | 12 ms |

小 chunk は転送を最小化し、大 chunk は request 数を減らして時間を短縮する。
この workload では 1 MiB が転送と時間のバランス点で、4 MiB が最速だが
転送削減はほぼない。逐次 prefetch は転送を増やして時間も悪化させた
（並列 prefetch にするなら別の実装が要る）。

full wall は payload がすでにローカルにある場合。ネットワーク越しの
全量 restore は 121 MB を 65 MB/s で約 2 s なので、lazy 1 MiB の 1.65 s と
同程度であり、この小さい tree では CI 時間の優位はまだ示せていない。

## 5. 残っている測定

- FUSE backing の試作で、転送量・request 数・初回アクセス遅延・CI 時間・
  メモリを full restore と比較する。
- 全量アクセス時に既存方式へ退行がないこと。
- 実際の GitHub Actions cache（Azure Blob）の SAS URL を使った範囲取得。

## 6. 並行取得・Range 結合・実 Cargo キャッシュ（2026-12-20）

lazyfs を worker pool に変更した。chunk 状態は Missing/Fetching/Ready/Failed で、
read は状態を確認して condvar で待つ。worker はネットワーク取得中に global
mutex を持たない。同一 chunk の要求は状態機械で集約され、異なる chunk は
独立した worker が並行処理する。in-flight は
`min(LAZY_CONCURRENCY, LAZY_MEM_MIB / ((1 + merge) * chunk))` に制限し、
取得済みデータはディスクの chunk cache に置く。

10k files、1 MiB chunk、10% seq の単発 sweep（runner 間の分散が大きい）:

| concurrency | chunks | transferred | fetch ms |
|---|---|---|---|
| 1 | 14 | 14.68 MB | 1960 |
| 2 | 13 | 13.63 MB | 305 |
| 8 | 14 | 14.68 MB | 1274 |
| 16 | 13 | 13.63 MB | 2775 |
| 4 + merge 2 | 13 | 13.63 MB | 520 |
| 4 + merge 4 | 14 | 14.68 MB | 677 |

1 run ずつで Azure の往復遅延の分散が支配的。並行度の優劣はこのデータでは
決められない。merge は転送をほぼ増やさず request 数を約半分にできるが、
同じく複数回の測定が必要。

### 実 Cargo キャッシュ

ripgrep の依存を `CARGO_HOME=/tmp/lr-cargo`（66.9 MB、3139 files）に取得し、
その tree を tmpdskfs checkpoint にして、`cargo build --offline` を
`CARGO_HOME=<clone>` で実行した。target は毎回消す。

| mode | build wall | 転送量 | chunk 数 | fetch 合計 | rg の SHA-256 |
|---|---|---|---|---|---|
| full restore | 11387 ms | payload はローカル | - | - | 107fc044… |
| lazy restore | 11915 ms | 6.38 MB | 31 | 1122 ms | 107fc044…（一致） |

67 MB の payload のうち 6.4 MB（9.5%）だけを Azure Blob から取得し、
生成物は full restore と同一だった。build 時間の差は +4.6% で、これは
コンパイル時間に比べて lazy の取得が小さいためである。転送量では 10×
以上の差だが、CI 全体の時間ではまだ「勝ち」とは言えない。

### 未完了

- pnpm / Go の実キャッシュを lazy 経由で動かすこと。
- SAS 10 分期限の再解決（現状は期限切れで EIO、full restore へは手動切替）。
- アクセス順に基づく chunk 配置の再評価。

### prefetch の効果（Cargo 実キャッシュ、target 削除後）

| config | full build ms | lazy build ms | transferred | chunks | fetch ms |
|---|---|---|---|---|---|
| c=4, prefetch 0 | 11387 | 11915 | 6.38 MB | 31 | 1122 |
| c=4, prefetch 4 | 11570 | 11999 | 12.69 MB | 46 | 1407 |
| c=8, prefetch 8 | 9673 | 10894 | 17.55 MB | 54 | 9098 |

有界 prefetch は転送量を 2–3 倍に増やし、wall time は改善しなかった。
demand fetch + 並行 worker（prefetch 0）が現状の最良点である。
