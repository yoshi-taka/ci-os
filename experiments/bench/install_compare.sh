#!/usr/bin/env bash
# Same-runner dependency-install comparison:
#   A = normal ext4 workspace (runner root filesystem)
#   B = manually mounted RustFS (same bundled module as Action)
#   C = workspace mounted through the checked-out RustFS Action entrypoint
# All conditions use the same module bytes/revision, same checkout input, same
# toolchain, same cache template and randomized order. Must run as runner user.
#
# Usage: bash install_compare.sh <outdir>
# Env: REPS=5 SEED=1 MODES="local registry-offline registry-online"
#      DIAG_REPS=0 DETAIL_TRACE=0 WORK=/tmp/install-eval-work REPO=...
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
REPO=${REPO:-$(cd "$HERE/../.." && pwd)}
OUT=${1:-install-eval-results}
REPS=${REPS:-5}
SEED=${SEED:-1}
MODES=${MODES:-"local registry-offline registry-online"}
DIAG_REPS=${DIAG_REPS:-0}
DETAIL_TRACE=${DETAIL_TRACE:-0}
WORK=${WORK:-/tmp/install-eval-work-$$}
SELF="$HERE/$(basename "$0")"
KO="$WORK/rustfs_probe.ko"
BARE="$WORK/base.git"
WARM_CACHE="$WORK/warm-npm-cache"
WARM_FIXTURE="$WORK/warm-dep-fixture"

now() { date +%s%N; }
ms_between() { echo $(( ($2 - $1) / 1000000 )); }
run_as_root() { sudo "$@"; }

cleanup_all() {
  if [ -n "${BASE:-}" ] && [ -d "$BASE/ws" ] && mountpoint -q "$BASE/ws" 2>/dev/null; then
    sudo umount "$BASE/ws" 2>/dev/null || sudo umount -l "$BASE/ws" 2>/dev/null || true
  fi
  if [ -d /sys/module/rustfs_probe ]; then
    sudo rmmod rustfs_probe 2>/dev/null || true
  fi
}
trap 'cleanup_all; rm -rf "$WORK"' EXIT
trap 'cleanup_all; exit 124' TERM INT

[ "$(id -u)" != 0 ] || { echo "run install_compare.sh as non-root runner user (it uses sudo)" >&2; exit 2; }
mkdir -p "$OUT" "$WORK" || exit 1
OUT=$(cd "$OUT" && pwd)
WORK=$(cd "$WORK" && pwd)
BASE=""
mkdir -p "$OUT/logs" "$OUT/strace"

arch=$(uname -m)
case "$arch" in
  x86_64) arch_name=x86_64 ;;
  aarch64|arm64) arch_name=arm64 ;;
  *) echo "unsupported arch $arch" >&2; exit 2 ;;
esac
release=$(uname -r)
bundle="$REPO/.github/rustfs-action/modules/rustfs_probe-${release}-${arch_name}-r1.bundle"
[ -f "$bundle" ] || { echo "missing bundled module $bundle" >&2; exit 1; }
python3 - "$bundle" "$KO" <<'PY'
import base64,gzip,json,sys
d=json.loads(gzip.open(sys.argv[1],"rt").read())
assert d["format"]=="rustfs-module-bundle/1"
open(sys.argv[2],"wb").write(base64.b64decode(d["module_b64"]))
PY
chmod 0644 "$KO"
MODULE_SHA=$(sha256sum "$KO" | cut -d' ' -f1)
MODULE_REV=$(modinfo -F rustfs_fs_rev "$KO" 2>/dev/null || true)
MODULE_VERMAGIC=$(modinfo -F vermagic "$KO" 2>/dev/null || true)

# Prepare a local bare checkout source and the warmed npm cache once, outside
# measured cells. The same bare source/cache template is used by every cell.
git clone -q --bare --no-hardlinks "$REPO" "$BARE" || exit 1
mkdir -p "$WARM_CACHE" "$WARM_FIXTURE"
cp -a "$REPO/experiments/bench/dep_fixture/." "$WARM_FIXTURE/"
( cd "$WARM_FIXTURE" && npm ci --ignore-scripts --no-audit --no-fund --cache "$WARM_CACHE" ) \
  > "$OUT/logs/warm-cache.log" 2>&1 || { echo "warm cache prep failed" >&2; exit 1; }
