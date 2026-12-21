# FS 本体性能の再評価（2026-12-20）

対象: checkpoint / clone を使わない通常の writer mount 上の tmpdskfs
（`tmpdskfs_mem_blocks=0`、`tmpdskfs_checkpoint=` なし、prebuilt Action なし）。
比較対象は ext4（loop image, default journal）と tmpfs。集計は
`results/fs-body/`、生データは各 CI run の artifact。

この文書の数値は **FS 本体性能** であり、Action・prebuilt 導入・checkpoint /
clone・Clear/Release の性能は含まない（`REQUIREMENTS.md` §2.1 の区分）。
全テストで tmpdskfs の module は master ブランチの最新 source から build した
（commit `b67de91` 系、module source はそれ以前から変更なし）。mount ごとに
ext4 image / tmpfs / tmpdskfs backing を新規作成し、再利用しない。

> **2026-12-20 追記（最適化後）**: §1–§11 は最適化前（baseline）の記録。
> §12 に同一評価基盤での最適化後 A/B（commit `fa3ea36`、run `50633605467`）を
> 追加した。最適化で大ファイル read/write、1M readdir、cgroup 128M、pnpm の
> syscall/copy/wall が改善し、sendfile/splice と同一 directory rename の
> rehash バグ修正も含む。baseline の集約 CSV は `results/fs-body/baseline/`、
> 最適化後は `results/fs-body/` 直下に置く。

## 実行

| suite | run | job | runner CPU（meta.txt） | 内容 |
|---|---|---|---|---|
| micro | `50624866626` | `fs-body-micro` | AMD EPYC 9V45 ×4 | ops、size sweep、並列度（3 反復） |
| read | `50624633941` | `fs-body-read` | Intel Xeon 6975P-C ×4 | warm/cold、preopen/path（3 反復） |
| perf | `50624633941` | `fs-body-perf` | AMD EPYC 7763 ×4 | PMU probe、perf stat、rdtsc（2 反復） |
| scale | `50624633941` | `fs-body-scale` | Intel Xeon 6975P-C ×4 | 1k/10k/100k/1M files（2 反復、1M は 1） |
| memory | `50624633941` | `fs-body-memory` | Intel Xeon Platinum 8573C ×4 | cgroup 128M/256M/512M/1G/4G（2 反復） |
| disk | `50625074101` | `fs-body-disk` | AMD EPYC 9V45 ×4 | 容量・物理 I/O・write amp（3 反復） |
| workloads | `50624633941` | `fs-body-workloads` | Intel Xeon Platinum 8573C ×4 | npm / pnpm / cargo OSS（3 反復） |

GitHub-hosted runner は job ごとに異なる CPU になる。絶対値は run 内でのみ
比較し、比率を主に読むこと。各 suite の `meta.txt` と `dmesg.txt` は artifact
に残している。

## 1. 通常操作（10k × 4 KiB、1 thread、3 反復中央値）

`fs-body-bench` の 1 操作あたり mean（ns）と rdtsc による cycles/op。
`read` は fd を事前に開いて `pread` のみを計測、`read_path` は open+read+close。
`stat`/`open` は同一プロセスで作成後の dcache/inode cache hit を含む。

| op | ext4 ns (cycles) | tmpfs ns (cycles) | tmpdskfs ns (cycles) | tmpdskfs/ext4 | tmpdskfs/tmpfs |
|---|---:|---:|---:|---:|---:|
| create (4K write) | 19,774 (51,266) | 7,291 (18,862) | 8,708 (22,542) | 0.44× | 1.19× |
| stat | 1,445 (3,686) | 1,417 (3,614) | 1,442 (3,678) | 1.00× | 1.02× |
| open+close | 2,293 (5,885) | 2,221 (5,699) | 2,216 (5,687) | 0.97× | 1.00× |
| read (pread 4K) | 1,623 (4,148) | 829 (2,086) | 992 (2,510) | 0.61× | 1.20× |
| read_path (open+read+close) | 3,038 (7,822) | 2,921 (7,518) | 3,345 (8,616) | 1.10× | 1.15× |
| write (pwrite 4K) | 1,829 (4,682) | 697 (1,744) | 1,316 (3,348) | 0.72× | 1.89× |
| readdir (per dir, 156 entries) | 48,228 (125,137) | 31,401 (81,456) | 31,089 (80,640) | 0.64× | 0.99× |
| rename | 21,759 (56,422) | 4,488 (11,585) | 4,281 (11,050) | 0.20× | 0.95× |
| unlink | 11,507 (29,806) | 4,846 (12,516) | 3,360 (8,659) | 0.29× | 0.69× |

- 小ファイル metadata（create / rename / unlink）は journal のない tmpdskfs が
  ext4 より速い。tmpfs と比べると create は 1.2 倍、rename は同等、unlink は
  0.7 倍。create の `p50` は tmpdskfs 3.1 µs / tmpfs 3.1 µs / ext4 12.3 µs。
- 大きく負けるのは **大きいファイルの read / write** と、1M の readdir（後述）。
- stat / open は warm では VFS の inode/dentry cache で処理され、FS 実装差が
  出ない（tmpdskfs の `.getattr`/`.open` はなく、cache hit では Rust 呼び出し 0）。

## 2. 小ファイル〜大ファイル

warm、1 thread、3 反復中央値。単位は ns（64B〜64K は µs 表記なしの ns）。
`create` は create+write+close、`read` は pread、`write` は pwrite。

| size | op | ext4 | tmpfs | tmpdskfs | R/e | R/t |
|---:|---|---:|---:|---:|---:|---:|
| 64 B | create | 24,052 | 7,217 | 6,892 | 0.29× | 0.95× |
| 64 B | read | 1,508 | 668 | 723 | 0.48× | 1.08× |
| 64 B | write | 1,795 | 664 | 1,173 | 0.65× | 1.77× |
| 4 KiB | create | 16,366 | 7,179 | 8,787 | 0.54× | 1.22× |
| 4 KiB | read | 1,616 | 763 | 932 | 0.58× | 1.22× |
| 4 KiB | write | 1,802 | 678 | 1,264 | 0.70× | 1.87× |
| 64 KiB | create | 25,734 | 25,184 | 47,719 | 1.85× | 1.89× |
| 64 KiB | read | 3,322 | 4,362 | 10,139 | 3.05× | 2.32× |
| 64 KiB | write | 3,572 | 4,164 | 12,061 | 3.38× | 2.90× |
| 1 MiB | create | 200,576 | 324,198 | 680,647 | 3.39× | 2.10× |
| 1 MiB | read | 42,693 | 103,939 | 198,779 | 4.66× | 1.91× |
| 1 MiB | write | 22,418 | 62,219 | 204,233 | 9.11× | 3.28× |
| 16 MiB | create | 2,906,448 | 5,011,755 | 10,615,259 | 3.65× | 2.12× |
| 16 MiB | read | 656,059 | 1,442,059 | 2,843,613 | 4.33× | 1.97× |
| 16 MiB | write | 707,620 | 1,141,323 | 3,260,393 | 4.61× | 2.86× |

64 B〜4 KiB は tmpdskfs が ext4 より速く、tmpfs には read 1.1–1.2×、write
1.8–1.9×。64 KiB 以上で tmpdskfs は ext4 の 1.9–9.1×、tmpfs の 1.9–3.3×遅い。
大ファイル write は create より差が大きく、1 MiB で ext4 の 9.1×。

## 3. read の内訳（Intel Xeon、8×8 MiB と 4096×4 KiB、3 反復中央値）

| mode | ext4 | tmpfs | tmpdskfs |
|---|---:|---:|---:|
| 64 MiB cold, preopen (MB/s) | 1,320 | 7,429（RAM） | 1,318 |
| 64 MiB cold, open+read (MB/s) | 1,321 | 7,610 | 1,321 |
| 64 MiB warm, preopen (MB/s) | 9,900 | 7,651 | 6,627 |
| 64 MiB warm, open+read (MB/s) | 9,897 | 7,802 | 6,653 |
| 4K files cold, preopen (µs/file) | 24.1 | 0.81 | 2.97 |
| 4K files cold, open+read (µs/file) | 13.2 | 1.78 | 3.70 |
| 4K files warm, preopen (µs/file) | 0.80 | 0.71 | 0.65 |
| 4K files warm, open+read (µs/file) | 1.89 | 1.74 | 1.63 |

### なぜ ext4 に負けるのか（結論）

1. **「read 全体で ext4 に負ける」わけではない**。warm の小ファイル
   （64B/4K）と cold の小ファイルでは tmpdskfs が ext4 より速い。大ファイルの
   warm sequential read でのみ 1.5–4.7×遅い。cold の大ファイルは ext4 と
   ほぼ同一（1.32 GB/s）で、これは disk I/O が律速なので差が出ない。
2. tmpdskfs の direct read は 4 KiB ごとに、C の stack `kbuf[4096]` へ
   backing file の `kernel_read()` → user へ `copy_to_iter()` の **2 copy**、
   per-ctx mutex の **lock/unlock 1 回**、extent map の lookup（`segments_ctx`
   を毎回先頭から作る）を実行する（`vfs_probe_main.c:551-589`,
   `vfs_probe_rust.rs:1416-1478`）。1 MiB の read でも 256 回この経路を通る。
   ext4/tmpfs の warm read は page cache から user へ 1 copy で済み、
   FFI/lock/backing file の別 VFS 読みが無い。
3. 実測でも大ファイル read は 4 KiB 当たり約 0.6–0.8 µs の固定費に比例し、
   ext4 の 0.16 µs/4K に対し 2–4×。64 KiB で 10.1 µs（ext4 3.3 µs）、
   1 MiB で 199 µs（ext4 42.7 µs）、16 MiB で 2.84 ms（ext4 0.66 ms）。
4. cold の 4K 小ファイルで ext4 が遅いのは、各ファイルが別 inode/data block
   で disk に向かうため。tmpdskfs は 1 つの backing file に密に並ぶため
   readahead が効きやすい。warm 小ファイルで tmpdskfs が tmpfs に近いのは、
   syscall の固定費が支配的で 4K の copy 差が小さいため。

### なぜ tmpfs との差が残るのか（結論）

- tmpfs は data が page cache そのものにあり、backing file を持たない。
  tmpdskfs は direct path でも data は backing file の page cache にあり、
  必ず 「backing page cache → 中間バッファ → user」の 2 copy と
  backing file への別 read/write 経路を通る。4K read の差
  0.93 vs 0.76 µs（1.2×）、write 1.26 vs 0.68 µs（1.9×）、
  大ファイル 2–3× はこの経路と VFS/Rust ブリッジのコスト。
- 小ファイル metadata の差は別で、create の 7 回の lock/unlock と
  namespace の name/table 操作、tmpfs の単純な shmem/inode 経路との差。
  ただし create は ext4 より速く、tmpfs 比 1.2×。

## 4. ファイル数による劣化（64B files、tree、1 thread）

2 反復（1M は 1 反復）中央値 mean_ns。括弧は 1k→1M の劣化倍率。

| op | fs | 1k | 10k | 100k | 1M |
|---|---|---:|---:|---:|---:|
| create | ext4 | 7,555 | 7,481 | 11,013 | 29,373 (3.89×) |
| | tmpfs | 2,907 | 2,959 | 3,113 | 3,156 (1.09×) |
| | tmpdskfs | 2,677 | 2,786 | 2,872 | 3,092 (1.16×) |
| read (64B) | ext4 | 941 | 965 | 965 | 1,250 (1.33×) |
| | tmpfs | 584 | 620 | 583 | 548 (0.94×) |
| | tmpdskfs | 422 | 424 | 417 | 435 (1.03×) |
| rename | ext4 | 7,845 | 8,280 | 13,433 | 27,415 (3.49×) |
| | tmpfs | 1,681 | 1,747 | 2,025 | 2,292 (1.36×) |
| | tmpdskfs | 1,719 | 1,797 | 2,034 | 2,842 (1.65×) |
| unlink | ext4 | 3,734 | 4,704 | 6,223 | 15,711 (4.21×) |
| | tmpfs | 1,495 | 2,009 | 2,342 | 2,368 (1.58×) |
| | tmpdskfs | 1,254 | 1,673 | 2,109 | 2,380 (1.90×) |
| readdir (ns/entry) | ext4 | 235 | 185 | 154 | 142 |
| | tmpfs | 129 | 244 | 305 | 326 |
| | tmpdskfs | 186 | 197 | 226 | 337 |

- tmpdskfs の create/read/rename/unlink は 1k→1M で 1.0–1.9 倍に留まり、
  ext4（1.3–4.2×）よりファイル数スケールが flat。1M でも create は
  ext4 の 0.11×、rename/unlink は 0.10–0.15×。
- 一方 **1M の readdir は tmpdskfs が ext4 の 2.37×遅い**（tmpfs と同等）。
  tmpdskfs は hash table 全容量（空 slot 含む）を走査し、entry ごとに
  `Node` を引いて name を Rust 内の buffer に copy し、C がさらに
  `dir_emit` で copy する。さらに `dctx->pos` を Rust に渡さず毎回 slot 0
  から走査するため、大きな directory を複数 `getdents` で読むと O(N·k) に
  なる（`namespace.rs:334-357`, `vfs_probe_rust.rs:931-958`,
  `vfs_probe_main.c:1153-1188`）。

## 5. 並列度による劣化（合計 16,000 files、4 KiB、4 vCPU、3 反復中央値）

各 thread の mean_ns（T=1 / 4 / 16）と、`T / mean` で換算した T=16 の
スループット倍率（T=1 比）。

| op | fs | T=1 | T=4 | T=16 | 倍率(T16/T1) |
|---|---|---:|---:|---:|---:|
| create | ext4 | 27,737 | 28,093 | 66,081 | 6.72× |
| | tmpfs | 7,228 | 8,309 | 23,144 | 5.00× |
| | tmpdskfs | 8,792 | 19,488 | 55,820 | 2.52× |
| read | ext4 | 1,664 | 1,933 | 3,817 | 6.98× |
| | tmpfs | 812 | 993 | 1,407 | 9.23× |
| | tmpdskfs | 991 | 1,862 | 3,881 | 4.09× |
| write | ext4 | 1,850 | 2,094 | 5,828 | 5.08× |
| | tmpfs | 704 | 884 | 1,096 | 10.27× |
| | tmpdskfs | 1,347 | 3,330 | 4,360 | 4.94× |
| rename | ext4 | 21,823 | 25,606 | 38,363 | 9.10× |
| | tmpfs | 4,489 | 5,255 | 13,772 | 5.22× |
| | tmpdskfs | 4,368 | 5,368 | 8,356 | 8.36× |
| unlink | ext4 | 12,721 | 15,129 | 44,760 | 4.55× |
| | tmpfs | 4,936 | 5,613 | 15,737 | 5.02× |
| | tmpdskfs | 3,466 | 4,813 | 7,468 | 7.43× |

- tmpdskfs は create/read/write の並列スケールが悪い（2.5–4.9×）。1 mount =
  1 `Ctx` で per-ctx mutex が 1 本しかなく、create は 1 syscall で 7 回、
  read/write は 4 KiB ごとに lock を取るため直列化する。T=16 では
  create 55.8 µs（tmpfs 23.1 µs、ext4 66.1 µs）、read 3.88 µs
  （tmpfs 1.41 µs、ext4 3.82 µs）、write 4.36 µs（tmpfs 1.10 µs、
  ext4 5.83 µs）。
- stat/open は dcache/inode cache hit が主体のため 1–16 thread でほぼ同じ
  （表省略、全 FS 1.4–2.3 µs / 1.4–3.8 µs）。rename/unlink は tmpdskfs の
  metadata が軽く、T=16 でも ext4 より速く、tmpfs と同程度〜速い。

## 6. 同一メモリ予算（50,000 files × 4 KiB = 200 MB、4 threads、2 反復）

`memrun.sh` で benchmark プロセスだけを cgroup v2 に入れ、`memory.max` を
制限。mount は cgroup 外。success は rc=0 かつ exit=0。tmpfs 128M は 2/2 で
SIGKILL（OOM、出力なし）。所要時間は成功 run の中央値。

| fs | 128M | 256M | 512M | 1G | 4G |
|---|---:|---:|---:|---:|---:|
| ext4 | 10.53 s (2/2) | 11.89 s (2/2) | 6.21 s (2/2) | 1.94 s (2/2) | 1.04 s (2/2) |
| tmpfs | **0/2 OOM** | 0.38 s (2/2) | 0.38 s (2/2) | 0.38 s (2/2) | 0.38 s (2/2) |
| tmpdskfs | 4.67 s (2/2) | 4.08 s (2/2) | 1.16 s (2/2) | 0.66 s (2/2) | 0.66 s (2/2) |

- 200 MB の data が上限に収まらない 128M/256M で、tmpfs は 128M で OOM、
  ext4/tmpdskfs は dirty data を backing disk へ writeback/reclaim して完走。
  tmpdskfs は 128M で ext4 の 2.3×速く、256M で 2.9×、512M で 5.4×。
- 逆に制限が十分（1G/4G）なら tmpfs 0.38 s が最速で、tmpdskfs 0.66 s、
  ext4 1.04–1.94 s。tmpdskfs は tmpfs の 1.7×、4G の ext4 の 0.63×。
- 圧迫時の主な遅れは create/read の reclaim。tmpdskfs の create は
  4G 24.5 µs → 128M 94.7 µs、read は 2.3 µs → 245 µs、ext4 は
  create 27.8 → 252 µs、read 2.3 → 467 µs。peak（cgroup）は tmpdskfs
  268 MB（128M で 131 MB、256M で 262 MB）で、4G の tmpfs 252 MB と近い。

## 7. ディスク使用量・物理 I/O・書き込み増幅（3 反復中央値）

`df` used（FS 内）と backing/loop image の host 割当、`/proc/diskstats`
の物理 write（root NVMe、512 B sector 換算）。

| pattern | fs | logical | df used (create) | df used (unlink 後) | image delta | 物理 write (create) | write amp | unlink write |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| 50k × 64B | ext4 | 3.20 MB | 206.1 MB | 1.34 MB | 219.0 MB | 232.3 MB | **72.6×** | 28.3 MB |
| | tmpfs | 3.20 MB | 204.8 MB（RAM） | 0 | 0 | 0.12 MB（背景） | — | 0.09 MB |
| | tmpdskfs | 3.20 MB | —（backing 3.20 MB） | 3.20 MB（未解放） | 3.20 MB | 3.33 MB | 1.04× | 0.09 MB |
| 20k × 4K | ext4 | 81.9 MB | 82.7 MB | 0.82 MB | 87.9 MB | 88.1 MB | 1.075× | 11.8 MB |
| | tmpfs | 81.9 MB | 81.9 MB（RAM） | 0 | 0 | 0.10 MB | — | 0.10 MB |
| | tmpdskfs | 81.9 MB | —（backing 81.9 MB） | 81.9 MB（未解放） | 81.9 MB | 82.1 MB | 1.002× | 0.09 MB |
| 64 MiB | ext4 | 67.1 MB | 67.1 MB | 0.03 MB | 67.1 MB | 67.3 MB | 1.003× | 0.23 MB |
| | tmpfs | 67.1 MB | 67.1 MB（RAM） | 0 | 0 | 0.09 MB | — | 0.09 MB |
| | tmpdskfs | 67.1 MB | —（backing 67.1 MB） | 67.1 MB（未解放） | 67.1 MB | 67.2 MB | 1.002× | 0.09 MB |

- ext4 は 64 B ファイルで 4 KiB block と journal により logical 3.2 MB に対し
  206 MB 使用・232 MB 物理 write（72.6×）。tmpdskfs は 8-byte dense pack で
  3.20 MB（1.04×物理 write）、write amp は 4K 以上で 1.0×。
- tmpdskfs の unlink は意味のない metadata 解放で disk は減らず（backing は
  残る）、物理 write はほぼ 0（sync で 0.09 MB）。ext4 は unlink で journal を
  書く（64B ケースで 28 MB、4K ケースで 11.8 MB）。tmpfs は memory のみで、
  4 KiB page 単位のため 64 B でも 204.8 MB を消費する。
- tmpdskfs の metadata は永続化しない設計（クラッシュ復旧なし）なので、
  小ファイルの disk metadata 使用が ext4 より小さいのは「metadata を disk に
  書かない」ことの効果も含む。耐久性を要求する比較ではない点に注意。

## 8. 実ワークロード（3 反復中央値、全 3/3 成功）

| workload | ext4 | tmpfs | tmpdskfs | 備考 |
|---|---:|---:|---:|---|
| npm ci（offline, 10 deps） | 1.32 s | 1.28 s | 1.29 s | peak 272–286 MB、sys 0.54/0.46/0.64 s |
| pnpm install（offline） | 0.15 s | 0.11 s | **0.63 s** | sys 0.21/0.16/0.60 s、tmpdskfs は 4.2×遅い |
| cargo OSS（ripgrep clone/build/test） | 19.12 s | 19.00 s | 19.33 s | clean 11.94/11.81/12.03 s、incr 0.64/0.64/0.67 s、test 6.40/6.36/6.48 s |
| cargo peak memory（cgroup） | 1,228 MB | 916 MB | 1,292 MB | user+sys 52.5/52.2/53.0 s |

- npm はほぼ同等（tmpdskfs は sys が 0.64 s とやや多い）。
- pnpm は tmpdskfs が 0.63 s で大きく遅い。store は host ext4 上にあり、
  node_modules への file copy/symlink/hardlink が tmpdskfs の 4K write 経路と
  sys 時間増（0.60 s）に乗る。行動 compare の 100k cache restore の優位は
  ここには効かない。
- cargo は build が支配的で FS 差は 1–2% 程度。tmpdskfs は clean/incremental/test
  がわずかに遅く、backing の page cache 分 peak が tmpfs より 376 MB 高い
  （build 主体の page cache 問題は残る）。

## 9. PMU・キャッシュ・TLB・instructions

- **ハードウェア PMU は GitHub-hosted runner で利用できない。**
  `/sys/bus/event_source/devices/` は `breakpoint/kprobe/msr/software/tracepoint/uprobe`
  のみで CPU PMU がない。`perf stat -e cycles,instructions,cache-references,
  cache-misses,L1-dcache-loads/misses,L1-icache-load-misses,LLC-loads/misses,
  dTLB-loads/misses,branch-instructions/misses` はすべて
  `No supported events found`（`perf-probe.txt`、run `50624633941`）。
- 利用できたのは software イベントのみ: `task-clock, cpu-clock, page-faults,
  minor-faults, major-faults, context-switches`。内容はほぼ
  72–75 page faults/プロセス、context-switch は rename で ext4 66 回 vs
  tmpdskfs 11 回、unlink で ext4 36 回 vs tmpdskfs 10.5 回。
- `cycles/op` は x86 `rdtsc` を操作前後に読み、各 op で実測した
  （`perf-bench.csv`）。例: 4K read ext4 5,227 / tmpfs 2,569 / tmpdskfs 3,324
  cycles/op、create ext4 62,864 / tmpfs 21,914 / tmpdskfs 27,385 cycles/op。
  `instructions/op`、L1/L2/LLC miss、dTLB miss はこの環境では **未測定** で
  あり、数値を捏造しない。必要なら PMU を公開する runner またはベアメタルで
  別途測る必要がある。

### 設計上の L2 活用とボトルネック（コードから確定する事項）

- 構造体サイズ: `Node` 48 B、`Child` 12 B、`Extent` 24 B、`FileData` 64 B
  （inline extent 2 個を含む 1 cache line）、`Ctx` 数 KiB。
- うまく使えている点: small file の `FileData` は 1 cache line に収まり、
  連続追記は 1 extent に merge されるため warm read は hot な Ctx/FileData
  だけで完結する。`Child` は 12 B で 4 KiB chunk に 341 slot、hash table
  走査は連続アクセス。
- L2 が効きにくい点:
  - lookup のたびに Child（table）・Node（48 B pool）・NameArena の 3 つの
    離れた pool を触る。100k files で Node だけで 4.8 MB、L2 2 MiB を超え、
    random lookup は 3 stream の misses になる（PMU がないため miss 率は
    未確定）。
  - `ChunkedVec` の要素アクセスが **byte ごと・要素ごとに runtime の
    `i / slots` 除算** を通る（`chunked.rs:240-253`）。name の比較・copy・
    rehash は 1 byte ずつこの経路で、L2 line を活かせない。
  - `segments_ctx` は呼び出しごとに index 0 から extent を走査するため、
    4 KiB read ごとに先頭から再走査（E extent で O(E) / 連続 read 全体で
    O(E²)）。extent が 2 個を超えると SharedExtents の間接参照も増える。
  - `kmalloc(4104 B)`（chunk ヘッダ 8 B 付き）は標準 SLUB では 8 KiB
    object に丸められる可能性があり、4 KiB ページを 2 枚跨ぐ。実際の slab
    丸めは今回 `/proc/slabinfo` で確認していない（仮説）。
  - per-ctx lock 配列は cacheline align されていない。1 mount では 1 本
    なので問題ないが、複数 mount の hot lock が同一 line を共有し得る。
- メモリを増やさずに効く見込みの改善（未実装・未検証、コード上の作業量）:
  1. read/write の lock/Guard と ctx/files 解決を 4 KiB ごとではなく
     syscall/transfer 単位にまとめる。stats 加算も per-4K ではなく per-call に。
  2. `ChunkedVec`/NameArena を chunk slice 単位の copy/compare/hash にし、
     runtime 除算をループ外へ出す。`try_reserve` と二重 zero-fill を避ける。
  3. create の 7 回の lock/unlock を 1 回に統合し（create+mode+aux+FileData+
     Stat/Open を一括）、`iget` 直後の `ns_stat`/`ns_open`/`ns_aux` 再参照を
     廃止する。`remove_child` の二重 find、insert 後の再 hash も除去。
  4. readdir は `dctx->pos` を Rust に渡して再開位置から走査し、空 slot を
     飛ばし、名前を 1 回だけ copy する。Child に kind を持たせれば entry ごとの
     random Node access も消える。
  5. extent は append/contiguous の fast path と read cursor を持ち、
     毎回の全 extent scan をなくす。`insert_ctx` の線形 scan も binary
     search 起点に変える。
  6. benchmark 計測用の namespace counter（lookup/probe/probes_max）と
     `record_file` histogram、C の非 atomic な計測グローバルを製品経路から
     外す（計測専用ビルドに隔離する）。
 これらは Node/Child/Extent/FileData のサイズや、backing file をやめる
  アーキテクチャ変更を含まない。後者（direct page-cache 化・1 copy 化）は
  Phase 1 の範囲を超えるので、性能上限は別途判断する。

## 10. 何が不要な処理として残っているか（コードから確定）

- **read 1 syscall あたり 4 KiB ごと**: ctx lock/unlock 1、backing
  `kernel_read()` 1、2 copy、extent lookup 1 回以上、stats 更新。
- **write 1 syscall あたり 4 KiB ごと**: ctx lock/unlock 1、2 copy
  （user→kbuf→backing page cache）、overwrite は lookup、append は
  全 extent の線形 split/overlap scan と merge、dense_alloc の global bump。
  1 MiB write で 256 回。
- **create**: 7 回の lock/unlock（ns_create, ns_set_mode, new_file,
  ns_set_aux, iget 内 ns_stat/ns_open/ns_aux）、name の二重 zero+write、
  入力 hash と stored-name hash の二重計算、table 再構築。
- **unlink/evict**: unlink 内で find を 2 回、Knuth shift 中の name 再 hash、
  evict での `record_file` histogram と `truncate_inode_pages_final`。
- **readdir**: 空 slot を含む table 容量全走査、entry ごとの `nodes.get`、
  name の 2 回 copy、`dctx->pos` 無視の先頭再走査。
- **open/stat warm**: Rust 呼び出し 0（不要処理はないが、逆に FS 本体の
  実装性能が出る測定ではない）。
- 計測用の `Cell` counter 更新は lookup ごとに 3–4 回走っており、計測ビルド
  以外では不要。

## 11. 適用限界

- GitHub-hosted runner は job ごとに CPU が異なり（本評価でも 4 種類）、
  同一 runner 内の比較以外は絶対値を混ぜられない。
- ハードウェア PMU がないため L1/L2/LLC/TLB miss と instructions/op は
  未測定。rdtsc cycles/op は TSC 基準で、`rdtsc` 自体の数十 cycle を含む。
- ext4 は loop image 上の mount（host の page cache/loop を経由）。raw
  block device の ext4 ではない。tmpfs は RAM のみで disk I/O は 0。
- 1M files の scale は 1 反復のみ。readdir は 1 回の `readdir` で読める
  範囲の計測で、複数 `getdents` の O(N·k) はコードから推定（未計測）。
- cold は `drop_caches` による。tmpfs では data page が RAM に残るため
  cold は metadata のみ。
- workload は offline cache/store を host に置いた。pnpm の store 配置・
  npm の network・Cargo の target dir 条件を変えると結果は変わる。
- 高並列の create/read/write は 1 mount の結果。複数 mount を同じ module
  で同時に走らせた場合の per-ctx lock の効果は今回測っていない。
- tmpdskfs の metadata は永続化しない（checkpoint なし）。disk usage/
  write amp は durability を保証する FS との比較ではなく、CI ephemeral
  workspace の条件での比較である。

## 12. FS 本体最適化の実装と A/B（2026-12-20 後半）

§1–§11 の baseline に対し、FS 本体の **不要な処理の削除** を行った。
範囲は checkpoint / clone / Lazy Restore を除く通常 writer mount の
namespace と data path のみ。A/B は baseline と同じ suite を使い、各 run
内の ext4 / tmpfs / tmpdskfs 比を主に読む（job ごとに CPU が異なるため）。

