#!/usr/bin/env bash
# One-time (and after every spot restart: idempotent) setup of the Linux build VM.
#   ssh sarko-linux 'bash -s' < scripts/linux-vm/setup.sh
# Ubuntu 24.04, 8 vCPU, 32 GB, local NVMe. Nothing on the VM is authoritative: the repo is
# cloned from GitHub (public), worktrees are recreated from pushed commits plus uploaded
# changes, and results are copied back to the Windows machine (tasks/build-vm.md).
set -euo pipefail
ROOT="${SARKO_VM_ROOT:-$HOME/sarko}"          # source: repo clone, worktrees, uploads (root disk)
BUILD="${SARKO_VM_BUILD:-/mnt/nvme/sarko}"     # build output and caches (local NVMe, erased on stop)
# The instance-store NVMe comes back blank after every stop: format and mount it if needed.
if ! mountpoint -q /mnt/nvme; then
  dev=$(lsblk -dpno NAME,MOUNTPOINT | awk '$2=="" && $1 ~ /nvme/ {print $1}' | while read -r d; do lsblk -no MOUNTPOINT "$d" | grep -q . || echo "$d"; done | head -1)
  [ -n "$dev" ] && { sudo mkfs.ext4 -q -F "$dev"; sudo mkdir -p /mnt/nvme; sudo mount -o noatime "$dev" /mnt/nvme; sudo chown "$USER:$USER" /mnt/nvme; }
fi
mkdir -p "$ROOT"/{wt,upload} "$BUILD"/{target,sccache,xwin}

echo "== packages"
export DEBIAN_FRONTEND=noninteractive
sudo apt-get update -qq
sudo apt-get install -y -qq \
  build-essential clang lld llvm pkg-config git curl python3 binutils m4 python3-venv \
  libfontconfig1 libfontconfig1-dev fontconfig fonts-liberation fonts-dejavu-core fonts-noto-core \
  fonts-noto-color-emoji fonts-noto-cjk mold sccache libdav1d-dev x11-apps imagemagick \
  xvfb libx11-6 libxcursor1 libxkbcommon0 libxkbcommon-x11-0 libxrandr2 libxi6 \
  libwayland-client0 libvulkan1 mesa-vulkan-drivers vulkan-tools \
  libasound2-dev exfatprogs gdb strace zstd rsync >/dev/null

echo "== rust (1.99.1; rust-toolchain.toml names the Windows host, so commands set RUSTUP_TOOLCHAIN)"
if ! command -v rustup >/dev/null; then
  curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain 1.99.1 >/dev/null
fi
. "$HOME/.cargo/env"
rustup toolchain install 1.99.1 --profile minimal >/dev/null
rustup target add --toolchain 1.99.1 x86_64-pc-windows-msvc >/dev/null

echo "== cargo-xwin and sccache (Windows MSVC cross builds; compile cache on the NVMe)"
command -v cargo-xwin >/dev/null || cargo +1.99.1 install --locked cargo-xwin >/dev/null
[ -n "${SARKO_VM_SCCACHE:-}" ] && { command -v sccache >/dev/null || cargo +1.99.1 install --locked sccache >/dev/null; }

echo "== repo"
if [ ! -d "$ROOT/repo/.git" ]; then
  git clone -q https://github.com/kabeer11000/sarko "$ROOT/repo"
fi
git -C "$ROOT/repo" fetch -q origin

echo "== versions"
rustc +1.99.1 --version; cargo xwin --version 2>/dev/null | head -1; clang --version | head -1
nproc; free -g | awk 'NR==2{print $2 " GB RAM"}'; df -h "$ROOT" | tail -1
df -h "$BUILD" | tail -1
echo "setup done: source $ROOT, builds $BUILD"
