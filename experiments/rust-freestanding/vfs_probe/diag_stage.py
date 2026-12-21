#!/usr/bin/env python3
"""Temporary arm64 write-path stage marker patcher (not for product)."""
import sys


def replace_once(s, a, b, label):
    n = s.count(a)
    if n != 1:
        raise SystemExit(f"{label}: anchor count {n}")
    return s.replace(a, b, 1)


cpath = "experiments/rust-freestanding/vfs_probe/vfs_probe_main.c"
c = open(cpath).read()

c = replace_once(
    c,
    "#define RUSTFS_IO_SEGS 64\n",
    "#define RUSTFS_IO_SEGS 64\n"
    "unsigned int rustfs_diag_stage;\n"
    "module_param(rustfs_diag_stage, uint, 0444);\n"
    "void kfs_diag(u32 s) { WRITE_ONCE(rustfs_diag_stage, s); }\n",
    "c stage var",
)

# C markers around the direct write path.
c = replace_once(
    c,
    "static ssize_t rustfs_write_iter_direct(struct kiocb *iocb,\n"
    "					struct iov_iter *from, loff_t *ppos,\n"
    "					size_t *leftp, ssize_t *done_out,\n"
    "					ssize_t *err_out)\n"
    "{\n",
    "static ssize_t rustfs_write_iter_direct(struct kiocb *iocb,\n"
    "					struct iov_iter *from, loff_t *ppos,\n"
    "					size_t *leftp, ssize_t *done_out,\n"
    "					ssize_t *err_out)\n"
    "{\n"
    "\tkfs_diag(50);\n",
    "c direct entry",
)
c = replace_once(
    c,
    "\t\tcov = rustfs_write_prepare(ctx, h, (u64)pos, (u64)left,\n"
    "\t\t\t\t\t   doffs, lens, is_new, RUSTFS_IO_SEGS,\n"
    "\t\t\t\t\t   &cnt);\n",
    "\t\tkfs_diag(51);\n"
    "\t\tcov = rustfs_write_prepare(ctx, h, (u64)pos, (u64)left,\n"
    "\t\t\t\t\t   doffs, lens, is_new, RUSTFS_IO_SEGS,\n"
    "\t\t\t\t\t   &cnt);\n"
    "\t\tkfs_diag(52);\n",
    "c prepare call",
)
c = replace_once(
    c,
    "\t\t\t@@BACKING@@\n" if False else
    "\t\t\tn = rustfs_backing_write(m, doffs[i], from, l);\n",
    "\t\t\tkfs_diag(53);\n"
    "\t\t\tn = rustfs_backing_write(m, doffs[i], from, l);\n"
    "\t\t\tkfs_diag(54);\n",
    "c backing call",
)
c = replace_once(
    c,
    "\t\t\tif (is_new[i] && n > 0) {\n"
    "\t\t\t\tcr = rustfs_write_commit(ctx, h, inode->i_ino,\n",
    "\t\t\tif (is_new[i] && n > 0) {\n"
    "\t\t\t\tkfs_diag(55);\n"
    "\t\t\t\tcr = rustfs_write_commit(ctx, h, inode->i_ino,\n",
    "c commit call",
)
c = replace_once(
    c,
    "static ssize_t rustfs_write_iter(struct kiocb *iocb, struct iov_iter *from)\n{\n",
    "static ssize_t rustfs_write_iter(struct kiocb *iocb, struct iov_iter *from)\n{\n"
    "\tkfs_diag(40);\n",
    "c write_iter entry",
)
c = replace_once(
    c,
    "\tif (left) {\n\t\trustfs_write_iter_direct(iocb, from, &pos, &left, &done, &derr);\n",
    "\tif (left) {\n\t\tkfs_diag(41);\n"
    "\t\trustfs_write_iter_direct(iocb, from, &pos, &left, &done, &derr);\n",
    "c before direct call",
)
open(cpath, "w").write(c)

rpath = "experiments/rust-freestanding/vfs_probe/vfs_probe_rust.rs"
r = open(rpath).read()
r = replace_once(
    r,
    "    fn kfs_stat_extent();\n",
    "    fn kfs_stat_extent();\n    fn kfs_diag(s: u32);\n",
    "rust diag extern",
)

# Markers inside dense_alloc.
r = replace_once(
    r,
    "fn dense_alloc(id: u32, len: u64) -> Option<u64> {\n"
    "    let len = (len + 7) & !7;\n"
    "    let clone = clone_of(id);\n",
    "fn dense_alloc(id: u32, len: u64) -> Option<u64> {\n"
    "    unsafe { kfs_diag(30); }\n"
    "    let len = (len + 7) & !7;\n"
    "    let clone = clone_of(id);\n"
    "    unsafe { kfs_diag(31); }\n",
    "dense start",
)
r = replace_once(
    r,
    "        let p = ctx_field!(id, data_next)?;\n"
    "        let mut off = *p;\n",
    "        unsafe { kfs_diag(32); }\n"
    "        let p = ctx_field!(id, data_next)?;\n"
    "        let mut off = *p;\n",
    "dense ctx",
)
r = replace_once(
    r,
    "        *p = end;\n"
    "        Some(if clone { BASE_LIMIT + off } else { off })\n",
    "        unsafe { kfs_diag(33); }\n"
    "        *p = end;\n"
    "        unsafe { kfs_diag(34); }\n"
    "        Some(if clone { BASE_LIMIT + off } else { off })\n",
    "dense end",
)

