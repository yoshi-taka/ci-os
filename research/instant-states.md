# Instant workspace states: restore / clone / reset / share

開発方針（2026-12-18）: CI/Agent 専用の高速・低メモリ FS。既存の Rust engine と
ディスクレイアウトを最大限活用し、全面再設計には戻らない。マイクロベンチだけの
最適化はしない。image 生成・索引構築・GC を測定区間の外へ移して性能を主張しない。

## 1. 既存資産（再利用できる範囲）

| 資産 | 場所 | そのまま使える点 | 不足している点 |
|---|---|---|---|
| VFS ブリッジ | `experiments/rust-freestanding/vfs_probe` | inode/dentry、read/write、mmap（read/write）、hard link、symlink、mode、rename | snapshot/reset の入口 |
| namespace | `crates/tmpdskfs-engine/src/namespace.rs` | pool/chunk backed の O(1) 操作、48 B node、1M create 5.6 s / remove 1.45 s | 永続化、COW、参照カウント、世代 |
| データパス | `vfs_probe_rust.rs` | dense 追記、write 増幅 1.0、extent map | extent の共有、COW、in-place 再利用 |
| ディスクレイアウト | backing file 1 本、append-only | 連続領域にそのまま置ける | 世代・共有・GC の区画 |
| ログ codec | `crates/tmpdskfs-engine/src/log.rs` | Create..Link の on-disk record、C kfs と wire 互換 | Rust namespace がまだ消費しない |
| 計測基盤 | `experiments/bench` | 同一 commit の実 OSS CI、cgroup 上限、PSI、I/O、寿命の行列 | 復元・clone・reset 用の workload |

現行 engine には **永続 namespace image・COW・refcount・世代・GC** がない。
4 方式はどれも同じ 3〜5 個のプリミティブの組み合わせで、個別の全面設計はしない。

## 2. 共通プリミティブ

- **P1 checkpoint**: namespace の不変 image（chunk 配列＋free list＋root＋カウンタ）。
- **P2 generation root**: ルートの参照カウント。clone = ref++、destroy = ref--。
- **P3 delta / COW**: 世代以降の変更を delta に置き、base を書き換えない。
- **P4 data extent 共有**: extent 範囲の参照カウントと、書き込み時の COW。
- **P5 epoch GC**: 参照の落ちた chunk/extent を遅延回収。

| 方式 | P1 | P2 | P3 | P4 | P5 |
|---|:-:|:-:|:-:|:-:|:-:|
| Instant restore | ● | ○ | ○ | ○ | ○ |
| Instant clone | ● | ● | ● | ● | ● |
| Instant reset | ○ | ● | ● | ● | ● |
| Workspace sharing | ● | ● | ● | ● | ● |

## 3. 候補設計

### 3.1 Instant restore

**仕組み**: 事前に作った workspace image（namespace checkpoint + データ）を mount 時に
取り込む。`fast-cache-action` が cache から image を取得し、FS はそれを 1 回の
シーケンシャル読み込みで開く。個々の mkdir/create/write は行わない。

- **省略できる操作**: 全ファイルの VFS create/write/close、dentry/inode 割当、extent insert、
  name arena へのコピー。1M ファイルなら 100 万回規模。
- **残る処理**: image の読み込み（O(bytes)）、chunk 割当、free list 再構築、
  軽い整合性検査。計算量は O(image bytes + chunks)。
- **必要メモリ**: namespace 48 B/node＋table＋name＋データの page cache。現行と同じ。
- **ディスク**: image サイズ ≒ namespace＋データ。重複排除は §3.4 の範囲。
- **期待短縮**: create 5.6 s/1M が image 読み込み（連続 I/O）に置き換わる。データが
  支配的な場合は namespace 分の短縮は小さい（要実測）。
- **既存 FS での代替**: tar cache 展開（現在の fast-cache-action）、EROFS/SquashFS lower、
  OverlayFS lower、reflink コピー。tar 展開は同一 runner で比較可能。
- **実装コスト**: 中〜高。image 形式、mount option、C ブリッジ、検証が必要。
- **反証条件**: image 読み込み＋検証が tar 展開より遅い。またはデータ支配で
  namespace 復元の寄与が 10% 未満。

### 3.2 Instant clone

**仕組み**: workspace = 不変 base root＋workspace ごとの delta。clone は root の参照
コピーだけで O(1)。更新は COW で delta に書く。

