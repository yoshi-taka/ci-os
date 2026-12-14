# Next Phase: 7つの研究ストリーム

2026-12-15開始。各ストリームは **H**（仮説）/ **E**（実験）/ **R**（結果）/
**F**（反証条件）/ **N**（次の実験）で管理する。結果は追記していく。
`[M]` は実測、`[H]` は仮説、`[F]` は文献。

---

## 1. 並列性能低下の原因特定

**H**
- H1a: 4 threadsでの create/rename/unlink の平均悪化は、ext4 の共有メタデータ直列化
  （jbd2 journal、inode allocator、block allocator）が主因。
- H1b: VFS の dentry/inode ロックやスーパーブロックロックの寄与は相対的に小さい。
- H1c: tmpfs/ramfs は ext4 より良くスケールし、FUSE は最悪。
- H1d: 同一ディレクトリ（shared）は private より悪い（directory i_rwsem）。

**E**
- `experiments/scaling/run_matrix.sh`: ext4 ordered / no-journal / data=journal /
  data=writeback、tmpfs、ramfs で同一の meta_bench（N=10 K/thread、1/4 threads、
  shared/private dir）。
- クロス比較: 1プロセス4t（1 mount） vs 2プロセス×2t（同一 mount） vs
  2プロセス×2t（別 mount）。差が「superblock/FS全体の直列化」を分離する。

**R**（2026-12-14/15, x64 AWS + arm64 Azure, 各1回 `[M]`。詳細は BENCHMARKS.md §10.4）
- ext4 の create は 1t 6.5 µs → 4t 13.8 µs（x64）。tmpfs は 3.0→5.5、ramfs 2.6→4.6。
  **VFS＋汎用inode/dentry だけで ext4 の約半分のコスト**がある。
- journal 無しでも create はほぼ同じ（6.46→6.29）。`data=journal` は 2–7倍遅い。
  → **H1a（jbd2 commit が主因）は棄却寄り**。
- 別 mount ≈ 同一 mount（436/397/398 ms）。→ **H1b（superblock直列化は主因でない）を支持**。
- shared directory: create 不変、rename ~2倍、readdir 3–4倍。→ **H1d は操作依存で部分的に支持**。
- tmpfs でも 1t→4t で約1.8倍遅くなる。VFS/CPU側の共有要因は残る。
- shared の第1回データはハーネスバグで無効（修正済み）。

**文献からの示唆** `[F]`（詳細 `research/scratch/vfs-scaling.md`）
- VFSの変更パス自体が直列化点: create/unlink/rename は directory の `i_rwsem` を排他取得。
  `inode_hash_lock` はグローバル、`rename_lock` はグローバルseqlock、
  クロスディレクトリrenameは per-superblock `s_vfs_rename_mutex`。
- ext4の競合点は2つ: jbd2 の commit/checkpoint（FAST'18の再設計で ext4比 2.2倍）と、
  block-group の inode/block 割り当て（2017のパッチで create 79–81 K → 691–814 K/s）。
- ScaleFS は 80コアで ext4 比 ~40倍（ext4はRAM diskで ≤13倍）、Commuter の競合なし 99.2%。
- tmpfsも万能ではない: FxMark では shared-directory create が4コアで頭打ち
  （superblockのinode-list lock）。
- FUSE のメタデータコスト: 最悪スループット −83.1%、create レイテンシ +604%、
  1操作あたり CPU cycles 1.2–10倍。
- 訂正: SpanFS は ATC'15、FlatFS は ATC'22（FAST'18ではない）。

**R** の解釈の更新:
- private directory でも 4t で平均が約4倍になるため、per-directory lock だけでは説明できない `[M]`。
- しかし **別 mount でも速度が変わらない** ため、ext4 の superblock 直列化も主因ではない `[M]`。
- 残る共通要因は **VFSグローバルロック（inode hash / rename）＋汎用 inode/dentry＋CPU/メモリ**。
  tmpfs も 1t→4t で約1.8倍遅くなる事実と整合する。
- これは C9 Dual-Interface（VFSを迂回するbulk経路）の動機を強くする。

**F**
- no-journal が journal とほぼ同じ、かつ cross-mount が same-mount とほぼ同じなら、
  ext4 のジャーナル仮説は棄却。VFS/CPU/メモリ帯域を疑う。→ **一部該当**。
- tmpfs が ext4 より遅ければ、ディスクではなくソフトウェアスタックが支配。→ 該当せず（tmpfsが速い）。
- 共有ディレクトリの readdir が private と同等なら、directory lock 仮説は棄却。→ 3–4倍悪化で支持。

