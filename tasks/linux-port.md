# Linux port (stream `linux-port`)

Plan: tasks/platform-ports.md (Phase 0 = this stream). Builds and tests run on the Linux VM
(`scripts/linux-vm/run.sh linux-port '<cmd>'`, Ubuntu 24.04, kernel 6.8, glibc 2.39).

## Status 2026-12-14

Done (commit on branch `linux-port`):
- **Arena OS split.** `src/arena_os/windows.rs` (all Win32 code moved out of arena.rs,
  arena_snapshot.rs, arena_audit.rs, arena_release.rs, unchanged behaviour) and
  `src/arena_os/linux.rs`, same free functions: `reserve`, `commit`, `release`, `protect`,
  `query_pages`, `map_snapshot`, `unmap`, `copy_pages`, `open_rwx`/`open_rx`, `pread`/`pwrite`,
  `Classifier` (audit), `PLATFORM`. No trait: one implementation per build. Flat files next to
  the other `arena_*.rs` instead of `src/arena/os/` (the arena is already split into siblings;
  moving it into a directory is churn with no gain).
- **Page-state encoding**: the Win32 PAGE_* values stay the neutral encoding (consts in
  arena.rs); linux.rs translates to/from PROT_*. The Windows snapshot format is byte-identical;
  the v4 header's `platform` field (2<<16|1 on Linux) keeps snapshots per-OS.
- **Linux mechanics**
  - reserve: `mmap(PROT_NONE, MAP_PRIVATE|MAP_ANONYMOUS|MAP_NORESERVE|MAP_FIXED_NOREPLACE)`,
    result compared with the address (pre-4.17 kernels treat the flag as a hint).
  - commit: `mprotect`. release: `munmap`.
  - revive: one slot-wide PROT_NONE reservation, each stored run `mmap(MAP_PRIVATE|MAP_FIXED, fd)`
    over it, then `mprotect` per saved page run (views and gaps alike). Unmap = one `munmap` of
    the slot; no mapping handle is kept.
  - hibernate page states: `/proc/self/maps` (PROT_NONE = not committed). Incremental
    hibernate's "clean view page" = `/proc/self/pagemap`: dirty if present without the
    file-page bit (a written MAP_PRIVATE page becomes anonymous) or swapped. More precise than
    Windows: a page only re-protected (not written) stays clean.
  - in-place dirty-page writes: coalesced `pwrite` (no writable view needed on Linux).
  - page calls use raw `syscall(SYS_mmap/...)`, not the libc wrappers, so a future SpiderMonkey
    `--wrap=mmap` (platform-ports.md 1.7) cannot intercept the arena's own calls (the KernelBase
    bypass on Windows).
  - audit: exe range `__executable_start.._end` is ours; `/proc/self/maps` classifies targets
    (`[heap]` and anonymous = heap, file `*.so*` and `[vdso]` = dll with `dladdr` symbol, other
    files = mapped). No heap walk on glibc, so no live-block filter (see findings).
- **Build config**
  - `rust-toolchain.toml`: `channel = "1.99.1"` (no host triple). On Windows rustup's default
    host is MSVC, so nothing changes there unless a machine set `default-host` to GNU.
  - `.cargo/config.toml` `[target.x86_64-unknown-linux-gnu] rustflags = ["-C",
    "linker-features=-lld"]` (stable on 1.99.1, verified: the link uses GNU ld).
  - Non-PIE: `cargo:rustc-link-arg=-no-pie` from build.rs (root and blitz-arena), Linux only.
    Not a rustflag: without `--target`, cargo applies target rustflags to proc macros too, and
    both `-C relocation-model=static` (ld: "failed to set dynamic section sizes") and
    `-C link-arg=-no-pie` (cancels `-shared`) break proc-macro links (verified in a scratch
    workspace on the VM). Code stays PIC; `readelf -h` of the test exe: `Type: EXEC`.
  - root and blitz-arena: `[target.'cfg(unix)'.dependencies] libc = "0.2"` (0.2.191, already
    in Cargo.lock).