- **再利用**: `NamespaceOver<N,T,W>` は store が trait なので、base を参照する COW
  `NodeStore`/`TableStore` を差し込める。name arena は追記専用なので共有しやすい。
  `FileExtents` はファイル単位なので、data handle の refcount＋COW を足す。
- **省略できる操作**: workspace 生成時の全ファイルコピー（pnpm の node_modules、
  agent workspace の初期化）。clone は数回の参照操作。
- **残る処理**: lookup は delta → base の 2 段（base probe が増える）。初回更新で
  対象 node/table の COW（1 回だけ）。計算量は O(1) clone、O(1) lookup（2 定数倍）。
- **必要メモリ**: base は共有、delta のみ。同一コンテナ 3 つでページキャッシュが
  3 倍になった OverlayFS の実測 [M] を避けられる可能性。
- **ディスク**: base 共有。更新分だけ。
- **期待短縮**: workspace 生成がファイル数に依存しなくなる。複数 Agent で効く。
- **既存 FS での代替**: OverlayFS（mount を跨ぐと page cache 非共有）、ext4 reflink
  （ツリー作成は必要）、btrfs/zfs snapshot（汎用・重い）。
- **実装コスト**: 高。COW store、refcount、data extent COW。
- **反証条件**: 小さな delta で COW のオーバーヘッドがコピーを上回る。
  または page cache 共有が実際には起きない。

### 3.3 Instant reset / destroy

**仕組み**: workspace を世代単位で捨てる。ルート参照を落とし、chunk/extent は GC に回す。
個別 unlink をしない。

- **省略できる操作**: 1M unlink 1.45 s（修正後）と、それに伴う VFS dentry/inode 破棄。
- **残る処理**: 参照の drop は O(1)。GC は chunk 単位の走査で償却。
- **必要メモリ**: GC まで保持。
- **ディスク**: GC まで保持。
- **期待短縮**: teardown と rollback。ただし DESIGN H6 のとおり、GH-hosted の
  単発 job は VM ごと破棄されるので効果は小さい。同一 job 内の snapshot/rollback、
  Agent sandbox、self-hosted で効く。
- **既存 FS での代替**: tmpfs umount（実質 O(1)）、OverlayFS upper の削除、
  btrfs subvolume delete（chunk 数に比例し遅いことがある）。
- **実装コスト**: 中。世代所有の arena と GC。
- **反証条件**: GC のコストが unlink 以上。または reset を使う実 workload がない。

### 3.4 Workspace sharing

**仕組み**: CAS（内容アドレス）と不変 image で、ファイル内容と namespace を
workspace 間で共有する。

- **省略できる操作**: 同一内容の再書き込み・再展開。pnpm は既に store の hard link で
  ユーザー空間 CAS をしている。
- **残る処理**: ハッシュ、dedupe 検索、COW。
- **必要メモリ**: 共有分だけ page cache。
- **ディスク**: 重複排除できるほど減る。
- **期待短縮**: 複数 workspace が同じ依存を展開する場合。
- **既存 FS での代替**: reflink、OverlayFS lower、pnpm store の hard link、EROFS。
- **実装コスト**: 高。ハッシュと整合性、COW。
- **反証条件**: 実 workspace 間の重複率が低い（DESIGN H4 の同一 workspace 内
  1.01–1.14× は低い。workspace 間は未測定）。

## 4. 現行版の実 workload 評価（2026-12-18 時点）

| workload | ext4 | Rust FS | 結果 |
|---|---|---|---|
| ripgrep CI（clean/test） | 8.55 / 4.64 s | 8.50 / 4.64 s | 差なし（§10.43） |
| agent list/read/edit | 0.00 / 0.05 / 0.02 s | 0.00 / 0.06 / 0.02 s | 同等 |
| pnpm install cold | 1.89 s | **0.24 s** | Rust FS が速い（1 run） |
| pnpm install warm | 0.09 s | **0.08 s** | 同等（1 run） |

pnpm は最初 `ERR_PNPM_PACKAGE_MANAGER_SYMLINK_FAILED`（EPERM）で失敗した。原因は
symlink 未対応で、`Kind::Symlink` はあったが作成 API がなかった。symlink を VFS に
接続した後は cold install が ext4 の 1.89 s に対して 0.24 s（書き込みは ext4
301,776 blocks vs Rust FS 49,944 blocks）。small file の密配置と journal なしが
効いている可能性があるが、1 run なので順位は断定しない。

## 5. 最小実装の選定

現時点で**最も有望**なのは **Instant restore**:

