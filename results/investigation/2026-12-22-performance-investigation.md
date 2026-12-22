# 独立ベンチマーク性能差の調査（2026-12-22）

対象: 最新 tmpdskfs（product branch `instant-clone-kernel`、rename 後 `95ed955` + 本調査の fsync 修正 `6912195`）。
FS の設計目標・最小構成は変更せず、新機構・新キャッシュ・世代管理・statfs 会計は追加していません。
調査用ハーネスと、確認された fsync の対象外 flush バグの最小修正のみ行いました。

## -1. 既定ブランチの取り違え（重要な付随原因）

`main` は長らく workflow ファイルだけを同期した別系統で、product のソース・README・`action.yml`・`tmpdskfs` rename が入っていませんでした（`main` と `instant-clone-kernel` は `c9700a9` で分岐し、`main` の最新 product code は旧 `4cb28eb` 相当）。既定ブランチ `main` を参照する独立ベンチマークは、最新 tmpdskfs ではなく旧実装（4 KiB bounce / LRU 経路）をビルド・ロードしていた可能性が高く、read 3.6 GB/s・fsync 260 IOPS の説明と整合します。

2026-12-22 に `instant-clone-kernel`（`a36ed2f`、fsync 修正・新 module bundle・調査レポート含む）を `main` に merge しました（merge commit `4c2c94b`、既定ブランチ `main`）。衝突は `extent-eval.yml` / `hotpath-eval.yml` / `rust-engine.yml` / `ws-eval.yml` の rename 修正 4 件だけで、product 側を採用しました。`main` にのみあった `direct-final-eval.yml` / `namespace-fingerprint-eval.yml` は維持しています。merge 後の `main` で `tmpdskfs-action.yml` run `51002239632` が 10/10 成功しました。

## 0. 先に結論

1. **`4cb28eb` は最新版ではありません。** `4cb28eb` は main ブランチの古い snapshot（merge-base `c9700a9`、2026-12-19）で、最新 product branch の祖先ではありません。旧 module は `rustfs_probe` / mount type `rustfs` / `rustfs_fs_rev` なしで、今回確認した 7 実装（LRU 削除、range I/O、bounce buffer 削除、range fsync、direct mmap、sparse backing span、最終 extent 簡素化）がいずれも入っていません。
2. **逐次 read の 3.6 GB/s（ext4 8.1 GB/s）は旧 `4cb28eb` 系の数値と整合し、最新 tmpdskfs では再現しません。** 同一 runner の x86_64 対照で旧 direct 6.04 GB/s・旧 LRU 2.28 GB/s に対し、最新は 29.31 GB/s（ext4 31.06 GB/s、比 0.94）。最新の warm 1 MiB read は x86 19.25 vs ext4 19.49 GB/s、arm64 14.89 vs 14.38 GB/s。64 KiB buffer では x86 0.89× / arm64 0.94× の小さな per-syscall オーバーヘッドがありますが 2.25× 劣化ではありません。
3. **fsync 260 vs 900 IOPS も最新 tmpdskfs では再現しません。** 同一 runner の single-file pwrite+fsync は x86 / arm64 とも ext4 と同程度（p50 76–198 µs 前後、run 間で 0.69–1.21×）、fdatasync・cyclic・新規 block append でも同等以上、backing FS を nojournal にしても差はありません。
4. **ただし最新にも「対象 extent 以外を flush する」実バグが 1 件見つかりました。** 1 ファイルが複数 extent を持ち、その間に別ファイル B の dirty data が挟まる配置で、`fsync(A)` が min..max の backing range を flush して B まで書き戻していました（dirty 2048→0 KB、disk write 4.22 MB vs ext4 2.12 MB）。`6912195` で extent ごとの `vfs_fsync_range` に修正し、dirty after 1044 KB / disk write 2.12 MB（ext4 と同じ）を確認しました。
5. **旧 `4cb28eb` の LRU 経路は fsync 比較に使えません。** 旧 LRU は `BlockStore` に dirty data を保持したまま `vfs_fsync(backing,0)` を呼ぶため、fsync がデータを永続化せず、見かけ上 285k IOPS になります。同じ耐久性条件では除外必須です。旧 direct 経路は `vfs_fsync(backing,0)` で backing 全体を flush します。
6. **`df` の used=0 はデータ消失ではなく statfs 未実装による報告上の問題です。** 64 MiB 書き込み後の readback SHA は一致し、backing file は 67.2 MB 実割当でした。一方で `statfs` は type UNKNOWN / blocks 0、`df` は 0/0/0、cache 中の inode は `st_blocks=0` を返します。既存 CI workload（npm/pnpm/cargo/git/Agent）は df に依存せず完走しているため、汎用 FS 同等性のための statfs 会計は追加しません。ハーネスは backing file の allocation を正として測るよう修正しました。
7. **独立ベンチマークの元データ・インスタンスは再実行できませんでした。** この環境の AWS credentials は無効（`InvalidClientTokenId`）で、EC2 CPU credit / EBS 設定 / 非バースト型インスタンスの比較は未実行です。GitHub Actions の同条件対照と、計測基盤の修正（モジュール SHA/rev 記録、exit/raw 検証、manifest、steal/throttle/EBS 情報の取得）を実施しました。独立値 3.6 GB/s / 260 IOPS の原因を「環境差」とだけ結論づけず、旧 revision の混入・旧 LRU の非耐久性・対象外 flush バグ・計測基盤欠損を切り分けました。

