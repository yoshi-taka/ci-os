# immich CI workload on ext4 / tmpfs / tmpfs+swap / XFS / tmpdskfs（2026-12-23）

目的は、合成 benchmark ではなく実在プロジェクトの CI 手順で FS を比較すること。
対象は immich の server CI（checkout、依存 install、workspace plugin / native
addon build、server build、server unit test）。

## 条件

| 項目 | 値 |
|---|---|
| runner | GitHub-hosted `ubuntu-24.04` x86_64、4 vCPU / 16 GiB |
| immich | `d6f568096656e7b7972fec6e121c41353470af7e`（`immich-app/immich`） |
| dev container | `ghcr.io/immich-app/base-server-dev:202612190043@sha256:e71d7c0dd51e25069d7b295b698bd5a91156df4d917250debb42790c6c459d5b` |
| module commit | `8c2f6595cb0ddd1ad2053adc8e4b7fc52f13758e` |
| module SHA-256 | `d6784ff6365b3c947ba6a32d6fd16f5c4a76364967aef7197cf5be31c6653866` |
| workload | `experiments/bench/immich_ci.sh`（`pnpm install --filter immich`、plugin/native build、`pnpm --filter immich build`、`pnpm --filter immich test --run`） |
| matrix | `ext4 tmpfs tmpfs_swap xfs tmpdskfs` × 3 reps、seed 1 で順序をランダム化 |
| memory | Docker `--memory=8G`。`tmpfs_swap` だけ `--memory-swap=12G`（4 GiB swap 許容） |
| backing | ext4 / XFS は 6 GiB loop image、tmpfs は 8 GiB、tmpdskfs は 6 GiB sparse backing |
| full run | [`51212348312`](https://github.com/yoshi-taka/tmpdskfs/actions/runs/51212348312) |
| preliminary 2-FS run | `51207464994`（ext4 vs tmpdskfs、2 reps） |

順序: `3 tmpdskfs, 3 ext4, 1 ext4, 3 xfs, 2 tmpfs, 2 ext4, 1 xfs, 2 xfs,
2 tmpfs_swap, 3 tmpfs, 1 tmpdskfs, 1 tmpfs, 3 tmpfs_swap, 2 tmpdskfs,
1 tmpfs_swap`。

## 結果（3 reps の median）

```
fs,reps,rc_all0,checkout_s,install_s,plugins_s,native_s,build_s,test_s,max_rss_kb,mount_ms,work_ms,export_ms,destroy_ms,total_ms,swapout_pages
ext4,3,1,1.35,3.66,1.75,199.13,28.52,133.59,1677796,23,373933,510,110,374577,0
tmpdskfs,3,1,1.33,3.17,1.29,198.48,27.80,130.59,1677584,14,373004,281,277,373580,0
tmpfs,3,1,1.24,3.62,1.32,196.92,28.94,133.24,1679520,4,373598,507,2,374116,0
tmpfs_swap,3,1,1.24,3.14,1.45,194.27,28.75,131.16,1675332,4,368009,495,2,368511,0
xfs,3,1,1.38,4.11,1.80,198.61,29.13,131.18,1679696,29,377635,402,130,378185,0
```

- 全 15 cell で全 stage が成功（`rc_all0=1`）。
- work time は tmpfs_swap 368.0 s、tmpdskfs 373.0 s、ext4 373.9 s、
  tmpfs 373.6 s、XFS 377.6 s。最大差は XFS に対する 2.6% で、
  tmpdskfs と ext4 / tmpfs の差は 0.2–0.4% 以内。
- native addon build（Rust、約 195–199 s）と server unit test（約 131–134 s）が
  work time の約 9 割を占め、CPU 中心。disk 待ちが支配的な stage はない。
- mount は tmpdskfs 14 ms、ext4 23 ms、XFS 29 ms、tmpfs 4 ms。
  export（sync + umount）は tmpdskfs 281 ms、ext4 510 ms、tmpfs 507 ms、
  XFS 402 ms。
- max RSS は全 FS で約 1.68 GiB、差は 0.3% 以内。
- `tmpfs_swap` は 8 GiB 制限では swap を使わず（`swapout_pages=0`）、
  tmpfs と同じ挙動だった。memory pressure を与える測定は別途必要。

## medium / integration tests（run `51242428615`）

immich の medium suite は `testcontainers` で Postgres を起動する。dev container に
host の Docker socket を渡し、`TESTCONTAINERS_HOST_OVERRIDE=host.docker.internal`、
Postgres image は immich の `globalSetup` が指定する
`ghcr.io/immich-app/postgres:14-vectorchord0.4.3` を使った。
plugin-core の wasm を作るため extism-js 1.7.0 と binaryen を入れた。

条件: FS_LIST `ext4 tmpfs tmpdskfs`、3 reps、乱順、memory 8 GiB。
module commit `b30c864e7fb621930e0346b31ff062895579b75b`、SHA-256
`6f611dd5cd4faff4e2d3caaa920d7cad88817e114b3fceb406b480bb5660661e`。

```
fs,reps,rc_all0,checkout_s,install_s,plugins_s,native_s,build_s,test_s,test_medium_s,max_rss_kb,mount_ms,work_ms,export_ms,destroy_ms,total_ms,swapout_pages
ext4,3,0,1.82,7.04,7.23,203.50,27.60,114.41,100.23,1678572,42,474609,434,117,475215,0
tmpdskfs,3,0,1.75,4.19,5.16,204.27,27.71,115.75,101.91,1676552,12,473599,256,345,474235,0
tmpfs,3,0,1.45,3.53,5.20,202.46,27.90,114.23,101.13,1677656,4,470617,353,2,470977,0
```

`rc_all0=0` は medium suite が全 FS で rc=1 のため。9 cell すべてで
`Test Files 6 failed | 75 passed (81)`、`Tests 966 passed | 18 failed |
2 skipped` で、失敗は media / exif / video の fixture 処理（libheif、ffmpeg、
libvips の差）に限られ、FS 固有の差はない。stage 時間は tmpdskfs 101.9 s、
ext4 100.2 s、tmpfs 101.1 s。work time は 3 FS で 1% 以内。

## 2 GiB memory limit（run `51257652391`）

Docker `--memory=2G`、`tmpfs_swap` だけ `--memory-swap=4G`（2 GiB swap 許容）。
FS_LIST `ext4 tmpfs tmpfs_swap tmpdskfs`、2 reps、乱順。module commit
`14dacaafb5d744daf8e5b4863d0aac2272696924`、SHA-256
`6f611dd5cd4faff4e2d3caaa920d7cad88817e114b3fceb406b480bb5660661e`。

| FS | checkout | install | plugins | native | build | test | work s | swapout pages |
|---|---|---|---|---|---|---|---|---|
| ext4 | 0 | 0 | 0 | **1** | **1** | **1** | 232–234 | 0 |
| tmpfs | 0 | 0 | 0 | **1** | **1** | **1** | 161–163 | 0 |
| tmpfs_swap | 0 | 0 | 0 | 0 (211 s) | **1** | 0 (145 s) | 412–413 | 1,018,401 |
| tmpdskfs | 0 | 0 | 0 | **1** | **1** | **1** | 233–279 | 0 |

- swap を許した tmpfs_swap だけが native addon build と unit test を完走した。
  swap なしの ext4 / tmpfs / tmpdskfs は同じ stage で OOM kill され、
  `rc_all0=0`。tmpfs の work time が短いのは、native build が早く落ちて
  残りの作業をしていないためで、速いという意味ではない。
- tmpdskfs の disk backing は page cache / file data を回収できるが、この
  workload の 2 GiB 制限を決めるのは anonymous memory（cargo / rustc /
  node）で、swap なしには回収できない。ext4 と同じ結果だった。
- 全 FS で build stage は失敗。2 GiB では immich server build には足りない。
- 1 回の 2 GiB 制限で「データ量がメモリを超えても完走」を示せたのは
  tmpfs_swap の native/test まで。FS 全体の完走にはより大きい制限か
  swap が必要。

## 結論

immich server CI では tmpdskfs は ext4 / tmpfs と同等（差は noise 内）で、
XFS よりわずかに速い。目標の「disk 待ちが大きい段階で 20% 以上速い」は、
この workload が CPU 中心のため成立しない。一方「CPU 中心の段階で 5% 以上
遅くならない」は満たす（native 198.5 vs ext4 199.1 s、test 130.6 vs 133.6 s）。
metadata 主体の fs-body 結果（create/rename/unlink/readdir）とは異なり、
immich のような build/test 中心の CI では FS 差が小さいという既存の結論と
一致する。

## 限界

- server の medium / integration test は未実行。immich の CI は
  `mise run ci-medium` を使い、Postgres / Redis などの service を必要とする。
  今回は unit test（vitest unit config）までを実行した。
- swap を使う条件（より小さい memory limit）は未測定。
- 1 つの runner 種別、x86_64 のみ。arm64 は未測定。
- Docker container の overlay（/var/lib/docker）への書き込みは host disk の
  diskstats に混ざる。比較は work time と stage 値で行う。
- native addon build は CPU 時間が大きく、FS の差を薄める。stage 別の表を
  残しているので、install/build/test だけの比較もできる。
