#!/usr/bin/env python3
"""Single-operation FS path counters (evaluation only).

Runs one syscall per measurement on a mounted tmpdskfs tree and reads the
module's gated counters: engine lock acquisitions, extent lookups, backing
VFS calls, copy events/bytes, chunk allocations/frees, and syscall time.
Usage: path_probe.py <mount-root> <rep>
"""
import os
import shutil
import sys
import time

PARAMS = "/sys/module/tmpdskfs/parameters"
DATA = ["locks", "extents", "backing_calls", "copy_events", "copy_bytes",
        "bounce_bytes", "temp_alloc_bytes"]


def write_param(name, value):
    with open(os.path.join(PARAMS, name), "w") as f:
        f.write(str(value) + "\n")


def read_params():
    vals = {k: 0 for k in DATA + ["allocs", "frees"]}
    try:
        with open(os.path.join(PARAMS, "tmpdskfs_data_stats")) as f:
            for tok in f.read().split():
                if "=" in tok:
                    k, v = tok.split("=", 1)
                    if k in vals:
                        vals[k] = int(v)
        with open(os.path.join(PARAMS, "tmpdskfs_alloc_stats")) as f:
            for tok in f.read().split():
                if "=" in tok:
                    k, v = tok.split("=", 1)
                    if k == "allocs":
                        vals["allocs"] = int(v)
                    elif k == "frees":
                        vals["frees"] = int(v)
    except OSError:
        pass
    return vals


def reset():
    write_param("tmpdskfs_data_stats_reset", 1)


def row(op, rep, vals, elapsed):
    cols = [str(vals[k]) for k in DATA] + [str(vals["allocs"]),
                                           str(vals["frees"]),
                                           str(elapsed)]
    return ",".join([op, "tmpdskfs", str(rep)] + cols)


def measure(op, rep, fn):
    reset()
    t0 = time.perf_counter_ns()
    try:
        fn()
    finally:
        t1 = time.perf_counter_ns()
    vals = read_params()
    print(row(op, rep, vals, t1 - t0), flush=True)


def main():
    root, rep = sys.argv[1], sys.argv[2]
    write_param("tmpdskfs_stats_enable", 1)
    base = os.path.join(root, "pathcost")
    if os.path.exists(base):
        shutil.rmtree(base)
    os.makedirs(base)

    # create: open(O_CREAT|O_EXCL) + close (VFS lookup + create).
    created = os.path.join(base, "created")
    def do_create():
        fd = os.open(created, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o644)
        os.close(fd)
    measure("create", rep, do_create)

    # lookup: cold dentry/inode lookup of an existing file.
    lookup = os.path.join(base, "lookup")
    with open(lookup, "wb") as f:
        f.write(b"L" * 4096)
        f.flush()
        os.fsync(f.fileno())
    os.sync()
    with open("/proc/sys/vm/drop_caches", "w") as f:
        f.write("2\n")
    os.stat(base)  # warm the parent directory dentry; not counted
    def do_lookup():
        os.lstat(lookup)
    measure("lookup", rep, do_lookup)

    # read: pread 4 KiB from a warm 4 KiB file.
    rfile = os.path.join(base, "read")
    payload = bytes((i * 37 + 9) & 255 for i in range(4096))
    with open(rfile, "wb") as f:
        f.write(payload)
        f.flush()
        os.fsync(f.fileno())
    rfd = os.open(rfile, os.O_RDONLY)
    def do_read():
        os.pread(rfd, 4096, 0)
    measure("read", rep, do_read)
    os.close(rfd)

    # write_overwrite: 4 KiB pwrite into the existing extent.
    wfile = os.path.join(base, "write")
    with open(wfile, "wb") as f:
        f.write(payload)
        f.flush()
        os.fsync(f.fileno())
    wfd = os.open(wfile, os.O_RDWR)
    def do_write_overwrite():
        os.pwrite(wfd, payload, 0)
    measure("write", rep, do_write_overwrite)
    os.close(wfd)

    # write_new: 4 KiB pwrite that allocates a new extent (empty file).
    nfile = os.path.join(base, "write_new")
    nfd = os.open(nfile, os.O_CREAT | os.O_RDWR, 0o644)
    def do_write_new():
        os.pwrite(nfd, payload, 0)
    measure("write_new", rep, do_write_new)
    os.close(nfd)

    # rename: one cached positive source -> cached negative target.
    src = os.path.join(base, "ren_src")
    dst = os.path.join(base, "ren_dst")
    with open(src, "wb") as f:
        f.write(b"R" * 64)
    os.lstat(src)
    try:
        os.lstat(dst)
    except FileNotFoundError:
        pass
    def do_rename():
        os.rename(src, dst)
    measure("rename", rep, do_rename)

    # unlink: cached positive entry.
    os.lstat(dst)
    def do_unlink():
        os.unlink(dst)
    measure("unlink", rep, do_unlink)


if __name__ == "__main__":
    main()