### 実行 ID

| 区分 | run | commit | suite |
|---|---|---|---|
| baseline | `50624866626` / `50624633941` / `50625074101` | `b67de91` 系 | micro / read,perf,scale,memory,workloads / disk |
| 最適化後（最終） | `50633605467` | `fa3ea36` | micro / read / perf / counters / scale / memory / disk / workloads / pnpmprobe (10 reps) / arm64-pmu |
| vfs-probe 回帰 | `50633602781` | `fa3ea36` | x86_64 module build + mount/I/O/clone/lifecycle/sendfile/range tests |

`fa3ea36` は data path range 化、namespace 改善、splice callback、PMU 用
独立 engine bench、および stress で見つかった同一 directory rename の
rehash バグ修正を含む最終 commit。集約は `results/fs-body/`（最適化後）と
`results/fs-body/baseline/`（baseline）。

### 12.1 削除・変更した処理

- **data path の range 化**: `read_iter`/`write_iter` は syscall 範囲全体を
  Rust の短い lock 内で extent snapshot / 新規 dense extent 割当だけ行い、
  lock を解放してから backing file へ `vfs_iter_read`/`vfs_iter_write` を
  呼ぶ。caller の `iov_iter` へ直接 copy するため 4 KiB bounce `kbuf` と
  user -> kbuf -> backing の二重 copy を削除した。write は成功 write 分だけ
  commit し、size 更新は syscall ごとに 1 回。LRU mode は従来経路へ
  `-EOPNOTSUPP` で fallback する。
- **namespace**: create + mode + aux + open + file handle 割当を 1 回の
  per-mount lock に統合。`ChunkedVec` に byte range の read/write/append/
  slice、`NameArena` に bulk cmp/get/hash/append/slice を追加。extent の
  append/contiguous fast path を追加。readdir に `dctx->pos` 由来の開始
  slot を渡し、slot 全走査・先頭からの再走査・name の二重 copy を削除。
  `Child` の既存 12 B 内に kind を cache し（sizeof assert 付き）、readdir の
  1 entry ごとの Node pool random access を削除。remove の二重 find/hash と
  evict の `record_file` histogram、kernel build の namespace counters、
  C の非 atomic timing グローバルを外した。
- **sendfile/splice**: pnpm の copyFile は cross-fs `copy_file_range` が
  EOPNOTSUPP のため `sendfile` に進むが、tmpdskfs が splice callback を
  持たず EINVAL になり user read/write へ fallback していた。`.splice_read
  = filemap_splice_read` / `.splice_write = iter_file_splice_write` を追加し、
  6,838 回の sendfile が成功するようにした（vfs-probe で両方向を検証）。
- **stress で見つけた rename バグ修正**: pnpm の stress で、同じ directory
  内の rename が `child_reserve` の table rehash を誘発するとき、rehash 前の
  slot 位置を再利用して別 entry を消してしまう競合があった。old slot を
  rehash 後に再解決するよう修正し、deterministic な regression test
  （`rename_same_dir_survives_table_rehash`）を追加した。このバグは name
  arena の二重 free から free-list cycle を作り、`NameArena::alloc` の
  infinite loop と hung task、`rm -rf` の失敗、pnpm の遅延/ENOENT を
  引き起こしていた。修正後は pnpmprobe 10 reps × 3 fs × clean/strace の
  60 回が全て成功した（`results/fs-body/pnpm-stress.txt`）。
- 回帰テスト追加: name bulk/hash、chunk 境界、extent append、readdir の
  kind/resume、rename rehash、vfs-probe の 80 disjoint extents range I/O、
  sendfile。

#### 1 MiB data path counters（`fs_body_eval.sh counters`、3 反復中央値）

| op | locks | extents | backing_calls | copy_events | copy_bytes | bounce_bytes | temp_alloc_bytes |
|---|---:|---:|---:|---:|---:|---:|---:|
| read before → after | 256 → 1 | 256 → 1 | 256 → 1 | 512 → 1 | 2,097,152 → 1,048,576 | 1,048,576 → 0 | 0 → 0 |
| write before → after | 256 → 1 | 256 → 1 | 256 → 1 | 512 → 1 | 2,097,152 → 1,048,576 | 1,048,576 → 0 | 0 → 0 |
| create before → after | 280 → 20 | 256 → 2 | 256 → 1 | 512 → 1 | 2,097,152 → 1,048,576 | 1,048,576 → 0 | 0 → 0 |

create の locks/extents には bench 側のファイル準備・検証の操作も含む
（file data の 1 MiB 分は read/write と同じく 1 回）。**backing/file copy は
1 MiB あたり 1 回・1 MiB、bounce buffer 0** になった。

### 12.2 通常操作・サイズ（run `50633605467`、3 反復中央値）

10k × 4 KiB、1 thread。tmpdskfs の mean ns と、同じ run 内の ext4/tmpfs 比。
括弧は baseline（run `50624633941`/`50624866626`）の比。

| op | tmpdskfs ns | R/ext4 | R/tmpfs |
|---|---:|---:|---:|
| create | 9,401 | 0.45 (0.44) | 1.15 (1.19) |
| stat | 1,739 | 0.98 (1.00) | 1.00 (1.02) |
| open+close | 2,639 | 0.98 (0.97) | 1.01 (1.00) |
| read 4K (pread) | 1,366 | 0.65 (0.61) | 1.21 (1.20) |
| read_path | 4,235 | 1.07 (1.10) | 1.12 (1.15) |
| write 4K | 1,881 | 0.79 (0.72) | 1.60 (1.89) |
| readdir (156 entries/dir) | 20,473 | 0.41 (0.64) | 0.41 (0.99) |
| rename | 4,861 | 0.22 (0.20) | 0.98 (0.95) |
| unlink | 3,515 | 0.28 (0.29) | 0.64 (0.69) |

小ファイル metadata は baseline と同水準（tmpdskfs > ext4、tmpfs と同等〜やや速い）。
4K write の tmpfs 比は 1.89 → 1.60 に改善した。readdir は 0.64 → 0.41
（tmpfs 比 0.99 → 0.41）に改善した。

#### サイズ sweep（create / read / write、tmpdskfs ns と比。括弧は baseline）

| size | op | tmpdskfs ns | R/ext4 (before) | R/tmpfs (before) |
|---:|---|---:|---:|---:|
| 64 B | create | 7,469 | 0.30 (0.29) | 0.91 (0.95) |
| 64 B | read | 976 | 0.52 (0.48) | 0.99 (1.08) |
| 64 B | write | 1,434 | 0.69 (0.65) | 1.55 (1.77) |
| 4 KiB | create | 9,532 | 0.55 (0.54) | 1.17 (1.22) |
| 4 KiB | read | 1,302 | 0.61 (0.58) | 1.10 (1.22) |
| 4 KiB | write | 1,701 | 0.71 (0.70) | 1.43 (1.87) |
| 64 KiB | create | 20,923 | 0.74 (1.85) | 0.71 (1.89) |
| 64 KiB | read | 5,498 | 0.91 (3.05) | 0.74 (2.32) |
| 64 KiB | write | 6,230 | 1.03 (3.38) | 0.90 (2.90) |
| 1 MiB | create | 197,447 | 0.88 (3.39) | 0.57 (2.10) |
| 1 MiB | read | 74,655 | 0.86 (4.66) | 0.63 (1.91) |
| 1 MiB | write | 35,021 | 0.76 (9.11) | 0.39 (3.28) |
| 16 MiB | create | 3,000,682 | 0.99 (3.65) | 0.52 (2.12) |
| 16 MiB | read | 1,306,686 | 0.99 (4.33) | 0.67 (1.97) |
| 16 MiB | write | 1,165,334 | 1.00 (4.61) | 0.58 (2.86) |

64 KiB 以上で 1.9–9.1× ext4 / 1.9–3.3× tmpfs だったのが、64 KiB–16 MiB で
ext4 と同等〜やや速く（0.74–1.03×）、tmpfs より速い（0.39–0.90×）水準に
なった。64 B–4 KiB は baseline と同じく ext4 より速く、read は tmpfs と同等、
write は tmpfs の 1.4–1.6×（baseline 1.8–1.9×）に改善。

### 12.3 read suite（run `50633605467`、3 反復中央値）

64 MiB（8×8 MiB）と 4096×4 KiB。括弧は baseline の R/ext4、R/tmpfs 比。

| mode | ext4 | tmpfs | tmpdskfs | R/e (before) | R/t (before) |
|---|---:|---:|---:|---:|---:|
| 64 MiB cold preopen (ms) | 7.33 | 1.10 | 6.10 | 0.83 (1.00) | 5.56 (5.64) |
| 64 MiB cold path (ms) | 4.93 | 1.09 | 5.22 | 1.06 (1.00) | 4.79 (5.76) |
| 64 MiB warm preopen (ms) | 0.81 | 1.09 | 0.59 | 0.73 (1.49) | 0.54 (1.15) |
| 64 MiB warm path (ms) | 0.82 | 1.06 | 0.60 | 0.73 (1.49) | 0.56 (1.17) |
| 4K files cold preopen (ms) | 0.021 | 0.001 | 0.003 | 0.14 (0.12) | 3.72 (3.65) |
| 4K files warm preopen (ms) | 0.001 | 0.001 | 0.001 | 0.87 (0.81) | 0.93 (0.91) |
| 4K files warm path (ms) | 0.002 | 0.002 | 0.002 | 0.93 (0.86) | 0.95 (0.94) |

warm 大ファイル read は baseline の ext4 1.49×遅い → 0.73×（約 1.4×速い）に
逆転した。cold 大ファイルは disk 律速で ext4 と同程度（0.83–1.06×）、
cold 小ファイルは baseline どおり ext4 より速い。

### 12.4 ファイル数スケール（run `50633605467`）

64 B files、tree、1 thread（1k/10k/100k は 2 反復、1M は 1 反復）。
readdir は ns/entry、その他は mean ns。

| op / n | tmpdskfs | ext4 | tmpfs | R/ext4 (before) | R/tmpfs (before) |
|---|---:|---:|---:|---:|---:|
| readdir 1k | 183 ns/e | 392 ns/e | 244 ns/e | 0.47 (0.79) | 0.75 (1.44) |
| readdir 10k | 154 ns/e | 340 ns/e | 243 ns/e | 0.45 (1.06) | 0.63 (0.81) |
| readdir 100k | 109 ns/e | 276 ns/e | 310 ns/e | 0.39 (1.47) | 0.35 (0.74) |
| readdir 1M | 92 ns/e | 256 ns/e | 299 ns/e | 0.36 (2.37) | 0.31 (1.03) |
| create 1M | 7.81 µs | 51.19 µs | 8.21 µs | 0.15 (0.11) | 0.95 (0.98) |
| read 1M | 0.98 µs | 6.43 µs | 0.96 µs | 0.15 (0.35) | 1.02 (0.79) |
| rename 1M | 5.30 µs | 53.52 µs | 5.28 µs | 0.10 (0.10) | 1.00 (1.24) |
| unlink 1M | 3.89 µs | 34.27 µs | 5.70 µs | 0.11 (0.15) | 0.68 (1.00) |

1M readdir は baseline の 337 ns/e・ext4 の 2.37×遅いから 92 ns/e・ext4 の
0.36×（約 2.8×速い）に改善。Node/Table/Name の per-entry copy と Node random
access を削除した効果。1M のその他 metadata は tmpfs と同等か速く、
ext4 より 6–10×速い。

### 12.5 並列度（run `50633605467`、16 threads、4 vCPU）

speedup は `threads / mean_ns` の T1 比。括弧は baseline。

| op | tmpdskfs T16 ns | tmpdskfs speedup (before) | ext4 speedup | tmpfs speedup |
|---|---:|---:|---:|---:|
| create | 42,060 | 3.67 (2.52) | 6.16 (6.72) | 5.39 (5.00) |
| read | 4,465 | 4.99 (4.09) | 5.92 (6.98) | 5.02 (9.23) |
| write | 11,173 | 2.64 (4.94) | 4.27 (5.08) | 5.76 (10.27) |
| rename | 19,369 | 3.96 (8.36) | 7.02 (9.10) | 4.24 (5.22) |
| unlink | 12,069 | 4.87 (7.43) | 5.21 (4.55) | 4.90 (5.02) |

create は 2.52× → 3.67×、read は 4.09× → 4.99×、unlink は 7.43× → 4.87×
（ext4 4.21×、tmpfs 4.90× と同程度）。read は lock 保持時間を backing I/O/copy
の外に出した効果。create/write/rename の T16 倍率はなお tmpfs/ext4 より低く、
1 mount の全 file が 1 本の backing file を共有することと per-mount mutex の
直列化が残る（T16 write 11.2 µs vs tmpfs 3.4 µs / ext4 8.7 µs）。
baseline との差は runner CPU の変動も含むため倍率を主に見る。

### 12.6 cgroup メモリ予算（run `50633605467`、200 MB 分、4 threads、2 反復）

| limit | ext4 | tmpfs | tmpdskfs (before) |
|---|---:|---:|---:|
| 128M | 10.27 s (2/2) | 0/2 OOM | **1.64 s** (4.67 s) |
| 256M | 8.84 s (2/2) | 0.41 s (2/2) | **2.06 s** (4.08 s) |
| 512M | 1.83 s (2/2) | 0.41 s (2/2) | **0.98 s** (1.16 s) |
| 1G | 1.75 s (2/2) | 0.41 s (2/2) | **0.44 s** (0.66 s) |
| 4G | 1.19 s (2/2) | 0.41 s (2/2) | **0.45 s** (0.66 s) |

tmpdskfs は全条件で 2/2 完走。128M で ext4 の約 6.3×速い（baseline 2.3×）。
peak は 128M 131 MB、256–512M 262–268 MB、1G/4G 269 MB（baseline 268 MB）
で、追加 DRAM はない。256M の tmpdskfs は min 1.46 / max 2.66 s と振れが大きい。

### 12.7 ディスク使用・write amp（run `50633605467`、3 反復中央値）

| pattern | fs | logical | df/image delta | physical write create | write amp | unlink write |
|---|---|---:|---:|---:|---:|---:|
| 50k × 64B | ext4 | 3.20 MB | 219 MB | 232 MB | 72.6× | 28.4 MB |
| | tmpfs | 3.20 MB | 204.8 MB RAM | 0.12 MB | — | 0.11 MB |
| | tmpdskfs | 3.20 MB | 3.20 MB | 3.35 MB | 1.05× | 0.10 MB |
| 20k × 4K | ext4 | 81.9 MB | 87.9 MB | 88.1 MB | 1.075× | 11.8 MB |
| | tmpfs | 81.9 MB | 81.9 MB RAM | 0.11 MB | — | 0.11 MB |
| | tmpdskfs | 81.9 MB | 81.9 MB | 82.1 MB | 1.002× | 0.10 MB |
| 64 MiB | ext4 | 67.1 MB | 67.1 MB | 67.3 MB | 1.003× | 0.25 MB |
| | tmpdskfs | 67.1 MB | 67.1 MB | 67.2 MB | 1.002× | 0.10 MB |

baseline と同等で退行なし（direct write は dense pack を維持）。物理
write は runner の background I/O が乗るため（別 run で 1 rep に 15.9 MB の
外乱を観測）、最終 run は 3 rep とも 3.3–3.4 MB に揃った値を使った。
unlink 後も backing が残る性質は変わらない。

### 12.8 実 workload と pnpm の内訳

run `50633605467`（commit `fa3ea36`、3 反復中央値）。

| workload | ext4 | tmpfs | tmpdskfs | 備考 |
|---|---:|---:|---:|---|
| npm ci | 1.52 s | 1.49 s | 1.50 s | 3/3 成功、sys 0.81/0.65/0.71 s |
| pnpm install | 0.17 s | 0.13 s | **0.17 s** | 3/3 成功、sys 0.32/0.21/0.29 s（baseline tmpdskfs 0.63 s） |
| cargo OSS（build+test 含む） | 18.79 s | 18.68 s | 18.88 s | 3/3 成功、sys 8.38/8.23/8.57 s |

cargo/npm は同等。pnpm は baseline 0.63 s vs ext4 0.15 s（4.2×遅い）から
0.17 s vs ext4 0.17 s（同等、tmpfs 0.13 s の 1.3×）へ改善した。
制御された `pnpmprobe`（WORK store 再利用、offline、10 反復、全 60 run 成功）:

| fs | clean wall s | user/sys s | strace wall s | sendfile | read / write | copy_file_range failures |
|---|---:|---:|---:|---:|---:|---:|
| ext4 | 0.155 | 0.08 / 0.305 | 1.125 | 6,838 | 692 / 54 | 3,419 |
| tmpfs | 0.110 | 0.08 / 0.20 | 1.100 | 6,838 | 692 / 54 | 3,419 |
| tmpdskfs | **0.150** | 0.075 / 0.29 | 1.110 | **6,838** | **692 / 54** | 3,419 |

- **baseline の >4× の主因 1**: tmpdskfs は per-4K に lock/backing call/copy を
  繰り返し（1 MiB で 256 回、bounce copy 1 MiB）。data path range 化で
  backing call/copy event を 256→1、copy bytes を 2 MiB→1 MiB に削減し、
  clean wall を 0.63→0.41 s に短縮した。
- **主因 2**: pnpm の copyFile は cross-fs `copy_file_range` が全 FS で失敗
  した後の `sendfile` も tmpdskfs では splice callback 不在で失敗し、user
  read/write fallback（約 16k read + 12k write）になっていた。splice 追加で
  tmpdskfs も sendfile 6,838 回成功・read/write 692/54 回となり、syscall
  分布は ext4/tmpfs と一致した。data counters は locks 32,534 / extents
  9,284 / backing calls 4,899 / copy 77.55 MB / bounce 0（splice 前は
  locks 55,650 / extents 24,692 / backing calls 12,604）。
- **主因 3（stress で発見）**: 同一 directory で table rehash を伴う rename
  が rehash 前の slot を再利用して別 entry を破壊していた。directory table の
  不整合と NameArena の free-list cycle を生み、`NameArena::alloc` の
  infinite loop（hung task）、`rm -rf` の失敗、pnpm の ENOENT/遅延を起こして
  いた。`fa3ea36` で rehash 後に old slot を再解決するよう修正し、回帰
  テストを追加。stress 10 reps の全 60 run が成功し、clean wall も 0.15 s
  に安定した（`results/fs-body/pnpm-stress.txt`）。この修正前は strace で
  1 回 ENOENT を観測し、repetition を増やすと hung task が出ていた。

### 12.9 arm64 PMU と独立 engine benchmark（run `50633605467`）

- x86_64 GitHub-hosted runner は `/sys/bus/event_source/devices` に CPU PMU が
  なく hardware events は全て失敗（§9 の再確認）。一方 `ubuntu-24.04-arm`
  （Neoverse-V3, 4 vCPU）では root で `armv8_pmuv3_0` が利用可能で、
  `perf stat` は cycles/instructions/cache-references/cache-misses/
  L1-dcache-loads/L1-dcache-load-misses/branch-instructions/branch-misses を
  取得できた。`perf_event_paranoid=4` のため **root で実行**する必要がある
  （非 root では全 event が FAIL）。実際の engine run で LLC-loads/
  LLC-load-misses/L1-icache-load-misses/dTLB-loads/dTLB-load-misses は
  `<not supported>` となり、これらの miss 率は未測定。`cache-misses` は
  観測上 `L1-dcache-load-misses` と同値で、汎用 cache-misses が L1D refill に
  対応していた。
- 独立 engine benchmark `experiments/rust-fs/crates/tmpdskfs-engine-kernel/examples/ns_pmu.rs`
  は VFS を介さず `KernelNamespace` + `ChunkedVec`（module と同じ storage）で
  build/lookup/readdir を実行する。`cargo build --release ... --example ns_pmu`
  （`RUSTFLAGS='--cfg kernel_build'` で counters を外す）を arm64 で perf stat。

| n | op | ns/op | cycles/op | instr/op | L1 loads/op | L1 misses/op | L1 miss % |
|---:|---|---:|---:|---:|---:|---:|---:|
| 10k | build | 323.5 | 1,303 | 3,055 | 1,076 | 7.28 | 0.68 |
| 10k | lookup | 56.1 | 186 | 451 | 103.7 | 2.09 | 2.02 |
| 10k | readdir | 20.6 | 68.6 | 138 | 22.1 | 0.03 | 0.15 |
| 10k | readdir (Node touch) | 24.3 | 80.5 | 169 | 27.4 | 0.83 | 3.02 |
| 100k | lookup | 125.7 | 414 | 471 | 102.3 | 3.11 | 3.04 |
| 100k | readdir | 21.2 | 70.5 | 147 | 22.1 | 0.02 | 0.08 |
| 100k | readdir (Node touch) | 44.3 | 147 | 179 | 27.3 | 1.02 | 3.74 |
| 1M | build | 549.9 | 1,815 | 2,943 | 998 | 10.6 | 1.06 |
| 1M | lookup | 372.5 | 1,227 | 493 | 110.2 | 4.74 | 4.30 |
| 1M | readdir | 18.6 | 56.0 | 127 | 20.5 | 0.002 | 0.01 |
| 1M | readdir (Node touch) | 85.7 | 278.8 | 159 | 25.6 | 2.21 | 8.64 |

- **Node/Table/NameArena の配置**: lookup は table slot・Node pool・NameArena の
  3 本の独立 stream を触るため、10k（L2 内）で 2.09 L1 miss/op、100k で
  3.11、1M で 4.74 と working set に比例して増える（1M で 372 ns/op）。
  一方 readdir は `Child.kind` を既存 12 B slot に cache したことで、Node
  random access を消した。旧方式を模した `readdir_nodes`（1 entry ごとに
  `stat` で Node を引く）では 1M で 85.7 ns/e・2.21 L1 miss/e だったのが、
  cached kind では 18.6 ns/e・0.002 L1 miss/e になり、1 entry あたり
  ~67 ns の削減になる。Child は sizeof <= 12 assert を維持し追加 DRAM はない。
  inline name 化や Child 拡張は table を 16 B/entry 以上に増やし DRAM を
  増やすため、今回の測定では採用しなかった。lookup の 3 stream は順当な
  残課題だが、通常操作の lookup は ext4 より速く、改修は memory layout の
  追加投資として別途判断する。LLC/dTLB はこの PMU で unsupported なので、
  L2/LLC/TLB miss 率の数値は出さない。

### 12.10 残課題・限界

- **mmap page-cache path は未最適化**: `read_folio`/`writepages` は従来の
  `tmpdskfs_read`/`tmpdskfs_write`（4 KiB buffer、extent lookup、per-page lock）を
  使う。今回の direct range 化は `read_iter`/`write_iter` と splice 経由の
  buffered I/O のみ。mmap 多用 workload は追加余地がある。
- **data は依然 backing file の page cache 経由**: 1 copy への削減で warm
  大ファイルは ext4 同等〜tmpfs 比 0.39–0.90× になったが、tmpfs のような
  direct page-cache FS ではない。cold I/O は disk 律速で ext4 と同等。
- **並列 create/write/rename の scaling**: T16 倍率は create 3.67×、write
  2.64×、rename 3.96× で、read/unlink/stat は tmpfs/ext4 と同程度まで改善。
  単一 backing inode と per-mount mutex の直列化が残る（pnpm の wall は
  修正後 ext4 と同等なので、主な pnpm 課題は解消済み）。
- **耐久性・回収**: baseline と同じく metadata は揮発（checkpoint なしの
  writer mount はクラッシュ復旧なし）、unlink は backing の data bytes を
  解放しない。write amp は小ファイルで ext4 の 72.6× に対し 1.05× だが、
  durability を要求する比較ではない。
- **PMU の適用限界**: x86 hosted runner は PMU なし。arm64 は root で
  armv8_pmuv3_0 の cycles/instructions/L1D/branch のみ実測でき、LLC/dTLB は
  unsupported。engine benchmark は VFS を含まない independent engine の
  結果であり、VFS/syscall を含む end-to-end の miss 率ではない。
- **sendfile/strace と pnpm**: splice_read は tmpdskfs source の sendfile で
  page cache を使う。pnpmprobe 10 reps は全 60 run 成功で、以前の strace
  ENOENT と hung task は rename rehash バグに由来していた。修正と regression
  test を fa3ea36 に含む。
- **run 間の比較**: 最適化後の run は 1 つの run（`50633605467`）で主な suite
  を揃えたが、baseline とは runner CPU が異なる。絶対値の比較ではなく
  同一 run 内の ext4/tmpfs 比と、baseline の比との変化を読む。

## 13. 追加ラウンド: 並列・mmap・layout・memory/disk の計測（2026-12-20/21）

baseline を `fa3ea36`（results は `651eb87` / `results/fs-body/baseline-fa3ea36/`）
に固定し、FS 本体性能（通常 writer mount、checkpoint/clone なし）だけを
継続した。範囲は (1) 並列性・共有状態の監査、(2) mmap の
`read_folio`/`writepages`、(3) CPU cache/metadata layout（arm64 PMU）、
(4) メモリ・ディスク計測の精緻化。各変更は独立に A/B し、メモリを増やす
layout は採用しなかった。

### 実行 ID

| 区分 | run | commit | suite |
|---|---|---|---|
| 基準（このラウンドの baseline） | `50633605467` | `fa3ea36` | micro/read/perf/counters/scale/memory/disk/workloads/pnpmprobe/arm64-pmu（`baseline-fa3ea36/`） |
| mmap 変更前スナップショット | `50637046773` | `4ed5d1f` | mmap（128×64 KiB, 3 reps） |
| par 変更前スナップショット | `50637330521` | `d1b383b` | par（T=1..16, 2 reps） |
| 最終（このラウンド） | `50641011374` | `f24fded` | 全 suite（micro/read/perf/counters/scale/memory/disk/workloads/pnpmprobe 10 reps/arm64-pmu/par/mmap） |
| vfs-probe 回帰 | `50641008523` | `f24fded` | module build + mount/I/O/clone/lifecycle/range/sendfile テスト成功 |

### 13.1 実装・計測の変更

- **評価用 counters / lock 待ちの gating（R4/M1/M4）**: `tmpdskfs_stats_enable`
  module param（既定 0）を追加し、`kfs_stat_*` と lock contended/wait 計測を
  C 側でだけ有効化した。通常 path では global atomic を更新しない。Rust から
  C の static を参照すると module load が `Unknown rela relocation: 9` で
  失敗したため、Rust は従来どおり `kfs_stat_extent()` を呼び、gate は C 内で
  行う（`c876cee`）。未使用の hot `CtxStats` 更新も削除。counters/par/
  pnpmprobe suite だけが明示的に有効化する。
- **mmap direct range path（R4/M4）**: `read_folio`/`writepages` は LRU
  fallback を残しつつ、dense store では `tmpdskfs_read_segments` /
  `tmpdskfs_write_prepare` / `tmpdskfs_write_commit` を再利用する
  `tmpdskfs_read_kbuf_direct` / `tmpdskfs_write_kbuf_direct` を使う。
  backing I/O は `kernel_read`/`kernel_write` で folio/kbuf へ直接行い、
  engine lock は segment snapshot/commit の間だけ保持して解放後に I/O する。
  hole/tail/短い backing read の分だけ zero fill し、全ページ zero を廃止。
  legacy LRU は `-EOPNOTSUPP` で従来経路へ fallback。
- **metadata layout の A/B（R4/M4）**: `Child` を 16 B にして 10 B 以下の
  name を inline 化する案を実装し、独立 engine bench（`ns_pmu`）で
  10 文字 name の lookup を 164→84 ns/op、build 343→248 ns/op、readdir
  19.2→12.7 ns/e に短縮した。ただし 1M entries で割当メモリが
  108.8→115.5 MB（+6.7 MB）になり、内訳は table 50.3→67.1 MB
  （slot 12→16 B × 高水位 2×cap）に対して name arena の節約 ~10.5 MB が
  追いつかなかった。要件により不採用。12 B のまま 6 B 以下を inline 化する
  縮小案も試したが、readdir API の分岐増で lookup も 155 ns と劣化した。
  最終的に `Child` は baseline の 12 B/arena のままに戻し、`NameArena` の
  `slice_ref` を使う zero-copy の `cmp`/`cmp_range`/`get`/`hash` だけを残した
  （`f24fded`）。`ns_pmu` は割当バイト数（`mem_bytes`）も出力する。
  1M entries の割当量は baseline と同じ 108,802,048 B。
- **create metadata 統合（R4）**: create 時の mode/aux/open を
  `set_created_meta` で 1 回の node lookup にまとめた（`1c2f555`）。
- **計測の精緻化（M4/M6）**: `memrun.sh` は mount と benchmark を同じ cgroup
  内で実行し、120 ms ごとの `memory.stat` 内訳（file/kernel/slab/shmem/
  anon/dirty）と mount 前の cgroup 使用量を保存。`disk` は filesystem
  割当（image delta / df used）と物理書き込み（`/proc/diskstats`）を
  別列にした。`fs_body_par.c`（同一 file / 同一 dir / 別 dir / 別 inode の
  隔離、tmpdskfs lock contended/wait の計時区間内計測）と `fs_body_mmap.c`
  （cold/warm read, write touch, msync）を追加。

### 13.2 data-path counters（run `50641011374`, 3 reps 中央値）

stats を有効化した counters suite の 1 MiB 操作。前ラウンドと同じく、
read/write は locks 1・extents 1・backing_calls 1・copy 1 回/1 MiB・
bounce 0、create は locks 20・extents 2・backing 1。通常 run は
`tmpdskfs_stats_enable=0` で atomic を更新しない。

