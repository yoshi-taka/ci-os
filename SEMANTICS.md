# 最小限のファイルシステム意味論

対象ツールを変更せずに動かすために、FSが実装すべき意味論を分類する。
**Scope:** 本FSは *Workspace*（ソース、依存、ビルド成果物、テスト一時ファイル）を載せる。
ルートFS、`/proc`、`/sys`、`/dev`、コンテナランタイムのgraph driverは対象外（既存機構をそのまま使う）。

分類:
- **A 必須** — 無いと代表ツールが正しく動かない。
- **B 条件付き** — 特定のツール・設定でのみ必要。未対応なら明確なエラーでfallbackさせる。
- **C 単純化代替** — より弱い/単純な意味論で置換できる。
- **D 不要** — 対象ワークロードでは削除できる。

`[H]` 仮説、`[F]` 文献・仕様から既知、`[M]` 実測（未実施）。

---

## 1. 名前空間操作

| 操作 | 分類 | 理由・使うツール | 削除時の影響 |
|---|---|---|---|
| lookup (path walk) | A | すべて | 動作不能 |
| `open(O_CREAT/O_EXCL)` | A | git lock file、npm、cargo、エディタ | 動作不能 |
| `mkdir` / `rmdir` | A | すべて | 動作不能 |
| `readdir` + `d_type` | A | git checkout、npm walk、agent探索 | `d_type` 無しは全エントリstatで2倍のsyscall |
| `rename`（上書き） | A | atomic write（tmp→final）、git、npm、cargo | 動作不能 |
| `renameat2(RENAME_NOREPLACE/EXCHANGE)` | B | `mv -n`、一部のパッケージマネージャー | `EINVAL` でfallbackするツールが多い |
| `link`（hardlink） | B/A | pnpm store、`git clone --local`、`cp -l` | pnpmはcopyにfallback（遅く、容量増）。意味論を偽装してはいけない |
| `symlink` / `readlink` | A | `node_modules/.bin`、venv、git | 動作不能 |
| `unlink`（open中も可） | A | 一時ファイル、git、コンパイラ | 動作不能 |
| `mknod` (fifo/socket) | B | テストランナー、一部のデーモン | 該当テストのみ失敗 |
| `mknod` (device) | D | Workspaceには不要 | コンテナを載せるなら別FS |
| `statfs` | A | cargo/npmの空き容量チェック | 誤った値は失敗・誤警告を招く |
| stable `st_dev`/`st_ino` | A | git index、hardlink判定、`find` | 不安定だとgitが全ファイル再ハッシュ |

---

## 2. ファイルI/O

| 操作 | 分類 | 理由 | 備考 |
|---|---|---|---|
| `open/close` | A | すべて | openのホットパスが最重要 |
| `read`/`pread` | A | すべて | |
| `write`/`pwrite`/append | A | すべて | |
| `truncate`/`ftruncate` | A | npm、コンパイラ、エディタ | |
| `mmap` (PRIVATE, SHARED read) | A | git packfile、rustc、リンカ、ripgrep | |
| `mmap` (SHARED write) | B | mold/lldの出力、一部DB | 非対応ならリンカがfallbackするか要検証 |
| `msync` | B | mmap利用者 | 成功を返せばよい場合が多い |
| `fsync`/`fdatasync`/`syncfs` | A | git index、npm、cargo | **必ず成功**を返す。実処理は永続化要求時のみ |
| `O_DIRECT` | B | DB、一部の計測ツール | 未対応: `EINVAL` でfallback |
| `O_TMPFILE` | B | glibc、一部ツール | `EOPNOTSUPP` でfallback |
| `copy_file_range`/`sendfile`/`splice` | B | `cp`、node、tar | VFSのgeneric fallbackで正しくなる |
| `fallocate` (mode 0) | B | SQLite、一部ツール | 未対応でもfallbackあり |
| `fallocate` (PUNCH_HOLE) | B | tar、一部 |
| `FICLONE` ioctl | B | `cp --reflink`、キャッシュ | あれば複製がO(1) |
| `SEEK_HOLE/DATA` | B | tar、`cp --sparse` | |
| `lseek` | A | すべて | |
| `fadvise` | C | ヒント | no-opでよい |

---

## 3. メタデータ

| 操作 | 分類 | 理由 | 単純化 |
|---|---|---|---|
| `stat/lstat/fstat/statx` | A | すべて | btimeは省略可。maskを正しく |
| `chmod/fchmod` | A | git exec bit、`chmod +x`、ssh鍵 | モードビットは保存・実行ビットは強制 |
| `chown/fchown` | B | rootでのtar展開、sudo | 単一所有者モデル。`EPERM`/成功の扱いを規定 |
| `utimensat/futimens` | A | tar、`cp -p`、git、ビルド | 失敗するとtarが非ゼロ終了 |
| `access/faccessat` | A | シェル、ツール | |
| xattr (`user.*`) | B | tar --xattrs、一部ツール | `ENOTSUP` で警告・継続が普通 |
| xattr (`security.*`, `trusted.*`) | D | SELinux/overlayをWorkspaceに載せない | 対象外と明記 |
| ACL | D | CIでは未使用 | |
| `umask` | A | VFSが処理 | FSは最終modeを保存 |

---

## 4. 同期・ロック・通知

| 操作 | 分類 | 理由 | 備考 |
|---|---|---|---|
| `flock` | B/A | cargoのビルド/パッケージロック | 未対応だとcargoが待機/失敗しうる |
| POSIX `fcntl` lock / OFD lock | B | SQLite、一部DB | |
| inotify/fanotify | B | watchモード（tsc/vite）、agent | 無ければpollingにfallbackするツールが多い |
| `sync_file_range` | C | ヒント | no-op |
| leases | D | 不要 |

