#!/usr/bin/env bash
set -euo pipefail
dir=$(mktemp -d "$1"/small.XXXXXX)
mkdir "$dir/m"
insmod ./small.ko
trap 'if mountpoint -q "$dir/m"; then umount "$dir/m"; fi; rmmod tmpdskfs' EXIT
for opts in defaults small_write disposable small_write,disposable; do
  img="$dir/$opts"
  truncate -s 4G "$img"
  mount -t tmpdskfs -o "$opts" "$img" "$dir/m"
  python3 - "$dir/m" "$img" "$opts" <<'PY'
import os,sys,mmap
root,img,opts=sys.argv[1:]
os.chdir(root)
blocks=lambda: os.stat(img).st_blocks
with open("first","w+b",buffering=0) as f:
    a=blocks()
    assert f.write(b"a"*16384)==16384
    assert (blocks()>a)==("small_write" in opts)
    assert os.pread(f.fileno(),16384,0)==b"a"*16384
    f.write(b"b")
    os.pwrite(f.fileno(),b"cd",4095)
    expected=b"a"*4095+b"cd"+b"a"*(16384-4097)+b"b"
    assert os.pread(f.fileno(),20000,0)==expected
    with mmap.mmap(f.fileno(),0) as mm:
        mm[1]=90
        mm.flush()
    os.fsync(f.fileno())
    assert os.pread(f.fileno(),20000,0)==b"aZ"+expected[2:]
    f.truncate(0)
    os.pwrite(f.fileno(),b"x",1024)
    assert os.pread(f.fileno(),1025,0)==bytes(1024)+b"x"
    os.fsync(f.fileno())
with open("tail","wb",buffering=0) as f:
    assert f.write(b"y"*1048576)==1048576
PY
  before=$(stat -c %b "$img")
  umount "$dir/m"
  after=$(stat -c %b "$img")
  echo "$opts $before -> $after"
  if [[ $opts == *disposable* ]]; then ((after==before)); else ((after>before)); fi
  rm "$img"
done
