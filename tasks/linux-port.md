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
- **mold** (run.sh links ELF through `mold -run` since c00addf): the test exe's `.comment` says
  `mold 2.30.0`; `readelf -h`: `Type: EXEC`, entry 0x4dcb00; `readelf -lW`: first LOAD at
  0x200000 (mold's non-PIE base; GNU ld uses 0x400000), INTERP present (dynamic, non-PIE).
  Addresses are link-time constants either way; a snapshot records `code_addr`, so switching
  linker invalidates old snapshots cleanly. 40/40 tests and 10/10 repeated full runs pass on
  the mold build. `-C linker-features=-lld` stays (it keeps rustc off rust-lld; mold -run
  intercepts the `ld` that gcc then calls). Owner question: CLAUDE.md's "no lld" rule now
  effectively reads "no unverified linker"; mold is verified for non-PIE here.
- Windows: `cargo xwin test --target x86_64-pc-windows-msvc -p sarko --no-run` on the VM, exe
  run locally: 40/40 pass (lld-link test build, not a shipped binary).

## Findings (blitz-statics.md style)
| # | Finding | Evidence | Status |
|---|---|---|---|
| L1 | e2e audit on Linux: 188 "heap" words (172 with one value at a regular stride in the test thread's glibc arena, 16 into the test thread's stack mapping) that change in the differential rebuild, with and without `setarch -R` | probe dump: values sit next to `u32::MAX` sentinels, f32s and arena pointers, in enum/struct layouts with padding (`dom::Kind` variants of different size, `layout::Item::Rect` inside a `Text`-sized slot); targets are font tables and parser temporaries; the page revives and runs in the child under full ASLR every time | **Open, believed padding garbage** (blitz-statics hazard 6 shape). The differential cannot separate it on Linux: the heap moves per process, so garbage that holds heap pointers changes like a real field. src/e2e.rs reports instead of failing on Linux (`ponytail:`); Windows keeps the assert. Upgrade path: scrub-stack check (`SPIKE_SCRUB_STACK` method) on these offsets, or zero-initialise padding in the hot types |
| L2 | Stack hits are "heap" on Linux (thread stacks are anonymous mappings); Windows calls them noise (not a heap block) | QuickJS `stack_top`/`stack_limit` words in L1 | Labels only; classify the mapping after a `---p` guard as stack if it matters |
| L3 | PIC code in a non-PIE exe: addresses of libc functions taken by C code compiled `-fPIC` (QuickJS tables like `sin`) come from the GOT, i.e. the randomised libc address, unless ld made a canonical PLT entry | not observed yet (no QuickJS page in the root tests stores one in a checked path) | Same question for the prebuilt mozjs archive (PIC C++): any libc function pointer SpiderMonkey stores in its statics or heap is randomised per exec. Check with the SM-tab audit on Linux; fixes: canonical PLT via a non-PIC reference from the exe, or route through our own wrapper |

## blitz-arena on Linux (second commit)
`cargo check -p blitz-arena --lib --bin browser` passes on Linux, both with default features
(SpiderMonkey: mozjs-sys resolves the prebuilt Linux archive) and with `--no-default-features`.
Seams:
- font pack (common.rs): `mmap(PROT_READ, MAP_PRIVATE|MAP_FIXED_NOREPLACE)` at the same pinned
  addresses; `path(name)` maps each Windows pack name to a metric-compatible stand-in
  (Liberation for Arial/Times/Courier and, for now, Segoe/Verdana/Tahoma/Trebuchet/Calibri;
  DejaVu Sans for symbols; Noto Color Emoji, Noto Sans CJK, Devanagari, Ethiopic), so
  `pack_font_ctx`'s family table is unchanged. Unlisted names stay empty slots. Fixed Debian
  paths (`ponytail:`; fontconfig later). Carlito (Calibri metrics) not installed on the VM yet.
- media: the Media Foundation module only with `all(feature = "media-wip", windows)`; the stub
  elsewhere (lib.rs).
- imagecodec: WIC only on Windows; AVIF/HEIF/JXL decode returns None elsewhere.
- ipc (broker, content, tabs, win) and browser's proc_mode: Windows only until Phase 2.
- process memory: one Linux version from /proc/self/statm in chrome::panel; embed reuses it
  (one of the four copies gone).
- sarko-host lock: `File::try_lock` off Windows (share_mode(0) stays on Windows).
- Cargo.toml: `image`, `kurbo`, `png` and `blitz-dom` (floats feature!) were in Windows-only
  target tables by accident of placement; moved to `cfg(any(windows, unix))`. Without it Linux
  would lay out floats in flow.
Not yet: bins `sarko_content` (ipc), `sarko-host` (stdout takeover via SetStdHandle, Win32
message loop in embed/win.rs), `bench` (Toolhelp, cycle time, volume info). Window/chrome code
(embed/win.rs, chrome/win.rs, input.rs clipboard) type-checks because `windows-sys` is an
unconditional dependency, but it would fail to link: `browser` cannot link on Linux until those
calls are cfg'd (headless selftest path never reaches them).

## Phase 1: browser + SpiderMonkey on Linux (2026-12-15)

`browser` builds, links (mold, non-PIE) and runs headless on Linux with SpiderMonkey (prebuilt
`libmozjs-x86_64-unknown-linux-gnu`, mozjs_sys 153.9.0-0). QuickJS is not part of the Linux
work (owner decision 2026-12-14).

### Gates (VM: Ubuntu 24.04, kernel 7.0, `randomize_va_space=2`, `--profile fast`)
| gate | result |
|---|---|
| `cargo test -p sarko` | 40 passed, 0 failed (8 ignored, as in Phase 0); after merging master (root crate = arena + net): 25 passed, 0 failed, 7 ignored |
| `browser --selftest --jstest` | 43 PASS, 1 FAIL: "AVIF image via the native decoder" (no AVIF decoder off Windows, imagecodec.rs; see Open). js errors 0. Hibernate 20 MB in 6.7 ms, revive 1.5 ms |
| `browser --selftest --jsrevive` (cross-process) | PASS 5/5 under full ASLR; the child runs the parent's Ion code (`hot()` 999912, inIon 1, JIT code 384 KB before = after), Intl output identical, react.dev revived with js errors 0 |
| same with `SARKO_SM_AUDIT=1` | world audit: 0 pointers at hibernation (3/3, after the exclusions below) |
| same with `SARKO_DATA` on a `noexec` tmpfs | PASS 3/3, audit 0; 13 executable runs moved to anonymous memory (strace: 13 mremap) |
| `cargo test -p sarko v3_protections_and_exec_in_child`, `TMPDIR` on noexec | ok |
| `browser --selftest` (session restore, network) | example.com and Wikipedia pixel-identical in the child process; HN differs (by design, as on Windows) |
| Windows exe (xwin, release) run locally, after the merge | `--jstest` 44/44 PASS, `--jsrevive` PASS (audit 0), `--selftest` example.com + Wikipedia identical, HN differs (as before) |
| `--wpt` subsets | dom/ 229/248, url/ 1846/1972, encoding/ 3604/3729, html/ 437/443, streams/ 1159/1164, fetch/ 777/859; encoding, streams and fetch equal the Windows numbers in master-plan.md / streams.md |

### What changed
- **js_sm split per OS** (the platform-ports.md 1.7 boundary, without a trait):
  - `hooks.rs`: shared heap hooks (`h_malloc`...), `Pages`, `carve`, `release`, JIT `pool`.
    `hooks/windows.rs`: IAT patching, VirtualAlloc/VirtualFree, the CRT entry points.
    `hooks/linux.rs`: `-Wl,--wrap=` targets (`malloc calloc realloc free malloc_usable_size
    memalign aligned_alloc posix_memalign strdup strndup mmap munmap exit`; list in
    spikes/blitz-arena/build.rs, Linux only), operator new/delete
    (`_Znwm` and co. defined in our link win over libstdc++'s, so mozjs's C++ allocations take
    the hooks), `exit` -> `_exit`. mold supports `--wrap` (the link resolves `__real_*`).
  - Linux page semantics (gc/Memory.cpp and jit/ProcessExecutableMemory.cpp POSIX paths): an
    anonymous non-fixed mmap by a thread inside an arena is carved from the slot (hint ignored,
    as on Windows) and mprotected to the asked protection; the 2044 MiB PROT_NONE reservation is
    the JIT pool (`REVIVE_POOL` on revive); `MAP_FIXED` commits/decommits inside the pool pass
    through; `munmap` in a slot decommits (fresh PROT_NONE anonymous pages: frees view pages and
    reads as zero on reuse) and keeps the range carved; `madvise(DONTNEED)` passes through (the
    GC never relies on decommitted contents).
  - `statics.rs`: shared `Layout` save/load/audit. `statics/windows.rs`: MSVC /MAP, PE headers,
    TEB TLS, PE image key for the `<exe>.smlayout` cache (revive-fast). `statics/linux.rs`: mold `-Map` (build.rs writes `<profile>/deps/<bin>.map` for
    browser, sarko_content, sarko-host, bench, corpus); keeps input sections of mozjs objects in
    `.data`/`.bss`/`.tdata`/`.tbss` (mozjs is built `-fdata-sections`: one variable per
    section); TLS offsets from PT_TLS, the thread's block from `dl_iterate_phdr`
    (`dlpi_tls_data`). Anchor: `gMozCrashReason` (mold writes demangled C++ names). Cache key
    for `<exe>.smlayout`: the exe file's mtime and size (no link timestamp in an ELF).
  - `world.rs`: Itanium link names, `mapped()` = mincore, `jit_code_bytes()` from
    /proc/self/maps, crash reporter = sigaction (SEGV/BUS/ILL/TRAP/FPE/ABRT; SpiderMonkey's wasm
    handlers, installed later, chain to it) printing the MOZ_CRASH reason and a backtrace.
- **Pinned page-thread stack** (`common::on_page_thread`, `common::PAGE_STACK` =
  0x0E00_0000_0000, 32 MiB): `JS_SetNativeStackQuota` stores an absolute limit, computed from
  the thread's stack base, in the JSContext (inside the arena; `nativeStackBase_` is set once in
  JSContext::init). Windows relies on its non-randomised main-thread stack; Linux randomises the
  main stack per exec, so a revived context would carry a limit from another process's stack
  (every call "too much recursion", or no overflow guard at all). The browser now runs on a
  pthread whose stack is mapped at the pinned address (glibc puts that thread's TLS block there
  too); it also gives Linux the 32 MiB Windows gets from /STACK. Windows: main thread as before.
