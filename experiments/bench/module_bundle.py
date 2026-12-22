#!/usr/bin/env python3
"""Pack a kernel module with its sha256 and attestation into one *.bundle file.

The bundle is gzip-compressed JSON:
  format             "tmpdskfs-module-bundle/1"
  name               original *.ko basename (attestation subject name)
  sha256             lowercase hex digest of the module bytes
  module_b64         base64 of the module bytes
  attestation_jsonl  offline-verifiable GitHub attestation bundle text

The action verifies the module hash, modinfo compatibility (vermagic, name,
tmpdskfs_fs_rev) and the Sigstore attestation against the bundled module bytes;
packing does not replace any verification step.
"""
import argparse
import base64
import gzip
import hashlib
import json
import os
import sys

FORMAT = "tmpdskfs-module-bundle/1"


def pack(ko, sha_path, attestation_path, out_path):
    module = open(ko, "rb").read()
    digest = hashlib.sha256(module).hexdigest()
    if sha_path:
        fields = open(sha_path, encoding="utf-8").read().strip().split()
        if not fields or fields[0].lower() != digest:
            sys.exit(f"sha256 mismatch for {ko}")
        if len(fields) > 1 and os.path.basename(fields[-1]) != os.path.basename(ko):
            sys.exit(f"sha256 filename mismatch for {ko}")
    attestation = open(attestation_path, encoding="utf-8").read()
    if not attestation.strip():
        sys.exit(f"empty attestation bundle for {ko}")
    payload = {
        "format": FORMAT,
        "name": os.path.basename(ko),
        "sha256": digest,
        "module_b64": base64.b64encode(module).decode("ascii"),
        "attestation_jsonl": attestation,
    }
    raw = json.dumps(payload, sort_keys=True, separators=(",", ":")).encode("utf-8")
    packed = gzip.compress(raw, compresslevel=9, mtime=0)
    os.makedirs(os.path.dirname(os.path.abspath(out_path)), exist_ok=True)
    with open(out_path, "wb") as f:
        f.write(packed)
    print(f"wrote {out_path} ({len(packed)} bytes, module {len(module)} bytes, sha256 {digest})")


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("ko")
    ap.add_argument("sha256")
    ap.add_argument("attestation_jsonl")
    ap.add_argument("out_bundle")
    args = ap.parse_args()
    pack(args.ko, args.sha256, args.attestation_jsonl, args.out_bundle)


if __name__ == "__main__":
    main()