### 13.3 通常操作・サイズ・scale・read（同一 run 内比）

`micro-ops` の tmpdskfs mean ns と ext4/tmpfs 比（括弧は `baseline-fa3ea36`）。
run が違うため絶対値ではなく比の変化を読む。

| op | tmpdskfs ns | R/ext4 | R/tmpfs |
|---|---:|---:|---:|
| create | 3,723 | 0.43 (0.45) | 1.22 (1.15) |
| stat | 773 | 0.83 (0.98) | 1.00 (1.00) |
| open | 1,068 | 0.89 (0.98) | 0.96 (1.01) |
| read | 857 | 0.75 (0.65) | 1.08 (1.21) |
| write | 1,032 | 0.86 (0.79) | 1.22 (1.60) |
| readdir | 13,341 | 0.46 (0.41) | 0.34 (0.41) |
| rename | 1,793 | 0.16 (0.22) | 0.98 (0.98) |
| unlink | 1,238 | 0.25 (0.28) | 0.63 (0.64) |

- **サイズ**: 64 B–4 KiB は ext4 比 0.24–0.85、tmpfs 比 0.70–1.23。64 KiB は
  ext4 比 create 0.82 / read 0.95 / write 0.96（baseline 0.74/0.91/1.03）。
  16 MiB は ext4 比 0.99–1.03（baseline 0.99–1.00）で同等。今回の runner は
  1 MiB buffered write が全 FS で遅く（ext4 1.9×、tmpfs 1.4×、tmpdskfs 2.5×）、
  R/ext4 は 0.76→1.01 に見える。1 MiB write の code path は前ラウンドから
  変更していないため、ホスト差として記録する（16 MiB は 0.99）。
- **scale**: 1M files で create 3.85 µs（ext4 比 0.09、tmpfs 比 0.85）、
  stat 1.03 µs（0.90/0.94）、open 1.40 µs（0.91/0.96）、read 589 ns
  （0.13/0.91）、rename 3.17 µs（0.07/1.04）、unlink 2.45 µs（0.09/0.74）。
  1M readdir は 139.8 ns/e（ext4 比 0.65、tmpfs 比 0.45、baseline 比 0.36/
  0.31）。readdir のコードは baseline と同じで、109 MB の namespace を
  走査する memory-latency bound のため runner のメモリ遅延差が出た
  （10k/100k は 128/109 ns/e、micro readdir は絶対値・tmpfs 比とも改善）。
  前ラウンドの 1M readdir 改善（337→92 ns/e）は維持され、絶対値は 2×・
  ext4/tmpfs より速い。
- **read**: large cold 5.0 ms（ext4 比 0.87、tmpfs 比 4.53）、large warm
  0.6 ms（0.78/0.71）、small cold preopen R/ext4 0.13、small warm 0.92
  （ext4）/1.01（tmpfs）。前ラウンドの範囲を維持。

### 13.4 mmap `read_folio` / `writepages` A/B

128 files × 64 KiB = 8 MiB、3 reps 中央値（ns/page）。変更前 run
`50637046773`（`4ed5d1f`）と最終 run の比較。ext4/tmpfs の prepare は
page cache を温めるため cold read は同一条件ではない（tmpdskfs は page fault
から read_folio、ext4/tmpfs は page cache hit）。

| fs / op | 変更前 ns/page | 最終 ns/page | 比 | R/ext4 (前→後) | R/tmpfs (前→後) |
|---|---:|---:|---:|---:|---:|
| tmpdskfs cold read | 2,228.9 | 2,149.7 | 0.96 | 14.05→14.15 | 8.40→9.02 |
| tmpdskfs warm read | 270.5 | 233.2 | 0.86 | 1.76→1.73 | 1.12→1.04 |
| tmpdskfs write_touch | 2,002.2 | 1,778.3 | 0.89 | 3.56→3.18 | 1.72→1.56 |
| tmpdskfs write_msync | 18,041.9 | 30,105.5 | 1.67 | 0.25→0.34 | 657→1,108 |
| ext4 cold/warm read | 158.6 / 153.8 | 151.9 / 134.7 | 0.96 / 0.88 | — | — |
| tmpfs cold/warm read | 265.3 / 241.4 | 238.4 / 224.8 | 0.90 / 0.93 | — | — |
| ext4 write_touch / msync | 561.7 / 73,390 | 559.4 / 88,070 | 1.00 / 1.20 | — | — |
| tmpfs write_touch / msync | 1,165.7 / 27.4 | 1,141.2 / 27.2 | 0.98 / 0.99 | — | — |

- **write_touch は改善**（R/ext4 3.56→3.18、R/tmpfs 1.72→1.56）。write fault
  後の dirty 化までで、backing copy と bounce が減った効果。cold read は
  page fault + 1 回の backing `kernel_read` が支配的で、R/ext4 は大きく
  変わらない（ext4/tmpfs は prepare で既に cache がある）。
- **warm read** は page cache hit で、direct path を通らない。比はほぼ同等。
- **msync は host disk の fsync 時間に支配される**。tmpdskfs 30.1 ms vs
  変更前 18.0 ms だが、同じ run で ext4 も 73.4→88.1 ms、tmpfs は 27 ms の
  まま。ext4 比は 0.25→0.34 に改善、tmpfs 比は悪化している。writepages は
  folio ごとに lock を解放して backing へ直接書き、最後の `vfs_fsync` は
  backing image 全体の dirty page を flush するため、runner の storage
  状態に強く依存する。ここでは msync の絶対値改善は主張しない。
- `writepages`/`read_folio` の direct helper は frame size warning
  （~1 KB）があるが、機能・回帰テストは vfs-probe `50641008523` で成功。

### 13.5 arm64 PMU と独立 engine bench（`mem_bytes` 付き）

`arm64-pmu` run の独立 engine bench（`ns_pmu`、10 文字 name、1M entries）。
括弧内は `baseline-fa3ea36`。別 arm64 runner なので ns と cycles は絶対比較
せず、instructions / L1D load・miss / 割当 bytes を読む。

| op (1M) | ns/op | instructions/op | L1D loads/op | L1D misses/op | mem_bytes |
|---|---:|---:|---:|---:|---:|
| build | 388.0 (549.9) | 2,743.8 (2,942.5) | 820.1 (998.0) | 9.87 (10.57) | 108,802,048 |
| lookup | 300.8 (372.5) | 461.4 (493.4) | 82.1 (110.2) | 4.05 (4.74) | 108,802,048 |
| readdir | 17.7 (18.6) | 133.2 (126.9) | 28.5 (20.5) | 0.03 (0.002) | 108,802,048 |
| readdir_nodes | 45.2 (85.7) | 163.6 (159.3) | 30.3 (25.6) | 1.93 (2.21) | 108,802,048 |

最終 run の arm64 runner（Cobalt 200 2.0 GHz）は `perf probe` で LLC/dTLB/
L1-i も OK を返したため、最終 run のみ次の値が取れている（baseline run の
arm64 runner では unsupported で、A/B は不可。値は multiplexed の
perf 補正値で、build 分を差し引いた per-op）:

| op (1M, 最終 run) | LLC loads/op | LLC misses/op | LLC miss % | dTLB loads/op | dTLB misses/op | dTLB miss % |
|---|---:|---:|---:|---:|---:|---:|
| lookup | 2.56 | 2.31 | 90.3% | 91.4 | 3.62 | 3.96% |
| readdir | ~0.00 | ~0.00 | — | 27.6 | 0.024 | 0.09% |
| readdir_nodes | 0.54 | 0.47 | 87.9% | 28.5 | 1.75 | 6.15% |

- zero-copy `NameArena` 比較で lookup の L1D load が 25% 減り、L1 miss も
  4.74→4.05/op に減った。割当メモリは 10k/100k/1M で
  999,424 / 12,156,928 / 108,802,048 B と baseline 12 B layout と同一。
- lookup は L1D load 82/op のうち 4.05 が L1 miss、LLC load 2.56 のうち
  2.31 が LLC miss（90%）で DRAM まで届く。dTLB は 91.4 load/op、
  miss 3.62/op（4.0%）。readdir は L1D 28.5 load/op・miss 0.03/op と
  ほぼ L1/L2 内で、dTLB miss も 0.024/op（0.09%）。readdir_nodes は
  Node pool を引くため LLC miss 0.47/op、dTLB miss 1.75/op（6.15%）に増える。
- readdir 経路は baseline と同一実装（inline layout は不採用）で、1M の
  ns/op は 17.7 vs 18.6 とほぼ同等。命令数 +5%・L1D load の差は runner と
  PMU の変動範囲として扱う。lookup と build の削減が主効果。
- baseline run の arm64 runner は LLC/dTLB/L1i が `<not supported>` で
  あった（`baseline-fa3ea36/pmu-arm64-unsupported.txt`）。最終 run は
  `pmu-arm64-unsupported.txt` が空で、全 event を取得している。
- x86 runner は hardware PMU なし。L2 miss 率は計測していない。

### 13.6 並列性・共有状態の監査（par suite）

`fs_body_par.c` で T=1,2,4,8,16、100 iters、64 KiB、tmpdskfs は計時区内の
`tmpdskfs_lock_stats`（contended/wait_ns）も取得。run `50641011374`。

| mode | tmpdskfs T1 ns | tmpdskfs T16 ns | ext4 T16 ns | tmpfs T16 ns | tmpdskfs T16 lock 状態 |
|---|---:|---:|---:|---:|---|
| same_file_read | 3,034 | 4,827 | 4,011 | 6,735 | cont 335 / wait 20.8 µs |
| same_file_write | 3,167 | 9,919 | 10,189 | 44,930 | cont 1 / wait 0.1 µs |
| same_file_write_off | 3,170 | 9,345 | — | — | cont 3 / wait 0.6 µs |
| diff_inode_read | 3,021 | 4,628 | 3,897 | 5,956 | cont 372 / wait 28.9 µs |
| diff_inode_write | 3,338 | 12,586 | 3,660 | 8,196 | cont 1 / wait 0.2 µs |
| same_dir_create | 6,220 | 15,836 | 298,039 | 21,161 | cont 0 / wait 0 |
| diff_dir_create | 5,073 | 7,395 | 29,681 | 8,167 | cont 948 / wait 702 µs |
| same_dir_rename | 4,791 | 12,048 | 344,496 | 20,870 | cont 0 / wait 0 |
| diff_dir_rename | 4,345 | 6,251 | 51,379 | 6,712 | cont 764 / wait 388 µs |
| same_dir_unlink | 3,451 | 5,221 | 88,238 | 8,256 | cont 11 / wait 1.1 µs |
| diff_dir_unlink | 3,413 | 4,254 | 14,380 | 5,022 | cont 1,054 / wait 370 µs |

監査結果:

- **per-mount ctx mutex（`tmpdskfs_ctx_locks[ctx]`）**: namespace と extent
  allocation を守る。別 dir の metadata（create/rename/unlink）だけが
  これに直列化され、T16 で cont 764–1,176 / wait 0.37–0.78 ms（全 1,600
  ops の合計、平均 ~0.25–0.49 µs/op）。mean は 4.3–7.4 µs で、同じ run の
  ext4（14–51 µs）より速く、tmpfs（5.0–8.2 µs）と同程度。ctx mutex は
  主要ボトルネックではない。
- **同一 dir の metadata**: VFS の parent inode lock により tmpdskfs の ctx
  lock は cont 0。tmpdskfs は ext4 の 1/10–1/20 の mean で、VFS 直列化の
  範囲では改善余地が小さい。
- **write の T16 劣化**: same_file と diff_inode がどちらも T1 の約 3–4 倍の
  mean になり、ctx lock の cont/wait はほぼ 0（1–3 回、<0.6 µs）。単一
  backing inode（1 mount = 1 backing image）への host FS inode lock が
  原因で、tmpdskfs の ctx mutex ではない。ext4 も同じ T16 劣化を示し、
  backing layout を変えずに shard するのは Phase 1 の範囲外。
- **read**: T16 で 4.6–4.8 µs（ext4 3.9–4.0、tmpfs 6.0–6.7）。extent
  snapshot の lock は cont 300–460 回 / wait 21–29 µs と小さく、backing
  read は lock 外。並列 read は ext4 と同程度まで改善済み。
- **chunk registry（`tmpdskfs_chunk_lock`）と global/retired lock**: chunk の
  allocate/free と mount/context 管理のみで、per-I/O path では取らない。
  ctx mutex は mount ごとに独立、共有しているのは chunk pool と backing
  image だけ。hot path の counters/lock wait atomic は既定で無効化した。
- 結論: 追加の lock 分割（namespace/data lock 分離や per-dir shard）は
  今回の測定では ctx lock wait が小さいため見送り。残る縮小は単一 backing
  inode のホスト FS 直列化で、backing layout の変更を伴う別フェーズ。

### 13.7 メモリ予算の測定範囲と内訳

`memrun.sh` を変更し、mount と benchmark を同じ cgroup v2 内で実行。
memory.max は 128M/256M/512M/1G/4G、200 MB 分（50k × 4 KiB）を 4 threads、
2 reps。結果（median、成功数）:

| limit | ext4 | tmpfs | tmpdskfs |
|---|---:|---:|---:|
| 128M | 13.96 s (2/2) | OOM rc=137 (0/2) | **1.21 s (2/2)** |
| 256M | 12.29 s (2/2) | 0.58 s (2/2) | 1.20 s (2/2) |
| 512M | 6.68 s (2/2) | 0.58 s (2/2) | 0.80 s (2/2) |
| 1G | 2.33 s (2/2) | 0.59 s (2/2) | 0.81 s (2/2) |
| 4G | 1.82 s (2/2) | 0.58 s (2/2) | 0.71 s (2/2) |

- **269 MB peak の意味**: 1G/4G の tmpdskfs peak は ~269.5 MB で、内訳は
  `memory.stat` の file 200.0 MB（backing image の dirty page cache が
  200 MB 分）＋ kernel 66 MB（slab 65.6 MB）＋ anon 2.4 MB。128M の peak は
  cgroup 上限の 131,072 KB で、tmpdskfs は上限内で reclaim/throttle して完走
  した（file 67.4 MB、kernel 60.8 MB）。「128M の peak が 269MB」ではなく、
  余裕のある limit での peak が 269MB である。
- mount 前の cgroup 使用量（`cg_before_kb`）は ~1.5–1.8 MB、128M の tmpfs
  OOM は 0/2。root cgroup の `memory.current` は runner の cgroup namespace
  内で 0 を返すため root 列は 0 として記録し、ホスト側は `/proc/meminfo`
  （15 GiB 中 ~1.1 GiB 使用）で確認する。mount・backing page cache・
  benchmark は同じ cgroup 予算に入っているので、3 FS は同じ総メモリ予算で
  比較できている。
- 前ラウンドの baseline 測定も mount を cgroup 外に置いていたが、backing
  write は benchmark process 文脈で行われ page cache は元々加算されていた。
  今回の変更で mount 前後の ~1.5 MB と内訳が明示された。128M での完走と
  上限、256M 以上での tmpfs 優位は前ラウンドと同じ傾向。

### 13.8 ディスク: 割当と物理書き込みの分離（3 reps 中央値）

| fs / pattern | logical | fs_alloc_create | alloc_amp | img_delta | disk_write_create | write_amp |
|---|---:|---:|---:|---:|---:|---:|
| tmpdskfs small64 (50k×64B) | 3.20 MB | 3.20 MB | 1.001 | 3.20 MB | 3.35 MB | 1.047 |
| tmpdskfs small4k (20k×4K) | 81.9 MB | 81.9 MB | 1.000 | 81.9 MB | 82.6 MB | 1.008 |
| tmpdskfs large64m | 67.1 MB | 67.1 MB | 1.000 | 67.1 MB | 67.2 MB | 1.002 |
| ext4 small64 | 3.20 MB | 206.1 MB | 64.4 | 219.0 MB | 234.2 MB | 73.2 |
| ext4 small4k | 81.9 MB | 82.7 MB | 1.01 | 87.9 MB | 88.8 MB | 1.084 |
| ext4 large64m | 67.1 MB | 67.1 MB | 1.00 | 67.1 MB | 67.9 MB | 1.011 |
| tmpfs small64 | 3.20 MB | 204.8 MB | 64.0 | 0 | 0.11 MB | ~0 |
| tmpfs small4k | 81.9 MB | 81.9 MB | 1.00 | 0 | 0.11 MB | ~0 |
| tmpfs large64m | 67.1 MB | 67.1 MB | 1.00 | 0 | 0.10 MB | ~0 |

- **allocation** は FS が持つ bytes（tmpdskfs は sparse image の `img_delta`、
  ext4/tmpfs は `df` used）。小ファイル 64 B では ext4/tmpfs は 4 KiB block
  単位で 64×論理になるが、tmpdskfs は dense extent で 1.00–1.001×。
- **physical write** は `/proc/diskstats` の実書き込み。tmpdskfs は
  write_amp 1.002–1.047（小64 で 3.35 MB）で、ext4 の 73.2 倍とは別物。
  tmpfs の ~0 は RAM のみで物理ディスク書込みなし（値は background
  I/O を含むノイズ）。前ラウンドの disk.csv は allocation と write の列が
  混在していたため、今回 `fs_alloc_*` と `disk_write_*` / `write_amp` を
  分離した。

### 13.9 実 workload と pnpm（run `50641011374`）

| workload / fs | ext4 | tmpfs | tmpdskfs | peak tmpdskfs |
|---|---:|---:|---:|---:|
| npm (3 reps) | 1.37 s | 1.38 s | 1.37 s | 271 MB |
| pnpm (3 reps) | 0.14 s | 0.12 s | 0.16 s | 176 MB |
| cargo (3 reps) | 20.13 s | 19.94 s | 20.34 s | 1.288 GB |

pnpmprobe（10 reps、clean/strace）は ext4 clean 0.13 s / tmpfs 0.10 s /
tmpdskfs 0.14 s、strace 0.945 / 0.950 / 0.980 s。全 60 run rc=0。counters は
baseline と同じ（locks 32,534、extents 9,284、backing 4,899、copy 4,899 /
77.55 MB、bounce 0）、strace の syscall 数も同一。`f24fded` は pnpm の
rename path を変更していない。

注意: このラウンドの bisect 用 run（同一 seed/reps）では同じ tmpdskfs code の
pnpm wall が 0.14–0.51 s の間で変動し、syscall/counter 数は一定だった。
runner の CPU/host storage 差によるもので、絶対値の A/B は pnpm について
不安定。同一 run 内では ext4/tmpfs と同等（0.16 vs 0.14/0.12）を維持した。

### 13.10 残課題・限界

- mmap の cold read は backing page fault + `kernel_read` 1 回が支配的で、
  ext4/tmpfs の warm page cache との差は残る。msync は backing image 全体の
  `vfs_fsync` と host disk に支配され、30 ms（ext4 88 ms）vs tmpfs 27 ms。
- 並列 write は単一 backing inode の host FS inode lock で直列化される。
  ctx mutex は主因ではなく、lock 分割だけでは解決しない。
- `Child` 16 B inline name は CPU は速いが 1M で +6.7 MB のため不採用。
  12 B layout のまま zero-copy `NameArena` 比較のみ採用し、メモリ増なし。
- 1M readdir は runner のメモリ遅延に敏感で、今回 139.8 ns/e（baseline
  91.9 ns/e、別 host）。コードは baseline 同一で、絶対値の劣化ではなく
  host 差として扱う。micro readdir は 13.3 µs（R/tmpfs 0.34）で改善。
- arm64 PMU は最終 run で LLC/dTLB/L1-i も取得できた（baseline run は
  unsupported で A/B 不可）。L2 miss は未計測、x86 は hardware PMU なし。
  independent engine bench は VFS を含まない。

## 14. ゼロベース再設計の検証: backend / metadata Pareto / mmap 分解（2026-12-21）

このラウンドの baseline は前回最終 `f24fded`（結果は
`results/fs-body/baseline-f24fded/`）、最終コードは `1e5d2ec`、全 suite は
run `50644936053`、vfs-probe 回帰は `50644933226`（同じコードの親 vfs は
`50644275195`）。前回の `baseline-fa3ea36/` は履歴として残す。単一 backing
file を前提にせず、Core Engine / VFS Adapter / Storage Backend の責務を
分け、各構造の存在理由を最小実験で測った。

### 14.1 責務分離と実装

- **Core Engine** (`tmpdskfs-engine` / `tmpdskfs-engine-kernel`): `backend.rs` に
  `DataBackend`（read_at/write_at/alloc_hint）と `AllocHint` だけを追加。
  namespace/extent/block/name_arena は backing file・block device・VFS を
  知らないまま。Node を 40 B、Child を 16 B（10 B 以下 inline name）、
  FileData を 40 B（inline extent 1 個）に圧縮した（§14.3）。
- **VFS Adapter** (`vfs_probe_rust.rs` + C の VFS 操作): `KernelBackend` が
  Core の trait を C の `kfs_base_*`/`kfs_priv_*` に接続。dense allocation は
  backend の `align`/`shards`/`owner` hint に従う。C の VFS は inode/
  page cache/range I/O を担当し、backend 種別を engine に渡さない。
- **Storage Backend** (C `struct tmpdskfs_backend`、mount option `backend=`,
  `shards=`): **single**（既定の単一 file、GitHub Actions の通常経路を維持）、
  **multi**（64 KiB region を 4 file に stripe）、**cpu**（64 KiB region を
  CPU ごとの所有 shard に配置。setup/worker を `tid % ncpu` に pin して
  評価）、**mem**（xarray 4 KiB page、`GFP_KERNEL_ACCOUNT`。性能分解用）、
  **block**（評価時だけ `losetup` で作る専用 loop block device。安全のため
  システム device は使わない）。clone の base は read-only、priv は mount
  ごと。`backend=mem`/`block` は clone 不可。`khint` は
  `kfs_data_align/data_shards/data_owner` で engine に意見だけを渡す。
- vfs-probe に multi/cpu/mem/block の write/read/mmap/rename/unlink/readdir
  smoke test を追加し、`50644933226` で成功。既存の single checkpoint/clone/
  LRU/COW/sendfile テストも成功。

### 14.2 backend 比較（run `50644936053`, 3 reps 中央値）

`fs_body_par` を `--pin` で実行（setup と worker を同じ CPU に固定）。
64 KiB × 80 iters/thread、T16 の mean ns:

| cfg | same_file_write | diff_inode_write | diff_inode_read | diff_dir_create | same_dir_create |
|---|---:|---:|---:|---:|---:|
| single | 15,567 | 14,655 | 5,301 | 8,675 | 15,761 |
| multi4 | 11,924 | 6,972 | 5,483 | 8,642 | 15,669 |
| cpu4 | 11,975 | **5,717** | 5,108 | 7,857 | 14,800 |
| mem | 8,941 | 7,440 | 7,305 | 7,913 | 17,206 |
| block | 54,940 | 6,374 | 5,480 | 7,864 | 14,876 |
| ext4 | 8,848 | 4,542 | 4,847 | 28,334 | 391,348 |
| tmpfs | 40,454 | 8,332 | 6,711 | 9,444 | 21,351 |

- **diff inode write の直列化は下層 inode lock**: single の T1→T16 は
  2.1→14.7 µs に悪化するが、multi4 6.97 µs、cpu4 5.72 µs、block 6.37 µs
  と 2.1–2.6× 改善。cpu4 は「alloc も write も同じ CPU の shard」で
  4 CPU に分散し ext4 に近い。mem は backing inode がないため 7.44 µs。
  same_file_write は multi/cpu でも 11.9 µs（同じ shard/同じ target に
  集まるため）で、mem 8.94 µs ≈ ext4 8.85 µs。single の 15.6 µs は
  VFS/engine ではなく backing file 経由の residual。
- **ctx mutex は主因ではない**: diff_dir_create の tmpdskfs lock wait は全
  cfg で 0.41–0.48 ms / 2,240 ops（~0.2 µs/op）、mean 8 µs の 2–6%。
  write の lock wait は single 0.5 µs、multi 9.8 µs、cpu 29 µs（各合計）で
  mean の 1% 未満。diff_inode/same_file write の差は ctx lock ではない。
- **VFS/engine の下限**: ops 1k files の 4 KiB read/write は mem 1.22/1.34 µs、
  single 1.51/1.98 µs、ext4 2.39/2.52 µs、tmpfs 1.25/1.22 µs。create は
  mem 8.57 µs、single 11.1 µs、ext4 21.9 µs。mem は backing file/page cache
  を外した VFS+engine+memory copy の下限を与える。
- **block** は same_file で 55 µs と遅い（block device 経路の直列化）。
  diff_inode_write/read は single より良いが dedicated device は評価専用。
- **物理 I/O**（mmap write 8 MiB、`backend-io.csv`）: mem と tmpfs は
  diskstats 4 KiB 程度（RAM）、file/block 系は 19–26 MB、fs_alloc は
  single/multi/cpu/block 15.6 MB、ext4 9.7 MB、mem 0。file 系の 15.6 MB は
  host ext4 の preallocation/rounding を含む。

### 14.3 metadata Pareto frontier と重複情報の監査

`ns_pmu` の 1M entries（128 dirs, 10 chars = inline 対象 / 20 chars = arena
fallback）を同一ホストで A/B。単位は bytes、lookup/build/readdir は ns/op
（または ns/entry）。3 つの measured point:

| layout | w10 mem | w10 lookup | w10 build | w20 mem | w20 lookup |
|---|---:|---:|---:|---:|---:|
| A: Child12 arena, Node48 (f24fded) | 108,802,048 | 123.6 | 281.1 | 118,820,864 | 159.3 |
| B: Child12 arena, Node40 | 100,757,504 | 124.5 | 281.7 | 110,776,320 | 167.1 |
| C: Child16 + 10B inline, Node40 (採用) | **107,487,232** | **70.8** | **234.9** | 127,528,960 | 165.2 |
| 参考: Child16 inline, Node48 (前回棄却) | 115,531,776 | 83.9 | 248 | — | — |

- **16 B inline をメモリ増だけで棄却しない**: 前回は Child 16 B の table
  増（12→16 B × 高水位 2×cap で 1M あたり +16.8 MB）だけを見たが、
  Node を 48→40 B（parent u32, aux u32）に圧縮すると 1M で -8 MB。
  C は A に対して **メモリ -1.31 MB かつ lookup 1.75×・build 1.20×・
  readdir ~1.4×** と、両軸で A を支配する。B は最短メモリ（A -8.0 MB）だが
  lookup は A と同等。C は 10 文字以下で B より 7 MB 多い代わりに
  lookup 1.76×。20 文字超では C の table 増が残り B がメモリ優位なので、
  Pareto 点は B と C の 2 点（A は C に支配される）。今回は一般的な
  短い名前と L1 局所性を優先して C を採用し、B は長 name 用の代替点として
  残す。
- **VFS inode / Node / FileData の重複監査**: VFS inode は `i_ino`,
  `i_mode`, `i_nlink`, `i_size`, `i_private(aux)` と address_space を持ち、
  Node も parent/kind/nlink/opens/size/table/children_len/mode/aux を持つ。
  VFS 操作を engine lock なしで行うため kind/mode/nlink/size の mirror は
  残す。`aux`（file handle+1）は Node.aux と i_private に重複するが、
  i_private は hot path の handle 取得、Node.aux は checkpoint/re-iget 用で
  現状は両方必要。Node から parent を u32、aux を u32 にして 40 B に、
  FileData は inline extent を 2→1 にして 64→40 B（-24 B/file、2 extent 目
  以降は arena へ spill）。合計 Node+FileData で -32 B/file。50k files の
  memory suite（4G）では kernel 66.3→64.3 MB（slab 65.6→63.6 MB）。
- **L1/L2 局所性**: 最終 arm64 run（Neoverse-N2, Cobalt 100）と
  baseline-f24fded（Neoverse-V3, Cobalt 200）は **CPU が異なる**ため ns の
  絶対比較は参考値。1M lookup は 300.8→174.1 ns/op、instructions
  461.4→421.7/op、L1D load 82.1→106.4/op、L1D miss 4.05→1.91/op
  （miss 4.93%→1.79%）、build の L1D miss 9.87→5.24/op、readdir
  17.7→12.9 ns/e・instructions 133→98.5/op・miss 0.029→0.009/op。
  inline により arena random access が消え、Node40/FileData40 で総
  footprint が縮む方向。最終 runner は LLC/dTLB/L2 専用 event が
  unsupported で、baseline 側の LLC/dTLB 値も CPU が違うため A/B には
  使わない（`pmu-arm64-unsupported.txt`）。L2 miss の数値は出さない。
- arm64 の `mem_bytes` は 10k/100k/1M で 942,080 / 12,435,456 /
  107,487,232 B（A は 999,424 / 12,156,928 / 108,802,048 B）。

### 14.4 mmap のコスト分解（run `50644936053`, 3 reps 中央値, ns/page）

128×64 KiB、anon は同じ 8 MiB の無名 mapping の read/write fault。

| cfg | cold read | warm read | write_touch | write_msync | anon read/write fault |
|---|---:|---:|---:|---:|---:|
| single | 2,229.8 | 317.8 | 1,842.6 | 17,002.4 | — |
| multi4 | 2,221.4 | 294.0 | 1,875.3 | 45,767.5 | — |
| cpu4 | 2,238.5 | 311.5 | 1,865.6 | 38,652.0 | — |
| mem | 2,035.6 | 291.0 | 1,727.9 | 2,191.3 | — |
| block | 2,278.4 | 300.4 | 1,882.9 | 27,821.7 | — |
| ext4 | 212.5 | 209.1 | 582.1 | 66,762.5 | — |
| tmpfs | 321.7 | 311.5 | 1,222.2 | 28.3 | — |
| anon | — | — | — | — | 706.1 / 1,691.1 |

