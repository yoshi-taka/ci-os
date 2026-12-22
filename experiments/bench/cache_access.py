#!/usr/bin/env python3
"""Turn an strace log into cache access metrics.

Usage: cache_access.py <strace.log> <cache-root> <out.json> [accessed.txt]

The traced workload is expected to have been run with something like:

    strace -f -tt -s 512 -o log \
      -e trace=openat,open,read,pread64,readv,preadv,lseek,close,dup2,dup3,clone,clone3,fork,vfork,execve \
      <workload>

Only paths below <cache-root> are counted. The parser tracks per-process fd
tables (approximating inherited fds), read offsets and byte ranges, and reports
which cache files were touched, how many unique bytes were read, the first
access order, and the unused fractions.
"""
import json
import re
import sys
from collections import defaultdict

LINE = re.compile(
    r"^(?:(\d+)\s+)?(?:\[pid\s+(\d+)\]\s+)?"
    r"(?:<\.\.\.\s+\w+\s+resumed>)?"
    r"(\d{2}:\d{2}:\d{2}\.\d+)\s+(\w+)\((.*)\)\s+=\s+(-?\d+)(?:\s+(.*))?$"
)


FD_ANNOT = re.compile(r"^(\d+)<(.*)>$")


def fd_path(pid, arg, fds):
    """Path for an fd argument, from strace -y if present, else the table."""
    m = FD_ANNOT.match(arg)
    if m:
        return int(m.group(1)), m.group(2)
    try:
        fd = int(arg)
    except ValueError:
        return None, None
    return fd, fds[pid].get(fd)


def parse_args(s):
    out, cur, quoted, esc = [], [], False, False
    for ch in s:
        if esc:
            cur.append(ch)
            esc = False
        elif ch == "\\":
            cur.append(ch)
            esc = True
        elif ch == '"':
            quoted = not quoted
            cur.append(ch)
        elif ch == "," and not quoted:
            out.append("".join(cur).strip())
            cur = []
        else:
            cur.append(ch)
    out.append("".join(cur).strip())
    return out


def unquote(a):
    if len(a) >= 2 and a[0] == '"' and a[-1] == '"':
        raw = a[1:-1]
        try:
            return bytes(raw, "utf-8").decode("unicode_escape")
        except Exception:
            return raw
    return a


def secs(t):
    h, m, rest = t.split(":")
    return int(h) * 3600 + int(m) * 60 + float(rest)


def merge(intervals):
    if not intervals:
        return []
    intervals.sort()
    out = [list(intervals[0])]
    for off, ln in intervals[1:]:
        end = off + ln
        if off <= out[-1][0] + out[-1][1]:
            out[-1][1] = max(out[-1][1], end - out[-1][0])
        else:
            out.append([off, ln])
    return out


