#!/usr/bin/env bash
# Build/test a local worktree on the remote build VM (SSD, no contention with local builds).
#
#   scripts/vm-build.sh <stream-name> <command...>
#   e.g. scripts/vm-build.sh forms cargo check -p blitz-arena --release --bin browser
#        scripts/vm-build.sh forms 'cargo build -p blitz-arena --profile fast --bin browser; $b = (Get-ChildItem C:\sarko\target\forms\fast\browser.exe).FullName; & $b --selftest'
#
# Run it from inside the worktree. It uploads only files that differ from the worktree's base
# commit (which must be pushed to origin), so each call costs seconds of upload. The command
# runs in PowerShell on the VM in C:\sarko\wt\<stream> with CARGO_TARGET_DIR=C:\sarko\target\<stream>.
# Requires the `sarko-vm` host in ~/.ssh/config (see tasks/build-vm.md).
set -euo pipefail
name="$1"; shift
cmd="$*"
# Which VM: $SARKO_VM overrides; otherwise scripts/vm-hosts maps stream -> host.
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
host="${SARKO_VM:-$(awk -v s="$name" '$1 == s { print $2 }' "$here/vm-hosts" 2>/dev/null)}"
host="${host:-sarko-vm1}"
base=$(git rev-parse HEAD)
if ! git branch -r --contains "$base" | grep -q origin/; then
  echo "base commit $base is not pushed to origin; ask the lead to push it" >&2
  exit 2
fi
tmp=$(mktemp -d)
{ git diff --name-only --diff-filter=ACMRT "$base"; git ls-files --others --exclude-standard; } | sort -u > "$tmp/files"
git diff --name-only --diff-filter=D "$base" > "$tmp/.vm-deleted" || true
if [ -s "$tmp/.vm-deleted" ]; then cp "$tmp/.vm-deleted" ./.vm-deleted; echo .vm-deleted >> "$tmp/files"; fi
if [ -s "$tmp/files" ]; then tar -cf "$tmp/changes.tar" -T "$tmp/files"; else : > "$tmp/changes.tar"; fi
rm -f ./.vm-deleted
remote="C:/sarko/upload-$name-$$.tar"
scp -q "$tmp/changes.tar" "$host:$remote" 2>/dev/null
rm -rf "$tmp"
# Pass the command base64-encoded so no quoting layer mangles it.
enc=$(python -c "import base64,sys; print(base64.b64encode(sys.argv[1].encode('utf-16-le')).decode())" "$cmd")
ssh "$host" "powershell -NoProfile -ExecutionPolicy Bypass -Command \"& C:\\sarko\\vm-run.ps1 -Name $name -Base $base -Archive $remote -Cmd ([Text.Encoding]::Unicode.GetString([Convert]::FromBase64String('$enc')))\"" 2>&1 \
  | grep -v -e 'post-quantum' -e 'server may need to be upgraded' -e 'pq.html' -e 'store now, decrypt later'
