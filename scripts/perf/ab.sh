#!/usr/bin/env bash
# A/B the cmp child of two bench builds, interleaved per site and run (load on the machine
# hits both sides alike). Usage: scripts/perf/ab.sh <old dir> <new dir> <runs> <name=url>...
# Prints one CHILD json per line prefixed with the side; scripts/perf/ab.py summarizes.
old=$1 new=$2 runs=$3; shift 3
export TMP='E:\Software\sarko\target-agents\perf2-vm\tmp' TEMP='E:\Software\sarko\target-agents\perf2-vm\tmp'
for site in "$@"; do
  name=${site%%=*} url=${site#*=}
  for r in $(seq "$runs"); do
    for side in old new; do
      dir=$old; [ $side = new ] && dir=$new
      line=$("$dir/bench.exe" --child-cmp .verify/bench/data "$url" 20 "$name" 2>/dev/null | grep '^CHILD ')
      echo "$side $name ${line#CHILD }"
    done
  done
done