**N**
- FUSE最小実装（in-memory namespace）で同じベンチ。
- `perf lock contention` / ext4 tracepoints（`ext4_es_insert_extent`, `jbd2_*`）で
  待ち時間を分解。
- 同一メモリ予算（cgroup）での比較。

---

## 2. 各基本操作の理論下限

**H**（1キャッシュミス ≈ 100 ns、64 B line）
- lookup（warm）: 1 miss + hash ≈ 100–150 ns。dentry cache hit ならほぼこれ。
- create: 1 bucket probe + 1 store（同一lineに収まる）+ ログ追記。
  アリーナなら確保はポインタ加算。≈150–300 ns。
- stat: hot field 1 line ≈ 100 ns。
- readdir: n×(entry+name) のコピー。64 Bあたり1 miss。
- read（cached）: memcpy のみ。I/O時は 1 I/O/ページ。
- write: memcpy + 追記。writebackで償却。
- unlink: tombstone 1 store ≈ 100 ns（回収は遅延）。
- rename: 2 probe + 2 store + ordering ≈ 200 ns。

**E**: 理論式と、実測（meta_bench: create 12 µs, unlink 6 µs, stat 0.8 µs）の比較。

**R**
- 実測の create は下限の約40–100倍。差分の候補: journal（2 writes）、
  inode確保、block確保、dentry/inode確保、パスwalk、権限・時刻更新。
- stat 0.8 µs は下限の約8倍。dcache hit後のinode取得とVFSオーバーヘッドを含む。

**F**: 分解実験で「下限に近い操作」が1つも作れなければ、モデルが間違っている。

**N**: 各操作を「VFSのみ（tmpfs上の空ファイル）」で測り、FS固有コストを引き算する。

---

## 3. L2-conscious metadata engine

**H**
- 16 Bエントリは1ラインに4個、32 Bは2個、64 Bは1個。probe期待回数 ~1.5 なので
  AoS 16–32 B が有利。
- ただし SoA（hash配列だけ走査）は probe 中のline数を最小化できる。
- hot/cold 分離は stat 中心のワークロードに効く。
- directory-local index（~32 KB/shard）はL2に収まり、TLB局所性も良い。
- SIMD group probe（16-way）は分岐とline数を削減。

**E**: `experiments/meta_layout/bench_layout.c` で 8 レイアウトを比較。
N=1 M、Q=4 M、load ~0.5。PMUはrunnerで per-variant 取得。

**R**（2026-12-14/15, x64 AWS + arm64 Azure `[M]`。全表は BENCHMARKS.md §10.5）
- 最速は packed8（14.8/15.2 ns）、次に soa（16.5/17.1）、packed16/hotcold（17–19）。
  aos64 は 31–32 ns で約2倍遅い。
- directory-local（32 KB shard）は packed16 と同等で、L2 residency だけでは勝てない。
- SIMD group probe はスカラー実装のため swiss が最遅（21–31 ns）。真の SIMD が必要。
- arm64 の PMU: cache-misses は packed8 10.4 M < packed16 11.5 M < hotcold 13.1 M
  < soa 15.9 M < aos32 16.2 M < swiss 20.3 M < aos64 23.7 M。
  **miss 数とレイテンシは一致しない**（soa は miss が多いが速い）。
- x64 は cache-misses/LLC が取れず、cycles/instructions/dTLB のみ。

**文献からの示唆** `[F]`（詳細 `research/scratch/meta-layout.md`）
- 24 Bエントリ・α=0.7 では linear probe が 1.58 lines/hit。α=0.9 では 3.25 に悪化するが、
  group probing は 1.4–1.7 を保つ。**8 Bエントリでは逆に linear が勝つ**。
  スロットが大きいときだけ group probing が正しい。
- SwissTable の control array は 24 Bスロット表の約4%。1 Mエントリでも ~1 MB で
  cache に残り、hit はほぼ slot line 1本。
- 24 MB の索引は 4 KiBページでは L2-TLB の到達範囲（~6 MiB）を超え、
  random lookup あたり ~3 page-walk miss を追加しうる。2 MiBページでほぼ0。
  huge page は NUMA・断片化・I/O増幅の副作用もある。
- 24 B・8 Bアラインメントのエントリは 25% でキャッシュラインを跨ぐ（1.25 lines/access）。
  32 Bアラインメントは跨がないがメモリが33%増える。`packed` はディスク形式向け。
- **snapshot-ability が決定的**: in-place な SwissTable/F14/Robin Hood は B/C評価。
  immutable run と log-prefix snapshot は O(1)。
- learned index は hashed-name の point lookup には無効。sorted name run 向け。
- succinct 構造は不変チェックポイントに置き、可変索引には使わない。

