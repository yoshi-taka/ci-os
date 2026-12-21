#!/usr/bin/env python3
"""Summarize a detailed `strace -f -y -T` dependency-install trace.

Usage: install_trace_summary.py detail <trace.log> <out.csv> <workspace> <cache>
Output columns: category,calls,ms,read_bytes,write_bytes.
The trace is classified into network, cache access, workspace file operations,
fsync, hardlink/symlink, mmap, scheduler/wait and other syscall buckets.
Unfinished/resumed lines are ignored; aggregate syscall counts/waits are also
available from a normal `strace -f -c` summary if needed.
"""
import re
import sys
from collections import defaultdict

LINE_RE = re.compile(
    r"^(?:\[pid\s+)?(\d+)(?:\]\s+)?\s+([A-Za-z0-9_]+)\((.*)\)\s+=\s+(.*?)\s+<([0-9.]+)>\s*$"
)
QUOTED_RE = re.compile(r'"((?:\\.|[^"\\])*)"')
FD_RE = re.compile(r"<([^>]+)>")

NETWORK = {
    "socket", "connect", "accept", "accept4", "bind", "listen", "shutdown",
    "sendto", "recvfrom", "sendmsg", "recvmsg", "getsockopt", "setsockopt",
}
FSYNC = {"fsync", "fdatasync", "sync_file_range"}
LINK = {"link", "linkat", "symlink", "symlinkat"}
MMAP = {"mmap", "munmap", "madvise", "mprotect"}
READS = {"read", "pread64", "readv"}
WRITES = {"write", "pwrite64", "writev"}
COPY = {"copy_file_range", "sendfile", "splice"}
WAIT = {"epoll_wait", "epoll_pwait", "poll", "ppoll", "select", "futex",
        "nanosleep", "clock_nanosleep", "wait4", "clone", "clone3"}
FILE = {
    "openat", "open", "creat", "mkdir", "mkdirat", "rename", "renameat",
    "renameat2", "unlink", "unlinkat", "newfstatat", "statx", "access",
    "faccessat", "getdents64", "readlink", "readlinkat", "close", "lstat",
}


def classify(name, args, ws, cache):
    if name in NETWORK:
        return "network"
    if name in FSYNC:
        return "fsync"
    if name in LINK:
        return "link_symlink"
    if name in MMAP:
        return "mmap"
    if name in WAIT:
        return "wait_sched"
    paths = []
    for m in QUOTED_RE.finditer(args):
        paths.append(m.group(1))
    for m in FD_RE.finditer(args):
        p = m.group(1)
        # -y prints fd path after syscall return / inside arguments.
        paths.append(p)
    in_ws = in_cache = False
    for p in paths:
        if not p:
            continue
        if p.startswith(cache + "/") or p == cache:
            in_cache = True
        elif p.startswith(ws + "/") or p == ws or (not p.startswith("/") and not p.startswith("<")):
            in_ws = True
    if name in READS or name in WRITES or name in COPY:
        if in_cache:
            return "read_write_cache"
        if in_ws:
            return "read_write_workspace"
        return "read_write_other"
    if name in FILE or name.startswith("open") or name.startswith("stat"):
        if in_cache:
            return "file_cache"
        if in_ws:
            return "file_workspace"
        return "file_other"
    return "other"


def main():
    if len(sys.argv) < 6 or sys.argv[1] != "detail":
        sys.exit(__doc__)
    trace_path, out_path, ws, cache = sys.argv[2:6]
    ws = ws.rstrip("/")
    cache = cache.rstrip("/")
    stats = defaultdict(lambda: {"calls": 0, "ms": 0.0, "read_bytes": 0, "write_bytes": 0})
    by_sys = defaultdict(lambda: {"calls": 0, "ms": 0.0, "read_bytes": 0, "write_bytes": 0})
    with open(trace_path, errors="replace") as f:
        for line in f:
            m = LINE_RE.match(line.rstrip("\n"))
            if not m:
                continue
            _pid, name, args, ret, dur = m.groups()
            cat = classify(name, args, ws, cache)
            s = stats[cat]
            s["calls"] += 1
            s["ms"] += float(dur) * 1000.0
            sy = by_sys[name]
            sy["calls"] += 1
            sy["ms"] += float(dur) * 1000.0
            # First integer token of return value is bytes for read/write.
            rm = re.match(r"(-?\d+)", ret)
            if rm:
                val = int(rm.group(1))
                if val > 0 and name in READS:
                    s["read_bytes"] += val
                    sy["read_bytes"] += val
                elif val > 0 and (name in WRITES or name in COPY):
                    s["write_bytes"] += val
                    sy["write_bytes"] += val
    total_calls = sum(x["calls"] for x in stats.values())
    total_ms = sum(x["ms"] for x in stats.values())
    stats["TOTAL"] = {"calls": total_calls, "ms": total_ms,
                      "read_bytes": sum(x["read_bytes"] for x in stats.values()),
                      "write_bytes": sum(x["write_bytes"] for x in stats.values())}
    with open(out_path, "w") as f:
        f.write("category,calls,ms,read_bytes,write_bytes\n")
        for cat in sorted(stats):
            x = stats[cat]
            f.write(f"{cat},{x['calls']},{x['ms']:.3f},{x['read_bytes']},{x['write_bytes']}\n")
    sys_path = out_path.replace(".csv", "-syscalls.csv")
    with open(sys_path, "w") as f:
        f.write("syscall,calls,ms,read_bytes,write_bytes\n")
        for name in sorted(by_sys):
            x = by_sys[name]
            f.write(f"{name},{x['calls']},{x['ms']:.3f},{x['read_bytes']},{x['write_bytes']}\n")


if __name__ == "__main__":
    main()
