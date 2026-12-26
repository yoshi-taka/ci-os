#!/usr/bin/env bash
# Run only on an isolated Linux runner as root, with a scratch directory.
set -euo pipefail
root=$(mktemp -d "$1/verify.XXXXXX")
mkdir "$root/m"
variants=(tail pack first4k combined)
if (($#>1)); then variants=("${@:2}"); fi
for variant in "${variants[@]}"; do
  truncate -s 128M "$root/$variant.img"
  insmod "./$variant.ko" tmpdskfs_checkpoint="$root/$variant.ckpt"
  for phase in create clone reopen; do
    mount -t tmpdskfs "$root/$variant.img" "$root/m"
    python3 - "$root/m" "$phase" <<'PY'
import mmap,os,sys
path,phase=sys.argv[1:]
os.chdir(path)
sizes=[57,4105,2000,8191,39,8192,513,12294,189,65535,930,65536]*10
def data(i):
    return bytes([i+1])*sizes[i]
if phase=='create':
    for i in range(len(sizes)):
        with open(str(i),'wb',buffering=0) as f:
            assert f.write(data(i))==sizes[i]
            os.fsync(f.fileno())
for i in range(len(sizes)):
    with open(str(i),'rb') as f:
        with mmap.mmap(f.fileno(),0,access=mmap.ACCESS_READ) as mm:
            assert mm[:]==data(i), (phase,i)
if phase!='reopen':
    for i in range(1,len(sizes),2):
        with open(str(i),'r+b') as f:
            with mmap.mmap(f.fileno(),0) as mm:
                mm[4094:4098]=b'abcd'
                mm.flush()
            os.fsync(f.fileno())
        if phase=='clone':
            os.unlink(str(i))
        else:
            with open(str(i),'r+b') as f:
                os.pwrite(f.fileno(),data(i)[4094:4098],4094)
                os.fsync(f.fileno())
    for i in range(0,len(sizes),2):
        with open(str(i),'rb') as f:
            assert f.read()==data(i), (phase,i)
PY
    umount "$root/m"
    if [[ $phase == create ]]; then
      sha256sum "$root/$variant.img" > "$root/hash"
    else
      sha256sum -c "$root/hash"
    fi
  done
  rmmod tmpdskfs
done
