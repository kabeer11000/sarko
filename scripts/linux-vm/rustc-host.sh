#!/usr/bin/env bash
# RUSTC_WRAPPER for Windows cross builds on the Linux VM. Cargo hands build scripts the
# target's rustflags (CARGO_ENCODED_RUSTFLAGS); a build script that runs `cargo metadata`
# (cbindgen in mozjs_collator_glue) then applies those MSVC link flags to the Linux host and
# rustc rejects `-C linker-flavor=lld-link`. A rustc call without --target is a host call:
# drop the MSVC-only flags there. Target calls pass through untouched.
rustc="$1"; shift
for a in "$@"; do [ "$a" = --target ] || [[ "$a" == --target=* ]] && exec ${SARKO_INNER_WRAPPER:-} "$rustc" "$@"; done
out=()
for a in "$@"; do
  case "$a" in
    -C) out+=("$a"); continue ;;
    linker-flavor=lld-link|link-arg=/*) out=("${out[@]:0:${#out[@]}-1}"); continue ;;
    -Lnative=*xwin*) continue ;;
  esac
  out+=("$a")
done
exec ${SARKO_INNER_WRAPPER:-} "$rustc" "${out[@]}"
