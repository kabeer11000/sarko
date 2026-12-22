#!/usr/bin/env bash
# Re-import the WPT subset into spikes/blitz-arena/tests/wpt from upstream, reproducibly.
#   scripts/wpt/import.sh [commit]        (run from a worktree root; default: upstream master)
# Clones upstream sparsely on the Linux VM (ssh alias sarko-linux, or $SARKO_LINUX_VM), or locally
# with SARKO_LINUX_VM=local (checkout in $SARKO_WPT_WORK, default E:/Software/ref/wpt-work), builds
# the upstream MANIFEST.json there, picks the static-servable tests (select.py) and copies
# back only those tests and the files they reference. Directories: select.py DIRS.
# The upstream commit lands in tests/wpt/UPSTREAM.
set -euo pipefail
host="${SARKO_LINUX_VM:-sarko-linux}"
rev="${1:-master}"
dest=spikes/blitz-arena/tests/wpt
here=$(cd "$(dirname "$0")" && pwd)
if [ "$host" = local ]; then
  work="${SARKO_WPT_WORK:-E:/Software/ref/wpt-work}"; mkdir -p "$work"
  put() { cp "$1" "$work/$2"; }; get() { cp "$work/$1" "$2"; }
  # exFAT records no owner: allow the checkout for this script only.
  remote() { GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=safe.directory GIT_CONFIG_VALUE_0="*" bash -s -- "$rev" "$work"; }
else
  work=/tmp
  put() { scp -q "$1" "$host:/tmp/$2"; }; get() { scp -q "$host:/tmp/$1" "$2"; }
  remote() { ssh "$host" "bash -s -- '$rev' /tmp"; }
fi
put "$here/select.py" wpt-select.py
put "$dest/sarko-manifest-extra.txt" wpt-extra.txt
# Interop-labelled reftests are imported too (scripts/wpt/interop.sh writes the list).
put "$dest/interop/labels.tsv" wpt-interop.tsv
remote <<'REMOTE'
set -euo pipefail
rev=$1; T=$2
cd "$T"
if [ ! -d wpt/.git ]; then
  git clone -q --depth 1 --filter=blob:none --sparse https://github.com/web-platform-tests/wpt wpt
fi
cd wpt
git fetch -q --depth 1 origin "$rev" && git checkout -q FETCH_HEAD
dirs=$(python3 -c "import importlib.util as u; s=u.spec_from_file_location('s','$T/wpt-select.py'); m=u.module_from_spec(s); s.loader.exec_module(m); D = m.DIRS + m.REFTEST_DIRS; print(' '.join(sorted({d.split('/')[0] for d in D} | {d for d in D if '/' in d})))")
git sparse-checkout set resources common tools docs interfaces fonts images css/support css/reference html/resources $dirs
python3 wpt.py manifest -p $T/wpt-MANIFEST.json --no-download >/dev/null 2>&1
rm -rf $T/wpt-sel && python3 $T/wpt-select.py . $T/wpt-MANIFEST.json $T/wpt-sel $T/wpt-extra.txt $T/wpt-interop.tsv
git rev-parse HEAD > $T/wpt-sel/UPSTREAM
tar --force-local -czf $T/wpt-import.tgz -T $T/wpt-sel/files.txt -C $T/wpt-sel MANIFEST.txt MANIFEST-server.txt MANIFEST-reftest.txt skipped.txt UPSTREAM
REMOTE
tgz="$dest.import.tgz"  # beside the tree (E:), never the system temp dir
get wpt-import.tgz "$tgz"
# Replace the imported tree (expect/ and interop/ are ours); harness glue we own (resources/testharnessreport.js is served by
# the runner itself) is not in the tarball, so nothing local is lost.
find "$dest" -mindepth 1 -maxdepth 1 ! -name expect ! -name interop ! -name .gitattributes ! -name 'sarko-*' -exec rm -rf {} +
tar -xzf "$tgz" -C "$dest"
rm -f "$tgz"
# Hand-picked extras from other streams (sarko-manifest-extra.txt), without duplicates.
grep -v '^#' "$dest/sarko-manifest-extra.txt" | grep -v '^$' >> "$dest/MANIFEST.txt" || true
awk -F'	' '/^#/ || !seen[$1]++' "$dest/MANIFEST.txt" > "$dest/MANIFEST.tmp" && mv "$dest/MANIFEST.tmp" "$dest/MANIFEST.txt"
echo "imported $(grep -vc '^#' "$dest/MANIFEST.txt") tests at $(cat "$dest/UPSTREAM")"
