#!/usr/bin/env python3
"""Split a payload into independently compressed zstd frames.

Usage: make_framed_payload.py <payload> <blob-out> <index-out> <chunk-bytes>

The blob is the concatenation of one zstd frame per chunk. The index records,
per chunk, the uncompressed length and hash plus the compressed offset and
length inside the blob, so a reader can fetch exactly one frame with an HTTP
Range request and decompress it on its own.
"""
import hashlib
import os
import subprocess
import sys


def main():
    src, blob, index, chunk = (
        sys.argv[1],
        sys.argv[2],
        sys.argv[3],
        int(sys.argv[4]),
    )
    size = os.path.getsize(src)
    rows = []
    off = 0
    with open(src, "rb") as f, open(blob, "wb") as b:
        while True:
            data = f.read(chunk)
            if not data:
                break
            comp = subprocess.run(
                ["zstd", "-q", "-3", "-c"],
                input=data,
                stdout=subprocess.PIPE,
                check=True,
            ).stdout
            b.write(comp)
            rows.append(
                (len(data), off, len(comp), hashlib.sha256(data).hexdigest())
            )
            off += len(comp)
    with open(index, "w") as idx:
        idx.write(f"size {size}\nchunk {chunk}\ncount {len(rows)}\n")
        for u, co, cl, h in rows:
            idx.write(f"{u} {co} {cl} {h}\n")
    print(
        f"payload={size} blob={off} chunks={len(rows)} chunk_bytes={chunk} "
        f"amplification={off / size if size else 0:.3f}"
    )


if __name__ == "__main__":
    main()
