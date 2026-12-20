# FS 本体性能の再評価（2026-12-20）

対象: checkpoint / clone を使わない通常の writer mount 上の RustFS
（`rustfs_mem_blocks=0`、`rustfs_checkpoint=` なし、prebuilt Action なし）。
比較対象は ext4（loop image, default journal）と tmpfs。集計は
`results/fs-body/`、生データは各 CI run の artifact。

この文書の数値は **FS 本体性能** であり、Action・prebuilt 導入・checkpoint /
clone・Clear/Release の性能は含まない（`REQUIREMENTS.md` §2.1 の区分）。
全テストで RustFS の module は master ブランチの最新 source から build した
（commit `b67de91` 系、module source はそれ以前から変更なし）。mount ごとに
ext4 image / tmpfs / RustFS backing を新規作成し、再利用しない。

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

| op | ext4 ns (cycles) | tmpfs ns (cycles) | RustFS ns (cycles) | RustFS/ext4 | RustFS/tmpfs |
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

- 小ファイル metadata（create / rename / unlink）は journal のない RustFS が
  ext4 より速い。tmpfs と比べると create は 1.2 倍、rename は同等、unlink は
  0.7 倍。create の `p50` は RustFS 3.1 µs / tmpfs 3.1 µs / ext4 12.3 µs。
- 大きく負けるのは **大きいファイルの read / write** と、1M の readdir（後述）。
- stat / open は warm では VFS の inode/dentry cache で処理され、FS 実装差が
  出ない（RustFS の `.getattr`/`.open` はなく、cache hit では Rust 呼び出し 0）。

## 2. 小ファイル〜大ファイル

warm、1 thread、3 反復中央値。単位は ns（64B〜64K は µs 表記なしの ns）。
`create` は create+write+close、`read` は pread、`write` は pwrite。

| size | op | ext4 | tmpfs | RustFS | R/e | R/t |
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

64 B〜4 KiB は RustFS が ext4 より速く、tmpfs には read 1.1–1.2×、write
1.8–1.9×。64 KiB 以上で RustFS は ext4 の 1.9–9.1×、tmpfs の 1.9–3.3×遅い。
大ファイル write は create より差が大きく、1 MiB で ext4 の 9.1×。

## 3. read の内訳（Intel Xeon、8×8 MiB と 4096×4 KiB、3 反復中央値）

| mode | ext4 | tmpfs | RustFS |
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
   （64B/4K）と cold の小ファイルでは RustFS が ext4 より速い。大ファイルの
   warm sequential read でのみ 1.5–4.7×遅い。cold の大ファイルは ext4 と
   ほぼ同一（1.32 GB/s）で、これは disk I/O が律速なので差が出ない。
2. RustFS の direct read は 4 KiB ごとに、C の stack `kbuf[4096]` へ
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
   で disk に向かうため。RustFS は 1 つの backing file に密に並ぶため
   readahead が効きやすい。warm 小ファイルで RustFS が tmpfs に近いのは、
   syscall の固定費が支配的で 4K の copy 差が小さいため。

### なぜ tmpfs との差が残るのか（結論）

- tmpfs は data が page cache そのものにあり、backing file を持たない。
  RustFS は direct path でも data は backing file の page cache にあり、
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
| | RustFS | 2,677 | 2,786 | 2,872 | 3,092 (1.16×) |
| read (64B) | ext4 | 941 | 965 | 965 | 1,250 (1.33×) |
| | tmpfs | 584 | 620 | 583 | 548 (0.94×) |
| | RustFS | 422 | 424 | 417 | 435 (1.03×) |
| rename | ext4 | 7,845 | 8,280 | 13,433 | 27,415 (3.49×) |
| | tmpfs | 1,681 | 1,747 | 2,025 | 2,292 (1.36×) |
| | RustFS | 1,719 | 1,797 | 2,034 | 2,842 (1.65×) |
| unlink | ext4 | 3,734 | 4,704 | 6,223 | 15,711 (4.21×) |
| | tmpfs | 1,495 | 2,009 | 2,342 | 2,368 (1.58×) |
| | RustFS | 1,254 | 1,673 | 2,109 | 2,380 (1.90×) |
| readdir (ns/entry) | ext4 | 235 | 185 | 154 | 142 |
| | tmpfs | 129 | 244 | 305 | 326 |
| | RustFS | 186 | 197 | 226 | 337 |