- **page fault + minor fault/PTE**: anon read fault 0.71 µs/page、file warm
  read 0.29–0.32 µs/page（mmap/munmap と minor fault を含む）。tmpdskfs の
  warm は page-cache hit で backend を触らず、全 cfg 同じ。
- **read_folio の engine snapshot + folio copy**: cold mem 2.04 µs − warm
  0.29 µs ≈ 1.75 µs/page（segment snapshot、page cache 確認、mem page →
  folio の 1 copy、zero fill）。single は 2.23 µs で backing file page cache
  経由の kernel_read が +0.19 µs。multi/cpu/block もほぼ同じで、cold read
  の差は backing 層より folio への copy が支配的。
- **write fault + dirty**: write_touch は 1.73–1.88 µs/page で backend
  非依存。cold read_folio を含むため ext4 0.58 / tmpfs 1.22 より高い。
- **writepages + 同期**: mem msync 2.19 µs/page（mem page への writepages
  copy のみ、fsync なし）に対し single 17.0 µs/page。差 ~14.8 µs/page が
  `vfs_fsync`/backing disk。multi/cpu は 4 shard を各々 fsync するため
  45.8/38.7 µs/page と悪化する。tmpfs は 0.028 µs/page、ext4 は 66.8。
  msync の削減は同期を弱めずには難しく、ここでは fsync 支配と特定するに
  留める。
- **メモリの二重 page cache**（64 MiB を write する `backend-memory`
  cell、cgroup 1G、exact peak）: single/multi4/cpu4/block は 136.9–137.6 MB
  （file ~131 MB）、mem は 135.6 MB（file 65.5 + kernel 66.7）、tmpfs は
  72.7 MB（file/shmem 65.5）、ext4 は 144.2 MB。tmpdskfs は mmap で
  tmpdskfs の folio page cache と backend storage の両方に 64 MiB を持つ。
  tmpfs は 1 層。`backend-io.csv` の disk write は mem/tmpfs ~4 KiB に対し
  file/block 系 19–26 MB。
- **必要な処理と不要な中間層**: page fault/PTE、page cache、dirty folio の
  writepages、MS_SYNC の fsync は意味論上必要。除去・削減候補は (1) 二重
  page cache と read_folio/writepages の copy（read-only mapping を
  backing page の直接 fault、または memory/direct backend 化）、
  (2) folio ごとの segment snapshot/read_folio 呼び出しを readahead/大きな
  folio でまとめる、(3) multi-shard の fsync 回数、(4) msync は fsync を
  含むため同期を落とさない限り不変。今回は (1)–(3) の候補を計測し、
  実装は見送った。

### 14.5 回帰・残課題

- micro/scale/read/memory/disk は同一 runner 差を含むが、1M readdir は
  139.8→84.8 ns/e（R/ext4 0.65→0.33、R/tmpfs 0.45→0.26）、micro readdir
  0.46→0.38（R/ext4）、micro read/write は R/ext4 0.75→0.65 / 0.86→0.77。
  一部の micro は runner が遅く絶対値が上がったため run 内比で読む。
- memory suite: 128M は tmpdskfs 1.31 s（2/2）vs ext4 14.01 s、tmpfs OOM。
  4G の tmpdskfs kernel/slab は 66.3/65.6→64.3/63.6 MB（Node40/FileData40）。
  `mem` backend の pages は `kernel` に、file/block 系の backing cache は
  `file` に計上される。
- disk: tmpdskfs small64 は fs_alloc 1.001×・physical write 1.043×（3.34 MB）、
  ext4 64.4× / 72.9×、tmpfs 64× / ~0。前回と同等。
- workload: npm 0.96 s = ext4/tmpfs 同等、cargo 16.20 vs 15.72/15.84 s。
  pnpm はこの host で 0.53 s（ext4 0.15、tmpfs 0.10）だったが、pnpmprobe
  60/60 成功、counters は locks 32,534→32,540（+6/10 reps）、extents/
  backing/copy bytes は完全一致。前回 0.16 s の host もあり、tmpdskfs code
  の変更は rename path を含めていない。host 依存の wall 変動として記録する。
- 残課題: (1) 単一 backing file 以外を通常運用にするか（CPU-owned は
  pin/ownership が必要、block は評価専用）、(2) mmap の二重 page cache と
  folio copy の削減、(3) 長 name 用の Child12/Node40 と短 name 用
  Child16/Node40 の選択または adaptive slot、(4) arm64 の LLC/dTLB/L2 を
  同一 CPU で測る（現 runner は unsupported）。

## 15. データ所有の一本化・CPU 所有の分離・実 CI 分布・pnpm 同一 runner A/B（2026-12-21 後半）

追加検証の最終コードは `f46afcc`（`d274871` + backend suite の測定順序/loop
image 修正）。既定の single backend の hot path は変えていない。run は
backend `50647102275`（3 reps、`multi16`/`single_evict`/scale 含む）、
workloads 分布 `50646538959`（2 reps, `d274871`）、pnpm 同一 runner A/B
`50646868889`（10 reps, `d268bf8`）、vfs-probe `50646536512`（`d274871`）。

### 15.1 データの二重保持と単一 owner の最小構成

64 MiB mmap（`backend-cell`: 16 files × 4 MiB prepare + writable mmap /
msync、cgroup 1G、peak は `memory.peak`、3 reps 中央値、run `50647102275`）:

| cfg | peak | file | kernel | 保持する層 |
|---|---:|---:|---:|---|
| single / multi4 / multi16 / cpu4 / block | 136.9–137.8 MB | 130.6–131.1 MB | 3.0–3.4 MB | VFS folio cache + backing page cache |
| single_evict (`backend=single,cache=evict`) | **74.9 MB** | 65.6 MB | 2.9 MB | VFS folio cache のみ |
| mem | 135.7 MB | 65.5 MB | 66.9 MB | VFS folio cache + memory backend pages |
| tmpfs | 72.9 MB | 65.5 MB | 1.4 MB | page cache のみ |
| ext4 | 144.4 MB | 136.1 MB | 4.9 MB | file cache + host/writeback 等 |

- **単一 owner は追加キャッシュなしで可能**: `cache=evict` は mmap の
  `read_folio` が backing page を folio に copy した後、および `writepages`
  が folio を backing に書いた後、該当 backing range を
  `filemap_write_and_wait_range` + `invalidate_inode_pages2_range` する。
  backing page を残さないので 64 MiB あたりの cgroup peak は
  137.6→74.9 MB（-62.7 MB、tmpfs 並み）になる。新しい cache/LRU は持たない。
- **代償は転送時同期**: single_evict の mmap は cold read 73,205 ns/page、
  write_touch 1,202 ns/page、msync 129,968 ns/page（single は
  1,808 / 1,114 / 28,388 ns/page）。prepare が backing cache に置いた
  dirty page を cold read で 1 page ずつ flush するため cold read が
  40×遅く、msync は folio ごとの flush/invalidate で 4.6×遅い。
  read/write/mmap/msync/truncate/append/rename/unlink は vfs-probe の
  `cache=evict` smoke test で成功。COW/参照寿命は backend range 分割と
  folio の lifetime を変えず、evict はデータを backing storage に flush
  してから page を落とすだけなので意味論は保たれる（COW の既定テストも成功）。
- **最小構成の比較**:
  - **A: 現行の二重 cache**（VFS folio + backing page cache）: 137 MB・
    読み書きが速い。regular read/write は backing cache、mmap は VFS cache
    という二つの所有者が共存する。
  - **B: VFS page cache 単一 owner**（`cache=evict`）: 74.9 MB・追加 cache
    なし。mmap と regular I/O の間で ownership を移すとき flush/evict が
    必要で、mixed workload では disk 再読込になる。今回の最小実装はこれを
    明示的に選ぶ mount option として保持し、既定にはしない。
  - **C: backing page cache 単一 owner（直接 fault mapping）**: read-only
    folio を backing page に直接 map すれば copy と VFS folio cache を
    消せる可能性があるが、dense offset は 8-byte 単位で page と一致しない
    ため、page-aligned extent mapping、`page_mkwrite`/dirty 追跡、rewrite/
    truncate/COW 時の unmap が必要。今回は未実装の候補。
  - **D: memory backend 単一 owner**: 現行 mem は backend pages と VFS
    folio cache の 2 層（135.7 MB）。真の単一 owner は VFS page cache 自体を
    memory storage にする（tmpfs/ramfs 型、72.9 MB 相当）か、backend page を
    PTE に直接 map する構成で、これも候補として残す。
- **folio と extent の対応**: 現行は 1 folio ごとに `read_folio`/`writepages`
  が extent snapshot を行い、folio の page offset が複数 extent/穴に跨がる。
  cache=evict でもこの構造は変えていない。batch 化（readahead/大きな folio）
  と直接 mapping の両方が、残る copy と per-folio lock の削減候補。

### 15.2 CPU 所有方式: inode 分散か排他所有か

`multi16`（16 file に offset stripe、inode 分散だけを増やす対照）を追加し、
`cpu4`（4 CPU 所有・pin）と比較した（run `50647102275`, T16 mean ns）:

| cfg | diff_inode_write | same_file_write | diff_inode_read | diff_dir_create | same_dir_create |
|---|---:|---:|---:|---:|---:|
| single | 7,665 | 20,379 | 3,637 | 5,237 | 10,799 |
| multi4 | 4,378 | 27,262 | 3,937 | 4,626 | 10,238 |
| multi16 | 4,174 | 21,961 | 3,935 | 5,668 | 10,420 |
| cpu4 | **4,137** | 23,400 | 3,788 | 4,592 | 12,365 |
| mem | 4,555 | **8,820** | 4,498 | 5,018 | 9,782 |
| block (loop) | 3,950 | 73,148 | 4,022 | 4,666 | 10,091 |
| single_evict | 8,724 | 26,809 | 4,006 | 4,628 | 8,847 |
| ext4 | 3,374 | 19,052 | 3,803 | 11,323 | 156,397 |
| tmpfs | 4,720 | 64,423 | 4,349 | 4,374 | 12,533 |

- **diff-inode write の改善は主に inode 分散**で、専有所有の追加効果は小さい。
  single 7.67 µs → multi4 4.38 → multi16 4.17 → cpu4 4.14 µs。cpu4 は
  multi16 に対して 0.9% 程度で、`multi16` が同じ 4 file 分散を 16 file に
  増やすだけで説明できる。ctx lock 待ちは write で cont 1–400 回・
  10–19 µs（全 1,280 ops 合計）、diff-dir で 0.26–0.52 ms / 2,240 ops と
  小さく、やはり backing inode lock の分散が本体。
- **read は backend 非依存**: diff_inode_read 3.6–4.5 µs で single/multi/
  mem/block の差は小さい。ext4 3.8、tmpfs 4.3 µs。
- **msync は shard ごとの fsync が増える**: single 28.4 µs/page、multi4
  37.0、multi16 39.8、cpu4 47.5、block 47.7 µs/page。mem は 1.54 µs/page
  （writepages copy のみ）で、fsync が大半であることを再確認。
- **物理 I/O**: mmap write 8.39 MiB で disk_write は single 17.2 MB、
  multi4 18.4、multi16 18.7、cpu4 18.8、block 17.4、mem は 4 KiB。
  fs_alloc は file/block 系 8.39 MB、mem 0。
- **ファイル数による劣化**: 10k→100k の ns/op 比は create 0.94–1.10、
  read 0.91–1.04、write 1.00–1.10、unlink 1.07–1.19 で、backend 固有の
  劣化はない。multi/cpu は create が single 4.61 µs に対し 5.4–5.5 µs
  （shard file の分だけ遅い）が read/write は同等。ext4 は 10k→100k で
  read 1.34→2.52 µs（1.87×）、write 1.57→3.06 µs（1.96×）と伸びる。
- **loop block の注意**: `block` は 1 GiB の host file を `losetup` した
  loop block device であり、物理 block device の性能ではない。loop worker
  と host FS/page cache を含むため、same_file_write 73 µs は block path の
  直列化を含む値で、物理 NVMe の値として解釈してはいけない。diff_inode
  write 3.95 µs は host FS inode lock を経由しないことの確認に留める。

### 15.3 実 CI workload のファイル名長・extent 数と metadata

run `50646538959` の実 workload（pnpm/npm/cargo の実 tree、2 reps、tmpdskfs
mount 上の名前と non-empty file の extent 数）:

| workload | entries（2 reps 合計） | name 中央値 | <=10 B | <=16 B | >32 B |
|---|---:|---:|---:|---:|---:|
| npm | 7,868 | 11 | 48.3% | 83.0% | 1.3% |
| pnpm | 9,482 | 11 | 46.2% | 83.1% | 1.3% |
| cargo (ripgrep) | 5,038 | 27 | 15.7% | 29.9% | 6.1% |

| workload | non-empty files | 1 extent | 2 | 3–14 | 15+ (bucket cap) |
|---|---:|---:|---:|---:|---:|
| npm | 6,996 | 82.9% | 10.2% | 5.5% | 1.4% |
| pnpm | 7,784 | 96.4% | 1.2% | 2.0% | 0.3% |
| cargo | 4,198 | 89.0% | 5.7% | 3.5% | 1.8% |

- **inline 10 B の適用範囲は workload 依存**: npm/pnpm は約 46–48% が
  10 B 以下、16 B 以下は 83%。cargo は Rust の長い file 名が多く 10 B 以下
  15.7%、中央値 27 B。16 B inline は npm/pnpm の半分を速くするが cargo
  のような長 name では table 16 B のコストだけが残る。この分布から
  短 name 用 `Child16+inline10` と長 name 用 `Child12` の 2 点が Pareto で
  あり、名前長で slot/table を選ぶ adaptive 化は今後の候補。現行は
  `Child16/Node40/FileData40` を全 mount で使い、長 name では Node40 +
  FileData40 の -32 B/file が table 増を相殺する。
- **FileData inline extent 1 個は妥当**: 1 extent が 83–96% を占め、
  2 extent 以上は 4–17%。inline 1 個で 1 extent file は arena を触らず、
  multi-extent だけ 4-slot arena に spill する。2 inline に戻すと 24 B/file
  の無駄で、実 workload の中央値は 1 extent。
- **重複情報の分離**: VFS inode の kind/mode/nlink/size/ino は Node の
  mirror だが、VFS が lock-free に stat/permission を返すために必要。
  Node.aux（handle+1）と VFS `i_private` は同じ handle を持つが、
  i_private は data path ごとの lock 取得を避けるため、Node.aux は
  namespace から file data を復元する checkpoint/re-iget のために残る。
  engine は VFS 型に依存せず、checkpoint 専用の aux を side table に
  分離すると Node から 4 B 減らせる余地はあるが lookup が 1 段増えるため
  今回は採らない。VFS inode 自体は Linux VFS 互換層の境界として残す。

### 15.4 pnpm 同一 runner ランダム順 A/B

旧版 `f24fded` と新版 `d268bf8` の module を同じ runner で build し、
旧/new/ext4 を 1 セットとしてランダム順に 10 reps 実行（run `50646868889`、
clean pnpm install、同じ store/template）:

| cfg | success | median s | min–max s | user s | sys s |
|---|---:|---:|---:|---:|---:|
| old (`f24fded`) | 10/10 | 0.445 | 0.39–0.60 | 0.060 | 0.235 |
| new (`d268bf8`) | 10/10 | 0.465 | 0.38–0.52 | 0.065 | 0.240 |
| ext4 | 10/10 | 0.145 | 0.13–0.24 | 0.065 | 0.240 |

- 同じ runner 上では **旧版も新版も ~0.45 s** で、差は +4.5%（範囲内）。
  ext4 は 0.145 s。前回の 0.53 s は「新版だけの回帰」ではなく host 依存で、
  前回別 host の 0.16 s も同じ現象の反対側だった。旧/new の sys/user 時間は
  ほぼ同一で、counters も locks +6/10 reps 以外一致している。
- したがって pnpm の 0.5 s 台は実装由来ではなく host（backing file の
  writeback/fsync/CPU/host storage）由来と確定。既定の single backend と
  既存の rename path は変えていない。

### 15.5 限界

- `cache=evict` は単一 owner の実証であって既定ではない。mixed mmap/
  regular I/O では ownership 移行の flush/evict が高く、backing page の
  直接 fault mapping（C）または page-cache-as-memory（D）の実装・検証が
  次の課題。folio↔extent の page-aligned mapping も未実装。
- CPU 所有の追加効果は multi16 対照でほぼ inode 分散に説明された。
  専有 ownership が必要な workload は file 数/thread 数/発散度による
  可能性があり、今回の 4 vCPU・16 threads の範囲では差が小さい。
- `block` は loop device であり物理 block device ではない。物理 device の
  評価は安全な実験環境での別測定が必要。
- 名前長/extent 分布は npm/pnpm/cargo の代表 2 reps。全 CI repository の
  分布ではない。arm64 の L2/LLC/dTLB は最終 runner で unsupported。

## 16. 二重保持を最初から持たない候補・shard 最小化・packed 比較・pnpm fsync 原因（2026-12-21 後半 2）

最終コード `ccadbcc`。`cache=evict` は性能面で棄却し、実装と既定 suite から
削除した。run は backend（2 reps, shard sweep + direct）・workload mmap 計測・
pnpm A/B `50650710083`、layout model arm64 PMU `50650294287`、vfs-probe
最終回 `50651374237`（direct smoke 含む）。既定 single のデータ経路は
変えていない。

### 16.1 二重保持を最初から避ける候補

- **page cache を経由しない backing I/O（`backend=direct`）**: backing file を
  `O_DIRECT` で開き、dense offset の任意位置は 4 KiB aligned bounce で
  read-modify-write する。backing page cache を作らないので mmap 64 MiB の
  cgroup peak は **70.4 MB**（single 137.3 MB、tmpfs 73.1 MB）、VFS folio
  cache 65.6 MB のみ。small-file の論理 dense 配置も保つ（fs_alloc 8.39 MB）。
  しかし同期 direct I/O の per-4KiB latency が大きく、non-mmap の 64 KiB
  read/write は 0.90/0.63 ms（single 3.3/27.7 µs）、mmap cold read
  49,942 ns/page（single 1,529）、msync 34,361 ns/page（11,708）、100k
  scale create 75,023 ns/file（3,610）。**メモリは単一 owner になるが速度で
  棄却**。per-folio 同期 direct I/O ではなく、page-aligned mmap extent の
  一括 direct I/O か、backing page の直接 fault mapping が必要。
- **VFS page cache を唯一の memory storage**: `backend=direct` は mmap に
  VFS folio cache だけ、non-mmap は cache なしを実現した。non-mmap と mmap
  を分けると、non-mmap は O_DIRECT の RMW が律速、mmap は folio ごとの
  O_DIRECT が律速で、どちらも page cache の async writeback / readahead を
  失うコストが支配的。`mem` は backend pages + VFS folio cache の 2 層
  （135.8 MB）のままで、VFS page cache 自体を memory storage にする案は
  未実装。
- **backing page を直接利用 / mmap 限定 page-aligned 配置**: dense offset は
  8-byte 単位で page と一致しない。small-file を 4 KiB に揃えると backing の
  物理配置が 64×に膨らむため全体には適用しない。mmap された file だけを
  page-aligned に再配置し backing page を直接 fault する案は、read-only の
  copy と folio cache を消せるが、page_mkwrite/dirty、rewrite/truncate/COW の
  unmap、参照寿命の検証が未実装。次の実装候補。
- したがって現時点の既定は「VFS folio cache + backing page cache」の
  二重保持ではあるが、`cache=evict` の事後 flush は削除し、二重保持を
  最初から持たない direct 経路のコストを実測して棄却理由を分離した。

### 16.2 実 workload における mmap の寄与

run `50650710083` の workload 内で `tmpdskfs_stats_enable=1`、tmpdskfs mount の
`read_folio` / `writepages` を計測（2 reps 中央値、毎 run fresh mount）:

| workload | read_folios | read_bytes | wp_folios | wp_bytes |
|---|---:|---:|---:|---:|
| npm | 0 | 0 | 0 | 0 |
| pnpm | 0 | 0 | 0 | 0 |
| cargo (ripgrep clone/build/test) | 157,508 | 645,152,768 | 23,763 | 97,288,472 |

- **npm/pnpm は mmap をまったく使わない**。pnpm の速度・メモリは non-mmap
  path と fsync で決まる。**cargo は 645 MB を mmap read、97 MB を mmap
  writeback** しており、cargo のメモリ差（tmpdskfs peak 1.285 GB vs tmpfs
  0.911 GB）と二重 cache は主に cargo で効く。評価は non-mmap（npm/pnpm）と
  mmap（cargo、mmap suite）を分ける必要がある。

### 16.3 shard 数と管理機構（CPU 専有は保留、単純 inode 分散を採用候補）

run `50650710083`（2 reps、T16 par、mean ns / ns_per_page）:

| cfg | diff_inode_write T16 | same_file_write T16 | diff_inode_read T16 | msync | mmap peak | disk write (8 MiB) |
|---|---:|---:|---:|---:|---:|---:|
| single | 10,313 | 27,718 | 3,308 | 11,708 | 137.3 MB | 12.3 MB |
| multi2 | 5,676 | 32,515 | 3,979 | 11,035 | 137.6 MB | 11.4 MB |
| multi4 | 4,158 | 15,402 | 3,462 | 10,026 | 137.5 MB | 11.4 MB |
| multi8 | 3,770 | 19,088 | 3,282 | 11,421 | 137.7 MB | 11.3 MB |
| multi16 | 3,359 | 26,031 | 3,485 | 8,943 | 137.7 MB | 11.1 MB |
| mem | 4,311 | 10,559 | 3,679 | 1,115 | 135.8 MB | 6 KiB |
| block (loop) | 3,647 | 64,446 | 3,731 | 14,855 | 154.0 MB | 11.1 MB |
| ext4 | 3,051 | 23,793 | 3,296 | 29,213 | 144.2 MB | 17.2 MB |
| tmpfs | 4,340 | 36,483 | 3,949 | 11.6 | 73.1 MB | 8 KiB |

- **multi4 が最小実用点**: diff_inode_write は single の 2.5×改善、
  multi2 からさらに 1.36×、multi8/16 は追加 10/24% に留まる。msync・memory・
  disk write は multi2/4/8 でほぼ同等（shard を増やしても fsync/ディスクの
  ペナルティはない。前回の multi4 msync 悪化は whole-image fsync の
  複数 file 呼び出しで、§16.5 の range fsync 後に解消）。管理機構は既存の
  stripe `(doff >> 16) % shards` だけで、新規 lock/allocator は不要。
  CPU 専有方式は前回の対照（cpu4 4.14 vs multi16 4.17 µs）で追加効果が
  実証されず既定 suite から外した（コードは比較用に残す）。
- **loop block 注意**: block は host file 上の loop device で、物理 block
  device の性能ではない。same_file_write 64 µs は loop 経路の直列化。
- **ファイル数**: 100k files で multi4 の create 4.36 µs・read 871 ns・
  write 1.11 µs 対 single 3.61/816/1.06 µs。read/write は同等、create は
  shard file 分 +20%。100→100k で backend 固有の劣化なし。direct は
  create 75 µs / read 73 µs で不適。

### 16.4 metadata layout 比較（実 CI 名前長分布、adaptive 実装前）

run `50650294287` の `ns_layouts`（200k entries、実 workload 名前長分布、
リポジトリの小 dir 32 entries モデル、table は buddy 高水位 2×cap、arm64
Cobalt 100 PMU。L1D/instructions のみ取得可、L2/LLC は unsupported）:

| workload | layout | table+name bytes | lookup ns | probes | L1D loads | L1D miss % |
|---|---|---:|---:|---:|---:|---:|
| npm | arena (Child12+arena) | 12.01 MB | 137.2 | 1.45 | 117.6 | 7.80 |
| npm | fixed16 (<=10 inline) | 14.46 MB | **128.3** | 1.45 | 119.9 | 6.61 |
| npm | packed (4B slot→record) | **6.81 MB** | 135.0 | 1.45 | 123.2 | 7.57 |
| npm | split (4B slot→short16/longpack) | 7.03 MB | 137.4 | 1.45 | 133.1 | 7.11 |
| pnpm | arena | 12.01 MB | 136.1 | 1.45 | 117.5 | 7.82 |
| pnpm | fixed16 | 14.51 MB | **117.8** | 1.45 | 119.7 | 6.67 |
| pnpm | packed | **6.81 MB** | 129.3 | 1.45 | 122.7 | 7.59 |
| pnpm | split | 7.03 MB | 138.7 | 1.45 | 133.0 | 7.13 |
| cargo | arena | 13.96 MB | 163.9 | 1.44 | 136.6 | 7.01 |
| cargo | fixed16 | 16.96 MB | 159.7 | 1.44 | 140.5 | 6.49 |
| cargo | packed | **8.76 MB** | 160.5 | 1.44 | 140.9 | 6.90 |
| cargo | split | 8.88 MB | **157.8** | 1.44 | 150.0 | 6.58 |

- **packed record は固定 inline の約半分のメモリ**（npm/pnpm 6.8 vs 14.5 MB、
  cargo 8.8 vs 17.0 MB）。lookup は固定 inline より npm +5%、pnpm +9%、
  cargo 同等で、table が 4 B slot になり参照する record が 1 回増えるため
  L1D loads/misses はやや増える。固定 inline は短名 workload で最速・L1 miss
  最小、arena は固定 inline よりメモリが少ないが cargo では固定 inline と
  同程度まで近づく。split は packed に対する利得がなく（cargo のみ -1.7%）、
  branch と pool 選択で複雑なので不採用候補。
- **結論**: 次に実装検討するのは「4 B slot + packed record」または
  「短名は inline / 長名は packed」の adaptive ではなく、まず packed record
  単体を Pareto 最適候補として実装・検証するのが妥当。fixed inline は
  速度優先、packed はメモリ優先の 2 点。arena は両軸で固定 inline/packed に
  劣後する。VFS 固有の ino/kind 情報は engine のままにし、VFS inode へは
  持ち込まない方針を維持。

### 16.5 pnpm 3× の原因特定と fsync range 修正

同一 runner の before 結果（§15.4）: old `f24fded` 0.445 s / new `d268bf8`
0.465 s / ext4 0.145 s。CPU 時間は old/new/ext4 とも user ~0.06、
sys ~0.23–0.28 でほぼ同一、wall だけが 3×であり、sleep/blocking が原因。
strace では syscall 回数・時間がほぼ一致し、唯一 `fsync` が tmpdskfs
10.1 ms vs ext4 0.8 ms（slow host, strace で書込みが分散された状態）だった。

- **原因**: `tmpdskfs_fsync` は対象 file ではなく **mount の backing image
  全体**に `vfs_fsync` を呼んでいた。pnpm install は最後に 1 回 fsync を
  呼ぶが、tmpdskfs ではその時点で全 file 分の dirty backing pages 7.7 MB を
  一括 flush する。host の writeback/fsync が遅い runner ではここで
  ~300 ms 待つ（strace で書込みが paced だと dirty が先に flush され 10 ms、
  非 strace の burst 書込みでは一括 7.7 MB flush になる）。ext4 は対象
  file のみを flush するため影響が小さい。`mem` は fsync が不要で
  pnpm 0.10 s（fast host）と速い。これは「host 差」ではなく、
  **fsync の scope が backing image 全体である実装由来の増幅**。
- **修正**: `tmpdskfs_file_fsync_range` が対象 file の extent map から
  backing data 範囲 [min,max) を返し、C の `tmpdskfs_be_fsync_range` がその
  範囲だけを `vfs_fsync_range` する（multi shard は各 shard の該当範囲、
  clone は priv 範囲、LRU は従来全体）。extent のない file は no-op。
  vfs-probe x86_64 成功。
- **修正後 same-runner A/B**（run `50650710083`, 10 reps 中央値、成功 10/10）:

| cfg | elapsed s | user s | sys s |
|---|---:|---:|---:|
| old (`f24fded`, whole-image fsync) | 0.14 | 0.075 | 0.27 |
| new (`df6884c`, range fsync) | **0.12** | 0.075 | 0.27 |
| multi4 (range fsync) | **0.12** | 0.07 | 0.23 |
| ext4 | 0.15 | 0.08 | 0.30 |
| tmpfs | 0.11 | 0.07 | 0.20 |
| mem | **0.10** | 0.07 | 0.175 |

  multi4 は修正前の fast-host 0.31 s から 0.12 s に改善し、fsync が
  shard 数だけ呼ばれていたコストも消えた。slow host の 0.45 s は修正前
  コードでの現象であり、原因は whole-image fsync の 7.7 MB flush。
  高速 host では old/new 差が 0.02 s でも、slow host では 7.7 MB flush が
  そのまま +0.3 s になる構造だった。counters は locks 32,549–32,551、
  extents 9,288、backing 4,901、copy bytes 77.6 MB で全 cfg 同一。

### 16.6 残る限界

- direct backend は単一 owner を実現したが同期 direct I/O の latency で
  不採用。mmap 限定 page-aligned + direct batching、または backing page の
  直接 fault mapping の実装・検証が次の候補。`mem` の VFS page cache 単一
  owner 化は未実装。
- packed record はモデル比較のみで engine 未実装。directory ごとの
  adaptive より先に packed 単体の実装・検証を優先する。
- loop block は物理 block device ではない。fsync 修正後も slow host での
  再測定は未実施（原因と修正の same-runner fast-host/multi4 差分で確認）。
