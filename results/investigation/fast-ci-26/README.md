# 一時作業領域の終了処理と小ファイル書き込み

## 測定条件

各試験とも GitHub-hosted Ubuntu 24.04 の x86_64 / arm64 各2台。
各 runner 内で条件をシャッフルし5反復した。以下の比率は同一 runner・反復で
所要時間を割った後の中央値。負が短縮。各条件10件だが、独立したホストは各2台。
この規模の npm 作業での比較であり、大規模ビルドやメモリ逼迫時は未評価。

Node 24 で Action の `main.js` と `post.js` を個別プロセスで実行。
計測範囲は起動、fixture のコピー・インストール・ビルド・テスト、別の依存ツリー
のオフライン npm ci、削除、tar 復元、後処理。モジュールのビルド、Action の
ダウンロード、検証走査、作業ディレクトリの破棄は除外。テスト出力、6,470件の
依存ツリー、lockfile ハッシュ、マウント種別、モジュール取得元を確認した。
`default` は同梱署名付きモジュール、`integrated` は `1224277` のビルド。
割り当て量は backing の st_blocks に基づく。デバイス書き込み量や RAM、
PMU カウンタは計測していない。

## 小ファイルの初回書き込み

[51950911186](https://github.com/yoshi-taka/tmpdskfs/actions/runs/51950911186)
（`4c57e84`、160サイクル）。初回が先頭からの書き込みで、空かつマッピングの
ないファイルに限って、既存の backing 書き込み経路を使用した。
試験用 Action にマウント引数を挿入。値は x86_64 / arm64。

| 条件 | CI 合計の変化（統合版比） | post 後の割り当て MiB |
|---|---:|---:|
| 統合版 | — | 34.90 / 34.91 |
| 16 KiB 以下 | −0.46% / −0.56% | 51.26 / 51.29 |
| 64 KiB 以下 | −0.37% / −0.64% | 51.27 / 51.29 |
| 終了時の同期省略 | −0.84% / −1.07% | 4 KiB / 4 KiB |
| 16 KiB 以下と同期省略 | −1.42% / −0.40% | 27.67 / 27.64 |

16 KiB 版の削除は 20.98 → 18.52 ms / 38.86 → 32.52 ms。ただし tar 展開は
50.73 → 52.85 ms / 72.44 → 75.41 ms。割り当ての増加に対し合計時間の
改善が小さいので直接書き込みは採用しなかった。

## 一時作業領域の終了

[51951371061](https://github.com/yoshi-taka/tmpdskfs/actions/runs/51951371061)
では `073abd4` の Action を使い、同じ `073abd4` のモジュールに対して
自動作成 (`final`) と明示パス (`custom`) を比較。`integrated` と `default`
も同じ Action からロードし、旧モジュールは `disposable` 指定を無視する。
最初の試験にあった小ファイル専用経路は含まない。

120サイクル成功。時間は ms。対統合版の post は全20回短縮、合計は
x86_64 10/10、arm64 7/10で短縮。runner 別の合計時間の変化は
x86_64 −1.18 / −0.60%、arm64 −1.71 / −1.57%。

| arch | post 中央値 変更前→後 | post 比 | CI 合計比 | CI 同梱版比 | CI ext4 比 |
|---|---:|---:|---:|---:|---:|
| x86_64 | 139.68 → 94.40 | −30.29% | −1.11% | +2.28% | +1.37% |
| arm64 | 122.84 → 92.51 | −25.21% | −1.64% | +1.23% | +2.95% |

終了後の割り当ては全20回で4 KiB。`custom` と `integrated` は
34.89 / 34.91 MiB。比較した CI 合計では旧同梱版が引き続き速く、
配布モジュールは差し替えなかった。両 arch 各1台で VFS 回帰も通過。

最終参照がなくなった `kill_sb` でのみ、対象マウントを破棄中に切り替える。
同期要求による最終書き戻しと、リンクが残る inode の属性保存・名前空間の
個別 close を省く。ページ解放と `clear_inode` は実行し、Core の表は
`ctx_destroy` で一括解放する。利用中の明示的な同期・メモリ圧力による
書き戻しは維持するため、書き込みが常にゼロになる保証はない。
checkpoint、clone、ブロックデバイスではこのモードを有効にしない。
任意のファイルを直接マウントするときは明示的な `-o disposable` が必要。

## 再集計

```sh
d=results/investigation/fast-ci-26
node experiments/io-round/fast-summary.mjs "$d"/first/*
FINAL_AB=1 node experiments/io-round/fast-summary.mjs "$d"/final/*
```

試験用 workflow は `experiments/io-round/fast-ci.yml` と `fast-final.yml`。
Action の引数選択のみの確認は `node experiments/io-round/disposable-inputs.cjs <073abd4 の .github/tmpdskfs-action/main.js>`。
