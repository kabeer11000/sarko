#!/bin/bash
# Publish an alpha prerelease to GitHub Releases. Run ONLY when the owner asks for a release.
#   bash scripts/release-alpha.sh [--dry-run] [commit]
# Never blocks ongoing work: it builds a pushed commit (default origin/master) in its own
# worktree (E:/Software/sarko-wt/release) and target dir, so the main tree, other worktrees and
# their builds are untouched; run it in the background. Builds release binaries (SpiderMonkey default, MSVC), runs the headless gates, packages
# browser.exe + sarko_content.exe + sarko-host.exe + README into a zip (each exe self-contained:
# SpiderMonkey layout embedded by scripts/embed-smlayout.py, DXC linked statically), tags
# alpha-YYYYMMDD-N on master and creates a GitHub prerelease with `gh`.
set -euo pipefail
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
cargo build -p blitz-arena --release --bin browser --bin sarko_content --bin sarko-host
rel="$CARGO_TARGET_DIR/release"
# One file per exe: embed the SpiderMonkey statics layout (parsed from the linker map that only
# exists in the build dir). Patch the deps/ copies cargo links, then refresh the top-level ones.
for b in browser sarko_content sarko_host; do
  rm -f "$rel/deps/$b.smlayout"
  python -I scripts/embed-smlayout.py "$rel/deps/$b.exe"
done
cp "$rel/deps/browser.exe" "$rel/browser.exe"
cp "$rel/deps/sarko_content.exe" "$rel/sarko_content.exe"
cp "$rel/deps/sarko_host.exe" "$rel/sarko-host.exe"

data=$(mktemp -d -p "$CARGO_TARGET_DIR")  # E:, not the system temp dir
n=1
while git rev-parse -q --verify "refs/tags/alpha-$(date +%Y%m%d)-$n" >/dev/null; do n=$((n + 1)); done
tag="alpha-$(date +%Y%m%d)-$n"
pkg="$data/sarko-$tag-windows-x64"
mkdir -p "$pkg"
cp "$rel/browser.exe" "$rel/sarko_content.exe" "$rel/sarko-host.exe" README "$pkg/"
# Gates on the packaged exe (no map or cache beside it, so the embedded layout is what runs):
# a release never ships without a passing cross-process revive and JS test.
SARKO_DATA="$data/st" "$pkg/browser.exe" --selftest > "$data/st.log" 2>&1 || true
grep -q "tab 0 pixels identical to parent: true" "$data/st.log" || { echo "selftest failed: $data/st.log"; exit 1; }
SARKO_DATA="$data/jt" "$pkg/browser.exe" --selftest --jstest > "$data/jt.log" 2>&1 || true
grep -q "PASS" "$data/jt.log" && ! grep -q "FAIL" "$data/jt.log" || { echo "jstest failed: $data/jt.log"; exit 1; }

(cd "$data" && powershell -NoProfile -Command "Compress-Archive -Path 'sarko-$tag-windows-x64' -DestinationPath 'sarko-$tag-windows-x64.zip'")
zip="$data/sarko-$tag-windows-x64.zip"
notes="Alpha build from $(git rev-parse --short "$commit"). Windows x64. Unzip and run browser.exe. Snapshots from other builds reload from their URL."

if [ "$dry" = --dry-run ]; then
  echo "dry run: would tag $tag and publish $zip"
  exit 0
fi
git tag -a "$tag" -m "$tag" "$commit"
git push origin "$tag"
gh release create "$tag" "$zip" --prerelease --title "sarko $tag" --notes "$notes"
echo "published $tag"