- arm64 の L1D は layout model で取得したが L2/LLC/dTLB は runner unsupported。
  分布は npm/pnpm/cargo の代表 workload で、全 CI repository ではない。

## 17. Packed metadata 実装・mmap 単一 owner 候補・multi4 実 CI 比較・最終同一 runner 評価（2026-12-21 後半 3）

コード: packed metadata `4357b70`、mmap 候補・mem pagecache・fsync テスト `d5a37d3`/`176ea68`、
比較基盤・final job `a581c03`/`f82c492`（miri 時間短縮 `d506cf1`）。既定 single の
通常データ経路は変えていない。run: vfs-probe `50656582846` 成功、
real engine/arm64 PMU `50656755732`、backend/workloads `50656758090`、
pnpm A/B fast host `50656801240` / slow host `50657020588`、final は §17.4。

### 17.1 Packed metadata: Core Engine 実装と単体評価

`tmpdskfs-engine` に可変長 packed record 名前空間を実装した。

- ハッシュ表スロットは **4 B**（`record_offset + 1`、0 は空）。従来の 16 B `Child`
  スロットと違い、名前・ino・kind をスロットに持たない。
- レコードは 6 B ヘッダ（ino u32、name_len u8、kind u8）+ 名前。専用
  `RecordArena` は **8 B 刻みの固定サイズクラス（8..264 B、33 クラス）** の
  free list だけを持つ。分割・合体・サイドテーブルなしで O(1) に確保・解放し、
  空きブロックの先頭 4 B に次ポインタを置く。レコードは最大 261 B（名前 255 B）。
- スロット表 `SlotStore` は userspace `VecSlots` と kernel `ChunkedSlots`
  （chunked スラブ + buddy、空きブロックの先頭 3 スロットにタグと前後リンク）の
  両方を実装。VFS adapter にはまだ接続せず、Core Engine 単体
  (`ns_engine` example、VFS なし・`ChunkedVec` 使用) で計測した。
- テスト (`namespace_packed.rs` / `alloc_fail.rs`): create/lookup/readdir/
  rename/unlink/link/rmdir/open-close、スロット途中再開 readdir、短名・長名・
  255 B 名、rename-over、same-dir rehash、混合 churn、単一 byte 名 churn、
  allocation failure（create/rename の各確保点で失敗させ、失敗前後で名前・ino・
  nlink のスナップショットが完全不変）、記録ブロック再利用・空きバイト・
  空間有界性を検証。通常ビルド 10/10 成功。miri でも時間を縮小して通過。

実 CI 名前長分布（`results/fs-body/workloads-names.csv`）をそのまま使い、
`ns_engine`（実 `PackedNamespaceOver`/`KernelNamespace`、4 KiB chunk source の
実確保バイトを `mem_bytes` として計測、`n=200k` x86・`n=100k` arm64、各 36 本）

| workload | layout | mem x86 MB | mem arm64 MB | build ns x86 | lookup ns x86 | lookup ns arm | readdir ns x86 | rename ns x86 | unlink ns x86 | churn ns x86 |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| npm | fixed16 | 18.37 | 9.19 | 280 | 154.5 | 106.5 | 18.6 | 8,425 | 135.5 | 86,246 |
| npm | packed | **14.79** | **7.41** | 281 | 193.1 | 162.7 | 22.5 | **263** | 112.6 | **200** |
| pnpm | fixed16 | 18.42 | 9.22 | 267 | 162.7 | 106.2 | 18.6 | 8,973 | 145.5 | 85,124 |
| pnpm | packed | **14.83** | **7.42** | 287 | 252.8 | 144.6 | 22.1 | **262** | 111.3 | **197** |
| cargo | fixed16 | 20.88 | 10.44 | 310 | 203.9 | 128.5 | 18.1 | 17,705 | 182.5 | 85,000 |
| cargo | packed | **17.15** | **8.59** | 332 | 241.1 | 197.6 | 23.8 | **300** | 126.9 | **204** |

- **総メモリ**: packed は固定 inline より **-18〜-20%**（x86 npm 18.37→14.79 MB、
  cargo 20.88→17.15 MB）。ただし Node 40 B × 200k = 8 MB は共通なので、モデルで
  見た table+name の差（約 2.1×）が総メモリでは約 1.2× にとどまる。x86 の内訳は
  table 8.39→2.10 MB、packed record live 4.38 MB（npm、8 B クラス slack 含む）。
- **lookup は劣化**: x86 npm +25%、pnpm +55%、cargo +18%。arm64 では +53%/+36%/
  +54%。arm64 PMU 実測でも packed は lookup の L1D miss はむしろ低い
  （6.46-6.82% → 4.93-5.15%）が、instructions/lookup が 387-469 → 507-574
  （+28〜31%）、cycles が 339-407 → 459-629（+36〜55%）。4 B スロットで表は
  小さくなるが、毎回 record を読みヘッダと名前を別アクセスする分が効く。
- **build/readdir/unlink も劣化**: build +7〜15%、readdir +27〜33%、unlink
  +15〜20%（record free list 書き込みと record アクセスのため）。
- **rename/churn は大幅改善**: fixed16 は長名 rename で `NameArena` の分割・
  非合体 free list を走査し、x86 npm rename 8.4 µs/churn 86 µs、cargo rename
  17.7 µs。packed は固定クラス O(1) で rename 0.26-0.30 µs/churn 0.20 µs
  （14〜430×）。churn 100k 回で packed は `record_reuses=99,995`、
  `record_frees=100,000`、空きブロック 200/free 200 B のみ、record arena 増加
  4 KB。fixed16 は同一 churn でメモリが x86 18.37→20.94 MB（+2.5 MB）、arm64
  9.19→10.48 MB（+1.3 MB）と単調増加し、長名 free list の断片化が残る。
- **判断**: packed 単体は「メモリ -18〜20%、rename/churn 14〜430×、lookup/
  readdir/create は +10〜55% 遅い」Pareto 点であり、単純な置換で全操作高速化
  にはならない。adaptive 実装はまだ行わず、既定も fixed16 のまま。短名 inline と
  固定クラス record の利点をどう分けるかは、まず packed の lookup アクセス
  （ヘッダ+名前の一括読み）と名前 arena のクラス化を別途検証してから判断する。

### 17.2 mmap を分離した単一 owner 候補の比較

全ファイルを page-aligned にせず、候補を 3 方式で実装・比較した
（vfs-probe 全バックエンド smoke `50656582846` 成功、backend run
`50656758090` 2 reps 中央値）。通常の single/read/write 経路は不変。

1. **backing page 直接 mapping (`mmap_direct=1`)**: read-only mapping かつ
   4 KiB 以上の確保（`len >= 4096` を page align、小ファイルは従来の 8 B
   密配置）で、ファイルオフセット→extent→backing offset を解決し、
   `read_mapping_page` の backing page を `vmf->page` として直接 PTE に
   map する（`tmpdskfs_direct_fault`）。実装は page-aligned、単一 extent の
   完全ページのみ。部分末尾・非整列・multi-extent/hole・writable mapping は
   `generic_file_mmap`/`filemap_fault` の通常 folio 経路へ fallback。
   engine write/truncate 時は `unmap_mapping_range` で direct PTE を消す。
2. **batched direct I/O (`backend=direct`)**: 既存 O_DIRECT backing に
   32 KiB（8 page）read window と write-back window（4 KiB page ごとの
   loaded/dirty bit）を追加。連続 mmap read_folio/writepages を 8 page 単位の
   aligned O_DIRECT にまとめ、通常操作の dense 8 B 配置は不変。
3. **VFS page cache 自体を storage とする memory backend
   (`backend=mem,mem_storage=pagecache`)**: 専用 memory backend の最小構成。
   `ram_aops` + `generic_file_read_iter`/`generic_file_write_iter`/
   `generic_file_mmap` で通常ファイルデータを VFS folio にのみ置く。backend
   pages/extent は持たない。bdi は ramfs 同様 non-writeback nodev のまま
   （`super_setup_bdi` を呼ぶと `noop_dirty_folio` と dirty accounting が
   不整合になり truncate で NULL wb 参照になるため）。評価用プロトタイプで、
   inode eviction でデータが消える・checkpoint/build ingest 不可の制約を明記。

`50656758090` の mmap `128 files × 64 KiB`（ns/page、2 reps）と cgroup peak
（`16 × 4 MiB`、1 GiB cgroup、write cell / read-only mmap read cell、MiB）:

| cfg | cold read | warm read | write_msync | write_touch | peak write | peak read | alloc 8 MiB | disk write 8 MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| single | 2,238 | **251** | 21,102 | 1,836 | 137.8 | 140.7 | 8.39 MB | 11.06 MB |
| multi4 | 2,225 | 269 | 26,616 | 1,864 | 137.8 | 140.1 | 8.39 MB | 11.77 MB |
| mmap_direct | **1,470** | 1,450 | 26,081 | 3,859 | 137.8 | **76.1** | 8.39 MB | 11.06 MB |
| direct (batch) | 22,274 | 268 | **14,182** | 1,820 | **70.4** | **75.5** | 8.39 MB | **8.46 MB** |
| mem | 1,904 | 240 | 2,166 | 1,709 | 136.0 | 140.5 | 0 | 0.002 MB |
| memvfs | **256** | 243 | 28 | 1,324 | **73.3** | **75.0** | 0 | 0.004 MB |
| tmpfs | 243 | 216 | 27 | 1,148 | 73.0 | 74.8 | 8.39 MB | 0.004 MB |
| ext4 | 177 | 152 | 56,180 | 581 | 144.7 | 143.0 | 8.42 MB | 16.36 MB |

- **backing page 直接 mapping**: read-only mmap の VFS folio cache 複製だけを
  除去し、cold read を 34% 短縮、peak read を 140.7→76.1 MB に半減。8 MiB
  write の物理書き込み・割当は single と同等（8.39 MB / 11.06 MB）。
  一方 warm read は 251→1,450 ns/page と 5.8×遅い。`map_pages`/fault-around を
  持たず 1 page ずつ fault するためで、warm の folio 経路の利点を失う。
  writable mapping は未対応なので write cell は 137.8 MB のまま（活性ページが
  直接 map されるのは read-only のみ）。単一 owner と低メモリは実証したが、
  既定化には writable direct mapping と fault-around、extent/COW/truncate の
  追加検証が必要。
- **batched direct I/O**: direct の欠点だった per-page 直列 O_DIRECT を
  8 page 単位にまとめ、cold read 49.9→22.3 µs/page（2.2×改善）、msync
  34.4→14.2 µs/page（2.4×改善、single の 21.1 より良い）、peak 70.4/75.5 MB、
  disk write 8.39 MB と **単一 owner を維持**。ただし regular read 22.1 µs/page
  （single 1.34 µs=16×）、write 73.7 µs/file（2.3 µs=32×）、100k create
  145 µs/file（11 µs=13×）、par diff_inode_write 4.87 ms（single 10.5 µs）で
  依然として遅く、既定採用不可。`backend=direct` はバッチ化後も棄却。
- **memvfs**: 専用 memory backend では最小構成かつ単一 owner。peak 73-75 MB
  （mem の 136-141 MB の約半分、tmpfs 同等）、mmap cold 256 ns/page（mem
  1,904）、write_msync 28（mem 2,166）、100k create 8.6 µs（mem 8.4）、
  read 1.08 µs（mem 1.01）、write 1.36 µs（mem 1.51）。通常操作も既存 mem と
  同等以上で、単一 owner の比較対象として成立。ただし page cache が唯一の
  ストレージなので inode eviction でデータを失い、checkpoint/build ingest は
  拒否。製品既定ではなく評価用の最小構成として記録する。

### 17.3 single vs multi4（並列・fsync・メモリ・ディスク・通常操作・実 CI）

run `50656758090`（同一 runner、2 reps）。multi4 は既存 stripe のみで追加の
管理機構なし。

| 指標 | single | multi4 | 差 |
|---|---:|---:|---|
| T16 diff_inode_write | 10,459 ns | **6,053 ns** | multi4 1.73× |
| T16 same_file_write | 12,323 | 12,295 | 同等 |
| T16 diff_inode_read / same_file_read | 4,960 / 5,176 | 5,227 / 4,919 | 同等 |
| T16 same_dir_create / diff_dir_create | 14,948 / 7,701 | 15,779 / 7,799 | multi4 約 1% 遅 |
| 100k create | **10,952 ns** | 13,113 ns | single 1.20× |
| 100k read / write / unlink / readdir | 1,341 / 2,263 / 4,121 / 640 µs | 1,407 / 2,321 / 4,131 / 632 µs | 同等 |
| 4k ops (1k files) rename/unlink | 5,166 / 3,580 | 5,162 / 3,618 | 同等 |
| peak (64 MiB write / mmap read) | 137.8 / 140.1 MB | 137.8 / 140.1 MB | 同等 |
| disk write 8 MiB mmap | 11.06 MB | 11.77 MB | multi4 +6% |
| 実 CI npm (`npm ci`) | 0.90 s | 0.88 s | -2% |
| 実 CI pnpm (`pnpm install`) | 0.14 s | 0.12 s | -14% |
| 実 CI cargo (clone+build+test) | 14.05 s | 13.59 s | -3% |
| cargo peak cgroup | 1.275 GB | 1.302 GB | +27 MB |

- multi4 は **並列 diff inode write を約 1.7×改善**するが、single-file read/
  write と通常 create は同程度〜+20% 遅く、実 CI の利得は npm -2%・cargo -3%・
  pnpm -14%（2 reps）と小さく、ノイズも含む。single は 100k create が速く、
  既定は single のままを維持し、**multi4 は shard 最小化の有力候補**として
  残す（既定化は更なる実 CI 反復が必要、と判断）。
- **fsync range の slow runner 再測定（run `50657020588`）**: AMD EPYC 9V45
  runner（10 reps 中央値、成功 10/10）で old `f24fded`（whole-image fsync）
  0.425 s（min 0.39/max 0.76） vs new（range fsync）0.10 s、multi4 0.09 s、
  ext4 0.13 s、tmpfs 0.08 s、mem 0.07 s。user/sys は old 0.05/0.22、new
  0.06/0.20 で CPU は同等のまま wall が 4.25×短縮。fast host `50656801240`
  （Xeon 6975P）では old 0.11 / new 0.09 / multi4 0.08 / ext4 0.09 / tmpfs
  0.07 / mem 0.07 s。counters は locks 32,549-32,551、extents 9,288、
  backing 4,901、copy bytes 77.6 MB で全 cfg 同一。低速 host で再現した
  old の 0.425 s は whole-image 7.7 MB flush の増幅であり、range fsync で解消。
- **fsync 検証**: vfs-probe `50656582846` 成功。同一ファイル fsync、
  80 extent 混在ファイルの fsync 後 readback、COW clone の部分上書き→fsync→
  他 clone/ベース隔離、read-only mmap 中の engine write + fsync 後の再 read、
  writable mmap の msync 前後、multi/cpu/mem/direct/mmap_direct/memvfs の
  各 backend smoke を通過。

### 17.4 最終同一 runner 評価（改善前 tmpdskfs / 最新 tmpdskfs / ext4 / tmpfs + Core Engine 単体）

run `50661333066`（AMD EPYC 9V74、4 vCPU、15 GiB、同一 runner・同一条件。
`tmpdskfs_old` = `f24fded`、`tmpdskfs` = 最新 `ee64a38`、ext4/tmpfs を各 suite で
シャッフル。micro/read は 2 reps、scale/memory/backend は 1 rep、mmap 2 reps、
workloads 2 reps。エラーなし）。

**通常操作（4 KiB、`micro-ops.csv`、mean ns / cycles per op）**

| op | tmpdskfs_old | tmpdskfs (latest) | ext4 | tmpfs |
|---|---:|---:|---:|---:|
| create | 9,367 (24,227 c) | **9,116 (23,580 c)** | 20,606 (53,406 c) | 8,155 (21,088 c) |
| open | 2,677 | 2,672 | 2,681 | 2,608 |
| read | 1,367 | 1,403 | 2,113 | 1,168 |
| write | 1,907 | **1,853 (4,733 c)** | 2,362 | 1,210 |
| rename | 4,597 | **4,477** | 22,421 | 4,982 |
| unlink | 3,628 | **3,584** | 13,288 | 5,544 |
| readdir | 20,497 | **18,195** | 50,132 | 49,801 |
| stat | 1,758 | 1,812 | 1,847 | 1,748 |

- 4 KiB 通常操作は最新 tmpdskfs が old を create/rename/unlink/readdir で
  1–11% 上回り、open/read/write/stat は同等〜数 % の範囲。ext4 比では
  create 2.3×/rename 5.0×/unlink 3.7×/readdir 2.8×/read 1.5×速い。
  CPU cycles/op も create 23.6k vs old 24.2k、write 4.73k vs 4.87k と
  同等〜やや低い。tmpfs は依然 read/write が速い（1.17/1.21 µs）。
- サイズ別では 64 KiB read 5.33 µs（old 5.11、ext4 6.08、tmpfs 7.65）、
  1 MiB read 77.1 µs（old 75.7、ext4 79.4、tmpfs 163.5）、
  1 MiB write 36.0 µs（old 35.6、ext4 38.3、tmpfs 121.8）。1 MiB の
  backing read/write は old と同等で、ext4 並みかわずかに速い。
- T=16 の速度倍率（vs T=1）: create 3.81×（old 4.07、ext4 5.89、tmpfs 5.16）、
  read 4.79×（old 5.53、ext4 6.93、tmpfs 6.30）、write **7.17×**
  （old 3.91、ext4 3.43、tmpfs 3.77）。write 並列性は最新で改善。

**ファイル数スケール 100k（`scale.csv`、mean ns/op）**

| op | tmpdskfs_old | tmpdskfs | ext4 | tmpfs |
|---|---:|---:|---:|---:|
| create | 7,520 | **7,475** | 26,490 | 8,215 |
| stat | 1,804 | 1,816 | 1,811 | 1,810 |
| read | 986 | 994 | 1,880 | 981 |
| rename | 4,745 | **4,682** | 27,730 | 5,101 |
| unlink | 3,714 | 3,744 | 15,536 | 5,843 |
| readdir (ns/entry) | 108.1 | **99.3** | 276.7 | 322.1 |

- 最新は old と同等で、readdir は -8%（4 KiB/entry の構造差ではなく
  100k の readdir 全体で old 42.5 µs/dir → new 39.0 µs/dir）。ext4 比では
  create 3.5×、rename 5.9×、unlink 4.2×、readdir 2.8×速い。メモリ消費は
  後述の memory で peak を確認した。

**メモリ予算（1 rep、`memory-runs.csv`）と物理 I/O・ディスク効率（`disk.csv`）**

| limit | tmpdskfs_old | tmpdskfs | ext4 | tmpfs |
|---|---:|---:|---:|---:|
| 128M 完走秒 | 2.87 | 4.84 | 18.54 | OOM (rc 137) |
| 256M | 4.62 | 5.82 | 21.98 | 0.51 |
| 512M | 1.26 | 1.77 | 8.66 | 0.49 |
| 1G | 0.63 | 0.64 | 2.26 | 0.50 |
| 4G peak | 270.7 MB | **268.5 MB** | 302.0 MB | 253.0 MB |

- 128–512M の tight limit では最新が old より遅い結果（1 rep、cgroup OOM
  ではないが host/計測ノイズと経路差の分離が必要）。4G では peak 268.5 MB で
  old 270.7 MB よりわずかに低く、ext4 302 MB より小さい。tmpfs は 128M で
  OOM する。
- ディスク効率は old/new 同等で良好: small64（50k×64 B）fs_alloc
  3,203,072 B（1.001×）、物理 writes 3,354,624 B（1.048×）、small4k
  （20k×4 KiB）fs_alloc 81,920,000 B（1.000×）、writes 82,087,936 B
  （1.002×）、large64m fs_alloc 67,108,864 B（1.000×）、writes
  67,254,272 B（1.002×）。ext4 は small64 で alloc 206 MB（64×）、writes
  232 MB（72.6×）。tmpfs は物理 writes 約 0.04×。
- read path（`read.csv`）は large_warm 651 µs（old 655、ext4 749、tmpfs
  1,130）、small_warm_preopen 1,247 ns（old 1,292、ext4 1,136、tmpfs 966）。
  最新は old と同等。cold は書き戻し状態で大きく揺れる（old large cold
  131.9 ms vs new 48.7 ms の 1 例のみで優位とは主張しない）。

**実 CI workload（`workloads.csv`、2 reps 中央値・全 24/24 成功）**

| workload | tmpdskfs_old | tmpdskfs | ext4 | tmpfs |
|---|---:|---:|---:|---:|
| npm ci (s) | 1.14 | 1.21 | 1.12 | 1.10 |
| pnpm install (s) | 0.56 | **0.15** | 0.18 | 0.11 |
| cargo clone+build+test (s) | 15.79 | 16.32 | 15.63 | 15.65 |
| cargo peak cgroup (GB) | 1.286 | 1.285 | 1.221 | 0.907 |
| pnpm step (ms) | 518.5 | **120.0** | 168.0 | 95.0 |

- pnpm は old の whole-image fsync（0.56 s）が最新の range fsync で 0.15 s
  に短縮し、ext4 0.18 s より速く tmpfs 0.11 s に迫る。これは §17.3 の
  slow-host 再測定と同じ機構の実 CI 確認。
- npm は最新 1.21 s（old 1.14、ext4 1.12、tmpfs 1.10）とやや遅く、cargo は
  16.32 s（old 15.79、ext4 15.63、tmpfs 15.65）で 3〜5% 遅い。単一 runner・
  2 reps ではノイズを含むため、npm/cargo に回帰があるとはまだ断定しない。
  cargo の peak は tmpfs の 0.907 GB に対し 1.285 GB（private backing の
  page cache が cgroup に載るため）。

**mmap と backend 最終値**

- mmap（`mmap.csv`、128×64 KiB、2 reps）: tmpdskfs は cold 1,894 / warm 329
  ns/page、msync 30,716、write_touch 1,559。old は 1,901 / 332 / 34,072 /
  1,541 で、最新は msync が約 10% 改善し他は同等。ext4 は 198 / 170 / 65,778
  / 529、tmpfs は 313 / 276 / 27.6 / 993。
- backend（1 rep、`backend-*.csv`）: 最新でも single/multi4 の peak は
  137.8 MB、mmapdirect read 75.9 MB、memvfs 73.3/75.2 MB、direct 70.5/75.3
  MB、tmpfs 73.1/75.3 MB。mmapdirect cold 1,242 ns/page と single 1,891 より
  34% 速く、single owner の 75.9 MB を維持した（warm は 1,228 vs 267 の
  劣化、§17.2 の通り fault-around 未実装）。direct は write msync 218 µs と
  大きく悪化した瞬間があり（flush/backing 状態依存）、1 rep のため §17.2 の
  2 reps 値を採用する。
- Core Engine 単体（VFS adapter なし、`ns_engine`）は §17.1 の 50656755732 に
  加え final run `50661333066` でも x86 で再測定した（`engine-layouts-final-x86.csv`）。
  200k entries のメモリは npm fixed 18.37 vs packed 14.79 MB、cargo 20.88 vs
  17.15 MB で再現し、churn は fixed 79.8–86.8 µs/cycle vs packed 186 ns、
  rename は fixed 8.4–17.8 µs vs packed 323–376 ns。lookup はこの run では
  npm/pnpm で packed が遅く（334/308 vs 265/266 ns）、cargo では逆転
  （301 vs 317 ns）とノイズも大きいが、packed の「メモリ減・churn/rename
  大幅改善・lookup は概ね劣化」という結論は変わらない。

### 17.5 残る限界と次の判断

- **packed**: 既定は fixed16 のまま。packed はメモリ -18〜20% と固定クラス
  record arena による churn/rename 改善が大きいが、lookup/build/readdir の
  オーバーヘッド（lookup +18〜55%）が残る。adaptive は未実装。次の候補は
  adaptive ではなく (1) packed lookup のヘッダ+名前一括読み・record 配置の
  最適化、(2) fixed layout の長名 `NameArena` を分割なし固定クラスに置換して
  churn/rename の断片化を直接除くこと。
- **mmap**: `mmap_direct=1` は read-only の単一 owner と 34% cold 短縮を
  実証したが、warm は fault-around がなく 5.8×遅く、writable mapping は
  まだ二重 cache。部分末尾ページ・COW・truncate の直接 mapping は未対応。
  `memvfs` は memory backend の最小単一 owner として有望だが、inode eviction
  でデータを失い checkpoint/build 不可の評価用プロトタイプ。batched direct は
  2×改善しても通常操作が 13–32×遅く不採用。
- **multi4**: 並列 write 1.7×、実 CI は pnpm -14% / cargo -3% / npm -2% と
  小さな改善で、create +20% の代償。既定化の判断は single のまま保留し、
  より多くの実 CI 反復で再確認する。
- **計測限界**: final host は AMD EPYC 9V74、scale/memory/backend は 1 rep、
  micro/read/mmap は 2 reps。cold read と msync は host の writeback 状態で
  変動する。arm64 PMU は L1D/cycles/instructions のみで L2/LLC/dTLB は
  unsupported。loop block は物理 block device ではない。rust-engine の miri
  job は既存の `clone` テスト失敗が残る（本ラウンドの packed tests は miri
  8.45 s で 10/10 成功、通常テストも全通過）。

## 18. 固定クラス名前 arena・ハッシュ分布修正・lookup 削減・mmap_direct 単一 owner 完了・同一 runner 最終評価（2026-12-21 後半 4）

コード: `818f9cd`（固定クラス `NameArena`、word hash、lookup 二重 table_get
除去、Node/Child padding 修正、mmap_direct fault-around/writable direct）、
`1dedc38`（`ChunkedVec` 定数 slots、`NameArena::eq`、kernel-build counters 除去）、
`8a112de`（vfs-probe writable/truncate/COW clone テスト、CI memory 入力）、
`2f750fa`/`846fa32`（old/new Core Engine A/B、arm64 PMU 4-event 化）、
`3bf1cbf`（hash fmix64 avalanche と回帰テスト）、`584559b`（`ChunkedVec::get`
inline hint 削除で readdir 復旧）。既定の single 経路と fixed16 既定は変えていない。
run: vfs-probe `50668530370` 成功（`50665096342`/`50667622505` も成功）、
arm64 engine A/B `50668527453`、rust-engine `50668528224` 成功（通常テスト・
Z3・TLA+・Miri・fuzz smoke）、final `50668702815`。

### 18.1 実装と検証

**固定クラス `NameArena`（fixed16 の長名）**

従来の power-of-two split + free-list 線形探索を廃止し、8 B 刻み 32 クラス
（8..256 B、ヘッダなし、free block 先頭 4 B に次ポインタ）に変更した。
alloc/free は O(1) で分割・合体・走査なし、slack は最大 7 B/name。image tail
は 32×4 = 128 B。class reuse・断片化上限・reuse without growth・allocation
failure・model random alloc/free・hash 回帰テストを追加した
（`name_arena.rs` 7/7、通常テスト全通過、Miri 20 test binaries 全通過、
rust-engine CI `50668528224` 成功）。`Node` 40 B / `Child` 16 B は増やさず、
`#[repr(C)]` + `_pad` + `Kind #[repr(u8)]` で checkpoint image の未初期化
padding を排除し、clone test の Miri 設定を `(2,8,3)` に修正した。

**hash_bytes の最終混合（分布バグの修正）**

8 B chunk + 長さ seed の乗算ハッシュは高速だが、低ビットが各 8 B block の
先頭付近しか混ざらず、共通接頭辞の短名（`d00000`..`d03124`）が同一バケットに
集中した。Core Engine harness の 3,125 ディレクトリ作成が 0.71 ms→35.4 ms
（52×、O(n²) 線形 probe）に劣化していたため、MurmurHash3 fmix64
（`h ^= h>>33; h *= 0xff51afd7ed558ccd; h ^= h>>33; h *= 0xc4ceb9fe1a85ec53;
h ^= h>>33`）を追加した。`hash_avalanches_short_shared_prefix_names` 回帰
テストを追加（32 個の `d00000..` が 64 bucket 中 20 以上に分散、共通 8 B
接頭辞の長名で低 byte が異なる）。npm 実分布 100k 名の平均 probe は FNV
0.438→新 0.456（cap64）、0.156→0.160（cap128）で同等、置換ディレクトリ名
3,125 個の max probe は 12（FNV も 12）、mkdir は 0.71 ms に復帰した。

**lookup・ChunkedVec・計測整備**

- fixed16/packed の `find_with_hash` が `(index, Child/u32)` を返し、`lookup`
  の二重 table_get を削除。長名は長さ不一致を先に拒否して arena 参照を回避。
  `NameArena::eq` fast path、`ChunkedVec` の slot 演算を
  `CHUNK_BYTES / size_of::<T>()` の定数計算にして実行時除算を除去した。
  kernel-build の計測用 `Counters` は空 struct、`Stats` は zero、未使用の
  `Child::TOMB` は削除した。
- `ChunkedVec::get` の `#[inline]` hint を外すと fixed16 readdir が local
  20.0→17.5 ns/entry に復旧し、arm64 でも old 16.1→new 16.5 ns/e（instructions
  112→97、cycles 55→57）、lookup/rename は同等〜改善だった。
- arm64 PMU は multiplex を避けるため 4 event（cycles/instructions/
  L1-dcache-loads/misses、percent 100）に限定し、`fs_body_summary.py` は
  build run のカウンタを差し引いて payload loop の per-op 値を算出する
  （setup/build は同一 n で相殺）。CI に old/new Core Engine worktree と
  memory sweep 入力を追加した。