**この結果からの設計修正**
- 可変ホット表は 16 B（cache resident）、checkpoint済みの不変runは 24 B packed を
  2 MiBページのアリーナに置く。
- snapshot点では in-place hash をコピーせず、runの参照と log prefix で表現する。
- α は 0.7 以下を目標にし、必要なら group probing。

**並行性の追試**（BENCHMARKS §10.9 `[M]`）
- 単一Mutexを廃止（64-shard inode表＋inode単位RwLock＋バッチ確保）すると、
  4-thread の create 平均は 1480→251 ns、stat は 1394→73 ns、p99 create は 12→0.63 µs。
- 同一ディレクトリでは create/rename/unlink だけが再び 1.7–2.0 µs に落ちる。
  **次の競合点はディレクトリの child map**。inode表・データパスではない。
- 1 thread では shardオーバーヘッドで約20–30%遅い。並列性とのトレードオフ。

**N**: エントリ 16/24/32/64 B の追加、huge page 版、name比較込みのlookup、
negative lookup、insert/update のコスト。

---

## 4. Disk layout の再検討

**H**
- 4K random 10–40 K IOPS では、1ファイル1 I/Oは1万ファイルで秒単位。
  **パッキングは必須**。
- CASの論理IDと物理配置を分離すれば、同一内容を任意の場所に置ける。
- directory-based packing は readdir とビルドの局所性に良い。
- lifetime-based segments は GC を減らす。
- immutable packed image は base/cache に最適。upperは append-only log。

**E（計画）**
- npm tree を (a) 個別ファイル、(b) directory-packed segment、(c) 単一tar、(d) EROFS
  にして、readdir / 全読み / ランダム読み / 展開時間 / 空間を比較。
- 増幅率を計算: read amplification = 物理read/論理read、write = 物理write/論理write、
  space = 物理/ユニーク、memory = index bytes/file。

**R**: 未実行。

**F**: packing がランダム読みで大きく劣化し、索引コストが節約を上回るなら、
directory packingは棄却し、別の局所性（access-order）を試す。

**N**: セグメントサイズ 64 K/256 K/2 M、圧縮有無、prefetch の有無。

---

## 5. 新規アーキテクチャ候補

### C7: Packed Namespace FS
名前空間をディレクトリ単位のパック配列（16–32 Bエントリ＋名前アリーナ）で持ち、
データも同じ局所性でパックする。lookupはディレクトリ内ハッシュ、readdirはシーケンシャル。
- 利点: 空間・局所性・readdir。
- 欠点: 更新はCOW/ログが必要。巨大ディレクトリの1エントリ更新が高くつく。
- 反証: node_modules のような 10 K エントリのディレクトリで、更新コストが許容できるか。

### C8: Directory-Sharded Log FS
ディレクトリ部分木ごとに独立した追記ログとロックを持つ。クロスディレクトリ操作だけ
2 shardをロック。GCもshard単位。
- 利点: グローバルロックの排除、局所性、並列スケール。
- 欠点: renameの原子性、shard間の参照、GCの分散。
- 反証: rename が多いワークロード（npm/git）でクロスshardコストが支配的になるか。

### C9: Dual-Interface FS
POSIXパス（VFS）に加え、bulk操作用の制御インターフェースを持つ:
import/export、checkout、cache restore、workspace clone、snapshot。
制御は ioctl / io_uring opcode / 制御inode 経由。データは共有リングか fd 渡し。
- 動機: 50万ファイルのcheckoutは VFS 経由で数百万syscall＋パスwalk。
  bulkなら1 syscall＋マニフェスト（32 B/file）で済む。
- 既存の部品: `open_tree`/`move_mount`（mount cloneはO(1)）、`FICLONE`、
  `copy_file_range`、`io_uring` バッチ、`fsopen`/`fsmount`。
- 互換性: 通常ツールはPOSIXのまま。CIオーケストレータだけがbulkを使う。
- 反証: bulkのマニフェスト解析・検証が、VFSのsyscall削減を打ち消すか。
- これが最も「不要な操作を消す」設計に近い。

**DESIGN.md の候補一覧に C7–C9 を追加する（採点は次の設計レビュー）。**

---

## 6. Generation-Aware CAS Overlay への反証

**H**: 各リスクは個別には致命的でないが、組み合わせとGCが危険。