## 1. 測定対象 revision の確認（最優先）

### 1.1 `4cb28eb` と最新版の差分

`git merge-base 4cb28eb 95ed955` は `c9700a9`（2026-12-19）。`4cb28eb` は main の workflow 同期 commit で、product branch の祖先ではありません。

| 実装 | `4cb28eb`（旧 main） | 最新 `95ed955` + `6912195` |
|---|---|---|
| LRU 削除 | **なし**。`BlockStore` / `rustfs_mem_blocks` の LRU 経路が現存 | **あり**。Rust-side block cache / LRU なし、backing page cache が data path |
| range I/O | **なし**。`rustfs_read_iter`/`write_iter` は 4 KiB `kbuf` を 1 chunk ずつ処理 | **あり**。`read_iter_direct`/`write_iter_direct` が最大 64 extent の segment snapshot を `vfs_iter_read/write` で直接処理 |
| bounce buffer 削除 | **なし**。read/write ごとに `u8 kbuf[4096]` + `copy_to_iter`/`copy_from_iter` | **あり**。read/write data path は bounce なし（`bounce_bytes=0`）。`kbuf` は mmap fallback page cache 経路のみ |
| range fsync | **なし**。`rustfs_fsync` が `vfs_fsync(backing, 0)` で backing 全体を flush | **あり**。対象 file の extent ごとに `vfs_fsync_range`。今回の修正で interleaved file を含む min..max flush を解消 |
| direct mmap | **なし**。`generic_file_mmap` + folio page cache (`read_folio`/`writepages`) | **あり**。`tmpdskfs_direct_fault` / `fault_around` が backing page を PTE に直接 map |
| sparse backing span | **なし**。dense bump のみ | **あり**。`direct_write_prepare` が Page 境界の sparse span を線形写像（4 KiB〜16 MiB、zero hole、`direct_reserve`） |
| extent 管理簡素化 | 一部のみ。inline extent / SharedExtents はあるが旧二重 data path と LRU が残る | **あり**。単一 data path、`FileData` 40 B / inline extent 1、sparse direct mapping と最終 extent 管理 |

### 1.2 実際にロードされた module の revision / SHA

調査ハーネスは毎 run、`git rev-parse HEAD`、module の出所（bundled/source）、`sha256sum`、`modinfo -F name`、`tmpdskfs_fs_rev`、vermagic、`/proc/modules` を記録します。

| module | module name / rev | x86_64 1020-azure SHA-256 | arm64 1020-azure SHA-256 |
|---|---|---|---|
| 旧 `4cb28eb` build | `rustfs_probe` / `rustfs_fs_rev` なし | `3c810d8a4c29752c11048d7b3ed67fe444dd91fb0287e2bbcbf852c3a4d70360` | 未取得（旧 arm64 は比較中に hang のため中止） |
| 最新（rename 直後 `95ed955`、修正前） | `tmpdskfs` / `tmpdskfs_fs_rev=1` | `8cf763ff1928f1a16edbd212f280e4eacf3056c0637b387e29cb4e9d81100e96` | `12be386b132a14eb07d5fc2baa3096d1b22fc790b622cd482a2c907ade51755f` |
| 最新（fsync 修正後 `6912195`） | `tmpdskfs` / `tmpdskfs_fs_rev=1` | `5ade5209360627d5efe3964807ebf00a04a46d7d4db2768ac3dd24896f8a40ca` | `4841bf8504f76be4b1573cefd910bfcaf86297379841d15e2d71e375f79009c2` |