**mmap_direct 単一 owner の完了**

- read-only: 16 page aligned window の fault-around（`vm_insert_page` +
  `VM_MIXEDMAP`、neighbor は backing cache が uptodate の場合のみ、cold 時の
  追加 I/O なし）。
- writable: normal mount で backing page を直接 mapping し
  `tmpdskfs_direct_page_mkwrite` を追加。clone の MAP_SHARED writable は generic
  folio fallback を維持して COW を保全。partial last page/unaligned/
  multi-extent/hole は従来 folio 経路。
- vfs-probe `50668530370` 成功: writable mmap 中の engine write + fsync の
  可視性、mapping 保持中の truncate→再拡張、COW clone への writable mmap/
  pwrite/truncate 分離と clone 間 read 整合、clone 操作後も base backing image
  の sha256 不変、COW allocation failure、各 backend smoke を確認した。

### 18.2 Core Engine 単体 A/B（VFS なし、`ns_engine`、同 runner old `4875b2e` vs new `584559b`）

run `50668527453`（arm64 Neoverse-N2 Cobalt 100 @3.4GHz、n=100k、6 modes ×
2 layouts × 3 workloads、old/new 各 36 本、4-event PMU）。x86 n=200k は final
run の §18.4。値は old→new（ns/op、lookup は ins/op・cycles/op）。

| workload | layout | build ns | lookup ns | readdir ns/e | rename ns | churn ns/op | mem MB | lookup ins/op | lookup cycles/op |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| npm | fixed16 | 227.8→**204.6** | 164.3→**127.2** | 16.1→16.5 | 4,172→**252** | 41,895→**145** | 9.20→9.37 | 380→**313** | 553→**427** |
| npm | packed | 242.5→**228.1** | 263.4→**226.6** | 22.3→21.9 | 314→**298** | 207→**168** | 7.41→7.41 | 544→**482** | 890→**764** |
| pnpm | fixed16 | 230.5→**207.2** | 168.8→**134.0** | 16.3→16.7 | 4,532→**253** | 42,174→**145** | 9.21→9.40 | 382→**314** | 565→**450** |
| pnpm | packed | 246.6→**226.8** | 267.5→**223.4** | 22.3→21.8 | 314→**298** | 208→**168** | 7.42→7.42 | 543→**482** | 902→**753** |
| cargo | fixed16 | 262.2→**224.9** | 199.8→**152.7** | 16.1→16.1 | 9,720→**260** | 42,393→**145** | 10.44→10.83 | 458→**342** | 672→**513** |
| cargo | packed | 274.1→**240.1** | 277.7→**252.0** | 22.8→22.1 | 350→**307** | 207→**168** | 8.59→8.59 | 598→**498** | 934→**851** |

- **lookup/命令数**: fixed16 は old 比 -21〜-24%（127–153 ns）、instructions
  -18〜-25%（342–314）、cycles -21〜-24%。L1D load miss は 6.5〜7.3% でほぼ
  同等（cargo 6.48→7.30%）。packed も -14〜-19%（223–252 ns）、instructions
  -11〜-17%、cycles -11〜-14%。fixed16 は packed より lookup が速く
  （127–153 vs 223–252 ns）、packed は依然メモリが -19〜-21%（7.41 vs
  9.37 MB 等）。fixed16 の長名クラス slack により old fixed16 比の総メモリは
  +1.9〜+3.6%（cargo +0.38 MB）、packed は不変。
- **断片化・rename/churn**: fixed16 rename は 4.2〜9.7 µs→252〜260 ns
  （16.6〜37.4×）、churn は 41.9〜42.4 µs→144.7 ns（290×）。build は
  -6〜-10%。fixed16 churn のメモリは 10.48〜11.74 MB→9.38〜10.83 MB で、
  旧 split free list の断片化 +1.3 MB が消えた。free blocks は build 0、churn
  後も class 内 0〜6 個（free 0〜216 B）に収まる。
- **readdir**: fixed16 は instructions 112→97（-13%）、時間は 16.1→16.5 ns/e
  とほぼ同等（npm +2.5% は setup 差引きノイズ範囲）。packed は 22.3→21.9 と
  instructions 180→173 で同等〜改善。
- **packed との関係**: 固定クラス arena で fixed16 の rename/churn が packed
  水準まで改善したため、両者は「fixed16 = lookup/build が速く +2% メモリ、
  packed = メモリ -20% で rewrite/churn は fixed16 と同等」の 2 点になった。
  adaptive 化は行わず、既定 fixed16 を維持し、packed はメモリ制約時の候補と
  して残す。
- **計測限界**: PMU は setup/build を差し引いた近似 per-op（差引きの揺れが
  readdir など短時間 loop で数 % 出る）。arm64 runner は L2/LLC/dTLB が
  unsupported のため L1D/cycles/instructions のみ。物理 block device は未対象。

### 18.3 VFS 経由の最終評価（suite 内は同一 runner・同一条件）

各 suite は 4 FS（`tmpdskfs_old` = `f24fded`、最新 `584559b`、ext4、tmpfs）を
同じ runner 上でシャッフル比較した。VFS-suite の runner は suite 間で異なる:
final `50668702815`（AMD EPYC 7763）は micro/read/scale と memory の完了
54/60 runs を採用した。final の memory step が 20 分 timeout で打ち切られ、
残存 mount が後続 disk/workloads/mmap/backend を汚したため、disk
`50673709251` と mmap `50673715144`（EPYC 9V74）、workloads `50674286338`
（EPYC 9V74）、backend `50673717989`（Xeon 6975P-C）は独立 job で再実行した。
workflow `d8f5008` で standalone 各 job が old モジュールを build するよう
修正し、final の timeout も延長した。以下の dedicated 結果は完全で、memory は
完了分のみ。絶対値の suite 間比較はせず、同一 suite 内の比を比較する。

**メモリ予算（`memory-runs.csv` / `memory-ops.csv` / `memory-breakdown.csv`、EPYC 7763、4 threads×50k×4 KiB）**

final `50668702815` の memory step は 60 runs 中 54 runs 完了（各 fs×limit
3〜5 reps）。残りは 20 分の step timeout で、うち `tmpdskfs_old` 128M の 1 反復が
15 分以上進行停止して timeout を誘発した（同 cell の他 3 反復は 1.2〜1.4 s で
成功）。new tmpdskfs は 128M を 5/5 完走。下記は完了した 54 runs の中央値で、
5 反復専用の再実行 job は同 suite の長時間化で採用しなかった（滞留原因は
cgroup reclaim と旧モジュールのどちらか未確定、次ラウンドの単離項目）。

| limit | fs | success | elapsed s median (min–max) | peak MB |
|---|---|---:|---|---:|
| 128M | tmpdskfs_old | 3/3 (+1滞留) | 1.36 (1.19–1.39) | 128.0 |
| 128M | tmpdskfs | **5/5** | **1.28** (1.23–1.35) | 128.0 |
| 128M | ext4 | 4/4 | 14.55 (12.58–15.32) | 128.0 |
| 128M | tmpfs | **0/5 OOM** | — (rc 137) | — |
| 256M | tmpdskfs_old | 5/5 | 1.24 (1.20–1.29) | 256.0 |
| 256M | tmpdskfs | 5/5 | **1.20** (1.14–1.27) | 256.0 |
| 256M | ext4 | 5/5 | 15.22 (10.66–16.03) | 256.0 |
| 256M | tmpfs | 5/5 | 0.62 (0.61–0.74) | 246.8 |
| 512M | tmpdskfs_old | 5/5 | 0.80 (0.78–0.81) | 263.8 |
| 512M | tmpdskfs | 4/4 | 0.80 (0.79–0.83) | 262.2 |
| 512M | ext4 | 4/4 | 6.62 (6.57–6.64) | 428.0 |
| 512M | tmpfs | 4/4 | 0.61 (0.61–0.62) | 246.9 |

- **低メモリ完走**: new/old tmpdskfs は 128M でも完了し、new は 5/5 完走・old は
  3/3 完了と 1 滞留。tmpfs は 128M で 5/5 OOM、ext4 は 128M で 14.6 s（tmpdskfs
  の約 11×）かかる。512M では tmpdskfs の peak 262 MB（old 264）、ext4 428 MB、
  tmpfs 247 MB で、tmpdskfs は ext4 より peak が小さい。
- **操作時間**（`memory-ops.csv`、ns/op）: 512M で read は new 2,067 / old
  2,085 / ext4 3,242 / tmpfs 1,568、create 22.0/22.9 µs（ext4 423 µs）、
  unlink 6.08/5.96 µs、rename 7.57/7.41 µs。256M は new/old create 38.6 µs、
  read 15.8/24.0 µs、unlink 6.1/6.1 µs、rename 7.65/7.66 µs。128M は
  create 39.7/45.1 µs、read 26.4/24.3 µs、unlink 6.37/6.24 µs、rename
  7.63/7.55 µs。低メモリでは ext4 が create 708–777 µs・read 289–304 µs と
  大きく劣化するのに対し、tmpdskfs は old/new 同等で明確な退行なし。
- 内訳（512M、`memory-breakdown.csv`）: tmpdskfs file 200,012 KB + kernel
  65,070 + anon 2,654、old file 200,012 + kernel 66,460。128M は file
  70,112 + kernel 58,072（reclaim で file cache が縮む）。

**通常操作（4 KiB、`micro-ops.csv`、EPYC 7763、2 reps 平均、ns/op）**

| op | tmpdskfs_old | tmpdskfs | ext4 | tmpfs |
|---|---:|---:|---:|---:|
| create | 10,998 | 11,015 | 26,034 | 9,467 |
| open | 2,990 | 2,966 | 3,078 | 2,954 |
| read | 1,441 | 1,449 | 2,259 | 1,153 |
| write | 2,010 | 2,037 | 2,638 | 1,229 |
| rename | 5,349 | 5,412 | 28,231 | 5,779 |
| unlink | 4,030 | 4,055 | 15,032 | 6,220 |
| readdir | 22,861 | **20,477** | 63,283 | 42,824 |
| stat | 1,912 | 1,951 | 1,926 | 1,863 |

最新は old と ±2% 以内（readdir は -10%）。ext4 に対し create 2.4×、rename
5.2×、unlink 3.7×、readdir 3.1×速く、tmpfs は read/write のみ速い。
サイズ別（`micro-sizes.csv`）は 64 KiB read 5.24→5.29 µs、1 MiB read
415→412 µs（old/new 同等、host storage 支配）、64 B write 1.75→1.66 µs、
read path（`read.csv`）は large_warm_preopen 3.13→3.15 ms、small_warm_preopen
1,304→1,356 ns（ext4 1,091、tmpfs 978）で退行なし。T16 並列の speedup は
`micro-conc.csv` で read 4.84→5.09、unlink 4.71→8.55、write 3.66→2.35 と
変動が大きく、単発値で断定しない。

**ファイル数スケール（`scale.csv`、EPYC 7763、1 rep、ns/op）**

| files | op | tmpdskfs_old | tmpdskfs | ext4 | tmpfs |
|---:|---|---:|---:|---:|---:|
| 100k | create | 8,503 | 8,402 | 32,708 | 9,421 |
| 100k | read | 1,063 | 1,095 | 2,031 | 916 |
| 100k | rename | 5,357 | 5,456 | 33,204 | 5,847 |
| 100k | unlink | 4,124 | 4,091 | 16,529 | 6,410 |
| 100k | readdir (ns/e) | 124.5 | **112.5** | 360.1 | 303.9 |
| 1M | create | 8,652 | 8,518 | 42,921 | 9,454 |
| 1M | read | 1,066 | 1,096 | 2,557 | 858 |
| 1M | rename | 5,804 | 5,811 | 37,715 | 6,145 |
| 1M | unlink | 4,249 | 4,244 | 26,704 | 6,501 |
| 1M | readdir (ns/e) | 108.3 | **97.7** | 341.5 | 308.2 |

最新は create/read/rename/unlink で old 同等、readdir は 100k/1M とも -10%。
1M で ext4 は create 5.0×、rename 6.5×、unlink 6.3×遅く、tmpfs は readdir
が 3.15×遅い。

**ディスク効率（`disk.csv`、EPYC 9V74、2 reps 中央値）**

- tmpdskfs old/new は同一: small64（50k×64 B）fs_alloc 3,203,072 B（1.001×）、
  physical writes 11.74/11.80 MB（3.668/3.686×）、small4k（20k×4 KiB）
  81,920,000 B（1.0×）/90.45 MB（1.104×）、large64m 67,108,864 B（1.0×）/
  71.44/71.70 MB（1.065/1.068×）。メタデータ変更による alloc 増なし。
- ext4 は small64 で 206.1 MB（64.4×）alloc / 276.4 MB（86.4×）write、
  small4k 1.01×/1.332×、large64m 1.0×/1.066×。tmpfs の small64 は
  page 単位 204.8 MB（64×）、writes 12.7 MB。

**既定 mmap（`mmap.csv`、EPYC 9V74、2 reps、128×64 KiB）**

- tmpdskfs old/new: cold 1,820/1,856 ns/page、warm 209/231、write_touch
  1,439/1,536、write_msync 29.1/51.8 µs/page。既定 mmap 経路は本ラウンド
  未変更で、msync の差は host writeback 状態の揺れと判断する（前ラウンド
  は 34.1→30.7 µs）。ext4 152/129/524/100,231、tmpfs 215/196/922/28。

**実 CI workload（`workloads.csv`、EPYC 9V74、2 reps、全 24/24 成功）**

| workload | tmpdskfs_old | tmpdskfs | ext4 | tmpfs |
|---|---:|---:|---:|---:|
| npm ci (s) | 1.15 | 1.16 | 1.12 | 1.13 |
| pnpm install (s) | 0.55 | **0.17** | 0.17 | 0.11 |
| cargo clone+build+test (s) | 15.57 | 15.53 | 15.50 | 15.32 |
| cargo peak (GB) | 1.293 | 1.282 | 1.176 | 0.910 |
| pnpm install step (ms) | 506 | **140** | 159 | 96 |

pnpm の range fsync 改善（old 0.55→new 0.17 s、ext4 同等、tmpfs 0.11 に
接近）は維持。npm/cargo は old と同等。`workloads-mmap.csv` は cargo で
read_folios 157,503（645 MB）、wp_folios 6,519（26.7 MB）、npm/pnpm は 0。

**backend 候補（`backend-*.csv`、Xeon 6975P-C、2 reps、全 cfg 成功）**

| cfg | cold read | warm read | write_msync | write_touch | peak write | peak read | 100k create | T16 diff write |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| single | 1,588 | 172 | 11,409 | 812 | 137.6 MB | 140.8 MB | 3,711 | 7,438 |
| multi4 | 1,583 | 164 | 11,977 | 804 | 137.8 | 140.3 | 4,438 | **4,102** |
| mmapdirect | **183.5** | **169** | **9,101** | 917 | **74.7** | **76.3** | 3,659 | 10,003 |
| memvfs | **151.9** | **131.5** | **11.8** | 663 | **73.2** | **74.4** | 2,973 | 4,244 |
| direct | 10,814 | 174 | 6,046 | 796 | 70.5 | 75.3 | 57,373 | 2,532,842 |
| ext4 | 96 | 83.5 | 30,329 | 303 | 144.6 | 142.8 | 12,446 | 2,845 |
| tmpfs | 165 | 145 | 11.7 | 638 | 73.2 | 75.1 | 3,082 | 4,645 |

（mmap 時間は ns/page、par は ns/op。）

- **mmap_direct 単一 owner 完了**: read-only は fault-around で cold
  1,588→183.5 ns/page（-88%）、warm は 169 vs single 172 で復旧、peak read
  140.8→76.3 MB（-46%）。writable mapping 直接化で peak write 137.6→74.7 MB
  （-46%）、write_msync 11.4→9.1 µs/page（-20%）、write_touch 812→917 ns
  （+13%）。8 MiB mmap write の disk write は single 11.36 MB vs mmapdirect
  11.33 MB で追加 I/O なし、fs_alloc 8.39 MB。COW clone は writable fallback
  で分離、truncate/write/再拡張と base backing sha256 不変を vfs-probe で確認。
- **memvfs** は memory backend 最小単一 owner の評価用プロトタイプ（peak
  73.2/74.4 MB、cold 151.9、write_msync 11.8 ns/page）。**direct** は batched
  後も 100k create 57.4 µs（single 3.71 の 15×）、T16 diff write 2.53 ms
  （single 7.44 µs の 340×）で不採用。**multi4** は T16 diff_inode_write
  1.81×改善だが 100k create +20%、same_file_write 21.7→32.5 µs と代償ありで
  既定 single のまま候補として保持（実 CI 2 reps でも同等〜pnpm 差のみ）。

### 18.4 Core Engine 単体 x86 最終再測

final run `50668702815` の x86 結果（EPYC 7763、VFS なし、`ns_engine`
n=200k、1 run、old `4875b2e` vs new `584559b`、ns/op）。PMU は x86 にない。

| workload | layout | lookup | readdir | rename | churn | mem MB |
|---|---|---:|---:|---:|---:|---:|
| npm | fixed16 | 223→225 | 21.5→21.0 | 9,077→**343** | 103,632→**174** | 18.37→18.73 |
| npm | packed | 249→**212** | 25.8→24.2 | 397→397 | 234→**187** | 14.80→14.80 |
| pnpm | fixed16 | 195→**188** | 21.4→20.0 | 10,101→**348** | 103,625→**174** | 18.42→18.79 |
| pnpm | packed | 278→**231** | 25.7→24.5 | 393→398 | 233→**187** | 14.83→14.83 |
| cargo | fixed16 | 297→**242** | 21.2→20.2 | 21,671→**357** | 104,792→**175** | 20.88→21.64 |
| cargo | packed | 374→**238** | 27.7→24.1 | 448→412 | 232→**187** | 17.16→17.16 |

build は fixed16 314→307 / 316→297 / 359→329 ns、packed 330→322 / 334→322 /
376→348 で -2〜-8%。x86 の lookup は 1 run で npm fixed が横ばい・packed が
速いなど workload 間で揺れるが、arm64 PMU（§18.2）の per-op instructions
-18〜-25%・cycles -21〜-24% と、rename/churn の 1〜2 桁改善・メモリ +2〜4%
（fixed16）/-0%（packed、packed は old 比 -19〜-21%）は再現した。fixed16 の
name_arena_bytes は n=200k で npm 2,016,024 B、pnpm 2,077,392 B、cargo
4,911,840 B、build 後の free block は 0。

### 18.5 判断・残る限界

- **固定クラス NameArena と hash fmix64** を既存 fixed16 に適用した結果、
  lookup は維持〜改善（arm64 -21〜-24%、instructions -18〜-25%）、rename/
  churn は 1〜2 桁改善し、free-list の線形走査と断片化を排除した。free block
  は churn 後も 0〜6 個（0〜216 B）に収まる。代償は fixed16 の長名 slack
  +1.9〜3.6%（packed は不変で -19〜-21%）で、adaptive 化は行わず既定
  fixed16・packed は低メモリ候補の 2 点を維持する。
- **Miri/CI**: `Node`/`Child` の padding 初期化と clone test 設定で Miri
  失敗を解消し、local/CI とも `tmpdskfs-engine`+`tmpdskfs-engine-kernel` の通常テスト・
  Z3・TLA+・Miri・fuzz smoke が成功（`50668528224`）。vfs-probe は mmap_direct
  の writable/truncate/COW clone を含め成功（`50668530370`）。
- **mmap_direct** は read-only の fault-around/writable direct/COW clone
  fallback まで検証完了。ただし partial last page/unaligned/multi-extent/hole
  は folio 経路のままで、既定化はせず mount option 候補。memvfs は inode
  eviction でデータを失い評価用プロトタイプのまま。multi4 は並列 write
  1.8×の一方 create +20% で既定 single を維持。
- **計測上の制約**: suite 間で runner が異なる（EPYC 7763、EPYC 9V74、
  Xeon 6975P-C、arm64 Neoverse-N2）。各 suite 内の old/new/ext4/tmpfs 比は
  同一 runner で有効だが、suite を跨ぐ絶対値比較はしない。arm64 PMU は L1D/
  cycles/instructions のみで L2/LLC/dTLB は unsupported、x86 は PMU なし。
  loop block は物理 block device ではない。final job の memory/backend は
  step timeout と残存 mount の影響で採用せず、dedicated run を採用した
  （workflow は timeout 延長・standalone suite の old build/入力対応済み）。
- **要求ID対応**: R1/R3/R4 は NameArena/hash/lookup/ChunkedVec/PMU 削減、
  R3/R4/M5 は mmap_direct fault-around/writable/COW/truncate 検証、
  R4/R6/M4 は ext4/tmpfs/old/new の同一条件比較と 3〜5-rep 低メモリ評価、
  M4/M6/M7 は通常テスト・Miri・vfs-probe・実 workload・disk 効率の継続確認。

## 19. 製品経路の最小化・mmap direct 既定化・理想経路との差分・低メモリ隔離・最終評価（2026-12-21 後半 5）

対象は通常の writer mount（checkpoint なし）と、checkpoint を共有する clone
mount。製品データ経路を **single backing file + clone 用 private backing** の
1 本に限定し、Core の VFS 固有状態・inode 相当・allocator・lock・cache・
extent 管理・間接参照を棚卸しした。本節の数値は特記なければ final run
`50710060366`（x86_64 Xeon Platinum 8573C、4 vCPU、seed 81）と dedicated
runs（counters `50710321570` Xeon 6975P-C、memory old `50710324405` EPYC 9V74、
memory new `50709740373` Xeon 6975P-C、vfs-probe `50709737480`）による。

### 19.1 機構の分類と削除・分離

| 機構 | 分類 | 処置・根拠 |
|---|---|---|
| Namespace（Node/Child/NameArena/固定クラス packed/fixed16、hash、ChunkedVec）、FileData（inline1 + extent arena）、dense allocator、per-mount Ctx | **本質的** | CI/Agent の create/lookup/read/write/rename/unlink に必要。Node/FileData は engine が所有 |
| Single backing file（通常）/ checkpoint 共有 + clone private COW backing（`BASE_LIMIT` 分割） | **本質的** | clone の isolation と通常 write の両方に必要。間接ブロックや block table なし |
| VFS C shim（inode/dentry/file_operations/super_operations）、inode metadata copy、aux handle | **OS 互換のみ** | Linux VFS が要求する i_mode/i_nlink/i_size/timestamps/i_blocks と `i_private` aux のみを保持。inode の所有権・検索・extent は engine。VFS page cache は mmap fallback と backing 用 |
| Direct mmap（page-aligned dense extent を backing page に直接 PTE map、read-only fault-around、writable `page_mkwrite`、clone writable は folio fallback） | **性能改善実証済み（既定）** | `mmap_direct` option を廃止し通常ファイルは常に direct vm_ops。cold 2,096→253 ns/page、warm 277→231、write_msync 36.0→25.2 µs/page。partial/unaligned/multi-extent/hole/clone shared writable は folio 経路を維持 |
| Chunk allocator の `GFP_NOFS` と engine lock 外の backing I/O | **本質的（reclaim 安全）** | 128M 時の direct reclaim 相互待ちを除去。lock 内は snapshot/commit のみ |
| Lock 統合（`ns_lookup_iget`、create_file の mode/aux/open、write_commit の size、release_inode の data release+close、truncate の size） | **性能改善実証済み** | lookup 2→1、unlink 3→2、create/write_new は 2（VFS lookup+create / snapshot+commit）。不要な lock 往復を削除 |
| gated counters / `tmpdskfs_file_hist`・mmap stats / path_probe / insn_audit / memrun 隔離 | **評価・計測用** | 通常経路は `tmpdskfs_stats_enabled=0` で atomic を触らない。製品判断には使わない |
| LRU `BlockStore`、backend trait/vtable、multi2/4/8/16、cpu 所有、mem/memvfs/block/direct backend、`cache=evict`、bounce buffer/temp alloc 実装 | **不要（削除）** | 製品経路から削除。shared crate 内の旧 backend/block/pool は製品ビルドから import しない。bounce/temp 列は評価 CSV に 0 で残るだけ |
| `build_dir` directory ingest、`priv_dir`、mount option `backend=`/`shards=`/`mem_storage=`/`mmap_direct=` | **不要（削除）** | tar ingest と通常 private backing に一本化。script/action の旧 option も削除 |
| `Ctx.store`/`next_block`/`CtxStats`/`FileExtents.peak`/`kfs_trace`/cache-stat report | **不要（削除）** | 状態・レポートを削除。必要最小の計測だけ gated 残置 |

現行の Core が持つ VFS 固有状態は「マウント ctx id」「tombstone 相当の名前
staging」「free-list/arena の再使用情報」に限られ、dentry/inode/page cache は
C 側（カーネル）にある。inode 相当の重複は Linux VFS 契約のための
mode/nlink/size/aux のみで、名前・extent・データ位置の二重管理はない。
データの間接参照は `foff → extent → doff` の直接対応だけで、indirect block は
持たない。dense data allocator は bump のみ（データ領域の再利用なし）で、
metadata の NameArena は固定クラス free-list で再利用する。

### 19.2 理想最短経路と現行差分（4 KiB、dense、warm）

計測は `path_probe.py` の単一 syscall とモジュール counter（lock 取得、
extent API、backing 呼び出し、copy event/bytes、chunk alloc/free）。
`locks` は engine の per-mount lock 取得数、`copy` は backing page cache と
user/page の間のコピー。値は counters run `50710321570`（2 rep）。

| 操作 | 理想最短経路 | 現行（locks / extent API / backing / copy） | 差分と理由 |
|---|---|---|---|
| create（`open(O_CREAT\|O_EXCL)`+close） | namespace insert + data handle を 1 lock、alloc は容量増時のみ、backing/copy 0 | **2 / 0 / 0 / 0**、chunk alloc 1、frees 0 | VFS が負の lookup → create を別 call で行うため +1 lock。`atomic_open` を新設すれば 1 にできるが、VFS callback 追加を避け未実施。alloc は node chunk の初回拡張 |
| lookup（cold dentry、既存名） | name 検索 + stat + aux + open を 1 lock、他 0 | **1 / 0 / 0 / 0** | 一致。`ns_lookup_iget` で統合済み |
| read 4 KiB（warm） | 1 lock で extent 解決、backing page cache から user iov へ 1 copy | **1 / 1 / 1 / 1（4096 B）** | 一致。bounce/temp alloc 0。`read()` の user copy は不可避（zero-copy は mmap direct が担当） |
| write overwrite 4 KiB | 1 lock で extent 解決、user から backing page cache へ 1 copy | **1 / 1 / 1 / 1（4096 B）** | 一致。 |
| write_new 4 KiB（既存 extent なし） | snapshot/alloc 1 lock → lock 外 backing copy → commit 1 lock、extent API は prepare+commit | **2 / 2 / 1 / 1（4096 B）**、alloc 0（inline extent） | 2 lock は lock 外 I/O のため必須。prepare 内で再利用 extent 探索と次の再利用境界探索を別々に行うが、API 呼び出し回数は 1（+commit 1）。holding lock across I/O は reclaim 安全のため不採用 |
| rename | 1 lock で old 削除 + new 挿入、他 0 | **1 / 0 / 0 / 0** | 一致 |
| unlink | namespace 削除 + data release を 1 lock が理想 | **2 / 0 / 0 / 0**、chunk free 2 | VFS の unlink と inode eviction（release_inode）が別 lifecycle のため +1 lock。open 中 inode があるため fuse は不可。free 2 は data/namespace chunk の実際の解放 |

静的コード寸法（`insn-audit.txt`、`.ko` の objdump、instructions / memory
operand / stack operand）は lookup 104/23/12、`ns_lookup_iget` 181/39/14、
create 122/45/18、read_iter
65/16/5、write_iter 113/35/17、rename 83/16/4、unlink 35/7/0、
read_segments 125/26/16、write_prepare 281/88/65、write_commit
1022/268/133、release_inode 86/8/0。write_commit は extent insert と
neighbor merge を含むため最大だが、hot path の多くは 35〜165 instructions
に収まる。VFS 呼び出しは各 syscall 1 callback（create の open は lookup と
create の 2 callback）、backing I/O は各操作 0〜1 回。

### 19.3 mmap direct 既定化と正当性

`mmap_direct=1` option と folio 既定分岐を削除し、通常ファイルの VMA は常に
`tmpdskfs_direct_vm_ops` を設定する。dense で page-aligned な extent だけが
backing page を直接 map し、partial last page / unaligned / multi-extent /
hole / clone shared writable は従来 folio 経路へ fallback する。read-only
fault-around は uptodate な隣接 backing page のみを map し、cold page の
追加 backing I/O を発生させない。

vfs-probe `50709737480`（commit `daf4ba0`）および `50712066525`（最終
`374ff7f`）は default direct mmap で
隣接ファイルの隔離、truncate 中の mapping、unlink 後の mapping 寿命、
並行 write + mmap read、writable mmap と engine write/fsync の可視性、
COW clone の分離と base sha256 不変、COW allocation failure をすべて成功。
`run.sh` の通常テストと `cargo test -p tmpdskfs-engine -p tmpdskfs-engine-kernel` も
継続成功。mmap 数値は 19.5 に示す。

### 19.4 低メモリ・128 MiB 滞留の単離と隔離

- **new tmpdskfs**: `GFP_NOFS` chunk alloc と lock 外 backing I/O 化（`daf4ba0`）後、
  128M を 10/10 成功（`50709740373`、Xeon 6975P-C、0.70〜0.87 s）、final
  でも 128/256/512M を各 5/5 成功。以前の 128M timeout は
  `pgscan_direct` 増加を伴う lock 内 reclaim と整合し、修正後は再現しない。
