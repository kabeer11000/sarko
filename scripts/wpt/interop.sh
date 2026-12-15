#!/usr/bin/env bash
# Refresh tests/wpt/interop/ (Interop 2023-2025 focus areas and their test URLs) on the VM.
#   scripts/wpt/interop.sh        (run from a worktree root; uses the commit in tests/wpt/UPSTREAM)
# Fetches web-platform-tests/wpt-metadata (labels), wpt.fyi's interop-data.json (areas) and the
# upstream manifest of the imported commit (wpt release asset), then runs interop.py.
set -euo pipefail
host="${SARKO_LINUX_VM:-sarko-linux}"
dest=spikes/blitz-arena/tests/wpt/interop
sha=$(cat spikes/blitz-arena/tests/wpt/UPSTREAM)
here=$(cd "$(dirname "$0")" && pwd)
scp -q "$here/interop.py" "$host:/tmp/interop.py"
ssh "$host" "bash -s -- '$sha'" <<'REMOTE'
set -euo pipefail
sha=$1
cd ~
if [ -d wpt-metadata/.git ]; then git -C wpt-metadata pull -q --depth 1; else git clone -q --depth 1 https://github.com/web-platform-tests/wpt-metadata; fi
curl -sfL -o /tmp/interop-data.json https://raw.githubusercontent.com/web-platform-tests/wpt.fyi/main/webapp/static/interop-data.json
# The release tag of a commit is merge_pr_<n>; find it through the releases API.
tag=$(for pg in 1 2 3 4 5 6 7 8 9 10; do curl -sf "https://api.github.com/repos/web-platform-tests/wpt/releases?per_page=100&page=$pg" | python3 -c "import json,sys; [print(r['tag_name']) for r in json.load(sys.stdin) if r['target_commitish'] == sys.argv[1]]" "$sha"; done | head -1)
curl -sfL "https://github.com/web-platform-tests/wpt/releases/download/$tag/MANIFEST-$sha.json.gz" | gunzip > /tmp/full-manifest.json
rm -rf /tmp/interop-out
python3 /tmp/interop.py ~/wpt-metadata /tmp/full-manifest.json /tmp/interop-data.json /tmp/interop-out
echo "wpt-metadata $(git -C ~/wpt-metadata rev-parse --short HEAD), wpt $sha ($tag)" > /tmp/interop-out/SOURCE
REMOTE
mkdir -p "$dest"
for f in areas.tsv labels.tsv SOURCE; do scp -q "$host:/tmp/interop-out/$f" "$dest/$f"; done
cat "$dest/SOURCE"
