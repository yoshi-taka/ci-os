# KASAN + lockdep on a QEMU x86_64 guest（2026-12-23）

目的は KASAN と lockdep を有効にした Linux kernel で VFS probe を完走させること。
最終 run は **成功** し、guest は `run.sh rc=0`・`TMPDSKFS_VFS_OK` で終わり、
console に KASAN / WARNING / BUG / Oops は 1 件もない。

## 最終結果

| 項目 | 値 |
|---|---|
| workflow | `vfs-qemu-kasan`（`.github/workflows/vfs-qemu-kasan.yml`） |
| run | [`51190548863`](https://github.com/yoshi-taka/tmpdskfs/actions/runs/51190548863) |
| 対象 | main `fdebef4` 相当（xattr、direct-lock、timing 修正を含む） |
| kernel | Linux v7.0 x86_64、`CONFIG_KASAN=y`、`CONFIG_KASAN_INLINE=y`、`CONFIG_PROVE_LOCKING=y`、debug spinlock/mutex/list |
| guest | QEMU 8.2、`accel=kvm`（`/dev/kvm` を runner user から利用）、4 vCPU / 4 GiB |
| root | runner の rootfs を 9p で export し、static init から chroot |
| backing | guest 内 tmpfs（`/run`）上のファイル |
| probe | `experiments/rust-freestanding/vfs_probe/run.sh` 全編 |
| guest 時間 | 約 158 秒 |
| 結果 | `run.sh rc=0`、`TMPDSKFS_VFS_OK`、KASAN/WARNING/BUG 0 件 |

xattr を含む直前の green は run `51187661076`（xattr 追加前）。run
`51189372464` は audit kernel に `CONFIG_OVERLAY_FS` がないため overlay の
test だけが失敗した。overlay が使えない kernel では test を skip するよう
`run.sh` を直して再実行したのが上記最終 run。

## KASAN/lockdep が見つけたもの

1. **VMA 寿命の rwsem**（lockdep）。direct mmap が `direct_lock` の read side を
   VMA の寿命中保持するため、"lock held when returning to user space" が
   出た。VMA ごとのカウンタと短い mutex に置き換え、punch 中だけ排他する
   方式にした（`45bf91d`、main `6301a65` に merge）。
2. run.sh の release backlog の深さを固定値で要求する 2 つの assert は、
   KASAN で遅いと release thread が先に進み、失敗した。deferral は最初の
   clear で確認済みなので、2 つ目以降は drain を待つ形に変更した
   （`conformance/kasan-timing`）。

最終 run では KASAN report はない。

## 失敗した・除外した経路（理由）

- **UML KASAN**: boot と `insmod` までは成功するが、最初の mount で
  kernel-mode instruction fault。UML は module を kernel text から約 4.3 GiB
  離して置き、x86 module loader が 32-bit PLT32 変位を無検査で書くため。
  `KASAN_VMALLOC` の有無では変わらず、UML の module ABI 問題。
  詳細は `results/investigation/2026-12-23-kasan-uml.md`。UML は中止した。
- **TCG 実行**: `/dev/kvm` が root:kvm 0660 で runner user から開けず、
  QEMU が TCG に fallback した。80 分で suite が完走せず、RCU stall
  detector が遅さだけで発火した。`/dev/kvm` を開けるようにして KVM 実行に
  切り替え、約 2.5 分で完走した。
- **module build**: 自前 kernel の `CONFIG_WERROR` で既存 warning が error に
  なったため `KCFLAGS=-Wno-error`。`bzImage` だけでは `Module.symvers` が
  生成されず、full build を cache する構成にした。
- **overlayfs**: audit kernel では `CONFIG_OVERLAY_FS` が無効。test を skip
  として記録した（通常 CI kernel では実行済み）。

## 限界

- x86_64 のみ。arm64 は KVM が無いため、通常の arm64 CI で KASAN は未実行。
- KASAN が instrument するのは C（adapter と kernel）。Rust の freestanding
  object は rustc の通常 build で、KASAN の load/store instrumentation は
  入っていない。Rust 側のメモリ安全性は engine の unit/property/fuzz と
  VFS 経由の動作で担保する。
- lockdep が見るのは kernel の lock（C adapter、VFS）。Rust Core 内部の
  atomic は lockdep の対象外。
- backing は guest tmpfs なので、disk I/O の誤りではなくメモリ安全性の
  test として解釈する。
