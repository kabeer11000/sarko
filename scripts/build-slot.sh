#!/usr/bin/env bash
# Run a build command in one of N shared build slots (default 2), so parallel agents never run
# more than N cargo builds at once on this machine. Waits for a free slot.
#   scripts/build-slot.sh cargo build -p blitz-arena --release --bin browser
# Slots are lock directories (mkdir is atomic) under C:/sarko-build/slots; a slot whose holder
# PID is gone is reclaimed. Builds share sccache (C:/sarko-build/sccache) and use 8 jobs each.
set -uo pipefail
n=${SARKO_BUILD_SLOTS:-2}
dir=C:/sarko-build/slots
mkdir -p "$dir"
slot=
while [ -z "$slot" ]; do
  for i in $(seq 1 "$n"); do
    if mkdir "$dir/$i" 2>/dev/null; then echo $$ > "$dir/$i/pid"; slot=$i; break; fi
    holder=$(cat "$dir/$i/pid" 2>/dev/null || true)
    if [ -n "$holder" ] && ! kill -0 "$holder" 2>/dev/null; then rm -rf "$dir/$i"; fi
  done
  [ -z "$slot" ] && sleep 5
done
trap 'rm -rf "$dir/$slot"' EXIT
export SCCACHE_DIR=${SCCACHE_DIR:-C:/sarko-build/sccache} SCCACHE_CACHE_SIZE=${SCCACHE_CACHE_SIZE:-8G}
export RUSTC_WRAPPER=${RUSTC_WRAPPER:-sccache} CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-8}
export RUSTUP_TOOLCHAIN=${RUSTUP_TOOLCHAIN:-1.99.1-x86_64-pc-windows-msvc}
export MOZJS_ARCHIVE=${MOZJS_ARCHIVE:-E:/Software/sarko/target-agents/mozjs-archive/libmozjs-x86_64-pc-windows-msvc.tar.gz}
echo "build slot $slot/$n (pid $$)" >&2
"$@"
