#!/usr/bin/env bash
# Fetch the pinned Chrome DevTools front end (BSD-3-Clause, built and packaged by chii, MIT)
# that build.rs embeds in the exe for F12 (src/devtools/frontend.rs, tasks/devtools.md).
# Nothing from the archive is ever executed on this machine or unpacked to disk: it is
# verified against the pinned sha512 and included as bytes; the exe reads it in memory.
# Licence notices: src/devtools/FRONTEND-LICENSE.txt.
#   bash scripts/fetch-devtools.sh      (idempotent; ~3.5 MB)
set -euo pipefail
cd "$(dirname "$0")/.."
version=1.15.5
sha512='O8c5ddK9iz0jsPqzl1JgeNanh04+4e/sXOBhqRnsr4ip4zwk7iRrv4Ff5NAH2Ddh2h3UwCI5GLt5mAbA0mY57Q=='
dir=.fetched/devtools
out=$dir/chii.tgz
check() { [ "$(openssl dgst -sha512 -binary "$1" | base64 | tr -d '\n')" = "$sha512" ]; }
mkdir -p "$dir"
if [ -f "$out" ] && check "$out"; then echo "devtools front end present: $out"; exit 0; fi
curl -sSfL --max-time 300 -o "$out.part" "https://registry.npmjs.org/chii/-/chii-$version.tgz"
check "$out.part" || { rm -f "$out.part"; echo "fetch-devtools: sha512 mismatch" >&2; exit 1; }
mv "$out.part" "$out"
echo "fetched $out"