- RustFS の create/read/rename/unlink は 1k→1M で 1.0–1.9 倍に留まり、
  ext4（1.3–4.2×）よりファイル数スケールが flat。1M でも create は
  ext4 の 0.11×、rename/unlink は 0.10–0.15×。
- 一方 **1M の readdir は RustFS が ext4 の 2.37×遅い**（tmpfs と同等）。
  RustFS は hash table 全容量（空 slot 含む）を走査し、entry ごとに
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
| | RustFS | 8,792 | 19,488 | 55,820 | 2.52× |
| read | ext4 | 1,664 | 1,933 | 3,817 | 6.98× |
| | tmpfs | 812 | 993 | 1,407 | 9.23× |
| | RustFS | 991 | 1,862 | 3,881 | 4.09× |
| write | ext4 | 1,850 | 2,094 | 5,828 | 5.08× |
| | tmpfs | 704 | 884 | 1,096 | 10.27× |
| | RustFS | 1,347 | 3,330 | 4,360 | 4.94× |
| rename | ext4 | 21,823 | 25,606 | 38,363 | 9.10× |
| | tmpfs | 4,489 | 5,255 | 13,772 | 5.22× |
| | RustFS | 4,368 | 5,368 | 8,356 | 8.36× |
| unlink | ext4 | 12,721 | 15,129 | 44,760 | 4.55× |
| | tmpfs | 4,936 | 5,613 | 15,737 | 5.02× |
| | RustFS | 3,466 | 4,813 | 7,468 | 7.43× |

- RustFS は create/read/write の並列スケールが悪い（2.5–4.9×）。1 mount =
  1 `Ctx` で per-ctx mutex が 1 本しかなく、create は 1 syscall で 7 回、
  read/write は 4 KiB ごとに lock を取るため直列化する。T=16 では
  create 55.8 µs（tmpfs 23.1 µs、ext4 66.1 µs）、read 3.88 µs
  （tmpfs 1.41 µs、ext4 3.82 µs）、write 4.36 µs（tmpfs 1.10 µs、
  ext4 5.83 µs）。
- stat/open は dcache/inode cache hit が主体のため 1–16 thread でほぼ同じ
  （表省略、全 FS 1.4–2.3 µs / 1.4–3.8 µs）。rename/unlink は RustFS の
  metadata が軽く、T=16 でも ext4 より速く、tmpfs と同程度〜速い。

## 6. 同一メモリ予算（50,000 files × 4 KiB = 200 MB、4 threads、2 反復）

`memrun.sh` で benchmark プロセスだけを cgroup v2 に入れ、`memory.max` を
制限。mount は cgroup 外。success は rc=0 かつ exit=0。tmpfs 128M は 2/2 で
SIGKILL（OOM、出力なし）。所要時間は成功 run の中央値。

| fs | 128M | 256M | 512M | 1G | 4G |
|---|---:|---:|---:|---:|---:|
| ext4 | 10.53 s (2/2) | 11.89 s (2/2) | 6.21 s (2/2) | 1.94 s (2/2) | 1.04 s (2/2) |
| tmpfs | **0/2 OOM** | 0.38 s (2/2) | 0.38 s (2/2) | 0.38 s (2/2) | 0.38 s (2/2) |
| RustFS | 4.67 s (2/2) | 4.08 s (2/2) | 1.16 s (2/2) | 0.66 s (2/2) | 0.66 s (2/2) |

- 200 MB の data が上限に収まらない 128M/256M で、tmpfs は 128M で OOM、
  ext4/RustFS は dirty data を backing disk へ writeback/reclaim して完走。
  RustFS は 128M で ext4 の 2.3×速く、256M で 2.9×、512M で 5.4×。
- 逆に制限が十分（1G/4G）なら tmpfs 0.38 s が最速で、RustFS 0.66 s、
  ext4 1.04–1.94 s。RustFS は tmpfs の 1.7×、4G の ext4 の 0.63×。
- 圧迫時の主な遅れは create/read の reclaim。RustFS の create は
  4G 24.5 µs → 128M 94.7 µs、read は 2.3 µs → 245 µs、ext4 は
  create 27.8 → 252 µs、read 2.3 → 467 µs。peak（cgroup）は RustFS
  268 MB（128M で 131 MB、256M で 262 MB）で、4G の tmpfs 252 MB と近い。

## 7. ディスク使用量・物理 I/O・書き込み増幅（3 反復中央値）

`df` used（FS 内）と backing/loop image の host 割当、`/proc/diskstats`
の物理 write（root NVMe、512 B sector 換算）。

