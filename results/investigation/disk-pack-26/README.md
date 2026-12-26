# 小ファイルのディスク配置

## 計測方法

対象は通常マウントの `2df9c12`（base）と、同梱モジュール（bundled）、
各候補、ext4、tmpfs。`disposable`、`fsync_noop` は使わない。各試験で
GitHub-hosted Ubuntu 24.04 の x86_64 と arm64 各2台、各5反復。
毎回、条件とツリーの組み合わせをシャッフルした。各割合は同じ runner・
反復内の base に対する比の中央値。各 arch 10組だが、独立した runner は2台。

- npm：ESLint・webpack・React・Express の node_modules。通常ファイル計
  32,883,288 bytes。インストール済みのツリーを tar 化して利用。
- mixed：91〜16,499 bytes の8サイズを混ぜた1万ファイル、計53,990,000 bytes。
- tiny：53〜975 bytes の5サイズを混ぜた1万ファイル、計4,046,000 bytes。

入力 tar を読み込んでから `tar xf`、マウントの `sync -f`、tmpdskfs はさらに
backing の `fsync` までを計時した。マウント・アンマウントと検証は時間外。
ブロックデバイスの `/sys/dev/block/<major:minor>/stat` の書き込み済み
セクター差 × 512 を計測。ホストでは同じデバイスの他の書き込みを含む。
loop では専用 ext4 のデバイスへの要求量。SSD 内部の物理書き込み量は不明。
割り当て量は backing の `st_blocks × 512`、ext4 と tmpfs はツリーの `du`。
tmpfs はメモリ上の対照。全件で tar と展開内容を比較。tmpdskfs では比較前に
対象ファイルと backing に DONTNEED を要求した。完全なキャッシュ排除は保証しない。
CI 全体の経過時間、ピーク RAM、PMU は測っていない。

## 初回

[51952948566](https://github.com/yoshi-taka/tmpdskfs/actions/runs/51952948566)
（`30ff52c`、360回）。tail は境界に揃えるときに飛ばした隙間を1か所だけ
マウントごとに覚え、次の小ファイルが収まるなら使う。npm の割り当ては
約3.1%、mixed は約2%減った。pack は 8 bytes 単位に丸めてから、64 KiB
未満で 4 KiB の倍数でない extent を詰める。状態、ロック、コピー、extent、
アロケータの追加なし。下表は x86_64 / arm64。

| ツリー | pack のデバイス書き込み量の変化 | 同期完了までの時間の変化 |
|---|---:|---:|
| npm | −7.52 / −7.50% | −1.47 / −0.98% |
| mixed | −20.39 / −20.42% | −3.43 / −10.79% |
| tiny | 0 / 0% | +0.18 / −1.15% |

## 専用 loop デバイス

[51953329086](https://github.com/yoshi-taka/tmpdskfs/actions/runs/51953329086)
（`445ca55`、480回）。1 GiB の専用 loop 上に ext4 を作成。入力・ログは外部。
次の表は pack 単体の比較。

| ツリー | base → pack の書き込み量 MiB（x86_64 / arm64） | 同期完了までの時間の変化 |
|---|---|---:|
| npm | 34.28 → 31.71 / 34.30 → 31.72 | −0.21 / −4.86% |
| mixed | 64.88 → 51.56 / 64.79 → 51.56 | −2.13 / −11.27% |
| tiny | 3.91 → 3.91 / 3.91 → 3.91 | +1.73 / +1.13% |

4 KiB 以下の初回書き込みを直接 backing に置く first4k と、その pack 併用
（combined）も比較。併用で tiny は 13.49 / 16.47% 短縮したが、遅延割り当て
による短命ファイルの書き込み回避が失われ、mixed の書き込み量は pack 単独より
増えたため採用しない。各候補で checkpoint 復元、隣接データ、clone の COW、
base SHA-256 不変を確認。

## 採用候補と読み戻し

[51953646447](https://github.com/yoshi-taka/tmpdskfs/actions/runs/51953646447)
（`6f1d7a5`）は unlink 時のブロック解放が有効な場合に4 KiB以上の配置を
従来どおりに保つ。4 KiB の倍数と64 KiB以上の配置も従来どおり。
[51953947542](https://github.com/yoshi-taka/tmpdskfs/actions/runs/51953947542)
（`425edef`）ではさらに明示的な hole punch の解放範囲を backing 上で
内側に丸め、ファイル間で共有する端のページを保護した。書き込み・読み戻しの
ベンチでは hole punch を呼ばない。

各試験300サイクル。base と pack は tar の比較後に再度 DONTNEED を要求。
ファイルを順次開き、読み取り専用の MAP_PRIVATE で4 KiB ごとの先頭と
末尾1バイトを読んで合計値を照合した。時間はディレクトリ走査、open、
mmap、ページ参照、munmap、close を含む。各ページ全体をコピーする
スループット、常駐時の mmap 性能や npm インストール時間とは異なる。

`6f1d7a5` の npm / mixed の mmap 走査は x86_64 で −24.01 / −49.77%、
arm64 で −23.87 / −44.10%。いずれも10/10短縮。同期完了までの時間は
npm が +0.08 / −2.55%、mixed が −3.83 / −8.72%（各 x86_64 / arm64）。
arm64 の mixed は runner 別の中央値が −8.92 / +5.95% と割れた。

`425edef` 単独では npm / mixed の同期完了までの変化が x86_64 で
−3.13 / −3.61%、arm64 で −1.79 / −13.40%。全4台で VFS 回帰、
隣接ファイルの内容、部分 hole punch の実割り当て減少、clone 分離を確認。

以下はこの2試験を合わせた各 arch 4台 × 5反復。値は x86_64 / arm64。
時間は展開から同期完了まで。npm はインストール済みのツリーの展開のみ。

| 対象 | デバイス書き込み量の変化 | 時間の変化 | mmap 走査の変化 | ext4 比の時間 | 旧同梱版比の時間 |
|---|---:|---:|---:|---:|---:|
| npm | −7.52 / −7.50% | −0.82 / −2.11% | −22.81 / −23.86% | −32.73 / −29.06% | +46.69 / +4.17% |
| mixed | −20.44 / −20.42% | −3.74 / −10.14% | −47.01 / −44.19% | −45.49 / −35.45% | +24.07 / −35.78% |
| tiny | 0 / 0% | −0.21 / −0.09% | +0.10 / +0.98% | −65.38 / −66.55% | +72.89 / +49.90% |

同期後の mixed の割り当ては 51.54 MiB。8 byte 丸め後の全ファイル長
54,040,000 bytes を4 KiB 境界まで切り上げた値と一致する。npm と mixed
のデバイス書き込み量は旧同梱版からも約13%、約29%減った。ただし旧同梱版
には遅延割り当て導入前からの差があり、特に x86_64 では時間で負けている。
配布モジュールの差し替えはしていない。

## 再集計

```sh
d=results/investigation/disk-pack-26
for run in first loop guard final; do
  node experiments/io-round/disk-summary.mjs "$d/$run"/*
done
node experiments/io-round/disk-pairs.mjs "$d"/{guard,final}/*
REF=ext4 node experiments/io-round/disk-pairs.mjs "$d"/{guard,final}/*
REF=bundled node experiments/io-round/disk-pairs.mjs "$d"/{guard,final}/*
```

試験時の harness は順に `30ff52c`、`445ca55`、`bb0b5a9`、`f50d05f`。
`experiments/io-round/` に当時の YAML を保存。初回と loop の再実行には
それぞれのコミットの JS とテストを使用する。
