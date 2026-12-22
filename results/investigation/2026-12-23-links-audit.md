# audit-links: 1M hardlinks / pnpm import / punch-hole A/B（2026-12-23）

- workflow: `audit-links` run [`51111051232`](https://github.com/yoshi-taka/tmpdskfs/actions/runs/51111051232)
- commit: `5f17a59`（`audit/release-final`）。製品コードは `main` の `8cb9f9b` と同一で、
  差分は `experiments/bench/audit_links.sh` の `rm -rf` timeout だけ
  （`git diff --stat main audit/release-final -- experiments/rust-freestanding/vfs_probe experiments/rust-fs` は空）。
- 結果: x86_64 / arm64 の両 job 成功。kernel BUG / WARNING なし（job log を確認）。
- raw: 同ディレクトリの `links-x86.metrics.txt` / `links-arm.metrics.txt`
  （job log から計測行だけを抽出。全文は上記 run の log と artifact）。

## 1M entries, mode=many（1 file につき hardlink 1 個、ns/op）

同一 run・同一 runner 内の比較。`link_bench` の値。

| arch | FS | create | link | stat | unlink | rm -rf (ms) |
|---|---|---:|---:|---:|---:|---:|
| x86_64 | tmpdskfs | 8,637 | 4,999 | 2,090 | 2,916 | 6,186 |
| x86_64 | ext4 | 41,528 | 28,437 | 2,032 | 9,229 | 90,573 |
| x86_64 | tmpfs | 9,624 | 4,868 | 2,029 | 3,668 | 6,382 |
| arm64 | tmpdskfs | 4,837 | 2,817 | 1,087 | 1,771 | 5,220 |
| arm64 | ext4 | 27,895 | 16,200 | 1,110 | 11,060 | 61,271 |
| arm64 | tmpfs | 4,752 | 2,641 | 1,068 | 2,041 | 3,305 |

- tmpdskfs は ext4 に対して create 0.17–0.21×、link 0.17–0.18×、
  unlink 0.16–0.32×、rm -rf 0.068–0.085×。tmpfs とは create/link がほぼ同等、
  unlink と rm -rf は tmpfs がやや速い。
- `total_ms`（create + link + stat + unlink の合計）は tmpdskfs 25,929 / 14,149 ms
  （x86 / arm）、ext4 87,761 / 60,156 ms、tmpfs 28,232 / 14,402 ms。
- ext4 の `rc=1` は mode=same（同一 inode へ 1M link）が ext4 の link 上限
  （65,000、`EMLINK`）に達したため。tmpdskfs と tmpfs は mode=same も完走し、
  1M link を保持できる。ext4 の total はこの失敗を含むため total 比較は参考値。
- ext4_nojrnl は create が約 131k で失敗しており（`create failed at 131058`）、
  rm -rf が 2,066 / 1,151 ms と短いのは tree が小さいため。比較に使わない。

## pnpm install after inode eviction（real seconds）

`drop_caches` の後に pnpm store を再読込する 2 反復。owner / 時刻の cold metadata
table が効いていると、全 file の再検証が起きない。

| arch | FS | post-evict r1 | post-evict r2 |
|---|---|---:|---:|
| x86_64 | tmpdskfs | 0.26 | 0.06 |
| x86_64 | ext4 | 0.26 | 0.07 |
| x86_64 | tmpfs | 0.24 | 0.05 |
| arm64 | tmpdskfs | 0.21 | 0.04 |
| arm64 | ext4 | 0.23 | 0.05 |
| arm64 | tmpfs | 0.21 | 0.03 |

全 FS で `files=1937 hardlinks=1910`。tmpdskfs は ext4 と同等で、
drop_caches 後の再検証による突出はない。

## punch hole A/B（last unlink + sync, 2 MiB × 50 files）

| arch | mode | delete+sync ms | backing blocks before | after |
|---|---:|---:|---:|---:|
| x86_64 | 0 | 5 | 343,680 | 343,680 |
| x86_64 | 1 | 17 | 548,480 | 343,688 |
| arm64 | 0 | 289 | 343,680 | 343,688 |
| arm64 | 1 | 9 | 548,488 | 343,688 |

mode=1 では 204,800 blocks（512 B 単位、100 MiB）を回収し、mode=0 では回収しない。
回収自体は unlink 時に行われ、sync の待ちは小さい。既定は off のまま
（`tmpdskfs_punch_hole=0`）。