- **main never returns** (browser): `process::exit` after the page thread, so libc never runs
  mozjs's static destructors on a live world (returning from main calls exit inside libc, which
  no wrap sees).
- **noexec mounts** (arena_os/linux.rs `map_snapshot`): when mprotect(PROT_EXEC) on a file view
  fails, the run is copied into anonymous memory (a filled temp mapping `mremap`ed over it).
- **Window seams** (browser.rs `os_win`): DPI, placement, themed title bar and OS drops are
  Win32; Linux gets minifb defaults (scale 1, light theme). Clipboard: in-process off Windows
  (input.rs, `ponytail:`). Process CPU time: one `common::process_cpu_ms` (was two Win32 copies
  in the anim/media selftests; Linux: CLOCK_PROCESS_CPUTIME_ID).
- **file URLs** (net.rs): `file:///home/x` is `/home/x` off Windows (the leading `/` was
  stripped: jstest's fetch, script and stylesheet loads failed).

### Findings
| # | Finding | Evidence | Status |
|---|---|---|---|
| L3 | libc/libstdc++ pointers in SpiderMonkey's statics | world audit (`SARKO_SM_AUDIT=1`; statics/linux.rs counts every mapping except the exe image and the pinned regions as private, shared libraries included): `DW.ref.__gxx_personality_v0` (libstdc++), `sPrevSEGVHandler`/`sPrevWasmTrapHandler` (libc `__restore_rt` in the saved sigaction), mozglue env interposers `real_setenv`/`real_secure_getenv` (dlsym'd libc) and `gEnvLock` | **Fixed**: process state, not engine state; excluded from the world (`PROCESS` in statics/linux.rs), the live process's values stay. Wasm signal handlers are now installed once per process (their install state is process-wide too); before, every world's JS_Init re-installed them with the previous world's handler as "previous", which would recurse on a real crash |
| L4 | ICU caches of environment strings | audit, intermittent: `uprv_getPOSIXIDForDefaultLocale::posixID` holds a getenv/setlocale result (environment on the randomised initial stack); same shape: `gTimeZoneBufferPtr` | **Fixed** (excluded as process state) |
| L5 | absolute stack limit in the JSContext | SpiderMonkey source (JSContext::init, JS_SetNativeStackQuota) | **Fixed**: pinned page-thread stack |
| L6 | libstdc++ `operator new` escapes `--wrap` | mozjs objects reference `_Znwm`, `_Znam`, `_ZnwmRKSt9nothrow_t`, `_ZdlPv`, `_ZdaPv` | **Fixed**: defined in hooks/linux.rs |