- 既存レイアウト（固定長 chunk 配列＋dense backing）をそのまま image にできる。
- COW・refcount・GC を必要としない（P1 だけで成立）。
- 比較対象が明確（tar 展開、EROFS、OverlayFS）。
- ユーザーが挙げた「大量ファイルを含む cache restore」に直結する。

ただし pnpm を動かすには symlink が必要だったので、先に実装した（済み）。
順序は **symlink（済）→ namespace checkpoint（P1）→ kernel mount で restore** とする。
clone/reset/share は P2–P5 が必要なので、この文書の設計に留め、実装は
restore の実測結果を見てから判断する。

進捗（2026-12-19）: P1 の核を `tmpdskfs-engine-kernel/src/chunked.rs` に実装した。
`export_chunks` で chunk 列を image に書き、`import_image` は image の範囲を直接
参照して chunk ポインタを張り（ファイル数に比例するコピーなし）、最初の変更で
chunk 単位に COW する。metadata は (chunks, slots, len) だけで、ポインタ・index
chunk・source state は image に含めない。境界・整合・alignment を検証し、
cargo test で読み出し・更新・成長・不正 image を確認済み。

カーネル統合（run 50461464677、vfs-probe 成功）: namespace の全 store、
node free list、buddy の free head/total、name arena の free head、FILES、
file free list、共有 extent arena（free head/bump/live）、NEXT_BLOCK、DATA_NEXT
を 1 つの checkpoint に載せ、mount で vmalloc した image へ直接参照、umount で
書き出す。3 回 mount して、復元後の内容・symlink・mode・nlink と、
復元後の更新・削除・新規作成が次回 mount でも見えることを確認した。
allocator の復元は free head 等のスカラのみで、全ファイル走査はない。

clone の namespace 半分（2026-12-19）: 同一 image を 64 Namespace が直接参照する形で
実測した（`tests/clone.rs`、100k files、image 8.34 MB）。64 clone の生成は 5 ms、
追加は index の 7 chunks/clone（28 KiB）だけで、全コピーなら 534 MB。create / unlink /
rename は clone 間と base に隔離され、image の digest は不変。COW chunk は変更率に比例
（1% 12、10% 118、100% 1,179 chunks）。残るのはデータ extent の COW と、実カーネルで
複数 mount を隔離するための per-mount namespace（現 probe は単一 namespace）。

## 6. 計測計画

- workload: cache restore（大量ファイル）、pnpm、git workspace 初期化、
  複数 Agent の並行 workspace 生成、snapshot/rollback/reset、job 終了 cleanup。
- 各区間: 準備 / 実行 / artifact export / 破棄。image 生成などの事前コストは
  別枠で報告し、複数回利用の償却効果と混ぜない。
- 比較: ext4、OverlayFS、reflink、tar/EROFS image。
- 指標: 経過時間、成功数、peak memory、物理 I/O、CPU、PSI。

## 7. 実カーネル Instant Clone の設計（次に実装する）

現 probe は 1 module = 1 namespace なので、複数 mount を隔離できない。以下の順で
per-mount 化する（全面再設計ではなく、グローバル状態の移動）。

1. **per-mount context**: `struct Ctx { files, file_free, store, arena, ns,
   next_block, data_next, image, private }` を固定長配列に置き、`tmpdskfs_*` は
   ctx id を受け取る。C 側は `sb->s_fs_info` に mount 状態を持ち、各 call site で
   inode/sb から ctx を渡す。ctx あふれは mount 失敗（明示）。
2. **共有 base image**: checkpoint image は 1 つだけ vmalloc し、mount ごとに
   refcount。最後の ctx 破棄後に vfree。base は書き換えない。
3. **データ COW**: extent の doff 空間を分割する。base は `[0, PART)`、private は
   `[PART, PART + private_len)`（PART = 1 TiB）。extent にタグを足さずに読み書き先を
   決められる。dense write は base extent を絶対に再利用せず、必ず private に
   新しい extent を割り当てる（部分上書きは extent map の split で old 部分が base に
   残るので、ファイル全体のコピーは不要）。LRU モードは block 単位の read-modify-
   write が base を壊しうるので、clone mount では direct のみ許可する。
4. **private backing**: mount ごとに 1 ファイル（例: `<source>.priv.<n>`）。
   unmount で close して削除し、private state を一括破棄する。
5. **checkpoint の扱い**: clone mount は base を書き換えない（restore 元が既存なら
   umount 時に保存しない）。workspace の更新は private に閉じ、破棄で消える。
   単一 mount の従来動作は、checkpoint が存在しない場合の作成 mount で維持する。