---

## 5. 実行

| 操作 | 分類 | 理由 |
|---|---|---|
| `execve`（ELF、shebang） | A | コンパイラ、テスト、スクリプト。FSはread+execビットを提供 |
| 動的リンカの読み込み | A | 多数の`.so`をopen/mmap |
| `fexecve` | B | 一部ツール |

---

## 6. 精査対象の意味論

### 永続性 (Persistence)
- **C/D（既定）**: WorkspaceはJobと共に消える。`fsync`は成功を返すが、永続化は
  「明示的な永続化マウント」または「キャッシュ/アーティファクトへのexport」時のみ。
- 理由: CIの出力はartifacts/cacheとして明示的に退避される。Workspace自体の永続性に依存するツールは少ない。
- 互換性影響: 電源断でWorkspaceが失われる。これはCIでは許容。Agentの長期セッションでは`persistent`プロファイルを使う。

### Crash consistency / Journaling
- **D（既定）**: クラッシュ後はWorkspaceを破棄して再生成する。journalを持たない。
- プロセスだけが落ちる場合はカーネルが整合性を保つ（ページキャッシュは有効）。
- 互換性影響: マシン障害からの復旧はFSではなくCIオーケストレータが行う。
- 例外: `persistent` プロファイルではチェックポイント＋CASで整合性を提供（journalではなくCOW/append）。

### タイムスタンプ
- `atime`: **D**（relatime/ noatimeが既定）。
- `mtime`/`ctime`: **C**。実時刻ではなく**単調増加バージョン**（64bit）でよい。
  ビルドシステムの本質的要求は「内容が変わったら増える」こと。
- `utimensat`: **A**（値は保存する）。tar展開や`cp -p`が失敗しないため。
- `btime`: **D**（statx maskで非提供）。

### 権限・所有者
- **C**: 単一所有者モデル。`st_uid/st_gid` はマウント設定値を返す。modeビットは保存し、
  少なくとも実行ビットと書き込みビットは強制する。
- `chown`: 制限付きで受ける（成功を返して保存、または`EPERM`）。CIは非rootが普通。
- setuid/setgid: **D**（Workspaceは`nosuid`相当）。
- ACL、SELinuxラベル: **D**。

### 領域管理
- **C**: 遅延回収（世代破棄＋バックグラウンドGC）。`statfs` は概算を返す。
- `fallocate` はヒントとして扱う。領域予約を保証しない。

### 同期
- `fsync` は成功。`O_SYNC`/`O_DSYNC` は受理し、必要ならwrite-through。
- `syncfs` は成功。
- `flock`/`fcntl` は本物の意味論を提供（プロセス間で効く）。

### ロックと並行性
- 同一ファイルへの並列書き込みはPOSIXどおり（最後のwriteが勝つ、read-modify-writeはツールがロック）。
- renameは原子的（同一ディレクトリ内は必須、cross-dirは可能なら）。
- `unlink` 後のopen fdはデータを保持。

### POSIX互換性
- 完全互換は目標にしないが、**「代表ツールがエラーなく動く」**を目標にする。
- 未対応操作は「黙って間違う」のではなく、正しい`errno`で失敗する。

---

## 7. 意味論プロファイル

| プロファイル | 用途 | 永続性 | fsync | timestamps | 所有者 | xattr |
|---|---|---|---|---|---|---|
| `ci`（既定） | CI JobのWorkspace | なし | no-op成功 | 論理バージョン | 単一 | `user.*`のみ |
| `agent` | Agentセッション | 明示checkpoint | checkpoint時 | 論理＋実時刻任意 | 単一 | `user.*` |
| `persistent` | 長期ストレージ | あり | 実処理 | 実時刻 | 拡張 | `user.*` |
| `cache` | 共有CAS（read-only） | あり | 不要 | 固定 | 固定 | 最小 |

`strict` プロファイル（全POSIX）は**非目標**。必要なテストのために部分集合のみ。

---

## 8. 互換性影響のまとめ

| 削る機能 | 影響 | 緩和策 |
|---|---|---|
| journal / crash consistency | マシン障害でWorkspace消失 | 再生成。persistentプロファイルでCOW |
| atime | ほぼ無影響 | noatime既定 |
| 実時刻mtime | tar展開後にmtimeが古くなるツール | 値は保存。既定は単調バージョン |
| chown/ACL/SELinux | rootコンテナ・特殊環境で警告 | 明確な`EPERM`/`ENOTSUP`。rootfsには使わない |
| device nodes | Workspace内の`mknod`のみ失敗 | 通常不要 |
| NFS export、quotas | CIでは未使用 | 非目標と明記 |
| O_DIRECT | DB系のみ | `EINVAL` fallback |
| shared writable mmap | 一部リンカ | 可能なら実装。要検証 |
| flock/fcntl | cargo等が影響 | 本物を実装 |
| d_type欠落 | git/npmが2倍stat | 必ず提供 |

---

## 9. 未確定・検証すべき点

- [ ] pnpm/Bunがhardlink失敗時に本当にcopyへfallbackするか（バージョン別）。
- [ ] cargoのlockが`flock`か`fcntl`か、失敗時の挙動。
- [ ] mold/lldがshared writable mmapなしで動くか。
- [ ] `git status` が論理mtime・共有inodeで正しく（かつ速く）動くか。
- [ ] tarがutimensat失敗時に非ゼロ終了するか。
- [ ] nodeの`fs.copyFile`が`copy_file_range`のエラーを正しくfallbackするか。
- [ ] Docker volumeとして使った場合に必要なxattr/device nodeの範囲（対象外の可能性が高い）。
