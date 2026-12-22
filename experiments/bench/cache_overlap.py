#!/usr/bin/env python3
"""Compare two cache access lists (from cache_access.py).

Usage: cache_overlap.py <accessed-a.txt> <accessed-b.txt> [out.json]

Each input line is "<bytes>\\t<path>". Reports path overlap and, when the
accessed data is small enough to hash, content overlap by SHA-256.
"""
import hashlib
import json
import sys

HASH_CAP = 2 << 30  # do not hash more than 2 GiB of accessed data


def load(path):
    out = {}
    with open(path) as f:
        for line in f:
            b, p = line.rstrip("\n").split("\t", 1)
            out[p] = int(b)
    return out


def main():
    a = load(sys.argv[1])
    b = load(sys.argv[2])
    out_path = sys.argv[3] if len(sys.argv) > 3 else None

    pa, pb = set(a), set(b)
    path_common = sum(a[p] for p in pa & pb)
    path_union = sum(a[p] for p in pa | pb)

    digests = {}
    hashed = 0
    content_ok = True
    for tag, paths in (("a", pa), ("b", pb)):
        s = set()
        for p in paths:
            try:
                size = __import__("os").path.getsize(p)
                if hashed + size > HASH_CAP:
                    content_ok = False
                    break
                h = hashlib.sha256()
                with open(p, "rb") as f:
                    for chunk in iter(lambda: f.read(1 << 20), b""):
                        h.update(chunk)
                hashed += size
                s.add((h.hexdigest(), size))
            except OSError:
                continue
        if not content_ok:
            break
        digests[tag] = s

    result = {
        "files_a": len(a),
        "files_b": len(b),
        "bytes_a": sum(a.values()),
        "bytes_b": sum(b.values()),
        "path_common_bytes": path_common,
        "path_union_bytes": path_union,
        "path_overlap": path_common / path_union if path_union else 0,
    }
    if content_ok and "a" in digests and "b" in digests:
        ca, cb = digests["a"], digests["b"]
        common = sum(sz for d, sz in ca & cb)
        union = sum(sz for d, sz in ca | cb)
        result.update(
            {
                "content_common_bytes": common,
                "content_union_bytes": union,
                "content_overlap": common / union if union else 0,
                "content_hashed_bytes": hashed,
            }
        )
    else:
        result["content_overlap"] = None
    if out_path:
        with open(out_path, "w") as f:
            json.dump(result, f, indent=1)
    print(json.dumps(result, indent=1))


if __name__ == "__main__":
    main()