- 追加の bundled module（x86_64 1018-aws）: 修正前 `8fb976700a1537f998e3e8cc045ddcf1dbc10e45f7c59b65604bd774b9b2d48c`（1,098,744 B）、修正後 `076db9090883c53d726c73a6dfa120a64a78f8873d7059a142608622756ad4a1`（1,102,192 B）。
- 最新 source build と bundled module の SHA は当時一致しており、Action 経由の run では `module_origin=bundled` の module が実際にロードされました。
- 独立ベンチマーク側の「実際にロードされた module SHA」は提供された結果に含まれていません。`4cb28eb` をロードしていれば module name は `rustfs_probe`、mount type は `rustfs` になり、最新の `tmpdskfs` / `tmpdskfs_fs_rev=1` とは区別できます。次回は同じハーネスの `loaded-module.txt` を必ず回収してください。

## 2. 逐次 read の調査

### 2.1 同一 runner 対照（x86_64）

`io_probe seqread`、256 MiB file、1 MiB buffer、warm 3 reps（legacy comparison run `50997646632`）。

| variant | warm 1 MiB | warm 64 KiB | cold 1 MiB |
|---|---:|---:|---:|
| ext4 (root) | 31.06 GB/s | 26.21 GB/s | 0.55 GB/s |
| 旧 `4cb28eb` direct (`rustfs_mem_blocks=0`) | 6.04 GB/s (0.19×) | 6.16 GB/s (0.24×) | 0.55 GB/s |
| 旧 `4cb28eb` LRU (`rustfs_mem_blocks=64`) | 2.28 GB/s (0.07×) | 2.28 GB/s (0.09×) | 0.55 GB/s |
| 最新 `tmpdskfs` | 29.31 GB/s (0.94×) | 23.11 GB/s (0.88×) | 0.56 GB/s |

旧 module は 1 MiB read ごとに 4 KiB bounce buffer で 256 回の `rustfs_read`/backing I/O を行い、LRU 経路ではさらに cache lookup/eviction が乗るため、独立値 3.6 vs 8.1 GB/s（比 0.44）と整合する大幅な劣化を示しました。最新は warm 1 MiB で ext4 の 0.94×、独立値の 2.25× 差は再現しません。

### 2.2 最新 tmpdskfs の read 分解（io-eval run `50998472577`）

512 MiB file、1 MiB buffer、warm 3 reps。

| arch | ext4 warm 1M | tmpdskfs warm 1M | ext4 warm 64K | tmpdskfs warm 64K |
|---|---:|---:|---:|---:|
| x86_64 | 19.49 GB/s | 19.25 GB/s (0.99×) | 15.29 GB/s | 13.61 GB/s (0.89×) |
| arm64 | 14.38 GB/s | 14.89 GB/s (1.04×) | 12.65 GB/s | 11.94 GB/s (0.94×) |

- **copy 回数**: `tmpdskfs` の 1 MiB read syscall は 1 回の `tmpdskfs_read_segments`、1 回の `vfs_iter_read` (backing file page cache → caller iov)、1 回の copy のみ。`bounce_bytes=0`、bounce buffer はありません。ext4 も page cache → user の 1 copy で、copy 回数は同等です。64 KiB では syscall 数が 16 倍になり、VFS/extent snapshot/lock の固定分が相対的に増えて 5–11% の差になります。
- **backing I/O / extent 探索 / lock**: 1536 timed calls（256 MiB ×3、warm 含む合計 2048 calls）で `locks=2048`、`extents=2048`、`backing_calls=2048`、`copy_events=2048`、`copy_bytes=2 GiB`、`bounce_bytes=0`、`contended=0`、`wait_ns=0`。**1 read syscall あたり 1 lock・1 extent snapshot・1 backing 呼び出し・1 copy**。各 file は 1 extent で、extent 探索は `segments_ctx` の binary search による 1 extent 参照です。
- **CPU**: x86 warm 1M の user/sys は ext4 0.999/85.998 ms、tmpdskfs 0/88.119 ms。ほぼ同じで、copy と page cache 処理が支配的です。
- **命令数（arm64 PMU。x86_64 は paranoid=4 で `instructions`/`cycles` が FAIL のため N/A）**: perf stat で warm+timed の 1 GiB read を計測。ext4 340,450,811 instructions / 235,191,266 cycles / 69.57 ms task-clock、tmpdskfs 341,645,614 instructions / 231,088,650 cycles / 68.28 ms。命令数差は **+0.35%**、cycle は tmpdskfs がわずかに少なく、1 syscall あたり約 333k instructions で同等でした（PMU 値は実測、x86 は取得不能のため報告しません）。
- **page cache 経路**: 最新は tmpdskfs folio cache を持たず、backing file の page cache を直接 `vfs_iter_read` で読む。read 前の `flush_range` は tmpdskfs inode mapping が空なら即 return。read/write の data path に bounce buffer や LRU cache はありません。