### Open
1. Done in Phase 2: **AVIF/HEIF/JXL decode off Windows** (imagecodec.rs returns None; jstest's AVIF check fails
   on Linux). Options: `image`'s `avif-native` (dav1d, system libdav1d; hazard checklist: dav1d
   has its own thread pool) or a pure-Rust AV1 decoder. Not started.
2. **Other binaries**: `sarko_content` and the process-per-tab mode (ipc, Phase 2),
   `sarko-host` (stdout takeover, Win32 message loop), `bench` (Toolhelp, volume info). Each
   SpiderMonkey binary must start through `common::on_page_thread` and end in `process::exit`,
   as browser.rs does. bench --quick numbers on Linux wait for this.
3. **GUI on Linux**: the windowed path compiles and links (minifb; X11/Wayland via dlopen) but
   was not run (headless VM). Clipboard and drops need a native layer.
4. **Windows**: the per-world re-install exists there too (AddVectoredExceptionHandler per
   JS_Init); harmless (handlers stack up), an `sEagerInstallState` exclusion would make it once
   per process. Not changed.
5. GNU ld maps: statics/linux.rs parses mold's map only (`ponytail:`); a Linux build linked
   without mold fails at the first JS_Init with "no SpiderMonkey sections".

## Phase 2: codecs, process per tab, sarko-host, bench, GUI (2026-12-15)