| pattern | fs | logical | df used (create) | df used (unlink 後) | image delta | 物理 write (create) | write amp | unlink write |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| 50k × 64B | ext4 | 3.20 MB | 206.1 MB | 1.34 MB | 219.0 MB | 232.3 MB | **72.6×** | 28.3 MB |
| | tmpfs | 3.20 MB | 204.8 MB（RAM） | 0 | 0 | 0.12 MB（背景） | — | 0.09 MB |
| | RustFS | 3.20 MB | —（backing 3.20 MB） | 3.20 MB（未解放） | 3.20 MB | 3.33 MB | 1.04× | 0.09 MB |
| 20k × 4K | ext4 | 81.9 MB | 82.7 MB | 0.82 MB | 87.9 MB | 88.1 MB | 1.075× | 11.8 MB |
| | tmpfs | 81.9 MB | 81.9 MB（RAM） | 0 | 0 | 0.10 MB | — | 0.10 MB |
| | RustFS | 81.9 MB | —（backing 81.9 MB） | 81.9 MB（未解放） | 81.9 MB | 82.1 MB | 1.002× | 0.09 MB |
| 64 MiB | ext4 | 67.1 MB | 67.1 MB | 0.03 MB | 67.1 MB | 67.3 MB | 1.003× | 0.23 MB |
| | tmpfs | 67.1 MB | 67.1 MB（RAM） | 0 | 0 | 0.09 MB | — | 0.09 MB |
| | RustFS | 67.1 MB | —（backing 67.1 MB） | 67.1 MB（未解放） | 67.1 MB | 67.2 MB | 1.002× | 0.09 MB |

- ext4 は 64 B ファイルで 4 KiB block と journal により logical 3.2 MB に対し
  206 MB 使用・232 MB 物理 write（72.6×）。RustFS は 8-byte dense pack で
  3.20 MB（1.04×物理 write）、write amp は 4K 以上で 1.0×。
- RustFS の unlink は意味のない metadata 解放で disk は減らず（backing は
  残る）、物理 write はほぼ 0（sync で 0.09 MB）。ext4 は unlink で journal を
  書く（64B ケースで 28 MB、4K ケースで 11.8 MB）。tmpfs は memory のみで、
  4 KiB page 単位のため 64 B でも 204.8 MB を消費する。
- RustFS の metadata は永続化しない設計（クラッシュ復旧なし）なので、
  小ファイルの disk metadata 使用が ext4 より小さいのは「metadata を disk に
  書かない」ことの効果も含む。耐久性を要求する比較ではない点に注意。

## 8. 実ワークロード（3 反復中央値、全 3/3 成功）

| workload | ext4 | tmpfs | RustFS | 備考 |
|---|---:|---:|---:|---|
| npm ci（offline, 10 deps） | 1.32 s | 1.28 s | 1.29 s | peak 272–286 MB、sys 0.54/0.46/0.64 s |
| pnpm install（offline） | 0.15 s | 0.11 s | **0.63 s** | sys 0.21/0.16/0.60 s、RustFS は 4.2×遅い |
| cargo OSS（ripgrep clone/build/test） | 19.12 s | 19.00 s | 19.33 s | clean 11.94/11.81/12.03 s、incr 0.64/0.64/0.67 s、test 6.40/6.36/6.48 s |
| cargo peak memory（cgroup） | 1,228 MB | 916 MB | 1,292 MB | user+sys 52.5/52.2/53.0 s |

- npm はほぼ同等（RustFS は sys が 0.64 s とやや多い）。
- pnpm は RustFS が 0.63 s で大きく遅い。store は host ext4 上にあり、
  node_modules への file copy/symlink/hardlink が RustFS の 4K write 経路と
  sys 時間増（0.60 s）に乗る。行動 compare の 100k cache restore の優位は
  ここには効かない。
- cargo は build が支配的で FS 差は 1–2% 程度。RustFS は clean/incremental/test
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
  RustFS 11 回、unlink で ext4 36 回 vs RustFS 10.5 回。
- `cycles/op` は x86 `rdtsc` を操作前後に読み、各 op で実測した
  （`perf-bench.csv`）。例: 4K read ext4 5,227 / tmpfs 2,569 / RustFS 3,324
  cycles/op、create ext4 62,864 / tmpfs 21,914 / RustFS 27,385 cycles/op。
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
- RustFS の metadata は永続化しない（checkpoint なし）。disk usage/
  write amp は durability を保証する FS との比較ではなく、CI ephemeral
  workspace の条件での比較である。