| リスク | 定量 | 判定 |
|---|---|---|
| Content hashing | xxh3 ~20–30 GB/s → 90 MB で 3–5 ms。BLAKE3 ~3 GB/s → 30 ms。2 GB checkout で 0.1–0.7 s | 低（I/O節約が上回る）。検証を遅延できる |
| Random CAS access | 4K random 10–40 K IOPS。5 K files → 0.15–0.5 s。packing/prefetchで償却可 | 中 |
| Overlay lookup | 層ごとに ~100 ns。2–3層で ~300 ns。ext4の12 µsより小さい | 低 |
| Copy-up | 初回書き込みで全ファイルコピー。node_modulesは読み取り専用が多い。新規ビルド出力は直接upperへ | 中（in-place編集に限る） |
| Log growth | 1 GB build → 1 GB garbage＋新データ。GC無しで2倍の空間 | 中〜高（永続環境） |
| Reference management | rootとsegmentの参照のみ。snapshot/clone/destroy時だけ更新 | 低 |
| Physical reclamation | 遅延GC。tail latency | 中 |
| FUSE overhead | 5–20 µs/op → メタデータでは致命的 | 高（カーネル実装が必要） |

**論理O(1)と物理コストの区別**
- clone: 論理は参照1つ。物理はデータが残る。dedupはコピーを消すが、GCと参照は残る。
- destroy: 論理は瞬時。物理はGCが後で行う。
- snapshot: 論理はマーク。物理は索引checkpoint（粗粒度ならO(index)）。

**F**: FUSE front-endでメタデータを実装した場合に ext4 を上回れなければ、
「GACOをFUSEで」は棄却。GCのtailが p99 を支配するなら、セグメント設計を変更。

**N**: ハッシュ・CAS lookup・copy-up・GCを個別にマイクロベンチ化し、
GACOの合成モデルに代入する。

---

## 7. FUSE 高速経路

**H**
- FUSE通常実装はメタデータで 5–20 µs/op。passthrough はデータだけ速く、メタデータは変わらない。
- io_uring transport は context switch を減らすが、VFS/FUSE プロトコルの往復は残る。
- libfuse 3.14 の制約はビルドで解消できる（3.17.1+）。

**E**
- libfuse をソースからビルド（meson/ninja）。
- (a) 通常FUSE、(b) passthrough有効、(c) FUSE-over-io_uring の3種で
  hello/passthrough FS を mount し、meta_bench と順次読みで比較。
- kernel config (`CONFIG_FUSE_PASSTHROUGH=y`, `CONFIG_FUSE_IO_URING=y`) は実測済み。
- `enable_uring=N` は sysfs で確認済み。

**R**（文献調査 2026-12-15 `[F]`。詳細 `research/scratch/fuse-fastpath.md`）
- runner kernel は `CONFIG_FUSE_PASSTHROUGH=y`, `CONFIG_FUSE_IO_URING=y`（実測）。`enable_uring=0` が既定。
- Ubuntu 24.04 の libfuse は 3.14。passthrough は 3.17.1+、io_uring transport は 3.18.0+
  （最新安定 3.18.3。3.18.0/1 には uring の CVE があり 3.18.2+ 必須）。
- **passthrough はデータ専用**。metadata（open/stat/create/unlink）はdaemon往復のまま。
  kernel build の実測例: FUSE 144.6 s → passthrough 133.8 s → native 109.4 s（約7.5%改善）。
- **io_uring は transport の改善**で、request は依然daemonに行く。pre-merge 測定では
  creates/s が 2.6–2.9倍、direct read が 1.5–3.6倍。小さい操作ほど効く。
- writeback cache + splice は 25–40% 改善の報告があるが、daemon往復は消えない。
  writeback と passthrough は併用不可。
- DAX は virtiofs 側の経路。virtiofs は passthrough 不可（`/dev/fuse` の connection fd が無い）。

**判断**: FUSE を高速化する研究には深く投資しない（方針どおり）。最小FSで
(a) 通常、(b) io_uring transport、(c) passthrough（データ）を meta_bench と順次読みで測り、
metadata が改善するかだけを確認する。

**F**: io_uring でも create/stat が改善しなければ、FUSE 路線を捨てる。
passthrough のデータ改善は metadata 主導のCIには影響しない。

---

## 9. 実行方式の性能上限（Level 0–4）

**方針（2026-12-15）**: 設計を前提にせず、まず実行経路の上限を測る。`DESIGN.md` の
GACO は候補の一つとして保持し、測定結果から優先順位を引き直す。

| Level | 内容 | 目的 | 状態 |
|---|---|---|---|
| 0 | Null FS（固定応答） | 実行経路のオーバーヘッド下限。正しいFSの性能ではない | 実行中 |
| 1 | 最小の名前空間とメタデータ | lookup/stat/mkdir/create/readdir のコスト | 実行中 |
| 2 | 正しい基本ファイル操作（volatile） | read/write/truncate/rename/unlink のコスト | 実行中 |
| 3 | Disk-backed | 永続化・ログ・回収 | 次段階（"diskない"方針に従い後回し） |
| 4 | CI向け追加意味論 | hardlink/symlink/lock/xattr/mmap 等 | 後段 |