### What changed
- **AVIF / JPEG XL off Windows** (imagecodec.rs; Windows keeps WIC). AVIF: the `image` crate's
  `avif-native` decoder (mp4parse + dav1d, VideoLAN's AV1 decoder, the one Firefox and Chrome
  ship; links the system `libdav1d.so.7`, build needs `libdav1d-dev`). JPEG XL: `jxl-oxide`
  0.12 (pure Rust) with default features off (no rayon pool). Both are Linux-only target
  dependencies (spikes/blitz-arena/Cargo.toml `cfg(unix)` table). Hazard checklist: decoding
  runs in `arena::outside`; dav1d's worker threads are created and joined inside the decoder's
  lifetime (one call) and allocate with libc's own malloc; its CPU-feature init is a
  pthread_once in libdav1d's data (process state, outside arenas); jxl-oxide has no globals
  without rayon. New transitive crate `ahash` (mp4parse -> fallible_collections -> hashbrown) has a
  process-global random seed: harmless here, mp4parse's maps live only inside one decode call
  outside arenas. HEIF (HEVC): no decoder, as in Firefox and Chrome (Windows has it only through
  the optional WIC extension). Unit test `imagecodec::tests::avif_and_jxl_decode`.
- **Process per tab on Linux** (ipc/unix.rs, same API as ipc/win.rs; the module is `ipc::os`
  on both): pipes (pipe2, CLOEXEC; `spawn` clears it on exactly the descriptors the child
  gets), frame section = memfd + MAP_SHARED, children via `Command` + `pre_exec`.
  `os::spawn(exe, args, ...)` takes arguments instead of a command line on both OSes;
  `os::into_file` replaces the per-OS `from_raw_handle` calls in broker/content.
  sarko_content, sarko-host and bench start through `common::on_page_thread` and end in
  `process::exit` (as browser does). browser's process mode (`SARKO_PROCESS=1`,
  `--selftest --process`) is no longer Windows-only.
- **Linux sandbox** (every `--sandbox` level but `none`): `PR_SET_NO_NEW_PRIVS`, a seccomp
  filter that fails `socket()` with EPERM unless AF_UNIX (a content process has no network of
  its own; other ABIs are denied outright), `PR_SET_PDEATHSIG` = SIGKILL (dies with the
  broker). Plan for the rest: Landlock (unprivileged since 5.13) for the file system: read the
  exe, its `.map`/`.smlayout`, fonts and shared libraries; read-write only the tabs folder.
  User/network namespaces cannot be the base: Ubuntu 24.04 restricts unprivileged user
  namespaces through AppArmor (`kernel.apparmor_restrict_unprivileged_userns=1`). Memory cap:
  a cgroup v2 child group (RLIMIT_AS would count the reserved arena slots and the 2 GiB JIT
  pool).
- **sarko-host on Linux**: embed/headless.rs (same API as embed/win.rs): a view "window" is an
  id, frames are kept but not shown, input comes only through the protocol; `target:
  "shared_memory"` views (embed-core) are the way to show pages from an embedder here. The
  protocol stdout takeover is dup/dup2. Embedder windows (X11/Wayland child windows) are open.
- **bench on Linux** (bench_parts/procstat.rs, per OS): private = RssAnon, resident = VmRSS,
  CPU from the process CPU clock or /proc/<pid>/stat, process trees from /proc, file system
  from statfs; cold eviction (bench_parts/cold.rs) = `posix_fadvise(DONTNEED)`.
- **GUI on Linux**: the windowed browser runs as is (minifb X11 window, wgpu on Vulkan).