rm -rf "$WARM_FIXTURE"
WARM_CACHE_BYTES=$(du -sb "$WARM_CACHE" | awk '{print $1}')
WARM_CACHE_FILES=$(find "$WARM_CACHE" -type f | wc -l)

{
  echo "date=$(date -u)"
  echo "arch=$arch_name"
  echo "release=$release"
  echo "module_bundle=$bundle"
  echo "module_sha256=$MODULE_SHA"
  echo "module_rustfs_fs_rev=$MODULE_REV"
  echo "module_vermagic=$MODULE_VERMAGIC"
  echo "repo_head=$(git -C "$REPO" rev-parse HEAD)"
  echo "node=$(node --version)"
  echo "npm=$(npm --version)"
  echo "work=$WORK"
  uname -a
  nproc
  free -b 2>/dev/null || true
  df -B1 -T "$WORK" "$REPO" 2>/dev/null || true
  findmnt -n -o TARGET,FSTYPE,SOURCE -T "$WORK" 2>/dev/null || true
} > "$OUT/meta.txt"

printf 'idx,diag,condition,mode,rep,rc,setup_ms,intro_ms,backing_ms,insmod_ms,mount_ms,chown_ms,action_step_ms,action_verify_ms,action_insmod_ms,action_mount_ms,action_total_ms,action_mounted,action_fallback,action_module_source,action_module_origin,action_sha_ok,checkout_ms,install_ms,install_user_s,install_sys_s,install_maxrss_kb,install_fs_in_blocks,install_fs_out_blocks,build_ms,build_user_s,build_sys_s,build_maxrss_kb,test_ms,test_user_s,test_sys_s,test_maxrss_kb,cleanup_ms,post_rc,cleanup_rc,run_total_ms,other_ms,mount_fstype,mount_source,mount_target,statfs_type,fixture,cache_kind,cache_bytes_start,cache_bytes_end,files_before,files_after,bytes_files_after,dirs_after,symlinks_after,hardlinks_after,install_rc,build_rc,test_rc,files_after_install,bytes_after_install,dirs_after_install,symlinks_after_install,hardlinks_after_install\n' > "$OUT/runs.csv"

get_kv() { # file key
  awk -F= -v k="$2" '$1 == k {print $2; exit}' "$1" 2>/dev/null
}
measure() { # timefile -- cmd...
  local tf=$1; shift
  [ "${1:-}" = "--" ] && shift
  local t0 t1
  t0=$(now)
  /usr/bin/time -f '%e,%U,%S,%M,%I,%O' -o "$tf" "$@"
  LAST_RC=$?
  t1=$(now)
  LAST_WALL_MS=$(ms_between "$t0" "$t1")
  e=0; u=0; s=0; rss=0; ib=0; ob=0
  IFS=, read -r e u s rss ib ob <<< "$(tail -1 "$tf" 2>/dev/null)"
  LAST_USER=${u:-0}; LAST_SYS=${s:-0}; LAST_RSS=${rss:-0}
  LAST_IN=${ib:-0}; LAST_OUT=${ob:-0}
  return $LAST_RC
}

fs_snapshot() { # dir -> counts
  local d=$1
  S_FILES=$(find "$d" -type f 2>/dev/null | wc -l)
  S_BYTES=$(find "$d" -type f -printf '%s\n' 2>/dev/null | awk '{s+=$1} END{print s+0}')
  S_DIRS=$(find "$d" -type d 2>/dev/null | wc -l)
  S_LINKS=$(find "$d" -type l 2>/dev/null | wc -l)
  S_HARDLINKS=$(find "$d" -type f -links +1 2>/dev/null | wc -l)
}

