#!/usr/bin/env bash
# Re-import the WPT subset into spikes/blitz-arena/tests/wpt from upstream, reproducibly.
#   scripts/wpt/import.sh [commit]        (run from a worktree root; default: upstream master)
# Clones upstream sparsely on the Linux VM (ssh alias sarko-linux, or $SARKO_LINUX_VM), builds
# the upstream MANIFEST.json there, picks the static-servable tests (select.py) and copies
# back only those tests and the files they reference. Directories: select.py DIRS.
# The upstream commit lands in tests/wpt/UPSTREAM.
set -euo pipefail
host="${SARKO_LINUX_VM:-sarko-linux}"
rev="${1:-master}"
dest=spikes/blitz-arena/tests/wpt
here=$(cd "$(dirname "$0")" && pwd)
scp -q "$here/select.py" "$host:/tmp/wpt-select.py"
scp -q "$dest/sarko-manifest-extra.txt" "$host:/tmp/wpt-extra.txt"
# Interop-labelled reftests are imported too (scripts/wpt/interop.sh writes the list).
scp -q "$dest/interop/labels.tsv" "$host:/tmp/wpt-interop.tsv"
ssh "$host" "bash -s -- '$rev'" <<'REMOTE'
set -euo pipefail
rev=$1
cd ~
if [ ! -d wpt/.git ]; then
  git clone -q --depth 1 --filter=blob:none --sparse https://github.com/web-platform-tests/wpt wpt
fi
cd wpt
git fetch -q --depth 1 origin "$rev" && git checkout -q FETCH_HEAD
dirs=$(python3 -c "import importlib.util as u; s=u.spec_from_file_location('s','/tmp/wpt-select.py'); m=u.module_from_spec(s); s.loader.exec_module(m); D = m.DIRS + m.REFTEST_DIRS; print(' '.join(sorted({d.split('/')[0] for d in D} | {d for d in D if '/' in d})))")
git sparse-checkout set resources common tools docs interfaces fonts images css/support css/reference html/resources $dirs
python3 wpt.py manifest -p /tmp/wpt-MANIFEST.json --no-download >/dev/null 2>&1
rm -rf /tmp/wpt-sel && python3 /tmp/wpt-select.py . /tmp/wpt-MANIFEST.json /tmp/wpt-sel /tmp/wpt-extra.txt /tmp/wpt-interop.tsv
git rev-parse HEAD > /tmp/wpt-sel/UPSTREAM
tar -czf /tmp/wpt-import.tgz -T /tmp/wpt-sel/files.txt -C /tmp/wpt-sel MANIFEST.txt MANIFEST-server.txt MANIFEST-reftest.txt skipped.txt UPSTREAM
REMOTE
tgz="$dest.import.tgz"  # beside the tree (E:), never the system temp dir
scp -q "$host:/tmp/wpt-import.tgz" "$tgz"
# Replace the imported tree (expect/ and interop/ are ours); harness glue we own (resources/testharnessreport.js is served by
# the runner itself) is not in the tarball, so nothing local is lost.
find "$dest" -mindepth 1 -maxdepth 1 ! -name expect ! -name interop ! -name .gitattributes ! -name 'sarko-*' -exec rm -rf {} +
tar -xzf "$tgz" -C "$dest"
rm -f "$tgz"
# Hand-picked extras from other streams (sarko-manifest-extra.txt), without duplicates.
grep -v '^#' "$dest/sarko-manifest-extra.txt" | grep -v '^$' >> "$dest/MANIFEST.txt" || true
awk -F'	' '/^#/ || !seen[$1]++' "$dest/MANIFEST.txt" > "$dest/MANIFEST.tmp" && mv "$dest/MANIFEST.tmp" "$dest/MANIFEST.txt"
echo "imported $(grep -vc '^#' "$dest/MANIFEST.txt") tests at $(cat "$dest/UPSTREAM")"
