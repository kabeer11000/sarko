#!/bin/sh
# S3.2c three-engine benchmark: each workload N times per engine/mode, one process per run,
# interleaved so machine-load drift hits all engines alike. Run from spikes/spidermonkey-arena
# after building: this crate (release), spikes/v8-arena (release, unedited) and
# target/qjs/qjsbench.exe (gcc -O2 from spikes/v8-arena/bench/qjsbench.c).
# Usage: bench/run3.sh <js-dir> [runs] [workloads...]   Output: one RESULT line per run.
D=${1:-../../.verify/qjit-js}; N=${2:-5}; shift 2 2>/dev/null
W=${*:-"octane:richards octane:deltablue octane:raytrace octane:splay octane:navier-stokes octane:crypto react-load react-first react-warm three-compile three-run"}
SM=target/x86_64-pc-windows-msvc/release/sm-arena.exe
V8=../v8-arena/target/x86_64-pc-windows-msvc/release/v8-arena.exe
QJS=target/qjs/qjsbench.exe
for w in $W; do
  for i in $(seq $N); do
    echo "qjs $($QJS $D $w)"
    echo "v8jit $($V8 bench $D $w)"
    echo "v8jitless $($V8 bench $D $w --jitless)"
    echo "smjit $($SM bench $D $w)"
    echo "smjitless $($SM bench $D $w --jitless)"
  done
done