run_cell() { # diag detail condition mode rep idx
  local diag=$1 detail=$2 cond=$3 mode=$4 rep=$5 idx=$6
  local tag="${diag:+diag-}${cond}-${mode}-r${rep}"
  local base="$WORK/runs/$tag-$$"
  BASE="$base"
  rm -rf "$base"
  mkdir -p "$base/ws" "$base/cache"
  local ws="$base/ws" cache="$base/cache" fixture_name logm
  case "$mode" in
    local) fixture_name=action_fixture ;;
    registry-offline|registry-online) fixture_name=dep_fixture ;;
    *) echo "unknown mode $mode" >&2; return 2 ;;
  esac
  local fixture="$ws/repo/experiments/bench/$fixture_name"

  local t_start t_pre0 t_pre1 t_chk0 t_chk1 t_inst0 t_inst1 t_bld0 t_bld1 t_tst0 t_tst1 t_cln0 t_cln1
  local t_backing0 t_backing1 t_insmod0 t_insmod1 t_mount0 t_mount1 t_chown0 t_chown1 t_action0 t_action1
  t_start=$(now)

  # setup: copy pristine cache template or create an empty one
  t_pre0=$(now)
  local cache_kind=empty
  if [ "$mode" = registry-offline ]; then
    cache_kind=warm-template
    cp -a "$WARM_CACHE/." "$cache/"
  fi
  local cache_bytes_start
  cache_bytes_start=$(du -sb "$cache" | awk '{print $1}')
  t_pre1=$(now)
  local setup_ms=$(ms_between "$t_pre0" "$t_pre1")

  local setup_rc=0 intro_ms=0 backing_ms=0 insmod_ms=0 mount_ms=0 chown_ms=0 action_step_ms=0
  local action_verify_ms="" action_insmod_ms="" action_mount_ms="" action_total_ms=""
  local action_mounted="" action_fallback="" action_src="" action_origin="" action_sha_ok=1
  local post_rc=0 cleanup_rc=0

  if [ "$cond" = ext4 ]; then
    : # ws is already an ordinary directory on runner root ext4
  elif [ "$cond" = manual ]; then
    t_backing0=$(now)
    truncate -s 4G "$base/backing.img" || setup_rc=1
    t_backing1=$(now); backing_ms=$(ms_between "$t_backing0" "$t_backing1")
    t_insmod0=$(now)
    run_as_root insmod "$KO" || setup_rc=1
    t_insmod1=$(now); insmod_ms=$(ms_between "$t_insmod0" "$t_insmod1")
    t_mount0=$(now)
    run_as_root mount -t rustfs "$base/backing.img" "$ws" || setup_rc=1
    t_mount1=$(now); mount_ms=$(ms_between "$t_mount0" "$t_mount1")
    t_chown0=$(now)
    run_as_root chown "$(id -u):$(id -g)" "$ws" || setup_rc=1
    t_chown1=$(now); chown_ms=$(ms_between "$t_chown0" "$t_chown1")
    intro_ms=$((backing_ms + insmod_ms + mount_ms + chown_ms))
  elif [ "$cond" = action ]; then
    mkdir -p "$base/runner-temp"
    : > "$base/gh-out"
    t_action0=$(now)
    env -u INPUT_CHECKPOINT -u INPUT_PREBUILT-MODULE -u INPUT_PREBUILT-SHA256 \
      -u INPUT_REUSE-BACKING \
      "GITHUB_ACTION_PATH=$REPO" "GITHUB_ACTION_REPOSITORY=yoshi-taka/ci-os" \
      "RUNNER_TEMP=$base/runner-temp" "GITHUB_OUTPUT=$base/gh-out" \
      "INPUT_MOUNT-POINT=$ws" "INPUT_SOURCE=$base/backing.img" "INPUT_FALLBACK=false" \
      node "$REPO/.github/rustfs-action/main.js" > "$base/action-main.log" 2>&1 || setup_rc=1
    t_action1=$(now)
    action_step_ms=$(ms_between "$t_action0" "$t_action1")
    intro_ms=$action_step_ms
    if [ -f "$base/gh-out" ]; then
      action_mounted=$(get_kv "$base/gh-out" mounted)
      action_fallback=$(get_kv "$base/gh-out" fallback)
      action_src=$(get_kv "$base/gh-out" module-source)
      action_origin=$(get_kv "$base/gh-out" module-origin)
      local at
      at=$(get_kv "$base/gh-out" timings)
      action_verify_ms=$(printf '%s' "$at" | tr ';' '\n' | sed -n 's/^verify_ms=//p')
      action_insmod_ms=$(printf '%s' "$at" | tr ';' '\n' | sed -n 's/^insmod_ms=//p')
      action_mount_ms=$(printf '%s' "$at" | tr ';' '\n' | sed -n 's/^mount_ms=//p')
      action_total_ms=$(printf '%s' "$at" | tr ';' '\n' | sed -n 's/^total_ms=//p')
    fi
    if ! grep -q "Using bundled module rustfs_probe-${release}-${arch_name}-r1.ko (${MODULE_SHA})" \
        "$base/action-main.log" 2>/dev/null; then
      action_sha_ok=0
    fi
    if [ "$action_mounted" != true ] || [ "$action_fallback" != false ] ||
       [ "$action_src" != prebuilt ] || [ "$action_origin" != bundled ]; then
      setup_rc=1
    fi
    cp "$base/action-main.log" "$OUT/logs/${tag}-action.log" 2>/dev/null || true
  else
    echo "unknown condition $cond" >&2; return 2
  fi

  local mount_fstype="" mount_source="" mount_target="" statfs_type=""
  mount_fstype=$(findmnt -n -o FSTYPE -T "$ws" 2>/dev/null | head -1 | tr -d ' ')
  mount_source=$(findmnt -n -o SOURCE -T "$ws" 2>/dev/null | head -1 | tr -d ' ')
  mount_target=$(findmnt -n -o TARGET -T "$ws" 2>/dev/null | head -1 | tr -d ' ')
  statfs_type=$(stat -f -c %T "$ws" 2>/dev/null || true)
  if [ "$cond" = ext4 ] && [ "$mount_fstype" != ext4 ]; then
    echo "warning: condition ext4 landed on $mount_fstype ($mount_target)" >> "$OUT/logs/warnings.log"
  fi
  if [ "$cond" != ext4 ] && [ "$mount_fstype" != rustfs ]; then
    setup_rc=1
  fi

  # checkout phase: same local bare source, same input tree
  t_chk0=$(now)
  local checkout_rc=0
  git clone -q --no-hardlinks --depth 1 "file://$BARE" "$ws/repo" > "$base/checkout.log" 2>&1 || checkout_rc=$?
  t_chk1=$(now); local checkout_ms=$(ms_between "$t_chk0" "$t_chk1")

  fs_snapshot "$fixture" 2>/dev/null || true
  local files_before=${S_FILES:-0}

  local install_ms=0 install_rc=1 install_user=0 install_sys=0 install_rss=0 install_in=0 install_out=0
  local build_ms=0 build_rc=0 build_user=0 build_sys=0 build_rss=0
  local test_ms=0 test_rc=0 test_user=0 test_sys=0 test_rss=0
  local files_after_install=0 bytes_after_install=0 dirs_after_install=0 symlinks_after_install=0 hardlinks_after_install=0
  if [ "$setup_rc" = 0 ] && [ "$checkout_rc" = 0 ]; then
    local npm_cmd
    case "$mode" in
      local|registry-offline)
        npm_cmd="npm ci --offline --ignore-scripts --no-audit --no-fund --cache '$cache'"
        ;;
      registry-online)
        npm_cmd="npm ci --ignore-scripts --no-audit --no-fund --cache '$cache'"
        ;;
    esac
    t_inst0=$(now)
    if [ "$diag" = 0 ]; then
      measure "$base/install.time" -- bash -c "cd '$fixture' && $npm_cmd" \
        > "$OUT/logs/${tag}-install.log" 2>&1
      install_rc=$LAST_RC
      install_ms=$LAST_WALL_MS; install_user=$LAST_USER; install_sys=$LAST_SYS
      install_rss=$LAST_RSS; install_in=$LAST_IN; install_out=$LAST_OUT
    elif [ "$detail" = 0 ]; then
      local sc="$OUT/strace/${tag}-summary.txt"
      measure "$base/install.time" -- bash -c \
        "cd '$fixture' && strace -f -c -o '$sc' $npm_cmd" \
        > "$OUT/logs/${tag}-install.log" 2>&1
      install_rc=$LAST_RC
      install_ms=$LAST_WALL_MS; install_user=$LAST_USER; install_sys=$LAST_SYS
      install_rss=$LAST_RSS; install_in=$LAST_IN; install_out=$LAST_OUT
    else
      local tr="$base/trace.log"
      local sc="$OUT/strace/${tag}-summary.txt"
      measure "$base/install.time" -- bash -c \
        "cd '$fixture' && strace -f -y -T -o '$tr' -s 256 -e trace=openat,open,creat,read,write,pread64,pwrite64,readv,writev,close,fsync,fdatasync,sync_file_range,link,linkat,symlink,symlinkat,rename,renameat,renameat2,unlink,unlinkat,mkdir,mkdirat,newfstatat,statx,access,faccessat,getdents64,readlink,readlinkat,mmap,munmap,mprotect,madvise,socket,connect,accept,accept4,bind,listen,sendto,recvfrom,sendmsg,recvmsg,getsockopt,setsockopt,shutdown,epoll_wait,epoll_pwait,poll,ppoll,select,futex,clone,clone3,wait4,clock_nanosleep,nanosleep,copy_file_range,sendfile,splice $npm_cmd" \
        > "$OUT/logs/${tag}-install.log" 2>&1
      install_rc=$LAST_RC
      install_ms=$LAST_WALL_MS; install_user=$LAST_USER; install_sys=$LAST_SYS
      install_rss=$LAST_RSS; install_in=$LAST_IN; install_out=$LAST_OUT
      python3 "$HERE/install_trace_summary.py" detail "$tr" "$OUT/strace/${tag}-detail.csv" "$ws" "$cache" || true
      rm -f "$tr"
    fi
    t_inst1=$(now)
    install_ms=$(ms_between "$t_inst0" "$t_inst1")
    fs_snapshot "$fixture" 2>/dev/null || true
    files_after_install=${S_FILES:-0}
    bytes_after_install=${S_BYTES:-0}
    dirs_after_install=${S_DIRS:-0}
    symlinks_after_install=${S_LINKS:-0}
    hardlinks_after_install=${S_HARDLINKS:-0}
    # build/test after dependency install
    if [ "$install_rc" = 0 ]; then
      t_bld0=$(now)
      measure "$base/build.time" -- bash -c "cd '$fixture' && npm run build" \
        > "$OUT/logs/${tag}-build.log" 2>&1
      build_rc=$LAST_RC; build_ms=$LAST_WALL_MS
      build_user=$LAST_USER; build_sys=$LAST_SYS; build_rss=$LAST_RSS
      t_bld1=$(now); build_ms=$(ms_between "$t_bld0" "$t_bld1")
      if [ "$build_rc" = 0 ]; then
        t_tst0=$(now)
        measure "$base/test.time" -- bash -c "cd '$fixture' && npm test" \
          > "$OUT/logs/${tag}-test.log" 2>&1
        test_rc=$LAST_RC; test_ms=$LAST_WALL_MS
        test_user=$LAST_USER; test_sys=$LAST_SYS; test_rss=$LAST_RSS
        t_tst1=$(now); test_ms=$(ms_between "$t_tst0" "$t_tst1")
      fi
    fi
  else
    install_rc=125; build_rc=125; test_rc=125
  fi

  fs_snapshot "$fixture" 2>/dev/null || true
  local files_after=${S_FILES:-0} bytes_after=${S_BYTES:-0} dirs_after=${S_DIRS:-0}
  local symlinks_after=${S_LINKS:-0} hardlinks_after=${S_HARDLINKS:-0}
  local cache_bytes_end
  cache_bytes_end=$(du -sb "$cache" | awk '{print $1}')

  # cleanup phase: post action for C, manual unmount/rmmod for B, workspace
  # removal for A; all paths remove the per-run workspace/base artifacts.
  t_cln0=$(now)
  if [ "$cond" = action ]; then
    env -u INPUT_CHECKPOINT -u INPUT_PREBUILT-MODULE -u INPUT_PREBUILT-SHA256 \
      -u INPUT_REUSE-BACKING \
      "GITHUB_ACTION_PATH=$REPO" "GITHUB_ACTION_REPOSITORY=yoshi-taka/ci-os" \
      "RUNNER_TEMP=$base/runner-temp" \
      node "$REPO/.github/rustfs-action/post.js" > "$base/action-post.log" 2>&1 || post_rc=$?
    if mountpoint -q "$ws" 2>/dev/null; then
      cleanup_rc=1
      run_as_root umount "$ws" 2>/dev/null || run_as_root umount -l "$ws" 2>/dev/null || true
    fi
    if grep -q '^rustfs_probe ' /proc/modules 2>/dev/null; then
      cleanup_rc=1
      run_as_root rmmod rustfs_probe 2>/dev/null || true
    fi
  elif [ "$cond" = manual ]; then
    if mountpoint -q "$ws" 2>/dev/null; then
      run_as_root umount "$ws" 2>/dev/null || { cleanup_rc=1; run_as_root umount -l "$ws" 2>/dev/null || true; }
    fi
    if grep -q '^rustfs_probe ' /proc/modules 2>/dev/null; then
      run_as_root rmmod rustfs_probe 2>/dev/null || cleanup_rc=1
    fi
  fi
  rm -rf "$base" 2>/dev/null || cleanup_rc=1
  BASE=""
  t_cln1=$(now); local cleanup_ms=$(ms_between "$t_cln0" "$t_cln1")
  local t_end=$(now)
  local run_total_ms=$(ms_between "$t_start" "$t_end")

  # Keep all time classified per run: total = setup + intro + checkout +
  # install + build + test + cleanup + explicit harness/residual bucket.
  local named=$((setup_ms + intro_ms + checkout_ms + install_ms + build_ms + test_ms + cleanup_ms))
  local other_ms=$((run_total_ms - named))
  [ "$other_ms" -lt 0 ] && other_ms=0
  local rc=0
  [ "$setup_rc" = 0 ] && [ "$checkout_rc" = 0 ] && [ "$install_rc" = 0 ] && [ "$build_rc" = 0 ] && [ "$test_rc" = 0 ] && [ "$post_rc" = 0 ] && [ "$cleanup_rc" = 0 ] || rc=1

  printf '%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s\n' \
    "$idx" "$diag" "$cond" "$mode" "$rep" "$rc" "$setup_ms" "$intro_ms" \
    "$backing_ms" "$insmod_ms" "$mount_ms" "$chown_ms" "$action_step_ms" \
    "$action_verify_ms" "$action_insmod_ms" "$action_mount_ms" "$action_total_ms" \
    "$action_mounted" "$action_fallback" "$action_src" "$action_origin" "$action_sha_ok" \
    "$checkout_ms" "$install_ms" "$install_user" "$install_sys" "$install_rss" \
    "$install_in" "$install_out" "$build_ms" "$build_user" "$build_sys" "$build_rss" \
    "$test_ms" "$test_user" "$test_sys" "$test_rss" "$cleanup_ms" "$post_rc" "$cleanup_rc" \
    "$run_total_ms" "$other_ms" "$mount_fstype" "$mount_source" "$mount_target" "$statfs_type" \
    "$fixture_name" "$cache_kind" "$cache_bytes_start" "$cache_bytes_end" \
    "$files_before" "$files_after" "$bytes_after" "$dirs_after" "$symlinks_after" \
    "$hardlinks_after" "$install_rc" "$build_rc" "$test_rc" \
    "$files_after_install" "$bytes_after_install" "$dirs_after_install" \
    "$symlinks_after_install" "$hardlinks_after_install" >> "$OUT/runs.csv"
  printf "[%s] %s %s %s r%s install=%sms rc=%s\n" "$(date -u +%H:%M:%S)" "$tag" "$cond" "$mode" "$rep" "$install_ms" "$install_rc"
  cleanup_all
}

