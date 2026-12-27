#!/usr/bin/env bash
# Run a command for a stream on the Linux build VM, on a worktree synced to the local one.
#   scripts/linux-vm/run.sh <stream> <command...>      (run from inside the local worktree)
#   scripts/linux-vm/run.sh lead cargo check -p sarko
#   scripts/linux-vm/run.sh lead 'cargo xwin build --target x86_64-pc-windows-msvc -p blitz-arena --release --bin browser'
#   scripts/linux-vm/run.sh --get <remote path> <local path>   (copy a result back)
#   scripts/linux-vm/run.sh --fetch <stream> <local dir> browser.exe browser.map   (changed outputs only)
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
# --fetch <stream> <local dir> <file...>: copy Windows build outputs (deps/ of the release
# profile, or $SARKO_VM_PROFILE) back, only those whose content changed since the last fetch.
if [ "${1:-}" = --fetch ]; then
  stream=$2 dir=$3; shift 3
  d="/mnt/nvme/sarko/target/$stream/x86_64-pc-windows-msvc/${SARKO_VM_PROFILE:-release}/deps"
  mkdir -p "$dir"; touch "$dir/.sums"
  remote=$(ssh "$host" "cd '$d' && sha256sum $*")
  want=$(comm -13 <(sort "$dir/.sums") <(printf '%s\n' "$remote" | sort) | awk '{print $2}')
  if [ -n "$want" ]; then
    ssh "$host" "cd '$d' && tar -cf - $(echo $want) | zstd -T0 -3 -q" > "$dir/.fetch.tar.zst"
    (cd "$dir" && /c/Windows/System32/tar.exe -xf .fetch.tar.zst && rm -f .fetch.tar.zst)
  fi
  printf '%s\n' "$remote" > "$dir/.sums"
  echo "fetched: ${want:-nothing changed}" | tr '\n' ' '; echo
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
{ git diff --name-only --diff-filter=ACMRT "$base"; git ls-files --others --exclude-standard; } | { grep -v "^spikes/blitz-arena/tests/wpt/" || true; } | sort -u > "$tmp/files"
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
# Sync without touching unchanged files: cargo rebuilds by mtime, so a file is rewritten only
# when its content changes (also immune to clock skew between the PC and the VM).
st="$R/stage/$name"; rm -rf "$st"; mkdir -p "$st"
tar -xf "$HOME/$up" -C "$st"; rm -f "$HOME/$up"
# Uploaded files come from a CRLF Windows checkout: normalize text files to LF.
while IFS= read -r f; do
  [ -f "$st/$f" ] && grep -Iq . "$st/$f" 2>/dev/null && sed -i 's/\r$//' "$st/$f"
done < "$st/changed"
# Local edits from earlier runs that are not in this upload go back to HEAD.
{ git diff --name-only HEAD; git ls-files --others --exclude-standard; } | sort -u | while IFS= read -r f; do
  [ -f "$st/$f" ] && grep -qxF -- "$f" "$st/changed" && cmp -s "$st/$f" "$f" && continue
  if git cat-file -e "HEAD:$f" 2>/dev/null; then git checkout -q HEAD -- "$f"; else rm -f "$f"; fi
done
if [ "$(git rev-parse HEAD)" != "$(git rev-parse "$base^{commit}")" ]; then
  git reset -q --keep "$base" 2>/dev/null || { git reset -q --hard "$base"; git clean -qfd; }
fi
while IFS= read -r f; do
  [ -f "$st/$f" ] || continue
  cmp -s "$st/$f" "$f" 2>/dev/null || { mkdir -p "$(dirname "$f")"; cp "$st/$f" "$f"; }
done < "$st/changed"
while IFS= read -r f; do [ -n "$f" ] && rm -f "$f"; done < "$st/deleted"
B="${SARKO_VM_BUILD:-/mnt/nvme/sarko}"
# A new stream starts from a copy of the lead's target dir: dependencies are already built.
[ -d "$B/target/$name" ] || [ ! -d "$B/target/lead" ] || cp -a "$B/target/lead" "$B/target/$name"
export RUSTUP_TOOLCHAIN=1.99.1 CARGO_TARGET_DIR="$B/target/$name" CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}"
command -v sccache >/dev/null && export SARKO_INNER_WRAPPER=sccache SCCACHE_DIR="$B/sccache" SCCACHE_CACHE_SIZE=60G
chmod +x scripts/linux-vm/rustc-host.sh; export RUSTC_WRAPPER="$PWD/scripts/linux-vm/rustc-host.sh"
# cargo-xwin: Microsoft's CRT/SDK, licence accepted by the lead for build use (tasks/build-vm.md).
export XWIN_ACCEPT_LICENSE=1 XWIN_CACHE_DIR="$B/xwin" XWIN_ARCH=x86_64
# dxcompiler.dll is not in the xwin SDK; without it a VM-built exe silently runs on Vulkan.
# Copy it once: scp "<Windows SDK>/bin/<ver>/x64/dxcompiler.dll" sarko-linux:
[ -f "$HOME/dxcompiler.dll" ] && export DXC_DLL="$HOME/dxcompiler.dll"
# The SDK is on a case-sensitive file system; mozjs asks for "Dbghelp.lib".
um="$B/xwin/xwin/sdk/lib/um/x86_64"
# A fresh NVMe has no SDK yet: let cargo-xwin download it before the build needs the alias.
# One download at a time: concurrent unpacks into the shared xwin cache fail ("unpack dir not empty").
[ -f "$um/dbghelp.lib" ] || flock "$B/xwin.lock" bash -c "[ -f '$um/dbghelp.lib' ] || cargo xwin env --target x86_64-pc-windows-msvc" >/dev/null 2>&1 || true
[ -f "$um/dbghelp.lib" ] && ln -sf dbghelp.lib "$um/Dbghelp.lib"
# The sccache server is a daemon: start it before taking a slot, or it inherits the slot's
# lock fd and holds that slot forever.
[ -n "${SARKO_INNER_WRAPPER:-}" ] && sccache --start-server >/dev/null 2>&1 9>&- || true
# Four build slots (owner, 2026-12-22): agent builds are incremental (one big crate + link,
# 1-2 cores each), so four fill 8 vCPU; RAM peaks ~6 GB per build of 32. Use 3 on a cold VM.
while :; do
  for i in 1 2 3 4; do exec 9>"$B/slot.$i"; flock -n 9 && break 2; done
  exec 9>&-; sleep 3
done
# mold links Linux (ELF) executables, build scripts included; lld-link (Windows) is untouched.
if command -v mold >/dev/null; then mold -run bash -c "$cmd"; else bash -c "$cmd"; fi
REMOTE
