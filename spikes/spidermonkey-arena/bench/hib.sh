#!/bin/sh
# S3.2c hibernation numbers: heap sizes x jitless/JIT x E: (exFAT) / C: (NTFS scratch).
# Usage: bench/hib.sh [runs]   (C: files go to $TEMP/sarko-sm-hib and are deleted after)
N=${1:-3}
E=target/x86_64-pc-windows-msvc/release/sm-arena.exe
CDIR="$(cygpath -m "$TEMP")/sarko-sm-hib"
for heap in 0 55 110; do
  for jit in "" --jit; do
    for dir in target/hib "$CDIR"; do
      for i in $(seq $N); do
        echo "== heap=$heap jit=${jit:-no} dir=$dir"
        $E run $jit --heap $heap --dir "$dir" 2>&1 | grep -E "GC heap|arena used|hibernate |child: revive|child probe:|CHILD OK|CRASH"
      done
    done
  done
done
# V8 (spikes/v8-arena, unedited) on the same machine in the same session, for comparison.
V8=../v8-arena/target/x86_64-pc-windows-msvc/release/v8-arena.exe
for heap in 0 25 50; do
  for jit in "" --jit; do
    for dir in target/hib "$CDIR"; do
      for i in $(seq $N); do
        echo "== v8 heap=$heap jit=${jit:-no} dir=$dir"
        $V8 run $jit --heap $heap --dir "$dir" 2>&1 | grep -E "^heap: used|arena top|^hibernate |^revive |child probe:|CHILD OK|CRASH"
        rm -f "$dir"/v8-arena.snap
      done
    done
  done
done
rm -rf "$(cygpath -u "$CDIR")"
