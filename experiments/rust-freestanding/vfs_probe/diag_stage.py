#!/usr/bin/env python3
"""Temporary arm64 write-path stage marker patcher (not for product)."""
import sys

mode = sys.argv[1] if len(sys.argv) > 1 else "all"


def want(tag):
    return mode in ("all", "c") or mode == tag


def replace_once(s, a, b, label):
    n = s.count(a)
    if n != 1:
        raise SystemExit(f"{label}: anchor count {n}")
    return s.replace(a, b, 1)


cpath = "experiments/rust-freestanding/vfs_probe/vfs_probe_main.c"
c = open(cpath).read()

# Always define the marker target for every C/Rust diagnostic mode.
c = replace_once(
    c,
    "#define RUSTFS_IO_SEGS 64\n",
    "#define RUSTFS_IO_SEGS 64\n"
    "unsigned int rustfs_diag_stage;\n"
    "module_param(rustfs_diag_stage, uint, 0444);\n"
    "void kfs_diag(u32 s) { WRITE_ONCE(rustfs_diag_stage, s); }\n",
    "c stage var",
)

if want("c40"):
    c = replace_once(
        c,
        "static ssize_t rustfs_write_iter(struct kiocb *iocb, struct iov_iter *from)\n{\n",
        "static ssize_t rustfs_write_iter(struct kiocb *iocb, struct iov_iter *from)\n{\n"
        "\tkfs_diag(40);\n",
        "c write_iter entry",
    )
if want("c41"):
    c = replace_once(
        c,
        "\tif (left) {\n\t\trustfs_write_iter_direct(iocb, from, &pos, &left, &done, &derr);\n",
        "\tif (left) {\n\t\tkfs_diag(41);\n"
        "\t\trustfs_write_iter_direct(iocb, from, &pos, &left, &done, &derr);\n",
        "c before direct call",
    )
if want("c50"):
    c = replace_once(
        c,
        "static ssize_t rustfs_write_iter_direct(struct kiocb *iocb,\n"
        "\t\t\t\t\tstruct iov_iter *from, loff_t *ppos,\n"
        "\t\t\t\t\tsize_t *leftp, ssize_t *done_out,\n"
        "\t\t\t\t\tssize_t *err_out)\n{\n",
        "static ssize_t rustfs_write_iter_direct(struct kiocb *iocb,\n"
        "\t\t\t\t\tstruct iov_iter *from, loff_t *ppos,\n"
        "\t\t\t\t\tsize_t *leftp, ssize_t *done_out,\n"
        "\t\t\t\t\tssize_t *err_out)\n{\n"
        "\tkfs_diag(50);\n",
        "c direct entry",
    )
if want("c51"):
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
if want("c53"):
    c = replace_once(
        c,
        "\t\t\tn = rustfs_backing_write(m, doffs[i], from, l);\n",
        "\t\t\tkfs_diag(53);\n"
        "\t\t\tn = rustfs_backing_write(m, doffs[i], from, l);\n"
        "\t\t\tkfs_diag(54);\n",
        "c backing call",
    )
if want("c55"):
    c = replace_once(
        c,
        "\t\t\tif (is_new[i] && n > 0) {\n"
        "\t\t\t\tcr = rustfs_write_commit(ctx, h, inode->i_ino,\n",
        "\t\t\tif (is_new[i] && n > 0) {\n"
        "\t\t\t\tkfs_diag(55);\n"
        "\t\t\t\tcr = rustfs_write_commit(ctx, h, inode->i_ino,\n",
        "c commit call",
    )
open(cpath, "w").write(c)

rust_mode = mode == "all" or mode.startswith("r_")


def rwant(tag):
    if mode == "all" or mode == "r_all":
        return True
    if mode == "r_loop":
        return tag in ("r_reuse", "r_next", "r_dense", "r_end")
    return mode == tag


if rust_mode:
    rpath = "experiments/rust-freestanding/vfs_probe/vfs_probe_rust.rs"
    r = open(rpath).read()
    r = replace_once(
        r,
        "    fn kfs_stat_extent();\n",
        "    fn kfs_stat_extent();\n    fn kfs_diag(s: u32);\n",
        "rust diag extern",
    )
    start = r.index("pub extern \"C\" fn rustfs_write_prepare(")
    end = r.index("#[no_mangle]\npub extern \"C\" fn rustfs_write_commit(", start)
    seg = r[start:end]
    if rwant("r_pro"):
        seg = replace_once(
            seg,
            "    let _g = Guard::new(ctx);\n    unsafe { kfs_stat_extent() };\n",
            "    unsafe { kfs_diag(1); }\n"
            "    let _g = Guard::new(ctx);\n    unsafe { kfs_stat_extent() };\n"
            "    unsafe { kfs_diag(2); }\n",
            "rust prologue",
        )
        seg = replace_once(
            seg,
            "    let Some(end) = pos.checked_add(len) else { return -75 };\n",
            "    unsafe { kfs_diag(3); }\n"
            "    let Some(end) = pos.checked_add(len) else { return -75 };\n"
            "    unsafe { kfs_diag(4); }\n",
            "rust end",
        )
    if rwant("r_reuse"):
        seg = replace_once(
            seg,
            "        let reuse = reusable_extent(ctx, h, off);\n",
            "        unsafe { kfs_diag(5); }\n"
            "        let reuse = reusable_extent(ctx, h, off);\n"
            "        unsafe { kfs_diag(6); }\n",
            "rust reuse",
        )
    if rwant("r_next"):
        seg = replace_once(
            seg,
            "        let boundary = next_reusable_start(ctx, h, off, end);\n",
            "        unsafe { kfs_diag(7); }\n"
            "        let boundary = next_reusable_start(ctx, h, off, end);\n"
            "        unsafe { kfs_diag(8); }\n",
            "rust next",
        )
    if rwant("r_dense"):
        seg = replace_once(
            seg,
            "        let Some(d) = dense_alloc(ctx, gap) else {\n",
            "        unsafe { kfs_diag(10); }\n"
            "        let Some(d) = dense_alloc(ctx, gap) else {\n",
            "rust dense",
        )
    if rwant("r_end"):
        seg = replace_once(
            seg,
            "    unsafe { *count = i };\n",
            "    unsafe { kfs_diag(13); }\n"
            "    unsafe { *count = i };\n",
            "rust end2",
        )
    r = r[:start] + seg + r[end:]
    open(rpath, "w").write(r)
print("patched", mode)
