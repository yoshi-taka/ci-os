#!/usr/bin/env python3
"""Workspace shape analyzer for CI-OS.

Walks a directory and reports:
  - file/dir/symlink counts and total bytes
  - log2 file-size histogram
  - extension breakdown
  - content-unique bytes (blake2b) and inode-unique bytes (hardlinks)
  - physical vs logical duplication ratios

Usage: analyze.py ROOT [--json] [--max-hash-bytes N]
"""
import argparse
import hashlib
import json
import os
import stat
from collections import Counter


def bucket(n: int) -> str:
    if n == 0:
        return "0"
    b = n.bit_length() - 1
    lo = 1 << b
    return f"{lo}-{2 * lo - 1}"


def bucket_key(label: str) -> int:
    return int(label.split("-")[0])


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("root")
    ap.add_argument("--json", action="store_true")
    ap.add_argument("--max-hash-bytes", type=int, default=2 << 30)
    a = ap.parse_args()

    files = dirs = links = other = 0
    total = 0
    hist: Counter = Counter()
    ext_count: Counter = Counter()
    ext_bytes: Counter = Counter()
    content_unique = {}
    inode_unique = {}
    hashed = 0
    unhashed = 0

    for dp, dns, fns in os.walk(a.root):
        dirs += len(dns)
        for fn in fns:
            p = os.path.join(dp, fn)
            try:
                st = os.lstat(p)
            except OSError:
                continue
            if stat.S_ISLNK(st.st_mode):
                links += 1
                continue
            if not stat.S_ISREG(st.st_mode):
                other += 1
                continue
            files += 1
            sz = st.st_size
            total += sz
            hist[bucket(sz)] += 1
            ext = os.path.splitext(fn)[1][:16] or "(none)"
            ext_count[ext] += 1
            ext_bytes[ext] += sz
            inode_unique[(st.st_dev, st.st_ino)] = sz
            if hashed + sz <= a.max_hash_bytes:
                h = hashlib.blake2b(digest_size=16)
                try:
                    with open(p, "rb") as f:
                        while True:
                            c = f.read(1 << 20)
                            if not c:
                                break
                            h.update(c)
                except OSError:
                    continue
                content_unique[h.digest()] = sz
                hashed += sz
            else:
                unhashed += 1

    cu = sum(content_unique.values())
    iu = sum(inode_unique.values())
    out = {
        "root": os.path.abspath(a.root),
        "files": files,
        "dirs": dirs,
        "symlinks": links,
        "other": other,
        "logical_bytes": total,
        "content_unique_bytes": cu,
        "inode_unique_bytes": iu,
        "content_dedup_ratio": (total / cu) if cu else 0.0,
        "inode_dedup_ratio": (total / iu) if iu else 0.0,
        "hashed_bytes": hashed,
        "unhashed_files": unhashed,
        "size_histogram": {k: hist[k] for k in sorted(hist, key=bucket_key)},
        "top_extensions_by_bytes": [
            {"ext": e, "bytes": b, "files": ext_count[e]}
            for e, b in ext_bytes.most_common(15)
        ],
    }
    if a.json:
        json.dump(out, ap.stdout, indent=2)
        print()
        return 0

    print(f"root:                {out['root']}")
    print(f"files:               {files}")
    print(f"dirs:                {dirs}")
    print(f"symlinks:            {links}")
    print(f"other:               {other}")
    print(f"logical bytes:       {total}")
    print(f"content-unique:      {cu}  (ratio {out['content_dedup_ratio']:.2f}x)")
    print(f"inode-unique:        {iu}  (ratio {out['inode_dedup_ratio']:.2f}x)")
    print(f"hashed bytes:        {hashed}  (unhashed files: {unhashed})")
    print("size histogram (bytes: files):")
    for k in sorted(hist, key=bucket_key):
        print(f"  {k:>22}: {hist[k]}")
    print("top extensions by bytes:")
    for e in out["top_extensions_by_bytes"]:
        print(f"  {e['ext']:<16} {e['bytes']:>14}  {e['files']:>8} files")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
