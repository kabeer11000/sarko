#!/bin/sh
# S3.2 benchmark driver: each workload N times per engine, one process per run.
# Usage: bench/run.sh <js-dir> [runs]   (run from spikes/v8-arena after building both harnesses)
D=${1:-../../.verify/qjit-js}; N=${2:-3}
V8=target/x86_64-pc-windows-msvc/release/v8-arena.exe; QJS=target/qjs/qjsbench.exe
for w in octane:richards octane:deltablue octane:raytrace octane:splay octane:navier-stokes octane:crypto \
         react-load react-first react-warm three-compile three-run; do
  for i in $(seq $N); do
    echo "qjs $($QJS $D $w)"
    echo "v8jit $($V8 bench $D $w)"
    echo "v8jitless $($V8 bench $D $w --jitless)"
  done
done