## 3. fsync の調査（耐久性条件を揃える）

### 3.1 同一 runner の fsync / fdatasync / append

`io_probe sync_loop`、16 MiB file、200 iterations、4 KiB。数値は IOPS（run 間ばらつきを含むため p50 も併記）。

| probe | x86 ioeval2 | arm64 ioeval2 | x86 ioeval3 | arm64 ioeval3 |
|---|---:|---:|---:|---:|
| ext4 pwrite+fsync (same) | 8,993 | 12,399 | 9,711 (p50 76.6 µs) | 2,709 (p50 197.7 µs) |
| tmpdskfs pwrite+fsync (same) | 8,902 (p50 77.8 µs) | 8,701 | 6,689 (p50 76.1 µs) | 3,267 (p50 195.4 µs) |
| ext4 pwrite+fdatasync | 12,556 | 13,974 | — | — |
| tmpdskfs pwrite+fdatasync | 12,804 | 13,457 | — | — |
| ext4 pwrite+fsync (cyclic) | 9,270 | 10,487 | 9,631 | 3,762 |
| tmpdskfs pwrite+fsync (cyclic) | 9,377 | 11,026 | 10,594 | 4,121 |
| ext4 append+fsync | — | — | 2,862 | 1,077 |
| tmpdskfs append+fsync | — | — | 3,227 | 1,196 |

- single-file pwrite+fsync は **0.69–1.21×** の範囲で、p50 は同等でした。独立値 260 vs 900 IOPS（0.29×）の 3.5× 劣化は再現しません。
- 新規 block を伸ばす append+fsync では tmpdskfs が ext4 より 1.1× 速い結果でした。
- **backing FS の影響**: tmpdskfs の backing を journal なし ext4 loop に置くと、x86 は tmpdskfs_nojrnl 4,988 vs ext4_nojrnl 4,857 IOPS、arm64 は 2,066 vs 1,955 IOPS（別 run: 7,305 vs 6,633）で、backing ext4 の journal/loop 処理が余分に効いている形跡はありません。
- **fsync-only**（dirty data なし）は ext4 / tmpdskfs とも µs 台で、比較に意味のある disk IOPS ではありません。
- **旧 LRU の注意**: 旧 `4cb28eb` LRU 経路は pwrite+fsync が 285k IOPS と出ましたが、dirty data を `BlockStore` に保持し、`vfs_fsync(backing,0)` は backing が clean なので即 return するためです。fsync 後にデータが backing に永続化されず、耐久性条件を満たしません。**この数値を性能改善として扱いません。** 旧 direct 経路は 11.3k IOPS（ext4 11.0k）でしたが、`vfs_fsync(backing,0)` で backing 全体を flush します。

### 3.2 対象 extent 以外の flush / 二重 writeback

- **複数ファイル dirty (16 × 1 MiB)**: 16 MiB dirty の状態で 1 file (1 MiB) を fsync すると、tmpdskfs は dirty を約 15.36 MB 残し（1 MiB のみ flush）、ext4 と同じ挙動。whole backing flush はありません。
- **1 file が複数 extent + 間に別 file の dirty data（新規発見バグ）**:
  - 修正前: file A の extent 2 個の間に dirty な file B を配置し A を fsync → `dirty_before=2048 KB → after=0 KB`、`disk_write_delta=4,218,880 B`（A と B の両方を flush）。ext4 は `after=1024 KB`、`2,121,728 B`。
  - 原因: `tmpdskfs_file_fsync_range` が A の全 extent の min..max を 1 range として返し、`vfs_fsync_range` が間に挟まる B の backing range まで書き戻していた。
  - 修正 `6912195`: `tmpdskfs_file_fsync_ranges` で extent ごとの range を返し、C 側は 32 range ずつ `vfs_fsync_range` を呼ぶ。修正後は dirty after 1044 KB（x86）/1052 KB（arm64）、disk write 2,121,728 B（ext4 と同一）を確認。io-eval の validation に回帰 checks を追加しました。