def main():
    log, root, out_json = sys.argv[1], sys.argv[2].rstrip("/"), sys.argv[3]
    out_txt = sys.argv[4] if len(sys.argv) > 4 else None
    root = root + "/"

    fds = defaultdict(dict)       # pid -> {fd: path}
    offs = defaultdict(dict)      # (pid, fd) -> offset
    reads = defaultdict(int)      # path -> bytes returned
    ranges = defaultdict(list)   # path -> [(offset, len)]
    first = {}                   # path -> (time, seq)
    seq = 0
    events = 0
    t0 = None

    with open(log, "r", errors="replace") as f:
        for line in f:
            m = LINE.match(line.rstrip("\n"))
            if not m:
                continue
            pid = int(m.group(1) or m.group(2) or 1)
            t = secs(m.group(3))
            if t0 is None:
                t0 = t
            name = m.group(4)
            args = parse_args(m.group(5))
            ret = int(m.group(6))
            events += 1

            if name in ("openat", "open"):
                if ret >= 0 and len(args) >= 2:
                    path = unquote(args[-2] if name == "openat" else args[0])
                    if path.startswith(root):
                        fds[pid][ret] = path
                        offs[(pid, ret)] = 0
            elif name == "close":
                if args:
                    try:
                        fd = int(args[0])
                    except ValueError:
                        continue
                    fds[pid].pop(fd, None)
                    offs.pop((pid, fd), None)
            elif name in ("dup2", "dup3"):
                if ret >= 0 and args:
                    try:
                        old = int(args[0])
                    except ValueError:
                        continue
                    if old in fds[pid]:
                        fds[pid][ret] = fds[pid][old]
                        offs[(pid, ret)] = offs.get((pid, old), 0)
            elif name in ("clone", "clone3", "fork", "vfork"):
                if ret > 0:
                    fds[ret] = dict(fds[pid])
                    for (p, fd), o in list(offs.items()):
                        if p == pid:
                            offs[(ret, fd)] = o
            elif name == "execve":
                # The image keeps fds, the fd table stays valid.
                pass
            elif name in ("read", "readv"):
                if ret <= 0 or not args:
                    continue
                fd, path = fd_path(pid, args[0], fds)
                if fd is None or not path or not path.startswith(root):
                    continue
                off = offs.get((pid, fd), 0)
                ranges[path].append((off, ret))
                offs[(pid, fd)] = off + ret
                reads[path] += ret
                if path not in first:
                    first[path] = (t, seq)
                    seq += 1
            elif name in ("pread64", "preadv"):
                if ret <= 0 or len(args) < 2:
                    continue
                fd, path = fd_path(pid, args[0], fds)
                try:
                    off = int(args[-1])
                except ValueError:
                    continue
                if fd is None or not path or not path.startswith(root):
                    continue
                ranges[path].append((off, ret))
                reads[path] += ret
                if path not in first:
                    first[path] = (t, seq)
                    seq += 1
            elif name == "lseek":
                if ret >= 0 and args:
                    try:
                        fd = int(args[0])
                    except ValueError:
                        continue
                    offs[(pid, fd)] = ret

    merged = {p: merge(v) for p, v in ranges.items()}
    accessed = {p: sum(l for _, l in v) for p, v in merged.items()}
    cache_bytes = cache_files = 0
    for dp, dn, fn in __import__("os").walk(root):
        for n in fn:
            try:
                cache_bytes += __import__("os").path.getsize(__import__("os").path.join(dp, n))
                cache_files += 1
            except OSError:
                pass

    total = sum(accessed.values())
    t_end = max((v[0] for v in first.values()), default=t0)
    items = sorted(first.items(), key=lambda kv: kv[1][0])
    share = [0] * 10
    for p, _ in items:
        b = accessed.get(p, 0)
        if total:
            share[min(9, int(b * 10 / total))] += 1
    # First-access time distribution: when was each accessed file first read.
    timeline = [{"files": 0, "bytes": 0} for _ in range(10)]
    span = max(t_end - t0, 1e-9)
    for p, (t, _) in items:
        b = min(9, int((t - t0) / span * 10))
        timeline[b]["files"] += 1
        timeline[b]["bytes"] += accessed.get(p, 0)
    result = {
        "cache_root": root,
        "cache_files": cache_files,
        "cache_bytes": cache_bytes,
        "accessed_files": len(accessed),
        "accessed_bytes": total,
        "read_bytes": sum(reads.values()),
        "read_calls": sum(1 for _ in ranges),
        "extents": sum(len(v) for v in merged.values()),
        "unused_file_fraction": 1 - (len(accessed) / cache_files if cache_files else 0),
        "unused_byte_fraction": 1 - (total / cache_bytes if cache_bytes else 0),
        "first_access": [
            {"path": p, "ms": (first[p][0] - t0) * 1000, "bytes": accessed.get(p, 0)}
            for p, _ in items[:32]
        ],
        "first_access_count": len(items),
        "first_access_timeline": timeline,
        "access_byte_share_histogram": share,
        "trace_span_ms": span * 1000,
        "events": events,
    }
    with open(out_json, "w") as f:
        json.dump(result, f, indent=1)
    if out_txt:
        with open(out_txt, "w") as f:
            for p in sorted(accessed, key=lambda x: -accessed[x]):
                f.write(f"{accessed[p]}\t{p}\n")
    print(json.dumps({k: v for k, v in result.items() if k != "first_access"}, indent=1))


if __name__ == "__main__":
    main()
