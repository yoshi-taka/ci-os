# Open Questions

未解決の問題を、優先度・現時点の証拠・次の実験とともに管理する。
優先度: **P0** = 研究の成否を左右する / **P1** = 設計の分岐 / **P2** = 後でよい。

---

## P0: まず測らないと決められない

### Q1. CI時間のうち、実際にFSがどれだけを占めるか
- なぜ: FS改善の上限を決める。ここが小さければ、FS以外（ネットワーク、CPU、テスト）を狙うべき。
- 現状: Job全体の時間は公開されている `[V]` が、フェーズ内訳は `[G]`。
- 次の実験: 代表的なJob（git checkout→npm ci→build→test→cache）を `strace -c` と
  `/usr/bin/time` で分解し、FS時間（syscall＋I/O待ち）の割合を出す。

### Q2. 最大のレバーはどこか（ライフサイクル / メタデータ / データ / キャッシュ復元）
- なぜ: 全部を作らず、効果の大きい順に実装する。
- 現状: `[H]` メタデータとキャッシュ復元が大きい。worktree実験はライフサイクルの重要性を示すが、
  GH-hostedではteardownがVM破棄で消える。
- 次の実験: Q1の分解結果と `workloads.sh` の各フェーズ時間を比較。

### Q3. FUSEのメタデータ操作上限はどこか
- なぜ: FUSEで設計を検証できるかを決める。
- 現状: FAST'17は最大83%劣化を報告 `[F]`。passthroughはデータのみ。
- 次の実験: FUSE hello FS（1ファイル／10 Kファイル）で open/stat/create/readdir を測り、
  ext4と比較。2倍以内ならC2を本命に昇格。

### Q4. runner上で自作カーネルモジュールをロードできるか
- なぜ: C3/C4の配布可能性を決める。
- 現状: headersが無いことが多く、Secure Boot状態は不明 `[F]`。
- 次の実験: `feasibility.yml` の probe（hello.ko のビルドと `insmod`）。

### Q5. 実CIワークスペースの重複率はどれだけか
- なぜ: CAS・dedup・共有の投資対効果を決める。
- 現状: node_modulesやworktreeの事例は重複が大きいことを示唆 `[V]`。
- 次の実験: `analyze.py` を npm/pnpm/cargo/git/キャッシュ展開に適用し、内容ユニーク率を測る。

---

## P1: 設計の分岐

### Q6. メタデータ索引は何が最適か（ハッシュ表 / LSM / Bε-tree）
- なぜ: 性能の中心。lookup 1–2ミスと書込追記のバランス。
- 現状: `[H]` ハッシュ＋追記ログが最短。TABLEFSはLSMの可能性、BetrFSはBε-treeを示した `[F]`。
- 次の実験: マイクロベンチで hash表 / LSM / B-tree をシミュレートし、100 K–1 Mエントリで比較。

### Q7. snapshotは細粒度か粗粒度か
- なぜ: per-entryの永続性はコストが高い。CIはcheckpointで足りるかもしれない。
- 現状: `[H]` coarse（ログ位置＋索引checkpoint）で十分。
- 次の実験: 1 Mファイルの索引checkpoint時間と、rollback時の再構築時間を測る。

### Q8. page cache共有とWorkspace隔離をどう両立するか
- なぜ: 別マウントにするとinodeが別になり共有されない `[M]`。1 superblock＋bind mountが必要。
- 現状: `[M]` overlayのコンテナ3つでメモリ3倍。
- 次の実験: 1 superblock内のサブツリーをbind mountし、同一lower inodeのページが共有されることを確認。

### Q9. hardlink / copy-up / pnpm をどう扱うか
- なぜ: pnpmはhardlink前提。overlay上ではcopy-upが起きる `[V]`。
- 現状: `[V]` hardlinkは同一FS内ならデータを書かない。
- 次の実験: pnpm install を（a）ext4、（b）overlay、（c）本設計のCAS上で実行し、書込量を比較。

### Q10. `st_ino` の安定性と内容アドレスをどう両立するか
- なぜ: git index は dev/ino/mtime/size を記録する。不安定だと全ファイル再ハッシュ。
- 現状: `[H]` upperはworkspace-local ID、lowerは(dev, ino)を固定。hardlinkは同一ID。
- 次の実験: git status を共有inode構成で実行し、再ハッシュが起きないか確認。

### Q11. dedupの粒度とハッシュ
- なぜ: CPUコストと重複率のトレードオフ。
- 現状: `[H]` 小ファイルはwhole-file、大ファイルは固定64 KiBチャンク。xxh3-128 vs BLAKE3。
- 次の実験: 実データで重複率とハッシュ時間を測定。

### Q12. 圧縮をどこで行うか
- なぜ: page cacheは非圧縮。独自キャッシュはVFS統合を失う。
- 現状: `[H]` CIデータはよく圧縮できる。ディスクが遅いので圧縮は有効。
- 次の実験: LZ4/zstd の CPU vs I/O 節約を、runnerのディスク速度でモデル化・測定。

### Q13. インライン閾値
- なぜ: 小ファイルのI/Oを消すが、メタデータが肥大する。
- 次の実験: 16/64/128/256 B でレコードサイズとI/O数をモデル化し、サイズ分布に当てる。

### Q14. モジュールかFUSEか、あるいはnested VMか
- なぜ: 実装経路と評価の妥当性。
- 現状: `[F]` モジュールは不安定、FUSEはメタデータが遅い、nested VMはx64のみ現実的。
- 次の実験: Q3/Q4の結果で決定。性能評価はnested VM内の相対比較、意味論はFUSEで。

### Q15. 新しいFSは本当に最良のレバーか（C5で足りないか）
- なぜ: overlay+EROFS+reflink+workspace manager で大半が得られる可能性。
- 現状: `[H]` C5は実装が容易で、ライフサイクルと共有を改善できる。メタデータはext4のまま。
- 次の実験: C5を先に実装し、ext4ベースラインとの差を測る。差が小さければFSの焦点を変える。

### Q16. GCと空間増幅をどう抑えるか
- なぜ: 追記ログは必ずゴミを出す。CIは短命だがビルドは大量に書く。
- 現状: `[H]` Workspace破棄で大半が回収できる。永続CASは別のGCが必要。
- 次の実験: 1 Jobの書込量とユニーク量から増幅率を推定し、セグメントクリーニングを設計。

### Q17. Agentセッションにクラッシュ整合性は必要か
- なぜ: 長寿命のAgentはcheckpointから再開したい。
- 現状: `[H]` CIは不要、Agentはcheckpointで十分（journalではない）。
- 次の実験: Agentの典型的な中断・再開ポイントを洗い出す。

---

## P2: 後で

### Q18. arm64で何が変わるか
- PMUなし、KVMなし、ページサイズ・キャッシュラインが異なる可能性。機能テストと時間計測のみ。

### Q19. マルチテナント / 権限
- 単一所有者を既定にする。複数ユーザーが必要な環境（共有runner）ではプロファイルを分ける。

### Q20. ネットワークCAS（リモートキャッシュ）
- 初期はローカルCAS。リモートはlazy fetch＋prefetchとして後で設計。

### Q21. 暗号化・完全性
- チームのCIではartifactの機密性が問題になりうる。内容ハッシュは完全性の基礎になる。暗号化は後。