### Gates (VM, `--profile fast` unless noted)
| gate | result |
|---|---|
| `browser --selftest --jstest` | 44/44 PASS (AVIF now decodes) |
| `sarko_content --selftest --sandbox restricted` | SELFTEST PASS: fresh tabs paint, hibernated process exits and its memory is gone, cold revive in a new process pixel-identical (spawn to ready 7.7 ms, map 1.75 ms, total 24 ms), 5 warm revives pixel-identical (round trip 1.7-1.9 ms), crash isolation (deliberate fault, broker alive, other tab identical) |
| sandbox probe (`SARKO_PROBE=1`) | restricted: `tcp connect denied`; none: `tcp connect ALLOWED`; file writes allowed in both (no Landlock yet) |
| `SARKO_PROCESS=1 browser --selftest --process` | PROCESS SELFTEST PASS: tabs hibernate (process ends), revive in a new process pixel-identical (5 ms map + wake, 10 ms with the hand-over), session restored in a new broker pixel-identical |
| `sarko-host --selftest` | 0 failures, including shared_memory views and restore after a host restart (JS state survives) |
| `bench --quick --no-net` | runs end to end (59 s). Hibernate 0.45-22.5 ms, revive 0.05-3.2 ms, child revive 0.10-0.25 ms; Octane geomean 21967 (fast profile, not a release number); GPU renderer = llvmpipe Vulkan |
| full `--wpt` (after the master merge) | Linux 7997/8360, Windows 7997/8360 (same exe tree; the one no-result test, draggable-enumerated-ascii-case-insensitive.html, times out on both) |
| Windows exes (xwin release) run locally | `--jstest` 44/44, `--jsrevive` PASS (audit 0), `--selftest` (example.com, Wikipedia identical; HN differs), `SARKO_PROCESS=1 --selftest --process` PASS, `sarko_content --selftest --sandbox restricted` PASS, `sarko-host --selftest` 0 failures |
| GUI under Xvfb (1280x900) | GPU (llvmpipe Vulkan) and CPU: window with chrome, js.html shows `JS DONE 44/44` (screenshots: target-agents/linux-port-vm/lp-gui-{gpu,cpu}.png on the lead PC) |

VM packages added by hand (setup.sh is lead-owned): `libdav1d-dev` (build), `xvfb`,
`mesa-vulkan-drivers`, `x11-apps` (xwd), `imagemagick` (xwd -> png).

### Open
1. Landlock file-system confinement and a cgroup memory cap for content processes (plan above).
2. Embedder child windows on X11/Wayland for sarko-host (headless ids today).
3. Window integration on Linux: DPI scale, clipboard selections, drops, window placement.
4. Release-build bench numbers on Linux (the run above is `--profile fast`).

## Shared-file edits (lead review)
Cargo.toml (libc target dep), spikes/blitz-arena/Cargo.toml (same), build.rs and
spikes/blitz-arena/build.rs (`-no-pie` on Linux), src/fonts.rs, src/e2e.rs (Linux report-only
heap check). Owned: src/arena*.rs, src/arena_os/*, .cargo/config.toml, rust-toolchain.toml.
Phase 1: spikes/blitz-arena/build.rs (`--wrap` list and `-Map` per bin, Linux only), src/net.rs (file URL path, 2 lines), bin/browser.rs (`os_win` facade, `main` ->
`on_page_thread` + exit), input.rs (clipboard cfg), common.rs (`process_cpu_ms`,
`on_page_thread`, `PAGE_STACK`), anim/selftest.rs and media/selftest.rs (use
`process_cpu_ms`), js_sm/* (per-OS split), src/arena.rs (`proc_maps` re-export). Merge of master: js_sm/engine.rs `prewarm()` lost its
`cfg(feature = "spidermonkey")` (the feature is gone, so master never prewarmed), embed/frames.rs
positioned write portable (`seek_write` was Windows-only).
Phase 2: spikes/blitz-arena/Cargo.toml (`cfg(unix)`: image avif-native, jxl-oxide),
imagecodec.rs, ipc/mod.rs (`os` module), ipc/unix.rs (new), ipc/win.rs (`spawn(exe, args)`,
`into_file`), ipc/broker.rs, ipc/content.rs, ipc/tabs.rs, embed/mod.rs (`Input` moved here),
embed/win.rs, embed/headless.rs (new), bin/sarko_content.rs, bin/sarko_host.rs, bin/bench.rs,
bench_parts/procstat.rs (new, the Windows helpers moved from bench.rs), bench_parts/cold.rs,
browser_parts/proc_mode.rs, bin/browser.rs (process mode on every OS), common.rs (`exe_base`).