実装状況（2026-12-19）: 上記 1–6 を `vfs_probe` に実装した。

- `Ctx` は 5,736 B。64 ctx で 367,104 B を静的確保する（mount 時 dmesg の
  `prealloc_bytes`）。ctx あふれは mount 失敗として返す。
- checkpoint image は module 全体で 1 つを vmalloc し、mount ごとに refcount を
  持つ。最後の unmount で vfree する。base backing は O_RDONLY で開き、
  書き換えない。
- data doff は `[0, 1 TiB)` を base、`[1 TiB, ...)` を private に分割する。
  dense write は base extent を再利用せず、backing write が成功した後にだけ
  extent を挿入する。LRU モードは clone mount では mount 時に拒否する。
- private backing は `<source>.priv.<n>`。unmount で close して unlink し、
  ctx の private chunk は chunk registry から解放する。
- vfs-probe は 4/16/64 同時 mount で read/write、mmap、truncate、rename/unlink、
  hardlink、異なる順序の unmount、base image/backing の hash 不変、4 KiB 上書きで
  private が 8 KiB 以内しか増えないこと、private 満杯時の write 失敗で旧データが
  残ることを確認した。
- 制約: engine lock は module 全体で 1 つ。並行 agent のスループットはここで
  直列化される（workspace 生成・メモリ・ディスクの優位とは別の軸）。

**正当性の検証（複数 mount 同時）**: read/write、mmap、truncate、rename/unlink、
hardlink、COW allocation failure、異なる順序の unmount、base image の不変性。
COW 失敗時は extent map を変更せず、その write だけを失敗させる。

**性能評価**: Workspace 1/4/16/64、files 10k/100k/1M、変更率 0/1/10/100%、
集中型とランダム分散型。比較は ext4 + full copy、EROFS + OverlayFS、reflink、
Rust FS + shared image。測定は VFS inode/dentry、page cache、backing cache を含む
mount からの総時間、peak memory、追加ディスク、COW コピー増幅、物理 I/O、
並行 Agent 実行時間、破棄時間。

**反証条件**: clone 生成が index chunk の割当より重い（ファイル数比例が残る）、
共有 page cache が実現せずメモリが workspace 数に比例、COW の断片化で
書き込み増幅が full copy を上回る、または既存方式に勝てない。


## 8. Instant clone の実測（2026-12-19/20）

GitHub `ubuntu-24.04` runner（Linux 7.0、4 vCPU、16 GiB、ext4）で、
10k/100k/1M files、W workspace、変更率 10%・集中型を比較した。`ext4-copy` は
workspace ごとに全コピー、`erofs-overlay` は EROFS lower + workspace ごとの
OverlayFS upper、`tmpdskfs` は 1 つの checkpoint image を共有する clone。
単位は ms と MiB（peak は cgroup memory.peak、disk は方法が持つ書き込み領域）。

| files | W | method | gen | agent | teardown | peak | disk |
|---|---|---|---|---|---|---|---|
| 10k | 16 | tmpdskfs | 43 | 569 | 450 | 226.1 | 28.2 |
| 10k | 16 | erofs-overlay | 44 | 2405 | 2357 | 353.5 | 60.1 |
| 10k | 16 | ext4-copy | 7421 | 411 | 3311 | 1277.6 | 647.5 |
| 100k | 4 | tmpdskfs | 12 | 705 | 704 | 495.0 | 72.9 |
| 100k | 4 | erofs-overlay | 9 | 4146 | 1063 | 883.1 | 161.9 |
| 100k | 4 | ext4-copy | 12263 | 794 | 4167 | 3055.5 | 1629.6 |
| 1M | 4 | tmpdskfs | 31 | 9566 | 10684 | 4150.9 | 127.6 |
| 1M | 4 | erofs-overlay | 16 | 71396 | 53954 | 7388.7 | 127.6 |

- 10k W=16: 生成は full copy の 173×、peak は 5.6×、disk は 23×少ない。
  OverlayFS 比では peak 1.6×、disk 2.1×少ない。
- 100k W=4: 生成は full copy の約 1000×。
- 1M W=4: agent 7.5×、teardown 5×、peak 1.8×、物理 write 20×少ない。
  1M は小ファイル中心なので OverlayFS の copy-up もほぼ変更バイトと同じ。
- COW 増幅（private bytes / changed bytes）は 1.00×。OverlayFS upper は
  10k/100k で 2.1–2.2×（4 KiB 変更でもファイル全体を copy-up する）。