# Markers inside reusable_extent.
r = replace_once(
    r,
    "fn reusable_extent(ctx: u32, h: u32, off: u64) -> Option<(u64, u64)> {\n"
    "    let files = files_of(ctx)?;\n"
    "    let fd = files.get(h as usize)?;\n"
    "    let (d, avail) = fd.map.lookup_ctx(off, &ctx)?;\n",
    "fn reusable_extent(ctx: u32, h: u32, off: u64) -> Option<(u64, u64)> {\n"
    "    unsafe { kfs_diag(20); }\n"
    "    let files = files_of(ctx)?;\n"
    "    let fd = files.get(h as usize)?;\n"
    "    unsafe { kfs_diag(21); }\n"
    "    let (d, avail) = fd.map.lookup_ctx(off, &ctx)?;\n"
    "    unsafe { kfs_diag(22); }\n",
    "reuse body",
)

# Markers inside next_reusable_start.
r = replace_once(
    r,
    "fn next_reusable_start(ctx: u32, h: u32, off: u64, end: u64) -> u64 {\n"
    "    let Some(files) = files_of(ctx) else { return end };\n"
    "    let Some(fd) = files.get(h as usize) else { return end };\n"
    "    let clone = clone_of(ctx);\n"
    "    for seg in fd.map.segments_ctx(off, end - off, &ctx) {\n",
    "fn next_reusable_start(ctx: u32, h: u32, off: u64, end: u64) -> u64 {\n"
    "    unsafe { kfs_diag(23); }\n"
    "    let Some(files) = files_of(ctx) else { return end };\n"
    "    let Some(fd) = files.get(h as usize) else { return end };\n"
    "    let clone = clone_of(ctx);\n"
    "    unsafe { kfs_diag(24); }\n"
    "    for seg in fd.map.segments_ctx(off, end - off, &ctx) {\n"
    "        unsafe { kfs_diag(25); }\n",
    "next body",
)
r = replace_once(
    r,
    "        if let Some(d) = seg.doff {\n"
    "            if !clone || d >= BASE_LIMIT {\n"
    "                return seg.foff;\n"
    "            }\n"
    "        }\n"
    "    }\n"
    "    end\n"
    "}\n",
    "        if let Some(d) = seg.doff {\n"
    "            if !clone || d >= BASE_LIMIT {\n"
    "                unsafe { kfs_diag(26); }\n"
    "                return seg.foff;\n"
    "            }\n"
    "        }\n"
    "        unsafe { kfs_diag(27); }\n"
    "    }\n"
    "    unsafe { kfs_diag(28); }\n"
    "    end\n"
    "}\n",
    "next end",
)

# Markers inside write_prepare, scoped to that function only.
start = r.index("pub extern \"C\" fn rustfs_write_prepare(")
end = r.index("#[no_mangle]\npub extern \"C\" fn rustfs_write_commit(", start)
seg = r[start:end]
seg = replace_once(
    seg,
    "    let _g = Guard::new(ctx);\n    unsafe { kfs_stat_extent() };\n"
    "    if doffs.is_null() || lens.is_null() || is_new.is_null() || count.is_null() || max == 0 {\n"
    "        return -22;\n    }\n"
    "    let Some(end) = pos.checked_add(len) else { return -75 };\n",
    "    unsafe { kfs_diag(1); }\n"
    "    let _g = Guard::new(ctx);\n    unsafe { kfs_stat_extent() };\n"
    "    unsafe { kfs_diag(2); }\n"
    "    if doffs.is_null() || lens.is_null() || is_new.is_null() || count.is_null() || max == 0 {\n"
    "        return -22;\n    }\n"
    "    unsafe { kfs_diag(3); }\n"
    "    let Some(end) = pos.checked_add(len) else { return -75 };\n"
    "    unsafe { kfs_diag(4); }\n",
    "write_prepare prologue",
)
seg = replace_once(
    seg,
    "        let reuse = reusable_extent(ctx, h, off);\n",
    "        unsafe { kfs_diag(5); }\n"
    "        let reuse = reusable_extent(ctx, h, off);\n"
    "        unsafe { kfs_diag(6); }\n",
    "write_prepare reuse",
)
seg = replace_once(
    seg,
    "        let boundary = next_reusable_start(ctx, h, off, end);\n"
    "        let gap = boundary - off;\n",
    "        unsafe { kfs_diag(7); }\n"
    "        let boundary = next_reusable_start(ctx, h, off, end);\n"
    "        unsafe { kfs_diag(8); }\n"
    "        let gap = boundary - off;\n"
    "        unsafe { kfs_diag(9); }\n",
    "write_prepare boundary",
)
seg = replace_once(
    seg,
    "        let Some(d) = dense_alloc(ctx, gap) else {\n"
    "            return -12;\n"
    "        };\n",
    "        unsafe { kfs_diag(10); }\n"
    "        let Some(d) = dense_alloc(ctx, gap) else {\n"
    "            unsafe { kfs_diag(12); }\n"
    "            return -12;\n"
    "        };\n"
    "        unsafe { kfs_diag(11); }\n",
    "write_prepare dense",
)
seg = replace_once(
    seg,
    "    unsafe { *count = i };\n",
    "    unsafe { kfs_diag(13); }\n"
    "    unsafe { *count = i };\n",
    "write_prepare end",
)
r = r[:start] + seg + r[end:]
open(rpath, "w").write(r)
print("patched")