- **二重 writeback の確認**: 128 MiB write_phase（下記）で disk built bytes は ext4 / tmpdskfs とも約 134.3 MB、pwrite_same_fsync 200×4 KiB の disk write も 1,126,400 vs 1,138,688 B と同等。二重 writeback は観測されませんでした。
- **ディレクトリ fsync**: 最新 tmpdskfs は directory file_operations に `.fsync` がなく `EINVAL` を返します（ext4 は成功）。whole backing flush ではありません。CI の既存 workload には必要ないため、機能同等性のための追加はしません（制約として記録）。

## 4. journal なし ext4 を含む 5 FS 比較

公式比較 run（`fs-body-five-eval.yml`、同一 runner 内で `ext4` root / `ext4_nojrnl` loop / `ext4_loop` with journal / `tmpfs` / `tmpdskfs` を乱順、2 reps、memory 1 rep、disk 2 reps）。
実行: **`50999509217`**（x86_64 / arm64、全 12 job、raw validation 付き）。

### 4.1 メタデータ処理（4 KiB / 10k files、median ns/op）

| op | x86 tmpdskfs | x86 ext4 | x86 ext4_nojrnl | x86 ext4_loop | x86 tmpfs | arm tmpdskfs | arm ext4 | arm ext4_nojrnl | arm ext4_loop | arm tmpfs |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| create | **10,664** | 27,992 | 25,270 | 26,407 | 9,440 | **4,267** | 8,229 | 7,942 | 8,103 | 3,605 |
| readdir | **20,813** | 63,853 | 64,029 | 63,037 | 42,445 | **8,788** | 27,790 | 27,475 | 27,642 | 20,861 |
| rename | **5,502** | 28,623 | 27,968 | 28,249 | 5,848 | **2,278** | 7,883 | 7,686 | 7,862 | 2,328 |
| unlink | **4,018** | 15,071 | 12,351 | 14,889 | 6,288 | **1,569** | 5,395 | 4,487 | 5,321 | 2,319 |
| stat | 1,916 | 1,913 | 1,971 | 1,956 | 1,926 | 759 | 789 | 797 | 806 | 742 |
| open | 3,004 | 3,072 | 3,051 | 3,041 | 3,031 | 1,045 | 1,076 | 1,083 | 1,095 | 1,020 |
| read | 1,320 | 2,245 | 1,877 | 2,267 | 1,155 | 1,013 | 1,269 | 1,182 | 1,230 | 1,014 |
| write | 2,079 | 2,604 | 2,223 | 2,608 | 1,224 | 899 | 1,219 | 1,085 | 1,200 | 713 |

### 4.2 1k–1M ファイル劣化曲線（median ns/op、x86_64 / arm64）

| n | op | x86 tmpdskfs | x86 ext4 | x86 ext4_nojrnl | x86 ext4_loop | arm tmpdskfs | arm ext4 | arm ext4_nojrnl | arm ext4_loop |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| 1k | create | 2,540 | 7,715 | 7,388 | 7,823 | 4,181 | 10,102 | 9,610 | 10,241 |
| 10k | create | 2,529 | 7,857 | 7,491 | 7,758 | 4,171 | 10,460 | 10,121 | 10,517 |
| 100k | create | 2,609 | 11,583 | 11,033 | 11,369 | 4,265 | 13,577 | 12,560 | 12,982 |
| 1M | create | 2,765 | 26,147 | 15,752 | 29,526 | 4,522 | 28,138 | 15,931 | 31,142 |
| 1k | readdir | 12,071 | 26,716 | 26,131 | 27,260 | 14,663 | 33,950 | 31,803 | 36,846 |
| 10k | readdir | 8,622 | 19,701 | 19,620 | 19,663 | 8,623 | 22,951 | 22,833 | 22,957 |
| 100k | readdir | 26,323 | 61,105 | 61,074 | 61,714 | 22,084 | 73,393 | 72,993 | 73,302 |
| 1M | readdir | 228,845 | 610,703 | 573,833 | 612,570 | 181,509 | 697,568 | 694,814 | 1,421,016 |
| 1M | unlink | 1,987 | 15,696 | 7,359 | 15,835 | 2,629 | 67,613 | 10,250 | 24,607 |

