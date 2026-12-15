#!/usr/bin/env bash
# Fetch Speedometer 3.1 (WebKit/Speedometer branch release/3.1, pinned commit) for
# bench --only speedometer and scripts/perf/edge.mjs --speedometer (tasks/speedometer.md).
# Usage: scripts/speedometer/fetch.sh [dest]   (default .verify/speedometer; ~60 MB, keep it off C:)
set -eu
cd "$(dirname "$0")/../.."
commit=1386415be8fef2f6b6bbdbe1828872471c5d802a
dest="${1:-.verify/speedometer}"
[ -f "$dest/index.html" ] && { echo "already there: $dest"; exit 0; }
tmp="$dest.download"
rm -rf "$tmp" && mkdir -p "$tmp"
curl -fsSL -o "$tmp/sp.zip" "https://codeload.github.com/WebKit/Speedometer/zip/$commit"
(cd "$tmp" && unzip -q sp.zip)
mv "$tmp/Speedometer-$commit" "$dest"
rm -rf "$tmp"
# A slow disk can drop files silently: check a few the runner imports.
for f in index.html resources/main.mjs resources/translations.mjs resources/tests.mjs; do
  [ -f "$dest/$f" ] || { echo "missing $dest/$f: extraction incomplete, delete $dest and rerun"; exit 1; }
done
echo "Speedometer 3.1 in $dest"