# Randomize every (rep, mode, condition) cell within each pass.
python3 - "$SEED" "$REPS" "$MODES" > "$WORK/order.txt" <<'PY'
import random,sys
seed,reps,modes=int(sys.argv[1]),int(sys.argv[2]),sys.argv[3].split()
xs=[(r,m,c) for r in range(1,reps+1) for m in modes for c in ("ext4","manual","action")]
random.Random(seed).shuffle(xs)
for i,(r,m,c) in enumerate(xs,1):
    print(i,r,m,c)
PY
idx=0
while read -r order rep mode cond; do
  [ -n "${order:-}" ] || continue
  idx=$((idx+1))
  run_cell 0 0 "$cond" "$mode" "$rep" "$idx"
done < "$WORK/order.txt"

if [ "$DIAG_REPS" -gt 0 ]; then
  python3 - "$SEED" "$DIAG_REPS" "$MODES" > "$WORK/diag-order.txt" <<'PY'
import random,sys
seed,reps,modes=int(sys.argv[1]),int(sys.argv[2]),sys.argv[3].split()
xs=[(r,m,c) for r in range(1,reps+1) for m in modes for c in ("ext4","manual","action")]
random.Random(seed+9000).shuffle(xs)
for i,(r,m,c) in enumerate(xs,1):
    print(i,r,m,c)
PY
  di=-1000
  while read -r order rep mode cond; do
    [ -n "${order:-}" ] || continue
    di=$((di-1))
    run_cell 1 "$DETAIL_TRACE" "$cond" "$mode" "$rep" "$di"
  done < "$WORK/diag-order.txt"
fi

echo "done $(date -u)" > "$OUT/done.txt"
