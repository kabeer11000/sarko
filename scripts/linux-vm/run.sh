#!/usr/bin/env bash
# Run a command for a stream on the Linux build VM, on a worktree synced to the local one.
#   scripts/linux-vm/run.sh <stream> <command...>      (run from inside the local worktree)
#   scripts/linux-vm/run.sh lead cargo check -p sarko
#   scripts/linux-vm/run.sh lead 'cargo xwin build --target x86_64-pc-windows-msvc -p blitz-arena --release --bin browser'
#   scripts/linux-vm/run.sh --get <remote path> <local path>   (copy a result back)
# The VM checks out the merge-base of HEAD and origin/master (fetched from GitHub), then
# applies every local change since it, committed or not (uploaded as a tar, CRLF normalized to LF). The command
# runs under bash in ~/sarko/wt/<stream> with CARGO_TARGET_DIR=/mnt/nvme/sarko/target/<stream>.
# Host: $SARKO_LINUX_VM or the ssh alias `sarko-linux` (~/.ssh/config). Spot VM: nothing there
# is kept; copy anything worth keeping back with --get.
set -euo pipefail
host="${SARKO_LINUX_VM:-sarko-linux}"
if [ "${1:-}" = --get ]; then
  scp -q "$host:$2" "$3"
  exit
fi
name="$1"; shift
cmd="$*"
# Base: the newest pushed commit this worktree builds on (agents' local commits are uploaded
# as files on top of it, like uncommitted changes).
git fetch -q origin master 2>/dev/null || true
base=$(git merge-base HEAD origin/master)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{ git diff --name-only --diff-filter=ACMRT "$base"; git ls-files --others --exclude-standard; } | sort -u > "$tmp/files"
git diff --name-only --diff-filter=D "$base" > "$tmp/deleted" || true
if [ -s "$tmp/files" ]; then tar -cf "$tmp/changes.tar" -T "$tmp/files"; else tar -cf "$tmp/changes.tar" -T /dev/null; fi
cp "$tmp/files" "$tmp/changed"
tar -rf "$tmp/changes.tar" -C "$tmp" changed deleted
up="sarko/upload/$name-$$.tar"
scp -q "$tmp/changes.tar" "$host:$up"
enc=$(printf '%s' "$cmd" | base64 -w0)
ssh "$host" "bash -s -- '$name' '$base' '$up' '$enc'" <<'REMOTE'
set -euo pipefail
name=$1 base=$2 up=$3 cmd=$(printf '%s' "$4" | base64 -d)
. "$HOME/.cargo/env"
R="$HOME/sarko"; wt="$R/wt/$name"
git -C "$R/repo" fetch -q origin
if [ ! -d "$wt" ]; then git -C "$R/repo" worktree add -q --detach "$wt" "$base"; fi
cd "$wt"
git reset -q --hard "$base"; git clean -qfd
tar -xf "$HOME/$up"; rm -f "$HOME/$up"
# Uploaded files come from a CRLF Windows checkout: normalize text files to LF.
while IFS= read -r f; do
  [ -f "$f" ] && grep -Iq . "$f" 2>/dev/null && sed -i 's/\r$//' "$f"
done < changed
while IFS= read -r f; do [ -n "$f" ] && rm -f "$f"; done < deleted
rm -f changed deleted
B="${SARKO_VM_BUILD:-/mnt/nvme/sarko}"
export RUSTUP_TOOLCHAIN=1.99.1 CARGO_TARGET_DIR="$B/target/$name" CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}"
command -v sccache >/dev/null && export SARKO_INNER_WRAPPER=sccache SCCACHE_DIR="$B/sccache" SCCACHE_CACHE_SIZE=60G
chmod +x scripts/linux-vm/rustc-host.sh; export RUSTC_WRAPPER="$PWD/scripts/linux-vm/rustc-host.sh"
# cargo-xwin: Microsoft's CRT/SDK, licence accepted by the lead for build use (tasks/build-vm.md).
export XWIN_ACCEPT_LICENSE=1 XWIN_CACHE_DIR="$B/xwin"
# The SDK is on a case-sensitive file system; mozjs asks for "Dbghelp.lib".
um="$B/xwin/xwin/sdk/lib/um/x86_64"; [ -f "$um/dbghelp.lib" ] && ln -sf dbghelp.lib "$um/Dbghelp.lib"
# At most two commands build at once (8 vCPU, 4 jobs each); the others wait for a slot.
while :; do
  for i in 1 2; do exec 9>"$B/slot.$i"; flock -n 9 && break 2; done
  exec 9>&-; sleep 3
done
# mold links Linux (ELF) executables, build scripts included; lld-link (Windows) is untouched.
if command -v mold >/dev/null; then mold -run bash -c "$cmd"; else bash -c "$cmd"; fi
REMOTE