- **old module (`f24fded`)**: 128M を 10/10 成功（`50710324405`、EPYC 9V74、
  1.73〜2.81 s）、256/512M も 5/5 成功（`50710063301`）。一方、複数 job を
  同時実行していた `50709743081` では old 128M r5 が 1 回 60 s timeout し、
  後続 cell が `insmod: ERROR: File exists` で失敗した。単独実行では再現せず、
  原因は旧版固有か同時 I/O 負荷かを切り分けられないため未確定のまま明記する。
- **隔離設計**: `memrun.sh` は cell ごとに独立 cgroup と timeout（既定 60 s）、
  timeout 時に `cgroup.kill` 後 **待ち続けず** 124 で返し、stack dump は
  task ごとに有界化。suite は cell ごとに独立 mountpoint/image を使い、
  timeout/OOM を区別して記録し、module が残った場合は tmpdskfs 系 cell だけを
  明示的に skip（rc=125）して ext4/tmpfs を継続する。timeout 時に残った
  module が後続 cell を `File exists` で汚染しない。final artifact はこの
  修正前の分類で tmpfs 128M の OOM kill（signal 9）を `timeouts.log` に
  記録したが、`cells/*.time` は signal 9・peak なしで OOM と判定できる。
  さらに harness/sampler を cgroup 外（workload のみ cgroup 内）へ移し、
  OOM kill で harness が死なず分類できることを `50712594583`（tmpfs 128M
  oom_kill=3・`memory cell oom-killed`、tmpdskfs 128M 成功）で確認した。
  final の memory peak は旧 harness が同じ cgroup にいた分だけ数 MB 上振れ
  し得る（tmpdskfs に不利な保守的値）。

final memory（Xeon 8573C、5 rep、`memory-runs.csv` / `memory-ops.csv` /
`memory-breakdown.csv`）:

| fs | 128M | 256M | 512M | 512M peak |
|---|---|---|---|---|
| tmpdskfs | **5/5 2.29 s** | **5/5 1.72 s** | **5/5 1.08 s** | **269 MB**（file 200 + kernel 64） |
| ext4 | 5/5 11.29 s | 5/5 11.41 s | 5/5 6.56 s | 504 MB（file 421 + kernel 79） |
| tmpfs | **OOM 5/5** | 5/5 0.40 s | 5/5 0.40 s | 255 MB（shmem 200 + kernel 49） |

128M では tmpdskfs が ext4 より 4.9× 速く完走、tmpfs は全滅。256/512M では
tmpfs が速く、tmpdskfs は 512M で ext4 より peak を 47% 削減しつつ 6.0× 速い。
tmpfs 比では 512M peak +5%、時間は 2.7×。tmpdskfs の tight 128/256M は
memory limit ちょうどまで使い切るが完走する。

### 19.5 最終同一 runner 評価（Xeon 8573C、old `f24fded` vs new、ext4/tmpfs）

**micro（4 KiB、10k ops、2 rep median、ns/op）**

| op | tmpdskfs_old | tmpdskfs | ext4 | tmpfs |
|---|---:|---:|---:|---:|
| create | 5,335 | 5,293 | 12,110 | 4,561 |
| open | 1,369 | 1,390 | 1,554 | 1,453 |
| stat | 988 | **986** | 1,129 | 1,073 |
| read | 1,089 | 1,078 | 1,496 | 1,044 |
| write | 1,515 | 1,482 | 1,730 | 1,173 |
| rename | 2,786 | **2,734** | 14,581 | 2,767 |
| unlink | 2,249 | **2,148** | 6,823 | 3,222 |
| readdir | 18,992 | **16,786** | 42,021 | 48,439 |

tmpdskfs は ext4 比で create 2.3×、rename 5.3×、unlink 3.2×、readdir 2.5×
速い。tmpfs との差は create 1.16×、rename 同等、unlink 1.50×、readdir 2.9×。
old 比は readdir -12%、unlink -4.5%、rename -2%、他は ±2% 以内。

**scale（1M files、256 dirs、1 rep）**: tmpdskfs create 3,761 ns（old 4,037、
ext4 40,343、tmpfs 4,728）、readdir 89.4 ns/entry（old 130.1、ext4 219.5、
tmpfs 322.5）。大量ファイルでも tmpdskfs は ext4 より create 10.7×、readdir
2.5× 速い。

**workloads（2 rep、median s）**: pnpm tmpdskfs **0.18**（old 0.48、ext4 0.60、
tmpfs 0.14）、npm 1.33（old 1.32、ext4 1.77、tmpfs 1.31）、cargo 18.76
（old 19.12、ext4 20.26、tmpfs 18.43）。cargo peak 1.261 GB（old 1.284、
ext4 1.231、tmpfs 0.915）。pnpm は range fsync 修正が old 比 -62% として
再現。npm/cargo は old と同等〜微改善で、cargo は tmpfs 比 +25% メモリ。

**mmap（2 rep、ns/page）**: cold tmpdskfs **252.6**（old 2,095.7、ext4 122.8、
tmpfs 246.5）、warm 231.5（old 277.4、ext4 126.5、tmpfs 219.8）、
write_msync 25,220（old 35,955、ext4 68,393、tmpfs 22.9）、write_touch 1,411
（old 1,415、ext4 424、tmpfs 1,017）。direct mmap 既定化で cold は old 比
-88%（8.3×）、warm -17%、msync -30%。ext4 は still cold/warm が速く、
tmpfs は msync が速い。

**disk（2 rep、logical write に対する比）**: tmpdskfs small64 alloc 1.001× /
write 1.191×、small4k 1.000×/1.002×、large64m 1.000×/1.002×。old は
1.001×/1.036×、1.000×/1.002×、1.000×/1.002×。ext4 は small64 alloc 64.4×、
tmpfs は backing なし。small64 の write 倍率は writeback 状態の影響で、
alloc 倍率は tmpdskfs/old とも 1.00× で ext4 の inode 表 64× を回避。

**backend（1 rep、single=既定 direct mmap vs ext4/tmpfs）**: 64 KiB mmap
cold 246.2（ext4 121.6、tmpfs 256.8）、warm 240.0（119.5、219.8）、
write_msync 23,446（71,929、25.6）、write_touch 1,410（430、1,041）ns/page。
peak memory は write 75.2 MB（ext4 145.0、tmpfs 73.4）、mmap-read 76.5 MB
（144.8、75.7）。8 MiB mmap write の disk write は 11.08 MB（ext4 16.39 MB、
tmpfs 4 KiB）。par T16 diff_inode_write は single 11,470 ns（ext4 3,667、
tmpfs 6,859）で、単一 global lock の並列書き込みコストが残る。

**Core Engine 単体（VFS なし、`ns_engine` x86、n=200k、1 run、ns/op）**:
fixed16 lookup npm 179.3（old 208.8、-14%）、pnpm 176.4（203.6）、cargo
220.2（285.5）；rename 369〜375（old 11,400〜20,377）；churn 162〜170
（old 127,804〜128,928）；packed lookup 279〜306（old 297〜350）。fixed16
memory npm 18.74 MB（old 20.94）、pnpm 18.80（20.99）、cargo 21.64（23.45）；
packed は 14.80/14.83/17.16 MB で old と同等。Core 単体の lookup 179 ns に
対し VFS の warm stat 986 ns・path_probe lookup 4,550 ns は、syscall・path
walk・dentry/inode・C shim・per-mount lock の分を含む。VFS 経由の read/write
は backing page cache と user copy を含む 1,078/1,482 ns で、engine の
extent 解決以外は VFS/カーネルコピーが支配する。静的 instructions は
19.2 の通りで、arm64 PMU の旧比較（§18.2）では lookup instructions
-18〜-25%、cycles -21〜-24% を確認済み。

### 19.6 判断・残る限界

- **削除の効果**: 製品経路は single backing + direct mmap の 1 本になり、
  LRU/cache/backend 選択の状態・lock・コピー・mount option を失った。
  create は still 2 lock（VFS lookup+create）、unlink は 2 lock（unlink+evict）、
  write_new は 2 lock（snapshot+commit）で、いずれも VFS lifecycle か lock 外
  I/O の正当性に由来する。それ以外の lookup/read/write/rename は 1 lock・
  bounce 0 で理想経路と一致する。
- **残る制約**: `atomic_open` 未実装のため create の負 lookup lock が残る。
  dense allocator は bump のみでデータ領域を再利用しない（churn 時の backing
  増加は未評価）。clone writable の共有 extent は folio fallback、partial/
  unaligned/multi-extent/hole も folio 経路。single global lock のため T16
  書き込みは ext4/tmpfs より遅い。物理 block device は未評価（loop のみ）。
  old module の 128M 同時負荷 timeout は単独 10/10 では再現せず原因未確定。
  x86 は HW PMU なし、arm64 は L1D/cycles/instructions のみ。
- **要求対応**: R1（全機構の分類・不要機構削除・Core 状態再監査）は 19.1、
  R2（六操作の理想経路と命令/メモリ/lock/alloc/copy/VFS/backing 差分）は
  19.2、R3（mmap direct の正当性・性能・既定化・二重保持削減）は 19.3/19.5、
  R4（128M 滞留単離・独立 timeout/cleanup/隔離）は 19.4、R5（ext4/tmpfs 比較・
  Core 単体と VFS 差分・速度/命令/メモリ/disk）は 19.5、M4〜M7 は継続テスト・
  vfs-probe・最終同一 runner 評価で確認した。

## 20. 新 baseline（round 7 削減後）での並列 write 分離・bump/一括回収の実測・atomic_open・最新比較（2026-12-21 後半 6）

round 7 末尾（`d6ecc94`）を新しい baseline とし、そこからの変更は
「不要な仕事をしない」方向だけに限定した。製品データ経路の
single backing file + clone private backing + direct mmap は変えていない。
実装変更は (1) VFS `atomic_open` と Core の lookup-or-create 統合、
(2) 空 mapping での `unmap_mapping_range` 省略、
(3) deferred-release kthread を module init ではなく最初の defer Clear 時に
作る遅延生成、の 3 点。新機能・キャッシュ・GC・multi-shard は追加していない。
結果は `results/fs-body/`（前ラウンドは `baseline-d6ecc94/`）に保存。

### 20.1 並列 write: Core global lock と backing inode 直列化の分離

独立ファイルへの上書き書き込みで共有される Core 状態を確認した:
既存 extent の overwrite は `write_prepare` で file handle table の読み取りと
そのファイルの inline extent map の読み取りだけを行い、`write_commit`・
namespace size 更新・dense allocator・共有 extent arena には触れない。
書き込み経路で共有される可変資源は single backing file（ホスト ext4 の
1 inode）である。Core 側は per-mount lock を持つが、計測では無視できる。

`par` 最終結果（Xeon 6975P-C、2 rep、64 KiB、`par.csv` / `host-inode.csv`）:

| 対象 | T1 | T4 | T16 | T16で観測した Core lock |
|---|---:|---:|---:|---|
| ホスト ext4 `same_inode` pwrite | 1,873 ns | 7,659 ns | **6,838 ns** | — |
| ホスト ext4 `diff_inode` pwrite | 1,859 ns | 3,062 ns | **2,467 ns** | — |
| tmpdskfs `diff_inode_write` | 2,038 ns | 7,251 ns | **6,937 ns** | locks 1/op、contended 3、wait 計 **1.7 µs** |
| ext4 `diff_inode_write` | 1,784 ns | 2,691 ns | 3,204 ns | — |
| tmpfs `diff_inode_write` | 2,728 ns | 3,832 ns | 3,629 ns | — |

T16 の tmpdskfs はホストの **same-inode pwrite 6.84 µs とほぼ一致**し、Core lock の
待ちは 1,600 ops 合計 1.7 µs（1 op あたり約 1 ns）だった。したがって
独立ファイル write の並列性能は Core global lock ではなく、single backing
inode に対するホスト FS の buffered write inode lock（ext4 の `inode_lock`）
で決まる。multi4 等の sharded backing を再導入すればこの直列化は減るが、
削除した multi-backend を別名で戻すことになり、single backing の最小構成にも
反するため採用しなかった。共有状態を減らす代わりに、以下で不要な仕事を削除した。

- **atomic_open（R3/VFS adapter）**: Core に VFS 固有フラグを持ち込まず、
  `tmpdskfs_ns_lookup_or_create_file` が 1 lock で「既存名の lookup+stat+aux+open」
  または「新規 regular file の create+handle+meta」を行い、C 側は `created`
  と metadata だけを見て `O_EXCL`/open を処理する。負 lookup + create の
  lock 2→1、検索 2→1 になり、`path-ops.csv` の create は **locks=1** と
  なった（round 7 は 2）。`atomic_open` は hashed negative dentry と
  in-lookup dentry を区別して `d_instantiate` / `d_splice_alias` を使う。
  並列 create（`diff_dir_create` T16）は tmpdskfs **3.63 µs**、ext4 9.32 µs、
  tmpfs 3.58 µs、locks 1/op（contended 532、wait 計 367 µs）。
- **空 mapping の `unmap_mapping_range` 省略**: direct mmap は backing page を
  直接 map しており、tmpdskfs inode の folio cache は fallback 経路だけが持つ。
  書き込み後に inode mapping が空なら unmap 対象の cached folio はないため、
  `mapping_empty()` のとき unmap を呼ばない（fallback folio がある場合のみ
  従来どおり invalidate/unmap）。毎 write の mapping interval-tree lock を
  不要にした。
- **deferred-release kthread の遅延生成**: 通常の CI/Agent mount は
  `tmpdskfs_defer_release=0` で同期 release のため、module init で kthread を
  作らない。最初に deferred Clear を使う mount でだけ生成する。

静的命令数（`insn-audit.txt`）は `tmpdskfs_atomic_open` 191/43/23、
`tmpdskfs_ns_lookup_or_create_file` 280/68/36、`tmpdskfs_write_iter` 115/35/17、
`tmpdskfs_read_iter` 65/16/5、`tmpdskfs_write_prepare` 281/88/65、
`tmpdskfs_write_commit` 1022/268/133。理想経路との差分は create の別 lookup が
消えた一方、unlink の 2 lock（unlink+evict）と write_new の 2 lock
（snapshot+commit）は VFS lifecycle / lock 外 backing I/O のため残る。

### 20.2 領域管理: bump + 一括回収と長時間 Agent の実測

データ領域は従来どおり **bump allocation + mount 破棄時の一括回収** で、
ファイル単位のデータ解放・GC・free-list は追加していない。metadata の
固定クラス free-list（NameArena/SharedExtents/FileFree）は round 6 で
rename/churn を 1〜2 桁改善し断片化を抑えた O(1) のスロット再利用であり、
データ用 GC とは分離して維持する（churn の実 workload に必要）。今回、
長寿命 Agent の条件を 2 種類の反復で測定した（最終 run、Xeon 6975P-C、2 rep、
`longrun-churn.csv` / `longrun-npm.csv`）。

1. **synthetic churn**: 1 mount 内で 5,000 files × 4 KiB の create→unlink を
   5 cycle 反復。live logical は unlink 後 0 だが tmpdskfs の backing は
   **1 cycle ごとに 20.48 MB 増加**し、5 cycle で 20.5→102.4 MB。ext4 は
   内部使用量が 20.64→0.16 MB に戻り（loop image 本体のホスト割当は別）、
   tmpfs は 0。tmpdskfs は累積書込量に比例して backing が伸びる。
2. **real npm ci 反復**: 同じ mount の workspace で `npm ci` → `rm node_modules`
   を 3 cycle 反復（live workspace 77.36 MB 一定）。tmpdskfs の backing は
   83.36→166.66→249.96 MB（**+83.3 MB/cycle**）、ext4 の内部使用量は
   89.25 MB 一定（loop image のホスト割当は 161.8→283.7 MB）、tmpfs は
   backing 0。cycle 時間は 853/861/856 ms で FS 間差はほぼなし。

問題になる条件は「同じ mount を長時間保持したまま、ツリー全体の再作成・
再インストールを繰り返して累積書込量が backing サイズを超える」場合である。
CI job の単回寿命や workspace を job/phase ごとに破棄する運用では backing も
一緒に消えるため個別回収は不要と判断した。長時間 Agent では既存の workspace
destroy/recreate（一括回収）でリセットする方針とし、個別回収機構や GC は
追加しない。ハーネスの `truncate -s 8G` は容量上限ではなく、実際の上限は
ホスト FS の空き容量/クォータ/VM ディスクである（§21.4）。累積書込がその
上限に達するまでの cycle 数は backing 容量と累積書込量で決まり、4 KiB churn
約 20.48 MB/cycle、npm ci 約 83.3 MB/cycle を目安にする。

### 20.3 最新版の総合評価（最終 run `50731095168`、Xeon 6975P-C、4 vCPU）

製品コードは `b5a405a`（+ 遅延 kthread を `82c6f23` で x86 vfs-probe 検証）。
`old` は `f24fded`。`errors.log` は空、全 suite 成功。memory は 3 rep、
その他 2 rep（scale 1 rep）。絶対値は runner 内比較のみ有効。

- **速度（4 KiB、ns/op）**: tmpdskfs create 3,735 / rename 1,902 / unlink 1,643 /
  readdir 11,601 / read 880 / write 1,105 / stat 806。ext4 は
  8,690 / 10,976 / 4,830 / 29,393 / 1,099 / 1,172 / 910、tmpfs は
  3,080 / 1,782 / 2,155 / 38,089 / 826 / 824 / 771。tmpdskfs は ext4 比で
  create 2.3×、rename 5.8×、unlink 2.9×、readdir 2.5× 速く、tmpfs 比では
  rename 同等・unlink 1.3× 速い。`cycles_per_op` は tmpdskfs create 9,984、
  readdir 31,225、rename 5,040、write 2,891。
- **scale 1M files**: tmpdskfs create 2.68 µs（ext4 27.8、tmpfs 3.19）、
  read 423 ns（2,610 / 561）、rename 2.48 µs（27.4 / 2.31）、unlink
  2.00 µs（15.7 / 2.46）、readdir 58.2 ns/entry（143.7 / 335.4）。
- **memory（cgroup budget、3 rep）**: tmpdskfs 128/256/512M は各 3/3、
  0.72/0.73/0.62 s、4G 0.44 s、4G peak **268.3 MB**（file 200.0 MB、
  kernel 62.9 MB、slab 62.6 MB）。ext4 は 128/256/512M 5.35/10.17/5.74 s、
  4G 0.86 s、4G peak 295.7 MB（file 220.6 + kernel 72.2）。tmpfs は 128M が
  OOM 3/3、256/512/4G 0.30 s、4G peak 253.6 MB。512M で tmpdskfs は
  limit を超えず ext4 より peak -42%、4G でも ext4 比 -9%・tmpfs 比 +6%。
- **実 workload（2 rep、median）**: pnpm tmpdskfs **0.14 s**（old 0.20、
  ext4 0.18、tmpfs 0.10）、npm 0.91（old 0.88、ext4 0.96、tmpfs 0.88）、
  cargo 14.29（old 14.32、ext4 14.94、tmpfs 13.97）。CPU は user で
  pnpm 0.08 s（ext4 0.07、tmpfs 0.06）、npm 1.14（1.12、1.11）、cargo 33.50
  （33.68、33.28）で FS 差は小さい。cargo peak は tmpdskfs 1.262 GB vs
  ext4 1.188、tmpfs 0.902 GB。
- **disk（2 rep）**: tmpdskfs small64 alloc 1.001×、small4k/large64m 1.000×、
  write 倍率は 1.048/1.002/1.002（old 1.052/1.003/1.002）。ext4 small64
  alloc 64.4×、tmpfs は backing なし。
- **mmap（2 rep、ns/page）**: tmpdskfs cold 164.6（old 1,498.7、ext4 101.9、
  tmpfs 165.0）、warm 156.4（old 117.6、ext4 76.7、tmpfs 133.1）、
  write_msync 8,132（old 6,371、ext4 26,494、tmpfs 11.8）、write_touch 894
  （old 779、ext4 303、tmpfs 639）。direct mmap 既定化は round 7 から継続。
- **生成・初期化・破棄（lifecycle、2 rep、ms）**: tmpdskfs は image 1.0、
  mount 1.5、populate 24.0、export 4.0、destroy 6.0、total 38.0。ext4 は
  6.5 / 4.5 / 36.5 / 6.0 / 31.0 / 86.5、tmpfs は 0 / 1.5 / 25.0 / 4.0 / 5.5 /
  37.5。module load は 3 ms（1 回）。tmpdskfs は mkfs 不要・mount/破棄が軽く、
  populate は ext4 より約 2/3。tmpfs と total 同等。
- **backend isolation（1 rep）**: single peak write 74.7 MB（ext4 143.0、
  tmpfs 72.8）、8 MiB mmap write の disk write 11.69 MB（ext4 17.56、
  tmpfs 4 KiB）。T16 diff_inode_write は single 6.94 µs（ext4 3.20、tmpfs
  3.63）で、上記 backing inode 直列化の差。
- **Core Engine 単体（VFS なし、x86 n=200k、old vs new）**: fixed16 lookup
  npm 131→**110 ns**、pnpm 135→**115**、cargo 157→**132**、packed も
  192→175 / 189→164 / 205→177。rename は fixed16 8.9–17.1 µs→**284–285 ns**、
  churn 102.7–103.7 µs→**122–125 ns**（packed churn 157–164→130–131 ns）。
  fixed16 memory は old 比 +1.9〜+3.6%（npm 18.37→18.73 MB、pnpm
  18.42→18.79、cargo 20.88→21.64）で packed は不変（14.80/14.83/17.16 MB）。
  VFS 経由の stat 806 ns / create 3.7 µs との差は syscall・path walk・
  dentry/inode・C shim・per-mount lock を含む。

### 20.4 x86_64 / arm64 の実 workload と残る arm64 blocker

`fs-body-eval` の workloads job を **x86_64/arm64 マトリクス**にし、
実際の npm ci / pnpm install / cargo build+test を各 FS で計測するようにした。
x86_64 は最終 run の上表どおり 24/24 成功（tmpdskfs/old/ext4/tmpfs）。

arm64 では tmpdskfs の **write(2) 経路がカーネルをハングさせる既存問題**が
再現し、arm64 の tmpdskfs 実 workload は完走できなかった。今回の切り分けで
分かったこと: arm64 でも module の insmod、mount、mkdir/rmdir、lookup
（negative 含む）、create-only（touch）、truncate、open+O_TRUNC は成功する。
一方、既存/新規 regular file への write syscall で hung する。module の
relocation（`-Z plt=yes` の arm64 無効化）と deferred-release kthread の
遅延化は arm64 では問題を解消せず、Rust/Core の write 経路内で停止する
（`write_prepare` の単純化を試した診断でも同様）。mount 後の mkdir/create が
通るため single backing/namespace 自体ではなく、arm64 固有の write 経路側の
カーネル hang として切り分け中で、x86_64 の結果には影響しない。同じ matrix で
arm64（Neoverse-N2）の ext4/tmpfs 実 workload を取得した（2 rep、全 2/2 成功、
`workloads-arm64.csv`）: npm ext4 1.56 s / tmpfs 1.26 s、pnpm 0.48 / 0.11 s、
cargo 20.20 / 18.52 s。arm64 の tmpdskfs 実 workload は上記 write hang のため
未達（blocker 記録）。

追記: この arm64 write hang は §21 で Rust の x18 使用とカーネル C の
shadow call stack (SCS) の ABI 不一致と特定し、`-Z fixed-x18` で解消した。
arm64 の tmpdskfs を含む実 workload と通常操作・メモリ・ディスク評価は
§21.3、ディスク上限・ENOSPC 検証は §21.4 を参照。

### 20.5 判断・残る制約

- **並列 write**: Core global lock は independent overwrite でほぼ競合せず
  （1,600 ops で待ち計 1.7 µs）、律速は single backing inode のホスト inode
  lock だった。sharded backing（旧 multi4 等）は再導入せず、single backing を
  維持する。同一ファイルへの並列 write は backing 側の同一 inode/range と
  VFS write の直列化で T16 19.9 µs（ext4 26.8、tmpfs 43.3）となる。
- **不要処理の削減**: atomic_open で create の lookup+create を 1 lock に
  統合し、空 mapping の unmap を省略し、deferred-release kthread を遅延化。
  新規 FS 機構・cache・GC・shard は追加していない。
- **領域管理**: bump + mount 破棄の一括回収を維持。長時間 Agent の累積
  書込（churn 20.5 MB/cycle、npm 83.3 MB/cycle）はホスト FS の容量/クォータ
  まで伸びるため（固定の内部上限なし、§21.4）、個別回収ではなく workspace
  destroy/recreate でリセットする。
- **制約**: arm64 tmpdskfs の write hang は §21 で解消。物理 block device
  未評価（loop のみ）、x86 HW PMU なし、arm64 PMU は前ラウンドの
  L1D/cycles/instructions のみ、arm64 の micro cycles は bench の x86 TSC
  依存で 0（CPU 時間は workloads/memory の user/sys を参照）。最終 x86 run は
  `b5a405a`、遅延 kthread は `82c6f23` 以降の x86 vfs-probe で検証済みだが、
  その変更後の lifecycle 再計測は未実施（差は module init の kthread 1 本）。
  要求ID対応: R1 は 20.1/20.2、R2 は 20.1/20.3、R3 は atomic_open と 20.1、
  R4 は 20.1–20.3、R5 は 20.3/20.4、M4〜M7 は x86 vfs-probe 50734378581・
  最終同一 runner・workload 実測で確認。arm64 の追補は §21。

## 21. arm64 write hang 修正（x18/SCS ABI）と x86_64/arm64 評価、ENOSPC・上限検証（2026-12-21）

### 21.1 原因特定・修正: Rust の x18 使用とカーネル shadow call stack の不一致

arm64 で regular file への write(2) が返らず runner の CPU が応答しなくなる
問題を、対象関数を絞った kprobe/ftrace と逆アセンブリで特定した。x86_64 の
write 経路は正常で、arm64 だけの ABI 問題だった。

- 症状: `tmpdskfs_write_iter` 入口 → `kfs_lock` → `write_prepare` 内の
  `kfs_stat_extent` 入口までは trace に出るが、その後の `write_commit` /
  backing write / `kfs_unlock` には到達しない。プロセスは `R (running)`、
  `wchan=0`、別 CPU からの sysrq-l NMI/IPI にも応答せず、ファイルサイズは 0 の
  まま。insmod/mount/mkdir/lookup/create-only/touch/truncate/open+O_TRUNC は
  成功するため、write 経路固有だった。
- 逆アセンブリ: arm64 カーネル C は `CONFIG_SHADOW_CALL_STACK` 用に
  `paciasp; str x30, [x18], #8; ... ldr x30, [x18, #-8]!; autiasp` を全 C
  関数の prologue/epilogue に置き、**x18 を SCS ポインタとして常時保持**する
  （`tmpdskfs_write_iter`、`tmpdskfs_write_iter_direct`、`kfs_lock` など）。
  一方 `aarch64-unknown-none` 向け Rust オブジェクトは x18 を予約せず、
  caller-saved の汎用レジスタとして使っていた。たとえば
  `tmpdskfs_write_prepare` は `mov w18, w25` で `max` を保持し、`lookup_ctx` /
  `Segments::next` も x18 をスクラッチに使う。ベース arm64 Rust オブジェクト
  には x18/w18 が 224 箇所あった（`tmpdskfs_write_prepare` の frame は
  `sub sp, sp, #0xf0`、C 側 `tmpdskfs_write_iter_direct` は 16 B 整列の
  frame）。Rust → C の呼び出しや C への復帰時に x18 が壊れ、次の C
  prologue/epilogue の SCS アクセスが fault、EL1 exception が再帰して
  割り込みを隠したまま CPU が固まる。マーカー挿入試験で結果が
  非単調だったのは、C 呼び出しの追加が Rust のレジスタ割り当てを変え、
  たまたま x18 を使わないコード列になったためと説明できる。
- 修正: `experiments/rust-freestanding/vfs_probe/Makefile` の arm64 だけに
  `RUST_X18 := -Z fixed-x18 -C unsafe-allow-abi-mismatch=fixed-x18` を追加
  （x86 は空）。`-Z fixed-x18` は既存の x86 `-Z plt=yes` と同じく
  `RUSTC_BOOTSTRAP=1` の範囲で使い、x18 を完全に予約する。
  `unsafe-allow-abi-mismatch` は sysroot の prebuilt core が fixed-x18 なしで
  ビルドされているため必要な例外で、モジュールの非 panic 経路が呼ぶ外部は
  カーネル `mem*` と C エントリだけ、core の panic stub は `BUG()` で停止する。
  修正後の arm64 Rust オブジェクトは x18/w18 参照 **0**。
- 検証: 制御 run で `file_size=6`・プロセス正常終了を確認。arm64/ x86_64
  vfs-probe マトリクス `50754978324` が両方 success、ENOSPC テスト追加後の
  `50756322705`（`c07c694`）も両方 success。vfs-probe workflow は arm64 の
  Rust オブジェクトに x18/w18 が現れたら落ちる静的ガードを持つ。新しい
  キャッシュ・GC・shard・データ経路の機構は追加していない。

### 21.2 x86_64 / arm64 の逆アセンブリ・ABI・スタック・atomic・整列の比較

