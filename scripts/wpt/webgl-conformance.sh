#!/usr/bin/env bash
# Import a Khronos WebGL conformance subset (KhronosGroup/WebGL sdk/tests) into
# spikes/blitz-arena/tests/wpt/sarko-webgl/ (the `sarko-` prefix survives import.sh).
#   scripts/wpt/webgl-conformance.sh [commit]      (run from a worktree root)
# Sparse-clones on the Linux VM (ssh alias sarko-linux), copies js/, resources/ and the DIRS
# below keeping sdk/tests' layout, and prepends an adapter to js/js-test-pre.js: the page's
# testPassed/testFailed become subtests in #__wpt (the runner's format, see
# sarko-testharnessreport.js). One manifest line per test page in sarko-manifest-extra.txt.
# The commit lands in sarko-webgl/UPSTREAM. Scores: tasks/conformance.md.
set -euo pipefail
host="${SARKO_LINUX_VM:-sarko-linux}"
rev="${1:-main}"
dest=spikes/blitz-arena/tests/wpt/sarko-webgl
DIRS="conformance/rendering conformance/state conformance/buffers conformance/canvas conformance/context
conformance/textures/misc conformance2/rendering conformance2/state conformance2/buffers"
ssh "$host" "bash -s -- '$rev' '$(echo $DIRS)'" <<'REMOTE'
set -euo pipefail
rev=$1 dirs=$2
cd ~
if [ ! -d webgl/.git ]; then git clone -q --filter=blob:none --sparse https://github.com/KhronosGroup/WebGL webgl; fi
cd webgl
git fetch -q --depth 1 origin "$rev" && git checkout -q FETCH_HEAD
sets="sdk/tests/js sdk/tests/resources"
for d in $dirs; do sets="$sets sdk/tests/$d"; done
git sparse-checkout set $sets
git rev-parse HEAD > /tmp/webgl-UPSTREAM
tar -czf /tmp/webgl-subset.tgz -C sdk/tests js resources $dirs -C /tmp webgl-UPSTREAM
REMOTE
rm -rf "$dest" && mkdir -p "$dest"
ssh "$host" cat /tmp/webgl-subset.tgz | tar -xzf - -C "$dest"
mv "$dest/webgl-UPSTREAM" "$dest/UPSTREAM"

# Adapter: js-test-pre.js reads window.parent.webglTestHarness at load (parent === window here).
pre="$dest/js/js-test-pre.js"
{ cat <<'JS'
// sarko patch (scripts/wpt/webgl-conformance.sh): report to the WPT runner (#__wpt JSON).
(function () {
  var out = [], seen = {};
  window.webglTestHarness = {
    reportResults: function (path, success, msg, skipped) {
      var name = String(msg).slice(0, 200), n = seen[name] = (seen[name] || 0) + 1;
      if (n > 1) name += ' #' + n;
      out.push({ name: name, status: skipped ? 'NOTRUN' : success ? 'PASS' : 'FAIL', message: null });
    },
    notifyFinished: function () {
      var pre = document.createElement('pre');
      pre.id = '__wpt';
      pre.textContent = JSON.stringify({ status: 'OK', message: null, subtests: out });
      (document.body || document.documentElement).appendChild(pre);
    },
  };
})();
JS
cat "$pre"; } > "$pre.new" && mv "$pre.new" "$pre"

# Manifest: every test page in DIRS (not the resource pages under */resources/).
extra=spikes/blitz-arena/tests/wpt/sarko-manifest-extra.txt
man=spikes/blitz-arena/tests/wpt/MANIFEST.txt
lines=$(cd "$dest" && for d in $DIRS; do find "$d" -maxdepth 1 -name '*.html'; done | sort | sed 's#^#sarko-webgl/#; s#$#\tlong#')
for f in "$extra" "$man"; do
  grep -v '^sarko-webgl/' "$f" > "$f.new" || true
  printf '%s\n' "$lines" >> "$f.new" && mv "$f.new" "$f"
done
echo "sarko-webgl: $(find "$dest" -type f | wc -l) files, $(printf '%s\n' "$lines" | wc -l) tests at $(cat "$dest/UPSTREAM")"