- ext4 の agent 時間が速いのは並列 I/O。tmpdskfs は module 全体で 1 lock なので
  ここは直列化する（生成・メモリ・ディスクの優位とは別の軸）。
- reflink は CI の ext4 で使えず未測定。1 run per point の共有 runner なので
  1.5× 未満の差はノイズとして扱う。

### 再現性（3 回、順序ランダム、10k files、W=16、変更 10%、集中型）

| method | gen ms | agent ms | teardown ms | peak MiB |
|---|---|---|---|---|
| tmpdskfs | 43 (41–44) | 501 (496–545) | 421 (413–429) | 226 (218–229) |
| erofs-overlay | 46 (45–47) | 3495 (3063–3833) | 2502 (2227–2581) | 355 (354–357) |
| ext4-copy | 7440 (7400–7451) | 410 (406–411) | 3368 (3328–3452) | 1284 (1284–2053) |

中央値（範囲）。tmpdskfs はばらつきが小さい。OverlayFS の agent 時間と ext4 の
peak は run 間で 25–60% 動く。生成時間の差（173×）はノイズよりはるかに大きい。

実際の OSS repo（ripgrep）で clone → 編集 → cargo build → 破棄を W=1/4 で
2 回測ると、W=4 の agent 時間は 48.6 s と 32.6 s で 33% 動いた。build が
支配する workload では FS 間の agent 時間差はノイズ内で、差が出るのは
workspace 生成（tmpdskfs 19 ms vs ext4-copy 107 ms）とディスク。

### 低メモリ（10k files、変更 10%、集中型）

| limit | W | method | exit | peak MiB | gen ms | agent ms | teardown ms |
|---|---|---|---|---|---|---|---|
| 512M | 16 | tmpdskfs | 0 | 222 | 55 | 657 | 481 |
| 512M | 16 | erofs-overlay | 0 | 285 | 52 | 1491 | 984 |
| 512M | 16 | ext4-copy | 0 | 524 (上限) | 16682 | 732 | 3329 |
| 512M | 32 | tmpdskfs | 0 | 419 | 93 | 938 | 980 |
| 512M | 32 | erofs-overlay | 0 | 401 | 89 | 1033 | 1062 |
| 512M | 32 | ext4-copy | 0 | 512 (上限) | 31294 | 3177 | 7532 |
| 1G | 64 | tmpdskfs | 0 | 906 | 203 | 2207 | 1721 |

512 MiB でも全方式が完走するが、ext4 は上限に張り付いて生成に 16–31 s かかる。
1 GiB では tmpdskfs が 64 workspace を 906 MiB で完走し（OOM なし）、ext4 は
16 workspace ですでに 1 GiB を使い切る。

メモリ内訳（512 MiB、W=16、変更 10%、MiB）:

| method | anon | file | kernel | slab |
|---|---|---|---|---|
| tmpdskfs | 59.4 | 10.0 | 142.6 | 140.3 |
| erofs-overlay | 67.2 | 46.1 | 160.8 | 158.2 |
| ext4-copy | 1.6 | 369.9 | 140.0 | 139.2 |

slab の大半は mount ごとの VFS inode/dentry。cgroup 外は共有 image の
vmalloc（10k で 1.6 MiB、1M で 164 MiB）、module text、Ctx 配列 367,104 B。

### lock の分離

`ExtentStore` に `Ctx` を追加し、extent 操作へ mount id を明示的に渡すように
した。module 全体の arena 参照はなくなり、C 側は ctx ごとの mutex、chunk
registry 用 mutex、共有 image 用 mutex に分かれる。

- OSS build（W=4）の lock 待ち: 8.86 s → 0.19 s（contended 193k → 12k）。
- 10k files、W=32、512 MiB: 239 ms → 0 ms（contended 255k → 0）。
- OSS build（W=1）: 44 ms → 19 ms。

分離前は W=4 build の agent 時間の約 18% が lock 待ちだった。残る共有状態は
chunk registry と image の寿命だけになる。

## 9. Cache image 生成の高速化（2026-12-19/20）

VFS の file 単位 create/write を避け、既存 checkpoint 形式と engine のまま
image を作る経路を追加した。

- `mount -o build=<tar>`: tar stream を C が解析し、Rust の namespace /
  file / data API へ直接流す。ディレクトリ入力は `tar -cf` で渡せる。
- `mount -o build_dir=<dir>`: 既存ディレクトリを `iterate_dir` で走査し、
  同じ API へ流す。regular file と directory のみ（symlink/hardlink は tar 経路）。