| 項目 | x86_64 | arm64 | 確認結果 |
|---|---|---|---|
| C ABI / FFI 引数 | SysV ABI。`ctx,h,pos,len,doffs,lens` を 6 レジスタ、`is_new,max,count` を stack 渡し。Rust `write_prepare` は `sub $0xa8`（6 push 後、ローカル 168 B）で `0xe0/0xe8/0xf0(%rsp)` から 3 引数を読む | AAPCS64。`ctx,h,pos,len,doffs,lens,is_new,max` を x0–x7、9 番目 `count` を `[sp]` 渡し。Rust は `sub sp,#0xf0` 後 `[sp,#0xf0]` から読む。C 側も `str x0,[sp]` で渡す | 引数順・型（u32/u64/ポインタ）は一致。C プロトタイプと Rust 定義に不一致なし。arm64 の 9 番目 stack 引数も正しく一致 |
| レジスタ制約 / 特別 ABI | SCS なし。`-Z plt=yes`、SSE/AVX 無効化 | カーネル C は x18 を SCS ポインタに使用（`str x30,[x18],#8` / `ldr x30,[x18,#-8]!`）。Rust の既定 x18 使用が唯一の不一致だった → `-Z fixed-x18` で予約 | 修正後は C/Rust とも x18 を触らない。`-Z plt=yes` は arm64 で無効のまま |
| スタック使用量 | Rust `write_prepare` ローカル 168 B + callee-save 48 B。C `tmpdskfs_write_iter` 128 B（disasm `sub sp,#0x80`） | Rust `write_prepare` frame 240 B（`sub sp,#0xf0`）、`lookup_ctx`/`next` 各 32 B。C `write_iter` 128 B。C `write_iter_direct` は 1,232 B（3 配列 64 要素）で kernel の frame 警告対象だが 16 KiB stack に対して余裕 | 両者ともスタックオーバーフローなし。arm64 の 9 引数は Rust が callee-save を stack に保存してから読む |
| atomic / barrier | Rust hot path に lock/xadd/cmpxchg/rdtsc なし。C の per-ctx mutex / atomic64 が排他 | Rust hot path に ldadd/ldxr/stxr/cas/dmb なし。C の kernel mutex / atomic64 / 16 B 整列ロックが排他 | atomic 実装差による write hang ではない。`cycles_per_op=0` は bench が x86 TSC のみのため（arm64 は CPU 時間を workloads/memory で計測） |
| alignment / FP・SIMD | 8 B 整列の u64 配列・ポインタ渡し、`-msse,-avx` 相当の Rust feature 無効化 | SP 16 B 整列（frame 0xf0 / C 0x540 とも 16 の倍数）、8 B 整列の u64 配列。FP/SIMD/HFA 引数なし、`-C target-feature=-neon` | 境界の整列・浮動小数点 ABI 問題なし。Rust の配列・ポインタは C と同一レイアウトで書き込む |
| fault 時の挙動 | 正常に ENOSPC / 部分 write を返す | 修正前は x18 破壊による C prologue の SCS fault が例外再帰し、割り込み不能で CPU hang | x18 予約後、arm64 も通常の write / ENOSPC 返却へ復帰 |

### 21.3 arm64 総合評価（run `50755319812`、Neoverse-N2、4 vCPU、2 reps、3 FS）

artifact `fs-body-arm64`（checkout `eff4c89`、製品修正は `2674698` と同じ
Makefile）。micro/read/memory（5 limits、2 reps）/disk/workloads/lifecycle が
すべて完了し、artifact の `errors.log` は空。x86_64 の既存 final
`50731095168`（Xeon 6975P-C）は x86 の Makefile を変更していないためそのまま
比較に使う。runner が異なるため絶対値の arch 間比較はせず、各 runner 内の
ext4/tmpfs 比を見る。

**通常操作（4 KiB、ns/op、2 reps 中央値）**

| op | ext4 | tmpfs | tmpdskfs | tmpdskfs / ext4 | tmpdskfs / tmpfs |
|---|---:|---:|---:|---:|---:|
| create | 10,962 | 4,929 | 5,858 | 0.53× | 1.19× |
| rename | 10,323 | 3,079 | 2,858 | 0.28× | 0.93× |
| unlink | 7,045 | 3,104 | 2,067 | 0.29× | 0.67× |
| readdir | 33,814 | 47,729 | 10,899 | 0.32× | 0.23× |
| read | 1,565 | 1,226 | 1,435 | 0.92× | 1.17× |
| write | 1,646 | 1,068 | 1,448 | 0.88× | 1.36× |
| stat | 1,054 | 1,044 | 1,023 | 0.97× | 0.98× |

arm64 の tmpdskfs は x86 と同じく metadata 系（create/rename/unlink/readdir）が
ext4 より大幅に速く、通常 read/write は ext4 並みで tmpfs より少し遅い。
64 B〜16 MiB のサイズ別・T1–T16 並列の全値は `micro-sizes-arm64.csv` /
`micro-conc-arm64.csv`。read の large cold は ext4 34.5 ms / tmpfs 1.81 ms /
tmpdskfs 69.4 ms、large warm は 1.07 / 1.74 / 0.64 ms、small warm preopen は
1.26 / 1.27 / 0.94 µs（`read-arm64.csv`）。

**メモリ予算（cgroup、2 reps、200 MB working set）**

| limit | ext4 | tmpfs | tmpdskfs |
|---|---:|---:|---:|
| 128M | 11.12 s (2/2), peak 131.1 MB | OOM 0/2 | 3.01 s (2/2), peak 131.1 MB |
| 256M | 13.68 s, peak 262.1 MB | 0.33 s, peak 253.7 MB | 2.48 s, peak 262.1 MB |
| 512M | 6.20 s, peak 503.5 MB | 0.33 s, peak 252.6 MB | 0.96 s, peak 268.2 MB |
| 1G | 1.61 s, peak 439.8 MB | 0.33 s, peak 253.3 MB | 0.68 s, peak 269.0 MB |
| 4G | 0.90 s, peak 298.8 MB | 0.33 s, peak 253.3 MB | 0.52 s, peak 268.5 MB |

tmpdskfs は 128/256M でも完走し、512M 以上では 0.52–0.96 s と tmpfs に次ぐ。
4G peak は ext4 より 10% 低く tmpfs より 6% 高い（ファイル 200.0 + kernel
64.3 + slab 63.9 MB、`memory-breakdown-arm64.csv`）。同じ 200 MB 処理の
CPU user/sys は tmpdskfs 0.12/1.35–1.79 s、ext4 0.11–0.15/2.37–3.40 s、tmpfs
0.11–0.12/0.95–0.98 s で、tmpdskfs は ext4 より sys が少ない。

**ディスク消費・書き込み増幅（2 reps）**

tmpdskfs は small64（50k×64 B）で allocation 1.001× / write 1.046×
（3.35 MB 物理 write）、small4k（20k×4 KiB）で 1.000× / 1.003×、large64m
（64 MiB）で 1.000× / 1.002×。ext4 は small64 で allocation 64.4× /
write 76.5×（244.9 MB / logical 3.2 MB）、tmpfs は 64× の RAM 使用で
バッキング書込みなし。tmpdskfs の disk 上限・ENOSPC の実測は §21.4。

**実 CI workload（2 reps、18/18 成功、median）**

| workload | fs | elapsed s | user s | sys s | peak MB |
|---|---|---:|---:|---:|---:|
| npm ci | ext4 | 1.60 | 1.29 | 0.56 | 290.3 |
| | tmpfs | 1.27 | 1.32 | 0.48 | 283.5 |
| | tmpdskfs | 1.29 | 1.33 | 0.52 | 278.3 |
| pnpm install | ext4 | 0.50 | 0.05 | 0.22 | 195.3 |
| | tmpfs | 0.11 | 0.06 | 0.15 | 189.2 |
| | tmpdskfs | 0.16 | 0.07 | 0.23 | 178.4 |
| cargo clone/build/test | ext4 | 20.38 | 36.89 | 7.51 | 1,479.8 |
| | tmpfs | 18.97 | 37.08 | 7.42 | 1,226.9 |
| | tmpdskfs | 25.17 | 37.02 | 14.81 | 1,706.6 |

tmpdskfs は pnpm が ext4 の 0.32×、npm が 0.81×で、cargo は ext4 より
1.23×遅く sys が 2×、peak が +15% だった（clean build 13.22 vs 10.50/10.41 s、
incremental 4.02 vs 1.50/1.65 s、test 7.70 vs 6.72/6.68 s、
`workloads-steps-arm64.csv`）。x86 final では tmpdskfs cargo 14.29 s が
ext4 14.94 / tmpfs 13.97 s と同等だったので、arm64 の cargo 残差は
今回解消しておらず、新しい機構を足さず制約として記録する。lifecycle
（2 reps、ms、median）は tmpdskfs total 129.5（image 2.0 / mount 4.0 /
populate 43.5 / export 6.0 / destroy 71.5）vs ext4 170.0、tmpfs 65.0
（`lifecycle-arm64.csv`。sync/umount の影響を含むため suite 内比較のみ）。

x86_64 final（`50731095168`）の 4 KiB tmpdskfs は create 3.73 µs / rename
1.90 / unlink 1.64 / readdir 11.6 / read 0.88 / write 1.10、workloads pnpm
0.14 s / npm 0.91 / cargo 14.29、memory 4G peak 268.3 MB、disk small64
alloc 1.001×。arm64 でも同じ「metadata は ext4 より速く、大 workload は
tmpfs/ext4 と同等〜やや遅い」傾向だが、arch を跨いだ絶対値は runner 差を
含むため比較しない。

### 21.4 ディスク使用量の上限・ENOSPC の正当性・長時間 Agent の再生成条件

**上限の実体**: tmpdskfs の単一 data backing file は dense bump allocation で
書き込みに応じて EOF を伸ばすため、`truncate -s 8G` で作ったファイルサイズは
ハード上限ではない。内部に容量クォータ/残量管理はなく、物理的な上限は
backing file を置くホスト FS の空き容量・プロジェクトクォータ・VM ディスク
である。metadata（名前・inode・extent map）はカーネル RAM にあり、unlink は
data を解放しないので、同一 mount のディスク使用量は累積書込量に比例して
ホスト上限まで増える（§20.2 の churn +20.48 MB/cycle、npm +83.3 MB/cycle）。
上限到達前に、backing file サイズ/累積書込量を監視して workspace を
destroy/recreate するか、ホスト側 quota で上限を設定する。

**ENOSPC 検証（vfs-probe `50756322705`、x86_64 と arm64 の両方で成功）**:
`run.sh` に通常 writer mount の ENOSPC 試験を追加した。ホスト tmpfs を 4 MiB
に制限して single backing の物理上限を作り、64 KiB ずつ fill 書き込みを行う。
検証した性質は次のとおり。

1. fill は途中で部分書き込み（正のバイト数）を返すことがあるが、最終的に
   `ENOSPC` を返し、エラーなしの 0 バイト書き込みは返さない。
2. 受理した総バイト数と `fill` のサイズ、内容が完全に一致する。ENOSPC 前に
   commit 済みの別ファイル `keep`（512 KiB）の SHA-256 は不変のまま。
3. full 状態で `keep` への append は `ENOSPC` で失敗し、`keep` の内容・
   サイズは変わらない。データの部分上書きや extent の誤 commit は起きない。
4. backing file のサイズはホスト tmpfs の上限（`f_blocks * f_frsize`）を
   超えない。partial write の再試行で data offset 側に未使用の隙間ができる
   ことはあるが、ファイル内容の連続性は extent map が保ち、物理使用量は
   ホスト上限で抑えられる。
5. unmount して backing file を削除するとホスト tmpfs の使用量が回収され、
   同じモジュールのまま新しい backing を mount して 1 MiB の書き込みが成功し、
   旧ファイルは見えない（workspace destroy/recreate = 一括回収）。個別
   unlink/GC は追加していない。

**長時間 Agent がデータを失わずに再生成する条件**: tmpdskfs の通常 mount は
metadata が揮発で、データも backing file のみに存在する。ENOSPC 後は unlink
しても容量が戻らないため、長時間 Agent の workspace をリセットする場合は
「消して再生成」が成立するデータだけを置く。具体的には、(a) 一意な成果物・
ユーザデータ・未 push の変更は reset 前に tmpdskfs 外の永続ストレージ/git/
artifact に保存済みである、(b) ソース・lockfile・入力と外部キャッシュ
（npm/pnpm/cargo store 等）が保持され、reset 後に同じ手順で再生成できる、
(c) ENOSPC で部分書き込みになったファイルは成功扱いせず、reset 後に削除して
再生成する、(d) open fd / 未 msync の mmap / 未取り出しの出力がないことを
確認してから unmount する、(e) 再生成後にサイズ・checksum・ビルド/テストで
検証する、の 5 条件を満たす。CI の短命 job は入力を外部から取得し workspace
全体を捨てるためこの条件を満たす。長時間 Agent でも、永続データを外に
退避し、再生成可能な作業ツリーだけを workspace destroy/recreate でリセット
すれば、累積書込でホスト上限に近づいた状態から容量を全量回収できる。
逆に tmpdskfs だけを唯一の永続保存先にする運用は、destroy で全データを失う
ため禁止する（クラッシュ復旧・世代管理も要求しない既存方針のまま）。

- **削除・不採用**: arm64 診断用の一時 workflow (`arm64-diag.yml`)、
  `diag_*.py`/`diag_*.sh` は原因特定後に削除。x18 修正以外の新機構、GC、
  shard、容量管理モジュールは追加していない。ENOSPC は「ホスト上限で
  partial/ENOSPC を正しく返し、壊さず、destroy で全量回収」を検証した。
- **残制約**: arm64 の cargo tmpdskfs は sys/peak が高く ext4/tmpfs より遅い
  （原因の深掘りは未実施）。arm64 micro の cycles は 0（bench の x86 TSC
  依存）。物理 block device は未評価、x86 HW PMU なし。arm64 vfs-probe は
  `50756322705` で ENOSPC 含め成功し、x86_64 も同 run で成功。

## 22. arm64 cargo 残差の解消・Core OS/CPU 非依存境界・最終 x86_64/arm64 評価（2026-12-21）

### 22.1 残差の分解: 同一ファイルへの out-of-order write と FileExtents の線形シフト

§21 の x18 修正後も arm64 cargo は ext4 より遅く、sys が 2 倍近かった。
`cargo_diag.sh` で clean build / incremental build / test を cgroup 化し、
strace 詳細（`-yy`）で write 先ファイルとオフセットを追った。

- **CPU・メモリ**: user CPU は tmpdskfs と ext4 で同等、minor fault は同等、
  `pgscan_direct` / `workingset_refault_file` は 0、mmap fallback の folio
  counters は 0 だった。CPU 演算や再利用・ページ回収の差ではない。
- **write 先**: cargo/link が書く `.../target/debug/build/ripgrep/*/out/rg`
  （clean build で 25,401 writes、約 2 KiB ずつ）が全体の write 時間を支配。
  `-e trace=write,lseek` で調べると、同じ fd に 35,394 回の lseek があり、
  `SEEK_SET` で 753,664 / 7,118,848 などの任意オフセットへ飛んでいた。
  つまり linker の out-of-order な sparse write で、25,401 個の extent が
  file の size-order 配列にランダム挿入されていた。
- **不要処理**: 製品の per-file extent 配列は `SharedExtents`（4 KiB chunk
  の `ChunkedVec`、1 chunk = `Extent` 170 slot）内の power-of-two range に
  置かれる。`FileExtents::insert` / `remove` は 1 slot ずつ
  `get_in` / `set_in` を呼び、その都度 arena chunk を引き直していた。
  n 個の extent がある file への m 回の out-of-order insert は O(n·m)、
  25,401 writes ではおおよそ数億 slot の移動になる。`segments_ctx` の
  upper_bound 修正と `insert_ctx` の overlap window 修正後も残っていたのは
  この配列シフトで、write_prepare / write_commit の lookup 走査ではない。
- **試作の扱い**: 先に汎用 `ChunkedVec::insert_at/remove_at` を bulk copy 化
  した（`8672be7`）が、製品データ経路は `FileExtents` であり不要な一般化
  だったため `af30839` で revert した。`FileExtents` 側だけを最小に直す。

### 22.2 修正: `FileExtents` の chunk 単位 bulk shift（製品コード `8bfb76f`）

`SharedExtents` に `shift_right` / `shift_left` を追加し、`FileExtents::
insert/remove` は chunk 境界をまたぐ場合も 1 chunk 内の連続範囲を
`core::ptr::copy`（コンパイル後は kernel の `memmove`）でまとめて動かす。
境界をまたぐ 1 slot だけは隣接 chunk の端を carry する。inline 1 extent の
fast path と fallible allocation 契約、power-of-two range、free-list は
変更していない。新しい tree / cache / GC / shard / 世代管理は追加していない。

回帰テスト `86a0bc8` を `run.sh` に追加した: 1 file に 800 個の 8-byte
sparse extent を疑似ランダム順（`(k*271)%800`）で書き、4 KiB arena chunk
を複数またぐ挿入・lookup を検証し、さらに先頭 200 extent 相当を 1 回の
大きな overwrite で置換して `shift_left` の除去・境界を検証する。vfs-probe
マトリクス `50771127996` は x86_64 / arm64 とも success（x18 静的ガード、
ENOSPC/一括回収、clone/COW/lifecycle を含む）。

### 22.3 修正後の arm64 cargo 分解（run `50769649328`、Neoverse-N2、4 vCPU、3 reps）

`cargo_diag.sh` の timing（RUN_MODES=timing detail、ext4/tmpfs/tmpdskfs）では、
3 反復の中央値が次のようになった（同一 runner 内比較）。

| fs | clean build ms | incremental ms | test ms | total ms | user s | sys s |
|---|---:|---:|---:|---:|---:|---:|
| ext4 | 10,885 | 1,531 | 6,843 | 19,258 | 37.01 | 7.43 |
| tmpfs | 10,601 | 1,477 | 6,575 | 18,636 | 36.16 | 7.21 |
| tmpdskfs | 10,705 | 1,740 | 6,825 | **19,217** | 35.95 | **8.16** |

tmpdskfs は ext4 と total で 1.00×（19.22 vs 19.26 s）、sys 差も +0.73 s に
縮まり、cargo 残差は解消した。strace detail の `out/rg` write は
`total_write_s` 2.111→1.151 s、`out/rg` 自体は 1.205→0.571 s、quintile
（µs/write）は 19.1/31.0/43.7/63.4/80.0 → 17.3/19.7/21.8/25.0/28.6 と
線形係数が大きく低下した（strace の追跡 overhead を含む値）。mmap suite は
同じ job で arm64 の 3 FS を 2 reps 実行し、cold/warm read は
tmpdskfs 約 378/372 ns/page、write_touch 1,305 ns/page、write_msync
20,001 ns/page（ext4 57,779、tmpfs 24 ns/page）。結果は
`results/fs-body/cargo-diag-arm64.csv` と `results/fs-body/mmap-arm64.csv` に保存した。

### 22.4 最終 x86_64 / arm64 body 評価（clean、post-fix、同一 runner 内比較）

- x86_64: run `50771491717`（commit `86a0bc8`、AMD EPYC 9V45 96-Core @ 2.6 GHz、
  4 vCPU、seed 1、2 reps）、micro/read/memory/disk/workloads/lifecycle 全完了、
  errors 空。成果物 `fs-body-x86` を `results/fs-body/*.csv` に反映。
- arm64: run `50772625791`（commit `86a0bc8`、Neoverse-V3 Cobalt 200 @ 2.0 GHz、
  4 vCPU、seed 1、2 reps）、全 suite 完了、errors 空。成果物 `fs-body-arm64`
  を `results/fs-body/*-arm64.csv` に反映。両 runner で kernel 7.0.0-1020-azure。
- runner が異なるため絶対値の arch 間比較はせず、各 runner 内の FS 比較のみ有効。

**通常操作（4 KiB、mean ns/op、2 reps 中央値）**

| arch | fs | create | rename | unlink | readdir | read | write |
|---|---|---:|---:|---:|---:|---:|---:|
| x86_64 | tmpdskfs | 8,495 | 4,411 | 3,344 | 17,835 | 1,034 | 1,351 |
| x86_64 | ext4 | 19,805 | 23,011 | 12,511 | 49,873 | 1,729 | 1,935 |
| x86_64 | tmpfs | 7,637 | 4,936 | 5,637 | 56,641 | 838 | 774 |
| arm64 | tmpdskfs | 4,206 | 2,205 | 1,591 | 8,795 | 964 | 966 |
| arm64 | ext4 | 8,096 | 7,766 | 5,496 | 30,825 | 1,210 | 1,215 |
| arm64 | tmpfs | 3,451 | 2,325 | 2,457 | 26,160 | 950 | 825 |

tmpdskfs は両 arch で create/rename/unlink/readdir が ext4 より速く、read/write は
ext4 並み、tmpfs より少し遅い。large read は x86 tmpdskfs cold 15.2–16.5 ms /
warm 0.34 ms（ext4 cold 13.8–15.4 / warm 0.42 ms、tmpfs cold 0.87–0.89 / warm
0.88 ms）、arm64 tmpdskfs cold 10.7–10.8 ms / warm 0.46–0.47 ms（ext4 cold 10.6 /
warm 0.63–0.67 ms、tmpfs cold 1.4 / warm 1.4 ms）。詳細は `read*.csv`。

**CPU・実 CI workload（2 reps 中央値）**

| arch | fs | npm s | pnpm s | cargo s | cargo user/sys s | cargo peak GB |
|---|---|---:|---:|---:|---:|---:|
| x86_64 | tmpdskfs | 0.94 | 0.15 | 14.43 | 31.59 / 6.88 | 1.252 |
| x86_64 | ext4 | 1.44 | 0.68 | 15.38 | 29.86 / 6.29 | 1.186 |
| x86_64 | tmpfs | 0.94 | 0.13 | 13.80 | 30.52 / 6.37 | 0.909 |
| arm64 | tmpdskfs | 0.72 | 0.11 | 12.03 | 22.54 / 4.73 | 1.725 |
| arm64 | ext4 | 1.08 | 0.50 | 12.77 | 22.35 / 4.45 | 1.732 |
| arm64 | tmpfs | 0.72 | 0.08 | 11.59 | 22.34 / 4.18 | 1.400 |

arm64 tmpdskfs cargo は ext4 より速く（12.03 vs 12.77 s）、tmpfs 比 1.04×。
clean/incremental/test は tmpdskfs 6.60/1.24/4.03 s（ext4 6.49/1.08/3.93 s、
tmpfs 6.37/1.14/3.91 s）。x86 tmpdskfs も ext4 比 0.94×、tmpfs 比 1.05×。
cargo peak は x86 で ext4 +5.6%、tmpfs +37.7%、arm64 で ext4 −0.4%、tmpfs +23.2%。

**メモリ予算（cgroup、2 reps）とディスク使用量**

| arch | fs | 4G elapsed s | 4G user/sys s | 4G peak MB | small64 alloc×/write× | small4k alloc×/write× | large64m alloc×/write× |
|---|---|---:|---:|---:|---:|---:|---:|
| x86_64 | tmpdskfs | 0.56 | 0.12 / 1.56 | 267.9 | 1.001 / 1.051 | 1.000 / 1.002 | 1.000 / 1.002 |
| x86_64 | ext4 | 1.50 | 0.14 / 4.61 | 295.8 | 64.419 / 72.585 | 1.010 / 1.076 | 1.000 / 1.003 |
| x86_64 | tmpfs | 0.46 | 0.11 / 1.43 | 252.1 | 64.000 / 0.040 | 1.000 / 0.001 | 1.000 / 0.002 |
| arm64 | tmpdskfs | 0.41 | 0.08 / 1.11 | 269.9 | 1.001 / 1.044 | 1.000 / 1.002 | 1.000 / 1.002 |
| arm64 | ext4 | 0.70 | 0.09 / 1.91 | 296.4 | 64.419 / 72.592 | 1.010 / 1.076 | 1.000 / 1.004 |
| arm64 | tmpfs | 0.27 | 0.09 / 0.77 | 254.6 | 64.000 / 0.035 | 1.000 / 0.001 | 1.000 / 0.002 |

両 arch で tmpdskfs は 128/256/512M/1G/4G すべて成功（tmpfs 128M は OOM 2/2）、
4G peak は ext4 より約 10% 低く tmpfs より約 6% 高い。tmpdskfs の small64 は
allocation 1.001× / write 1.044–1.051× で、ext4 の 64× allocation / 72× write
を避けている。tmpfs は backing write なし。

**初期化・破棄（lifecycle、2 reps、ms）**

| arch | fs | total | image | mount | populate | export | destroy |
|---|---|---:|---:|---:|---:|---:|---:|
| x86_64 | tmpdskfs | 115.0 | 2.0 | 4.0 | 58.5 | 7.0 | 42.5 |
| x86_64 | ext4 | 198.0 | 17.0 | 6.0 | 86.5 | 7.0 | 79.5 |
| x86_64 | tmpfs | 82.5 | 1.0 | 2.5 | 60.5 | 6.0 | 11.0 |
| arm64 | tmpdskfs | 69.0 | 1.0 | 1.0 | 30.5 | 3.5 | 31.0 |
| arm64 | ext4 | 116.0 | 12.0 | 4.0 | 42.0 | 4.0 | 52.5 |
| arm64 | tmpfs | 43.0 | 0.0 | 1.0 | 31.0 | 3.0 | 5.5 |

tmpdskfs lifecycle total は x86 で ext4 の 0.58×、arm64 で 0.59×。tmpfs は
backing がなく破棄が最も軽い。

### 22.5 Core Engine の OS/CPU 独立性と Linux 制約の境界

Core Engine（`experiments/rust-fs/crates/tmpdskfs-engine` と `tmpdskfs-engine-kernel`）は
`no_std` の generic storage として OS/CPU 固有分岐を持たない。`rust-engine`
workflow に次の境界ガードを追加し、run `50769638594`（commit `8bfb76f`、
HEAD と Core コード同一）が success した。

```
rustup target add x86_64-unknown-none aarch64-unknown-none
cargo check -p tmpdskfs-engine -p tmpdskfs-engine-kernel --lib --target x86_64-unknown-none
cargo check -p tmpdskfs-engine -p tmpdskfs-engine-kernel --lib --target aarch64-unknown-none
grep -RInE 'target_os|target_arch|cfg\((unix|linux|windows)|core::arch|asm!' \
  crates/tmpdskfs-engine/src crates/tmpdskfs-engine-kernel/src   # 0 hits でなければ失敗
```

- **Core**: extent / namespace / extent store は generic trait と chunk 単位の
  汎用 API のみ。Linux VFS、x86/arm64 の ABI、syscall、CPU feature を持たない。
- **Adapter**: `vfs_probe_rust.rs` の FFI、panic の `ud2` / `brk`、mount 固有
  `Ctx`・backing path、x18 を避けるコードは Adapter 側だけに置く。
- **Linux/arch 固有設定**: `vfs_probe/Makefile` の `-Z fixed-x18`（arm64 x18/SCS）、
  `-mgeneral-regs-only` 相当の SIMD 無効化、x86 の `-Z plt=yes`、kernel headers /
  Kbuild、kprobe・ENOSPC の C shim は Adapter と build 設定に限定。Core の
  API に Linux 固有条件を漏らさない。
- 変更は `fe09a37`（workflow guard）、`8bfb76f`（FileExtents bulk shift）、
  `86a0bc8`（many-extents regression）。`8672be7` の汎用 ChunkedVec 変更は
  未使用だったため revert し、Core には性能目的の不要な API を残していない。

### 22.6 判定

- arm64 cargo 残差は原因（out-of-order extent 配列の per-element shift）を
  特定し、Core/Adapter の最小修正で解消した。x86_64/arm64 とも cargo は
  ext4 と同等〜やや優位、通常操作・メモリ・disk・lifecycle は §22.4 の通り。
- 新 cache / GC / shard / 世代管理 / 追加データ機構はなし。Core の OS/CPU
  非依存境界は CI で機械的に検査される。
- 残る制約: arm64 micro の `cycles_per_op` は 0（bench の x86 TSC 依存）、
  物理 block device 未評価、x86 HW PMU なし、runner が異なる arch 間の絶対値
  比較は不可（各表は同一 runner 内比較）。最終 RC は
  `REQUIREMENTS.md` §11 と `GITHUB_ACTIONS.md` を参照。

### 22.7 RC 固定後の残性能候補と評価の分離

現行の簡素な実装（`v0.1.0-rc2`、製品コード `86a0bc8`）を release candidate と
して固定し、single backing file + clone private backing + direct mmap、Core
Engine の OS/CPU 非依存、OS 固有処理の Adapter 閉じ込めを維持する。汎用 FS 化は
目指さない。残る性能改善候補は次の 3 項目だけに限定する。

1. L1/L2 局所性と命令数の削減
2. extent 管理の最小化
3. 高並列 write の不要な直列化の除去

これ以外の性能改善や、実 CI / Agent で効果が見込めない機構は追加しない。
GitHub Actions の動作確認（`tmpdskfs-action.yml`、第三者 `use.yml`）は mount /
fallback / prebuilt / `findmnt` / データ I/O だけを検証し、時間で合否を決めない。
導入性能は別 workflow `action-intro-perf.yml`（run `50801125893`、x86_64/arm64
各 3 shard）で評価し、`target_ms=1000` を維持する。製品制御の
`local_intro_ms`（verify+insmod+mount）中央値は arm64 40.6 ms / x86_64 68.9 ms で
<1 s。end-to-end total は download を含むため回線依存で、同 run は download が
2.3–3.2 s かかり total 中央値 2,538.5 / 2,524.5 ms だった（別 run
`50773977510` は 657.4 / 447.2 ms）。詳細は `REQUIREMENTS.md` round 11。