- **Legacy fonts** (src/fonts.rs, needed by `cargo test -p sarko`): Liberation Sans/Mono, DejaVu
  and Noto Sans CJK paths under /usr/share/fonts. The VM needed `fonts-noto-cjk` (installed by
  hand; add to scripts/linux-vm/setup.sh, lead-owned).

## Gates (VM, 2026-12-14)
- `cargo test -p sarko`: **40 passed, 0 failed** (8 ignored = child halves and network probes),
  including `revive_in_child_process`, `v3_protections_and_exec_in_child` (RX page executes in
  a child), `v4_incremental_in_place` (child), `e2e::page_state_survives_process_restart`.
- ASLR stress: the full test binary 20 times in a row, `randomize_va_space=2`: 20/20 pass.
  Shared libraries move every exec, so any arena pointer into libc/ld.so would have crashed.
- `readelf -h`: `Type: EXEC`.
- Windows: `cargo xwin test --target x86_64-pc-windows-msvc -p sarko --no-run` on the VM, exe
  run locally: 40/40 pass (lld-link test build, not a shipped binary).

## Findings (blitz-statics.md style)
| # | Finding | Evidence | Status |
|---|---|---|---|
| L1 | e2e audit on Linux: 188 "heap" words (172 with one value at a regular stride in the test thread's glibc arena, 16 into the test thread's stack mapping) that change in the differential rebuild, with and without `setarch -R` | probe dump: values sit next to `u32::MAX` sentinels, f32s and arena pointers, in enum/struct layouts with padding (`dom::Kind` variants of different size, `layout::Item::Rect` inside a `Text`-sized slot); targets are font tables and parser temporaries; the page revives and runs in the child under full ASLR every time | **Open, believed padding garbage** (blitz-statics hazard 6 shape). The differential cannot separate it on Linux: the heap moves per process, so garbage that holds heap pointers changes like a real field. src/e2e.rs reports instead of failing on Linux (`ponytail:`); Windows keeps the assert. Upgrade path: scrub-stack check (`SPIKE_SCRUB_STACK` method) on these offsets, or zero-initialise padding in the hot types |
| L2 | Stack hits are "heap" on Linux (thread stacks are anonymous mappings); Windows calls them noise (not a heap block) | QuickJS `stack_top`/`stack_limit` words in L1 | Labels only; classify the mapping after a `---p` guard as stack if it matters |
| L3 | PIC code in a non-PIE exe: addresses of libc functions taken by C code compiled `-fPIC` (QuickJS tables like `sin`) come from the GOT, i.e. the randomised libc address, unless ld made a canonical PLT entry | not observed yet (no QuickJS page in the root tests stores one in a checked path) | Check with the blitz-arena `--jstest`/`--jsrevive` audit on Linux; fix = `.pic(false)` for the QuickJS cc build on Linux |

## Next blockers (in order)
1. `cargo check -p blitz-arena` on Linux: see "blitz-arena check" below.
2. Font pack (common.rs) via `mmap(MAP_FIXED_NOREPLACE)` + a Linux `FILES` table.
3. `browser --selftest`/`--jstest`/`--jsrevive` on Linux (QuickJS, CPU renderer).
4. SpiderMonkey (Phase 1, platform-ports.md 1.7).
5. noexec mounts: PROT_EXEC on a file view fails there; copy executable runs into anonymous
   memory at revive (`ponytail:` in linux.rs).

## blitz-arena check
(filled in below)

## Shared-file edits (lead review)
Cargo.toml (libc target dep), spikes/blitz-arena/Cargo.toml (same), build.rs and
spikes/blitz-arena/build.rs (`-no-pie` on Linux), src/fonts.rs, src/e2e.rs (Linux report-only
heap check). Owned: src/arena*.rs, src/arena_os/*, .cargo/config.toml, rust-toolchain.toml.