- tmpdskfs は 1k–1M の全点で create/readdir/unlink が ext4 系より低く、劣化勾配も緩やかです。
- `ext4_nojrnl` は `ext4_loop` より unlink が速く、fsync も x86 5,360 vs 2,357 IOPS / arm64 6,633 vs 3,594 IOPS と journal の差が現れますが、通常 root ext4 と tmpdskfs の fsync 差は上記の通り同等でした。
- 同条件 read suite（512 MiB×8 files）: large warm は x86 ext4 11.87 GB/s / tmpdskfs 11.25 GB/s（0.95×）、arm64 12.68 / 14.99 GB/s（1.18×）、cold large は x86 0.45 / 0.54 GB/s、arm64 0.66 / 0.64 GB/s。

### 4.3 同一メモリ予算（cgroup、4 threads × 4 KiB）

| limit | x86 tmpdskfs | x86 ext4 | x86 ext4_nojrnl | x86 ext4_loop | x86 tmpfs | arm tmpdskfs | arm ext4 | arm ext4_nojrnl | arm ext4_loop | arm tmpfs |
|---|---|---|---|---|---|---|---|---|---|---|
| 128M | **5/5** 2.16s | 5/5 7.19s | 5/5 10.21s | 5/5 10.54s | 4/5 (1 OOM) | **5/5** 2.96s | 5/5 4.74s | 4/5 (1 OOM) | 4/5 (1 OOM) | 4/5 (1 OOM) |
| 256M | 5/5 1.66s | 5/5 6.20s | 5/5 14.76s | 5/5 11.47s | 5/5 0.41s | 5/5 2.42s | 5/5 5.03s | 5/5 9.71s | 5/5 10.48s | 5/5 0.33s |
| 512M | 5/5 0.99s | 5/5 4.34s | 5/5 6.65s | 5/5 6.54s | 5/5 0.41s | 5/5 0.83s | 5/5 2.69s | 5/5 6.80s | 5/5 6.19s | 5/5 0.34s |
| 1G | 5/5 0.56s | 5/5 2.76s | 5/5 2.63s | 5/5 1.84s | 5/5 0.40s | 5/5 1.04s | 5/5 1.46s | 5/5 1.62s | 5/5 1.40s | 5/5 0.34s |
| 4G | 5/5 0.56s | 5/5 1.10s | 5/5 1.26s | 5/5 1.39s | 5/5 0.40s | 5/5 0.55s | 5/5 0.73s | 5/5 0.88s | 5/5 0.94s | 5/5 0.33s |

- tmpdskfs は両 arch・全 5 budget で完走（OOM なし）。tmpfs は 128M で OOM、arm64 の ext4_nojrnl/ext4_loop も 128M で OOM しました。

### 4.4 ディスク割当量（各 pattern 作成後、実データ）

| pattern | 論理 bytes | tmpdskfs backing | ext4_nojrnl 実割当 | ext4_loop 実割当 | tmpfs 使用 |
|---|---:|---:|---:|---:|---:|
| small64 (50k × 64 B) | 3,200,000 | **3,203,072** (1.001×) | 223,375,360 | 290,488,320 | 204,800,000 |
| small4k (20k × 4 KiB) | 81,920,000 | **81,920,000** (1.000×) | 92,258,304 | 159,371,264 | 81,920,000 |
| large64m (1 × 64 MiB) | 67,108,864 | **67,108,864** (1.000×) | 71,516,160 | 138,629,120 | 67,108,864 |

- tmpdskfs の backing allocation は論理サイズとほぼ一致し、ext4 loop/nojournal の 1.1–90×（small64 は約 70–90×）より小さい。tmpdskfs は unlink 後も backing allocation を解放しません（img_create=img_unlink）。これは領域回収の制約として README に明記済み。
- なお `df` の used は tmpdskfs では 0 のため、上の割当は backing file の `du`/`stat` で計測しています。

## 5. write 完了・writeback・fsync・CI 寿命終了時回収の分離

`io_probe write_phase`、128 MiB file、`write(2)` 連続後。wall 時間（median、ms）。