- 既存 Rust FS workspace は、従来の checkpoint が namespace と extent を
  直接直列化する。

10k files（42.4 MB）の image 生成、同一 runner、ms:

| 経路 | warm 生成 | warm save | warm 合計 | cold 生成 | cold save | cold 合計 |
|---|---|---|---|---|---|---|
| VFS copy | 229 | 860 | 1089 | 1870 | 279 | 2149 |
| tar ingest | 59 + 40 | 71 | 170 | 1943 + 35 | 467 | 2445 |
| dir ingest | 55 | 52 | 107 | 1882 | 229 | 2111 |
| EROFS (mkfs) | 150 | - | 150 | 1927 | - | 1927 |

warm では directory 直読が EROFS より速い（107 ms vs 150 ms）。cold では
全方式が source 42 MB の読み出しと image 書き込みで約 2 s になり、差は
I/O に埋もれる。以前の「tmpdskfs 5.8 s / EROFS 0.22 s」は cold と warm を
混ぜた比較だった。ingest 自体は tar 経路で 35–40 ms。

100k files（427 MB source、warm、tar 経路）では tar 503 ms、ingest 314 ms、
save 6532 ms（backing への書き戻しを含む）、EROFS 7159 ms。100k では
image 生成そのものより payload の書き戻しが支配的になる。

なお、`tmpdskfs_handle()` を一括置換が自分自身への再帰に書き換えてしまい、
clone 上の read が D state で止まる問題があった。helper を修正し、
vfs-probe は 64 同時 mount で tar-ingest image の内容一致まで通している。

### build 主体 workload のメモリ

ripgrep を clone → 検索 → 編集 → cargo build → 破棄（W=4）の sampled peak
内訳（MiB）: tmpdskfs anon 512 / file 2819 / kernel 71 / slab 64、OverlayFS
anon 1343 / file 869 / kernel 56 / slab 39。共有 image はこの repo で
57 KiB しかなく、差は page cache（private backing の dirty pages）にある。
1M files の共有 image 164 MiB は vmalloc で cgroup 外なので、評価では
cgroup peak に加えて別掲する。

## 10. GitHub cache save/restore（2026-12-20）

10k files、約 125 MB のランダムデータ tree を tar / EROFS / tmpdskfs
checkpoint+backing にし、`actions/cache`（Azure Blob  backed の GitHub cache
service）と `fast-cache-action` で save job → 別 runner の restore job へ
転送した。数値は 1 run、step の秒は 1 s 解像度。

| 方式 | image 生成 ms | 転送量 | upload step | download step | restore+利用 ms |
|---|---|---|---|---|---|
| tar + actions/cache | 297（tar 168 + zstd 129） | 121.2 MB | 4 s | 2 s | 620（extract 372 + scan 248） |
| EROFS + OverlayFS | 290 | 121.1 MB | 4 s | 3 s | 686（mount 69 + overlay 11 + scan 606） |
| tmpdskfs + actions/cache | 491（VFS 458 + save 33） | 121.1 MB | 3 s | 3 s | 352（insmod 13 + mount 13 + first 3 + scan 285 + umount 38） |
| tmpdskfs + fast-cache-action | 同上 | 121.1 MB | 3 s | 7 s | 同上 |

転送は 64–69 MB/s。3 方式とも payload は約 121 MB（tree のデータが同じだけ
必要）なので、転送量そのものでは差がつかない。差は生成と restore+利用にある。

再利用回数 N の総費用（秒、1 回の生成 + upload + N ×（download + restore+利用））:

| 方式 | N=1 | N=10 | N=100 |
|---|---|---|---|
| tar + actions/cache | 6.9 | 26.5 | 262 |
| EROFS + OverlayFS | 8.0 | 41.0 | 373 |
| tmpdskfs + actions/cache | 6.8 | 36.8 | 337 |
| tmpdskfs + fast-cache-action | 10.8 | 73.8 | 735 |

N が大きいと転送が支配し、方式差は数秒の step 解像度に埋もれる。tmpdskfs の
優位は restore の計算（mount 13 ms、first access 3 ms）と image 生成にあり、
転送を含めた総費用では N=1 で僅差、N>=10 では tar と同程度である。
fast-cache の restore step 7 s は action 起動を含む step 時間で、転送自体は
actions/cache と同じ 121 MB を 64 MB/s 前後で受信している。

CI 全体は workflow 1m7s（save job 46 s、restore job 37 s、module build 8 s、
install 11–13 s を含む）。
