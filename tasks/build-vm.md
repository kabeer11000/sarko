# Remote build VM

Purpose: take Rust builds off the local machine (E: is a spinning HDD; many parallel builds
thrash it). The VM has an SSD and no contention, but only 4 vCPU, so it hosts at most 2 agents'
builds at a time comfortably; more agents can share it when their builds are spread out.

- Windows Server 2022, 4 vCPU, 32 GB RAM; C: network disk (toolchain, repo clone), D: local
  temporary SSD (~150 GB: worktrees, targets, sccache). Defender excludes C:\sarko, D:\sarko and
  the compiler processes.
- SSH host alias `sarko-vm` in `~/.ssh/config` (key file `~/.ssh/azure_buildvm`, user from the
  owner; credentials are never committed or written to task files).
- Toolchain (scripts/vm-setup.ps1, re-runnable): rustup with 1.99.1-x86_64-pc-windows-msvc (the
  default via rust-toolchain.toml, needs VS 2022 Build Tools) and 1.99.1-x86_64-pc-windows-gnu,
  WinLibs gcc 16 (UCRT) at C:\sarko\tools\mingw64, repo clone at C:\sarko\repo.

## Availability
**Off since 2026-12-14 01:00 (+05:00); return date unknown -- ask the owner.** All builds are
local until then (one build queue, run by the lead).

Five VMs (see scripts/vm-hosts and the `sarko-vm1`..`sarko-vm5` aliases): South India, East Asia,
Israel Central, Korea Central, Sweden Central; same spec. They are available until
2026-12-14 01:00 (+05:00). vm-build.sh refuses new remote work from 00:45; agents then build
locally. D: (local temporary SSD) is wiped when a VM is deallocated: worktrees, targets and the
compile cache there are rebuildable; nothing authoritative lives on the VMs.

## Using it from a worktree
```
cd E:/Software/sarko-wt/<stream>
bash ../../sarko/scripts/vm-build.sh <stream> cargo check -p blitz-arena --release --bin browser
bash ../../sarko/scripts/vm-build.sh <stream> 'cargo build -p blitz-arena --profile fast --bin browser; & C:\sarko\target\<stream>\fast\browser.exe --selftest'
```
- Uploads only files changed relative to the worktree's base commit (the base must be pushed to
  origin; the lead pushes `integration` after each merge). Round trip ~20 s plus build time.
- The command runs in PowerShell on the VM in C:\sarko\wt\<stream> with
  CARGO_TARGET_DIR=C:\sarko\target\<stream> and 4 jobs.
- No GPU on the VM: GPU-specific checks run locally; headless selftests (CPU/legacy render path)
  run fine there. Edge is not installed on the VM.
- Snapshot timings measured on the VM are SSD numbers; label them as such.

## Assignment
Streams on the VM: jsengine, forms, webcomponents, networking, firstload, webapis (network-heavy,
no GPU/Edge/codec needs). Local: media (Media Foundation codecs), render (GPU), csseffects (Edge
pixel comparisons), interaction, process. The VM's IP is in India (Azure South India); sites may
answer differently than from the owner's network.

## Linux build VM (from 2026-12-14): the main build machine
Ubuntu 24.04, 8 vCPU, 32 GB RAM, local NVMe, **spot**: it can disappear at any time, so
nothing authoritative lives there. The repo is cloned from GitHub (public); worktrees are
recreated from pushed commits plus uploaded local changes; results come back with `--get`.
- Setup (also after every spot restart, idempotent): `ssh sarko-linux 'bash -s' < scripts/linux-vm/setup.sh`
  (packages, Rust 1.99.1 + the x86_64-pc-windows-msvc target, cargo-xwin, sccache, the clone).
- Run: `scripts/linux-vm/run.sh <stream> <command>` from the local worktree. HEAD must be
  pushed; uncommitted changes are uploaded and CRLF-normalized. CARGO_TARGET_DIR is
  ~/sarko/target/<stream>, 4 jobs per build (two builds at once on 8 vCPU), sccache on.
- SSH alias `sarko-linux` in ~/.ssh/config (address and key from the owner; never committed).

### Who builds what
| work | where |
|------|-------|
| cargo check / clippy / unit tests of portable crates | VM |
| Linux builds, Linux gates (once the port runs: tasks/platform-ports.md) | VM |
| Windows release builds (cross, cargo-xwin) once validated (below) | VM, exe + map copied back |
| Windows test runs: GPU, Media Foundation, SpiderMonkey selftests, WPT, preview, releases | local |
| quick one-off Windows builds while the VM is off | local (target-agents/lead) |
Tests and conformance suites (selftests, jstest, WPT, test262) run on **both** OSes once the
Linux build runs; results are reported per OS.

### Validating Windows cross builds (first VM session)
CLAUDE.md forbids lld because its no-ASLR handling was unverified, and cargo-xwin links with
lld-link. Before any shipped binary comes from the VM:
1. `run.sh lead 'cargo xwin build --target x86_64-pc-windows-msvc -p blitz-arena --release --bin browser'`
   (the [target.x86_64-pc-windows-msvc] rustflags pass /DYNAMICBASE:NO /HIGHENTROPYVA:NO
   /STACK /MAP to lld-link). mozjs-sys must find its prebuilt MSVC archive; if it tries to
   build SpiderMonkey from source, point MOZJS_ARCHIVE at the archive.
2. `llvm-readobj --file-headers browser.exe`: DllCharacteristics without DYNAMIC_BASE and
   HIGH_ENTROPY_VA, ImageBase 0x140000000; compare with the local MSVC build.
3. lld-link writes its own map format (`Address Size Align Out In Symbol`), not MSVC's; the
   SpiderMonkey statics parser (spikes/blitz-arena/src/js_sm/statics.rs) needs a second format
   (address, symbol, owning object per line).
4. Copy exe + map back (`run.sh --get`), run every Windows gate locally, including
   cross-process revive and `--jsrevive`. Only then lift the lld rule for this target in
   CLAUDE.md (owner decision) and switch release builds to the VM.