| arch | fs | write syscall 完了 | sync() writeback 完了 | fsync 完了 | disk write bytes（write+fsync） |
|---|---|---:|---:|---:|---:|
| x86_64 | ext4 root | 32.1 | 248.4 | 300.9 | 134,316,032 |
| x86_64 | ext4_nojrnl loop | 32.0 | 247.8 | 305.3 | 134,299,648 |
| x86_64 | ext4_loop | 31.7 | 247.9 | 301.5 | 134,361,088 |
| x86_64 | tmpdskfs | 33.5 | 242.8 | 285.7 | 134,275,072 |
| x86_64 | tmpfs | 53.9 | 1.06 | 0.003 | 0 (RAM) |
| arm64 | ext4 root | 21.0 | 400.8 | 399.7 | — |
| arm64 | tmpdskfs | 22.7 | 369.2 | 367.8 | — |

- write syscall 完了は ext4 / tmpdskfs とも 128 MiB を約 20–34 ms（page cache へ）、writeback と fsync は別に計測し、どちらも同等。disk write は約 134.3 MB で二重 writeback なし。
- **CI 寿命終了時の回収**: tmpdskfs は umount 6–7 ms、rmmod 21–42 ms、backing 削除 19–23 ms。ext4 root の rm -rf 20–26 ms、loop ext4 の umount 23–31 ms + image 削除 20–26 ms と同程度。workspace destroy で kernel chunk を一括返却し、backing file は caller が削除。unlink ごとの領域回収はしない。CI の短命 workspace では個別 file の領域回収を寿命終了時まで省略できることを正当な設計上の優位として扱い、**先送りした write/fsync を速く見せることはしません**（write phrase と fsync を分離）。旧 LRU の 285k IOPS は先送りかつ未永続化のため除外。

## 6. `df used=0` と未対応機能の正当性確認

feature probe run `50999711141`（x86_64 / arm64）:

| 項目 | tmpdskfs | ext4 | 判定 |
|---|---|---|---|
| 64 MiB write+fsync+readback SHA | 一致（`281e519d…`）、backing 67.2 MB 実割当 | 一致 | データは正しく保存。`df used=0` はデータ損失ではない |
| `df -B1` / `stat -f` | size/used/avail=0、type UNKNOWN、blocks=0 | 正常 | statfs 未実装（`simple_statfs`）。報告値のみの不正確さ |
| `stat -c %b`（cache inode） | 0（inode reload 後は size 相当に更新） | 131072 | `i_blocks` 更新は reload 時のみ。`du` も cache 中は 0 |
| 通常 CI ツール（npm/pnpm/cargo/git/Agent） | 既存 workload 完走 | 完走 | df に依存せず、statfs 会計の追加は不要と判断 |
| truncate / mmap shared / hardlink / symlink / rename / unlink | OK | OK | CI で必要、実装済み |
| `O_DIRECT` read | EINVAL | OK | CI workload で不要、未対応として記録 |
| user xattr | ENOTSUP | OK | 不要、未対応として記録 |
| fallocate punch hole | ENOTSUP | OK | 不要、未対応として記録 |
| directory fsync | EINVAL | OK | metadata は元々非永続。CI で不要、未対応として記録 |

**結論**: `df used=0` はデータ不正ではなく statfs 未実装による報告上の問題です。ハーネスの disk suite は tmpdskfs の df 差分を 0 と記録していましたが、backing file の allocation (`img_create` / `stat`) を正として評価すべきでした。汎用 FS 同等性のための statfs 会計・xattr・O_DIRECT・punch hole・directory fsync は追加しません（既存 CI ツールに必要がないため）。README の制約にも追記しました。

## 7. 計測基盤の修正