**実行方式**

| 方式 | 実装 | 状態 |
|---|---|---|
| Direct userspace engine | `experiments/rust-fs/crates/engine` + `bench engine` | 実装済み |
| FUSE（Null / MemFs） | `crates/fusefs` + `bench path/null` | workflowで実行中 |
| FUSE-over-io_uring | `fuser` は `/dev/fuse` ベース。libfuse 3.18+ が必要 | 未検証 |
| Kernel module | Rust（ZeroFS方式）または C | 実装言語の制約であり研究上の限界ではない。TBD |
| Kernel-path proxy | `bench path` on tmpfs/ramfs/ext4 | 実装済み |
| Disk-backed FS | Level 3 | 後段 |

**Level差 = 追加処理のコスト**: L0→L1 は名前空間とメタデータ、L1→L2 はデータ操作、
L2→L3 は永続化、L3→L4 は追加意味論。各段の差を `BENCHMARKS.md` に記録する。

**R（2026-12-15, x86_64 AWS / arm64 Azure `[M]`、詳細 BENCHMARKS §10.7）**
- direct engine は 0.04–0.2 µs。カーネル経路（ext4/tmpfs/ramfs）は 0.8–10 µs。
- カーネル内メモリFSがカーネル経路の上限: tmpfs/ramfs create 2–5 µs、ext4 は約2倍。
- **FUSE Null FS でも stat 12–15 µs**で ext4 の 8–13倍遅い。FUSEはメタデータ本経路に不可。
- したがって **per-op最適化の上限は約2倍**（ext4→tmpfs）。桁の改善は操作の削除から。
- engine の4スレッドは単一Mutexで崩壊（平均10倍、p99 12 µs）。並行設計が支配的。
- 初回FUSE結果はマウント失敗で無効だった。マウント検証を追加し、上記は修正版。
- **Level 3（disk-backed kernel FS）**: `experiments/kfs` を実装。メタデータは ext4 同等以上、
  read はほぼ同等、索引 4.4 MB、store 105 MB（BENCHMARKS §10.10）。mmap と GC は未実装。
- **Level 4（部分）**: mmap（page cache経由の読み書き）、hardlink、symlink、rename、truncate、
  open-unlink を実装・検証。xattr、POSIX locks、ACL は未実装。
- **End-to-end**: git / tar / npm / pnpm / cargo / agent探索が kfs 上で成功。
  残差は書き込み系（arm64 の cargo が最大28倍、npm 7.7倍）。ボトルネックは backing file への
  同期書き込みで、P1（バッチ予約・per-shard segment）の根拠になる（BENCHMARKS §10.11）。
- **Write-path ablation**（BENCHMARKS §10.12 `[M]`）: 64 KiB の有界バッファで npm は 3.7–5.0倍、
  arm64 cargo build は 3.8倍改善。unmount flush は 7–11 ms で先送りではない。
  バッファを増やしても改善せず、残る最大コストは単一 write-buffer ロックの待ち。
  次は per-shard segment。メモリは索引 3.6–3.7 MB＋バッファ 64 KiB。

## 10. 実装言語の方針（2026-12-15）

- 新規プロトタイプは **Rust**。C は新規に書かない（既存の測定ハーネスはそのまま維持）。
- Rust のビルド・実行・ベンチマークは **GitHub Actions 上**で行う（ローカルはmacOSで
  FUSE/kernel機能を検証できないため）。
- カーネルモジュールは Rust-for-Linux の in-tree 抽象だけでは書きにくいが、**Rustで不可能ではない**。
  ZeroFS は out-of-tree の Rust 製カーネルFSモジュールを実装している（VFSブリッジと netfslib の
  一部にCを使う。正確なカーネルheadersと CONFIG_RUST、または特別なbitcodeリンク方式が必要）。
  Rustは必須条件ではなく、必要ならCを使う。

## 11. 研究ポリシーの運用

- **同一メモリ予算での比較**: 現時点の scaling 実験はメモリ制限なし。次回は cgroup で
  2/4/8 GB に制限し、tmpfs と ext4 を同じ予算で比較する（tmpfs は size 指定）。
- **早期収束しない**: C0–C9 を保持。各実験の後に候補表を更新するが、1回の結果で確定しない。
- **記録**: この文書に H/E/R/F/N を追記し、`BENCHMARKS.md` に生の数値を残す。
