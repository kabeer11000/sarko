#!/bin/bash
# Publish an alpha release to GitHub Releases. Run ONLY when the owner asks for a release.
#   bash scripts/release-alpha.sh [--dry-run] [commit]      (NOTES_FILE=<md> for the notes)
# Never blocks ongoing work: it builds a pushed commit (default origin/master) in its own
# worktree (E:/Software/sarko-wt/release) and target dir, so the main tree, other worktrees and
# their builds are untouched; run it in the background. Builds browser.exe with
# SARKO_RELEASE_TAG (release identity: self-install, self-update, telemetry; src/update.rs),
# self-contained (SpiderMonkey layout embedded by scripts/embed-smlayout.py, DXC linked
# statically), runs the headless gates and the live smoke on the packaged exe, and publishes as the latest
# release (the updater reads releases/latest):
#   sarko-<tag>-windows-x64.zip       sarko.exe + README, for first installs
#   sarko-windows-x64.exe.gz (+.sha256) what installed copies download to update
# sarko-host.exe (embedding) is not packaged; process per tab runs browser.exe --content.
set -euo pipefail
# E: is exFAT (no ownership records): git refuses its worktrees without this, for this run only.
export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=safe.directory GIT_CONFIG_VALUE_0='*'
cd "$(dirname "$0")/.."
dry=${1:-}
git fetch -q origin
commit=$(git rev-parse "${2:-origin/master}")
wt=E:/Software/sarko-wt/release
[ -d "$wt" ] || git worktree add -q --detach "$wt" "$commit"
cd "$wt"
git checkout -q --detach "$commit"

export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-E:/Software/sarko/target-agents/release}
export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-4}
n=1
while git rev-parse -q --verify "refs/tags/alpha-$(date +%Y%m%d)-$n" >/dev/null || git ls-remote --exit-code -q origin "refs/tags/alpha-$(date +%Y%m%d)-$n" >/dev/null; do n=$((n + 1)); done
tag="alpha-$(date +%Y%m%d)-$n"
export SARKO_RELEASE_TAG=$tag
# DevTools front end, pinned and checksummed; build.rs refuses a release build without it.
bash scripts/fetch-devtools.sh
# Releases only, so everyday builds stay quick: fat LTO measured on Linux at Speedometer +5-7%,
# DOM about 10% faster, build time about 2x, CPU-renderer scrolling 5% slower.
export CARGO_PROFILE_RELEASE_LTO=fat CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1
cargo build -p blitz-arena --release --bin browser
rel="$CARGO_TARGET_DIR/release"
# One file: embed the SpiderMonkey statics layout (parsed from the linker map that only exists
# in the build dir) into the deps/ copy cargo links, then package that.
rm -f "$rel/deps/browser.smlayout"
python -I scripts/embed-smlayout.py "$rel/deps/browser.exe"

data=$(mktemp -d -p "$CARGO_TARGET_DIR")  # E:, not the system temp dir
pkg="$data/sarko-$tag-windows-x64"
mkdir -p "$pkg"
cp "$rel/deps/browser.exe" "$pkg/sarko.exe"
cp README LICENSE "$pkg/"
cp spikes/blitz-arena/src/devtools/FRONTEND-LICENSE.txt "$pkg/DEVTOOLS-LICENSE.txt"
# Gates on the packaged exe (no map or cache beside it, so the embedded layout is what runs;
# test modes never install or update): a release never ships without a passing cross-process
# revive and JS test.
SARKO_DATA="$data/st" "$pkg/sarko.exe" --selftest > "$data/st.log" 2>&1 || true
grep -q "tab 0 pixels identical to parent: true" "$data/st.log" || { echo "selftest failed: $data/st.log"; exit 1; }
SARKO_DATA="$data/jt" "$pkg/sarko.exe" --selftest --jstest > "$data/jt.log" 2>&1 || true
grep -q "PASS" "$data/jt.log" && ! grep -q "FAIL" "$data/jt.log" || { echo "jstest failed: $data/jt.log"; exit 1; }
# Reboot stand-in (tasks/aslr.md): the child is a copy (Windows loads it at another ASLR base)
# and every system DLL is recorded 64 GB higher, so the revive must rebase exe and DLL pointers.
cp -p "$pkg/sarko.exe" "$data/sarko-moved.exe"
SARKO_CHILD_EXE="$(cygpath -w "$data/sarko-moved.exe")" SARKO_TEST_DLL_SHIFT=1000000000 SARKO_DATA="$data/rb" "$pkg/sarko.exe" --selftest --jsrevive > "$data/rb.log" 2>&1 || true
grep -q "JSREVIVE PASS" "$data/rb.log" || { echo "reboot revive failed: $data/rb.log"; exit 1; }
rm -f "$data/sarko-moved.exe"
# Real sites in the packaged exe (tasks/quality-gates.md, Live smoke): needs network and a
# desktop session. SARKO_SKIP_LIVE=1 skips it.
if [ "${SARKO_SKIP_LIVE:-}" = 1 ]; then
  echo "live smoke SKIPPED (SARKO_SKIP_LIVE=1)"
else
  bash scripts/gate.sh --live "$pkg/sarko.exe" --work "$data/live" || { echo "live smoke failed: $data/live (SARKO_SKIP_LIVE=1 skips)"; exit 1; }
fi

(cd "$data" && powershell -NoProfile -Command "Compress-Archive -Path 'sarko-$tag-windows-x64' -DestinationPath 'sarko-$tag-windows-x64.zip'")
zip="$data/sarko-$tag-windows-x64.zip"
gz="$data/sarko-windows-x64.exe.gz"
gzip -9 -n -c "$pkg/sarko.exe" > "$gz"
(cd "$data" && sha256sum sarko-windows-x64.exe.gz > sarko-windows-x64.exe.gz.sha256)
notes_file=${NOTES_FILE:-}
if [ -z "$notes_file" ]; then
  notes_file="$data/notes.md"
  echo "Alpha build from $(git rev-parse --short "$commit"). Windows x64: unzip and run sarko.exe; it installs itself and updates automatically." > "$notes_file"
fi
ls -l "$zip" "$gz"

if [ "$dry" = --dry-run ]; then
  echo "dry run: would tag $tag and publish $zip"
  exit 0
fi
git tag -a "$tag" -m "$tag" "$commit"
git push origin "$tag"
gh release create "$tag" "$zip" "$gz" "$gz.sha256" --latest --title "sarko $tag" --notes-file "$notes_file"
echo "published $tag"