- **exit status と生成物の整合性**: 新規 harness は各 probe の rc、raw/stats の存在、validation.txt、manifest.sha256 を検証し、1 件でも失敗/欠損なら job を失敗。`fs-body-five-eval.yml` は 5 FS 用の公式 run で、run→validation→artifact upload→final enforcement の順に実行。既存 `fs-body-eval.yml` の `|| true` と `if-no-files-found: warn` も除去しました。
- **インスタンス削除前の raw 回収・検証**: `io-eval-raw.tar.gz` と `manifest.sha256`、`validation.txt` を job 内で作成し、artifact として回収。validation が通る前に runner/インスタンスを破棄しない運用に変更。公式 5 FS run も manifest + validation を artifact に含め、検証後に job 終了。
- **CPU credit / EBS / steal / throttle 記録**: `io_eval.sh` と `fs_body_eval.sh` の meta/env に、CPU model、cgroup `cpu.max`/`cpu.stat`、`throttled_usec` delta、`/proc/stat` の steal tick before/after、root/work mount の fstype/options、`lsblk`、`/sys/block/*/queue/*`（scheduler/rotational/read_ahead_kb/nr_requests/write_cache/max_sectors_kb）、NVMe model/serial、IMDS の instance-type/instance-id/AZ（取得可能な場合）を追加。GitHub-hosted runner では steal=0、throttle=0、CPU credit/EBS config は `unavailable`、IMDS は応答なしとして記録されました。
- **非バースト型インスタンス**: この環境の AWS credentials は `InvalidClientTokenId` で利用できず、EC2 の CPU credit 設定・EBS volume type/IOPS/throughput の変更や非バースト型インスタンス比較は実行できませんでした。`BENCH_CPU_CREDIT` / `BENCH_EBS_CONFIG` と IMDS 取得フックは実装済みで、EC2 上では同じ run で記録できます。
- **過去 GitHub Actions ベンチとの同条件対照**: 同じ ubuntu-24.04 / 24.04-arm、同じ `fs_body_eval.sh`、同じ 5 FS 構成で対照 run を実施し、既存値（ext4 3 FS 条件）と整合することを確認。旧実装比較も同一 runner 上で old_direct / old_lru / current / ext4 を同時に測定しました。
- **module SHA/revision**: `resolve_module` が bundled bundle の format/name/sha を検証し、実ロード module の sha256、name、tmpdskfs_fs_rev、vermagic、`/proc/modules` を run 成果物に保存。
- **回帰テスト**: io-eval validation に dirty_split の dirty_after >= 128 KB チェックを追加し、`vfs-probe.yml` に `fsync_scope_check.sh` ステップを追加（fsync(A) が B の dirty 1 MiB を残すこと、write delta < 3.5 MB を確認）。

## 7.1 修正後の再検証

| 検証 | run | 結果 |
|---|---:|---|
| `vfs-probe.yml`（fsync scope regression 含む） | `51001617112` | x86_64 / arm64 success |
| `module-release.yml`（fsync 修正後の署名付き module） | `50999318399` | 13/13 success、新 bundle SHA は §1.2 |
| `tmpdskfs-action.yml`（bundled / explicit / release bundle / fallback / post） | `51001373241` | 10/10 success |
| 第三者 `tmpdskfs-action-test` `use.yml` | `51001377973` | 15/15 success |
| `io-eval.yml`（全 probe、dirty_split / dir_fsync / perf 含む） | `51000629115` | success（x86 108 / arm 114 probes、manifest 検証済み） |
| `fs-body-five-eval.yml`（5 FS 公式比較） | `50999509217` | 12/12 job success、raw validation `complete=true` |

修正後 module は x86_64 `5ade5209…` / arm64 `4841bf85…`（1020-azure）で、io-eval の実ロード module SHA と一致しました。

## 8. まとめと次に必要なこと

- 4cb28eb は最新ではなく、独立ベンチの `rustfs0: 3.6 GB/s` は旧実装の 4 KiB bounce/LRU 経路と整合します。最新 tmpdskfs は read で ext4 と同等（warm 1M 0.99–1.04×、64K 0.89–0.94×、cold 約 1.0×）で、命令数も arm64 で +0.35%（x86 PMU は取得不能）でした。
- 最新 tmpdskfs の single-file fsync は ext4 と同等以上で、backing nojournal でも同等。whole-backing flush ではなく、複数ファイル dirty では対象 1 MiB のみ flush。ただし発見した multi-extent の min..max 過剰 flush を `6912195` で修正し、回帰チェックを追加しました（新 module bundle も再生成済み）。
- 5 FS 公式比較では、tmpdskfs は metadata・1k–1M・低メモリ・ディスク割当で優位で、journal なし ext4 も含めても優位は維持。fsync は ext4 と同等域で、journal なし ext4 loop との差は backing/loop 条件でも切り分けました。
- `df used=0` はデータ損失ではなく statfs 未実装の報告問題。CI に必要な機能ではないため汎用互換の追加はしません。
- **未完了事項**: 独立ベンチマークの元スクリプト/raw log と実ロード module SHA が手元になく、AWS EC2 も再実行できませんでした。次回は同じ `io-eval` / `fs-body-five-eval` harness を独立インスタンスで実行し、`loaded-module.txt`（SHA/rev）、CPU credit、EBS volume/IOPS/throughput、steal/time、exit status、manifest を削除前に回収して比較してください。その結果なしに 260 IOPS を最新 tmpdskfs の恒久的な劣化と断定せず、同様に旧実装・不正なベンチ結果を根拠にアーキテクチャを再設計しません。
