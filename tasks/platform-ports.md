# Platform ports: Linux (x86_64, then aarch64) and macOS (arm64, x86_64)

## Status 2026-12-24 (read first; the 2026-12-14 plan below predates it)
- Owner goal: run reliably on Linux, macOS, iOS and Android, with ASLR on (tasks/aslr.md),
  and snapshots that survive reboots and months (aslr.md, last section).
- **Linux:** Phase 0 and 1 landed on 2026-12-15 (linux-port.md). Since then Windows-only code had
  crept into the browser binary. ba955de3 fixed that, and windows-sys is now a Windows-only
  dependency, so a Linux `cargo check` catches unguarded Win32 calls (they used to
  type-check and fail only at link).
  - From Windows: `. C:/sarko-build/xenv.sh;
    cargo check -p blitz-arena --target x86_64-unknown-linux-gnu --lib --bins`. The headers
    come from WSL; a fake pkg-config handles fontconfig and dav1d.
  - Windowing is minifb, which supports X11 and Wayland, and the GPU surface goes through
    raw-window-handle, so the windowed browser should work. Not yet run on Linux.
- **CI** (.github/workflows/platforms.yml, owner-approved 2026-12-24):
  - Linux builds and runs `cargo test -p sarko` and the jstest, jsrevive and selftest gates.
  - macOS, iOS and Android jobs type-check only and are allowed to fail until their ports land.
- **Facts that shape the remaining ports:**
  - mozjs 153.9.0-1 ships prebuilt archives for aarch64/x86_64 apple-darwin and
    aarch64/x86_64/armv7 android, **but not iOS**. iOS needs a SpiderMonkey source build
    without JIT (iOS forbids JIT outside BrowserEngineKit).
  - **Page size:** Apple Silicon and iOS use 16 KB pages, and Android 15+ requires apps to
    work with 16 KB pages. `PAGE = 4096` in arena.rs (the snapshot page table and mprotect
    granularity) must become 16 KB on those targets. The header's page_size field already
    keeps snapshots apart.
  - **PIE everywhere except Linux:** macOS arm64, iOS and Android executables and .so files are
    always position-independent, so those ports depend on the rebase work in aslr.md.
  - **Interposing malloc:** GNU `--wrap` (js_sm/hooks/linux.rs) does not exist in ld64.
    - macOS: define malloc and friends in the exe (the static mozjs archive binds to them at
      link time) and reach the system allocator through `malloc_default_zone()`.
    - Android: lld supports `--wrap`.
  - **Windows on mobile:** minifb has no Android or iOS backend. Mobile needs a native
    surface: android-activity / NativeActivity, and UIKit through a small Swift or ObjC
    host. Both are raw-window-handle compatible.
  - **Mobile arena addresses:** BASE 0x1000_0000_0000 and the font pack at 0x0F00_0000_0000 do
    not fit iOS or 39-bit Android address spaces. Make these per-target constants.
- **CI port type-checks after 98ff99ae** (dav1d named without pkg-config), run 51593112998:
  - macOS reaches our code: no `arena_os`/`ipc::os` module for macOS (113x E0433 `os`), Linux
    libc calls in ipc/unix.rs (memfd_create, prctl, pipe2, SOCK_CLOEXEC, MAP_FIXED_NOREPLACE,
    PR_SET_PDEATHSIG), `linux_sandbox` and `arena::proc_maps` referenced off Linux. That is the
    macOS port proper (arena_os/macos.rs, a Darwin ipc os layer).
  - iOS and Android stop in wayland-backend / wayland-cursor: minifb is an unconditional
    dependency and its unix backend pulls Wayland there. Mobile needs minifb behind
    `cfg(not(any(target_os = "android", target_os = "ios")))` plus the native surface shell
    (above); until then these jobs stop before our code.
- Order: Linux verified (CI, plus the build VM on owner login), then macOS (arena_os/macos.rs,
  hooks/macos.rs, statics via ld64 `-map`, 16 KB pages), then Android (PIE + rebase, NDK
  build, activity shell), then iOS (mozjs source build without JIT, app shell, small VA).

## macOS arena layer (2026-12-24, branch macos-arena)
- **Done:** `cargo test -p sarko` (arena, snapshots, cross-process revive) passes on GitHub
  macOS arm64 runners. CI job `macos-root` in platforms.yml runs it and must pass.
- **Layout:**
  - `src/arena_os/unix.rs`: the POSIX half shared by Linux and macOS. It holds reserve,
    commit, release, protect, the snapshot view mapping (`map_snapshot`, `unmap`), file I/O,
    `copy_pages`, prefetch, the empty module stubs, `Target` and `symbol`.
  - Each of linux.rs and macos.rs includes unix.rs as `unix`, re-exports it, and supplies the
    rest: the page calls, `RESERVE_FLAGS`, `to_anonymous`, `query_pages`, the image range and
    stamp, and the audit `Classifier`.
  - Linux behaviour is unchanged. linux.rs is now 221 lines, down from 416.
- **macOS specifics (macos.rs):**
  - Page calls go through libc, because Darwin has no stable syscall ABI.
  - `reserve` passes the address as a hint (there is no MAP_FIXED_NOREPLACE) and undoes a
    mapping that lands elsewhere.
  - Page states come from `mach_vm_region` (VM_REGION_BASIC_INFO_64). The libc crate does not
    bind it, so it is declared from libSystem. No new dependency.
  - `to_anonymous` copies the bytes out, maps fresh anonymous pages over the range with
    MAP_FIXED, copies them back and flushes the icache. There is no mremap on macOS.
  - The image range runs from `_mh_execute_header` to the end of the highest LC_SEGMENT_64
    (slide applied, __PAGEZERO skipped).
  - `image_stamp` and `file_stamp` fold LC_UUID with FNV-1a, the same fold as the Linux
    build-id (`unix::fnv1a`). `file_build_id_matches_running` passes.
  - `PLATFORM = 3 << 16 | 2` (macos, aarch64; section D). x86_64 macOS would be `| 1`.
  - The audit classifies a hit as dll (dladdr: dyld shared cache or a dylib), mapped
    (`proc_regionfilename`) or heap.
- **16 KiB pages:** `PAGE` in arena.rs is 16384 on `target_vendor = "apple"`. It drives the
  page table, run sizes, the snapshot page_size field and the protection granularity. The
  first page table covers ~250 MiB instead of 13 MiB, so `page_table_grows` puts an untouched
  256 MiB block in front.
- **W^X:** Apple arm64 refuses RWX pages outside MAP_JIT.
  - `unix::prot` maps the writable executable states to RW on Apple, so the rebase can patch
    JIT code and then put RX back.
  - Patched executable runs are flushed with `sys_icache_invalidate` (arena_rebase.rs).
  - Executable snapshot pages run in a child process (`v3_protections_and_exec_in_child`).
- **PIE rebase works:** every child revive rebases the exe range by its code_addr delta.
  Measured in `revive_in_child_process` on a macos-26 arm64 runner: 2 words patched in 19 us.
- **Measured CI cost:** ~1m50s to build the root crate tests cold (fast profile), seconds to
  run them.
- **Deliberate shortcuts (ponytail comments in the code):**
  - `query_pages` never reports clean pages, so an in-place hibernate rewrites every live page
    of the chunks it keeps. This is correct but not incremental, and the
    `v4_written_view_pages_are_dirty` clean asserts are skipped on macOS. Upgrade:
    mincore MINCORE_MODIFIED / MINCORE_COPIED per file-view page, checked on hardware.
  - `modules()` is empty, as on Linux (the shared cache slides per boot).
  - Prefetch uses Linux's 128 KiB steps; not measured on macOS.
  - No per-file cache eviction for the ignored cold-revive bench.
- **What remains for macOS:**
  - `hooks/macos.rs`: SpiderMonkey malloc interposition. ld64 has no `--wrap`: define malloc
    and friends in the exe and reach the system allocator through `malloc_default_zone()`.
    The arena's page calls use libc mmap here, so interposed mmap must leave them reachable.
  - Statics layout via ld64 `-map` (js_sm/statics).
  - A Darwin ipc os layer: ipc/unix.rs uses memfd_create, prctl, pipe2, SOCK_CLOEXEC,
    MAP_FIXED_NOREPLACE and PR_SET_PDEATHSIG.
  - MAP_JIT for SpiderMonkey's JIT pages.
  - The incremental dirty-page query (above).

Status 2026-12-14: plan only. Nothing here is implemented. Written from a read of the tree at
52f2155 (master). No build or test was run for this plan. Line numbers refer to that commit.
Anything marked **Assumption** has not been checked against source, docs or hardware and must
be confirmed by the step that depends on it.

Scope: Linux x86_64 first, then Linux aarch64. macOS gets a slot in the layout and a design, but
no work starts on it until the macOS spike (`spikes/macos-aslr/aslr_check.c`, tasks/macos-aslr.md)
has been run on real hardware.

Related: tasks/macos-aslr.md (macOS fixed-address research), tasks/snapshot-format.md,
tasks/blitz-statics.md, tasks/js-engine.md, tasks/process-model.md, tasks/embed.md,
tasks/code-health.md, tasks/build-vm.md.

---------------------------------------------------------------------------------------------

## 0. Findings that shape the whole plan

1. **`rust-toolchain.toml` pins a host triple** (`channel = "1.99.1-x86_64-pc-windows-msvc"`).
   On Linux rustup would try to install the Windows MSVC toolchain as the host. Phase 0
   blocker. Fix: `channel = "1.99.1"` (rustup on Windows defaults to the MSVC host anyway), or
   a `rustup override set 1.99.1` on the VM (a directory override beats the toolchain file).
   Recommendation: change the file; the comment already explains why MSVC is needed on Windows.
2. **The "no ASLR" invariant maps cleanly onto Linux, not onto macOS arm64.** Linux: link a
   non-PIE executable (`-C relocation-model=static`, `-no-pie`), image at its linked address in
   every process, exactly like `/DYNAMICBASE:NO`. macOS arm64: PIE is mandatory; the only
   cheap route is spawning content processes with `_POSIX_SPAWN_DISABLE_ASLR` (unverified on
   hardware) or a fork server (section 1.6).
3. **Linux is a stronger audit platform than Windows.** Windows randomises system DLL bases
   per boot (same in every process), so a leaked pointer into a DLL only breaks after a
   reboot. Linux randomises every shared library per exec, so any leaked pointer into libc,
   libstdc++, libm, libX11 or a driver breaks on the very next cross-process revive. Every
   existing cross-process test becomes a cross-boot test for free. Run them on Linux early.
4. **Rust >= 1.90 links with rust-lld by default on x86_64-unknown-linux-gnu** (stable opt
   out `-C linker-features=-lld`, see Sources). CLAUDE.md forbids lld until its no-ASLR handling
   is verified. On Linux the question becomes "does it produce an ET_EXEC at the linked
   address", which is easy to verify (`readelf -h`). Recommendation: opt out (bfd) for phase 0
   to keep the rule, then evaluate lld with the readelf gate (it links much faster).
5. **The snapshot format stores Win32 page-protection constants** (`PAGE_*`, arena.rs
   1010-1032 and the page table written at 865-870) and has no platform field. Snapshots must be
   OS-specific anyway (raw code pointers, ABI, page size), but the core snapshot code should not
   be: v4 adds a platform tag and page size to the header and stores a neutral protection
   encoding (section 1.4, section D).
6. **`src/arena.rs` is 1644 lines**, double the CLAUDE.md limit, and its Win32 layer is
   interleaved with the allocator, snapshot and audit code. The split already proposed in
   tasks/code-health.md (alloc / slots / snapshot / audit / win32 / tests) is the porting
   seam. Do the split on Windows first, with no behaviour change, before any Linux code.
7. **SpiderMonkey's statics capture needs three per-OS mechanisms**: import interception
   (IAT patching today), locating mozjs writable data and TLS (MSVC `/MAP` + PE headers +
   `gs:[0x58]` today), and suppressing C++ static destructors at exit (CRT `exit` hook). Linux:
   `-Wl,--wrap=` + a GNU ld map + `dl_iterate_phdr`'s `dlpi_tls_data`; macOS: a symbol-renamed
   mozjs archive (ld64 has no `--wrap`) + an ld64 map + TLV descriptors.
8. **On Linux, libstdc++ and libc allocate behind the wrap.** `operator new` lives in
   libstdc++.so and calls libc malloc internally; `--wrap` only rewrites references inside the
   linked objects. If mozjs data reachable from the arena is allocated by `operator new` or
   `strdup`, it lands on the glibc heap. Windows has the same shape (UCRT-internal malloc calls
   are not IAT-patched) and the audit is clean there, but this must be re-proved on Linux
   (`-static-libstdc++` or own `operator new` definitions are the fixes).
9. **Wayland and macOS cannot parent a window from another process.** The embedding protocol's
   `parent_hwnd` child-window model works on Win32 and X11 only. Shared-memory frame delivery
   (already planned as S2.3 "frame delivery", needed for Panes' offscreen mode) is the
   portable path and should become the default outside Win32/X11.
10. **Platform code is scattered and duplicated.** Four copies of "process memory"
    (render.rs 584-597, embed/mod.rs 279-282, chrome/panel.rs 91-95, ipc/win.rs `self_memory`),
    two copies of the QuickJS `cc` build (build.rs, spikes/blitz-arena/build.rs), hard-coded
    `.exe` names (proc_mode.rs 24, browser.rs 336), `WINDIR` font paths (common.rs 78,
    src/fonts.rs 23), `LOCALAPPDATA`/`USERPROFILE` data folders in five places, and
    `windows-sys` as an unconditional dependency (spikes/blitz-arena/Cargo.toml `[dependencies]`).
    One `platform` module per crate fixes all of these at once.

---------------------------------------------------------------------------------------------

## 1. Inventory: every platform dependency

Size: S = under a day, M = a few days, L = a week or more (lead working serially).

### 1.1 Arena (critical path)

Files: `src/arena.rs`, `src/arena_shared.rs`; included by spikes/blitz-arena/src/lib.rs
(`#[path = "../../../src/arena.rs"]`).

**Windows today**
- Address plan: `BASE = 0x1000_0000_0000` (16 TiB), `SLOT_SIZE = 4 GiB`, `MAX_SLOTS = 64`
  (arena.rs 23-26): slots span 0x1000_0000_0000 .. 0x1040_0000_0000. Font pack at
  0x0F00_0000_0000 (common.rs 11), 49 files x 32 MiB = ~1.5 GiB. Allocation granularity
  `GRAN = 64 KiB` (27), `PAGE = 4096` (40).
- Win32 layer (63-208): `VirtualAlloc`/`VirtualFree` resolved from KernelBase directly so the
  SpiderMonkey IAT hooks never see the arena's own page calls (84-124);
  `CreateFileMappingW`, `MapViewOfFileEx`, `VirtualQuery`, `VirtualProtect`, `GetModuleHandleW`,
  `GetModuleFileNameW`, `K32GetMappedFileNameW`, heap walking (`GetProcessHeaps`/`HeapWalk`,
  171-192).
- Reserve: `Arena::fresh` reserves the whole slot with `MEM_RESERVE` at the fixed address and
  fails if the address is taken (628-652). Commit: `commit_to` grows the committed prefix in
  1 MiB steps (241-256). `reserve_in` (arena_shared.rs 66) carves reserve-only ranges for
  engines (GC chunks, the 2 GiB JIT pool).
- Hibernate (`hibernate_to`, 834-881): `snapshot_layout` (1046-1113) walks the slot with
  `VirtualQuery`, records per-page state (0 = uncommitted, else the Win32 protection), stores
  only 64 KiB chunks that hold readable non-zero bytes outside free large blocks; file =
  chunks + table + footer. Header carries `build_id` (exe size + mtime, 594-609) and
  `code_addr` (address of a function, 611-616).
- Revive (`Hibernated::map`, 1219-1327): open with `GENERIC_READ|GENERIC_EXECUTE` (1125), one
  `PAGE_EXECUTE_WRITECOPY` mapping, one `FILE_MAP_COPY|FILE_MAP_EXECUTE` view per stored run at
  its address, separate reservations for gaps, then page states reapplied (`cow_form` for views,
  `private_form` for gap pages). Lazy paging and copy-on-write come from the OS.
- Global allocator routing: `Router` (465-490) routes `alloc` by the thread's `CURRENT` slot
  (thread_local, 436-442) and `dealloc`/`realloc` by address (`slot_of`). Portable as is.
- Audit (704-805): conservative scan; classifies targets with `VirtualQuery` region kind
  (image / mapped / private), names DLLs and nearest PE export (`nearest_export`, 961-998),
  checks heap hits against live heap block starts.
- Exe image: linked without ASLR via `.cargo/config.toml` (`/DYNAMICBASE:NO /HIGHENTROPYVA:NO`,
  plus `--disable-dynamicbase` for GNU). Snapshot validity = `build_id` + `code_addr` match.
- Statics arena slot 0: built by `engine::prewarm` (engine.rs 1104-1126) then sealed
  (`style::sarko_seal_statics(BASE, SLOT_SIZE)`). Pure Rust, deterministic, portable.
  Validity check is `statics_fp = statics.used()` (browser.rs 329, engine.rs 512-515).

**Linux design**
- Address plan: keep BASE, SLOT_SIZE, PACK_BASE. x86_64 user space is 47 bits (128 TiB). With a
  non-PIE exe, the image sits at 0x400000, the brk heap just above it, and the mmap base near
  0x7fxx_xxxx_xxxx going down; 15-16.25 TiB is free. aarch64: fine with 48-bit VA kernels
  (Ubuntu/Debian/Fedora defaults, **Assumption**); a 39-bit VA kernel (512 GiB, common on
  Raspberry Pi and Android-style configs) cannot host BASE at all. Startup check: try the slot 0
  reservation; on failure print "address space too small (VA bits)" and run without hibernation.
- Reserve: `mmap(addr, len, PROT_NONE, MAP_PRIVATE|MAP_ANONYMOUS|MAP_NORESERVE|MAP_FIXED_NOREPLACE)`
  (libc 0.2.191 exports `MAP_FIXED_NOREPLACE` for Linux: libc src/unix/linux_like/linux_l4re_shared.rs
  1335). Kernels before 4.17 treat the flag as a hint, so always compare the result with `addr`
  and `munmap` + error if different. Never plain `MAP_FIXED` for a fresh reservation (it would
  silently replace whatever is there).
- Commit: `mprotect(RW)` on the reserved range (pages materialise on first touch). Decommit:
  `mmap(addr, len, PROT_NONE, MAP_FIXED|MAP_PRIVATE|MAP_ANONYMOUS|MAP_NORESERVE)` over the range.
  This atomically replaces file-backed copy-on-write pages with zero pages. Do not use
  `madvise(MADV_DONTNEED)` on a revived range: on a `MAP_PRIVATE` file mapping it drops the
  private copy and the page reverts to the *file* contents, not to zero.
- Page states for hibernate: parse `/proc/self/maps` for the slot range once per hibernate
  (start, end, rwx). PROT_NONE = state 0. Committed-but-untouched pages read as zero (the shared
  zero page), so the existing zero-chunk skip works unchanged. Later optimisation:
  `/proc/self/pagemap` present/swapped bits to skip never-touched pages without reading them;
  soft-dirty bits or `PAGEMAP_SCAN` (6.7+) for incremental hibernate (tasks/snapshot-format.md
  "Future").
- Revive: one `PROT_NONE` reservation of the whole slot first, then
  `mmap(base+lo, hi-lo, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_FIXED, fd, file_off)` per stored
  run on top of our own reservation (MAP_FIXED is safe here: we own the range), then
  `mprotect` per page run to the saved protection; gap pages with a saved state get
  `mprotect`. Simpler than Windows: no piecewise reservations, and `Backing::View` needs no
  mapping handle; the fd can even be closed after mapping (the VMA keeps the file referenced).
  Unmap = one `munmap` of the slot.
- File semantics, three Linux hazards that Windows hides:
  1. A `MAP_PRIVATE` page that was never written shows later writes to the file, and a
     truncated file raises SIGBUS on access. Windows refuses to truncate a mapped file; Linux
     does not. Rule: never rewrite or truncate a snapshot that may be mapped; always write a
     new file and `rename` over (what `hibernate_inner` already does, 825-830). The broker path
     (`hibernate_to(File)`, content.rs 374-383) must hand out a fresh file, never an existing
     one. Add a test (section D).
  2. Executing revived JIT code needs `PROT_EXEC` on a file mapping. That fails with EPERM if the
     snapshot folder is on a `noexec` mount (common for /tmp, sometimes /home) or under an
     SELinux policy that denies execmod. Fallback: copy executable runs into anonymous memory
     at revive (JIT code is ~132 KB typical, js-engine.md measurements). Detect at startup.
  3. exFAT on Linux supports `mmap` (no sparse files, the v3 format already copes).
- Global allocator: unchanged. `System` is glibc malloc.
- Exe image without ASLR: `[target.x86_64-unknown-linux-gnu] rustflags = ["-C",
  "relocation-model=static", "-C", "link-arg=-no-pie", "-C", "linker-features=-lld", ...]`.
  **Assumption**: rustc passes `-no-pie` by itself when the relocation model is static; the
  explicit link-arg is harmless either way. Gate: `readelf -h browser` shows `Type: EXEC` and the
  entry point is identical across builds of the same commit. Rust's prebuilt std and the mozjs
  archive are PIC; linking PIC objects into a non-PIE exe is fine.
  Side effects of non-PIE worth knowing: function pointers to shared-library functions taken in
  exe code resolve to the exe's canonical PLT entry, and data objects of shared libraries that
  the exe references (for example libstdc++ vtables) get copy relocations into the exe's .bss.
  Both make more pointers stable than on a PIE build. Pointers that a shared library creates
  itself (libc FILE objects, locale data, getenv strings on the initial stack) stay randomised.
- Alternative considered: keep PIE and re-exec with `personality(ADDR_NO_RANDOMIZE)` (backlog
  line 42). It also fixes libraries and the stack, but only while every process loads the same
  libraries in the same order (GPU drivers do not), it can be blocked by hardened kernels or
  container seccomp profiles, and it hides real leaks into .so files. Use it only as a
  diagnostic (`setarch -R`) in the test plan, not as the mechanism.
- Build id: replace exe size + mtime with the ELF `.note.gnu.build-id` (`-Wl,--build-id`,
  default on most distros) read from our own image; keep `code_addr`. Same idea on Windows
  later (PE debug directory GUID) and macOS (`LC_UUID`).
- Audit on Linux: region classification from `/proc/self/maps` (path for file-backed regions,
  `[heap]`, `[stack]`, anonymous). The exe image range is "ours" (skip); any other file-backed
  executable mapping is "so" (the "dll" class); names and nearest symbol via `dladdr`.
  `heap_block_starts` has no glibc equivalent (no heap walk API). Use the existing differential
  confirmation (src/e2e.rs, blitz-statics.md hazard 7) as the only heap check on Linux; the
  brk heap of a non-PIE exe sits below 4 GiB exactly like the Windows heap, so small integers
  will collide the same way.
- Size: L (with the split). Risks: VA-bits on aarch64, noexec mounts, MAP_PRIVATE+truncate.

**macOS design** (do not start before the spike)
- Reserve: `mmap` with a hint and no `MAP_FIXED`, then check the result (macOS has no
  `MAP_FIXED_NOREPLACE`; `MAP_FIXED` replaces silently). `mach_vm_allocate(VM_FLAGS_FIXED)` is
  the strict alternative (tasks/macos-aslr.md); it is not in the libc crate (needs the `mach2`
  crate or a hand-declared extern).
- Page size: 16 KiB on arm64, 4 KiB on x86_64. `PAGE` must become the runtime page size;
  GRAN (64 KiB) stays a multiple of every page size we target (4K, 16K, 64K).
- Address plan: **Assumption** that 0x0F00..0x1040_0000_0000 is free in arm64 macOS user space
  (the arm64 malloc nano zone and dyld shared cache live elsewhere); aslr_check.c already maps at
  0x1000_0000_0000 and will confirm.
- JIT pages: on Apple Silicon executable memory must be code-signed or inside a `MAP_JIT` region
  (with the `com.apple.security.cs.allow-jit` entitlement under the hardened runtime), and W^X is
  toggled per thread with `pthread_jit_write_protect_np` (libc exports both: src/unix/bsd/apple/mod.rs
  3298, 4796). So revived JIT code cannot run from a file view: at revive, copy the executable
  runs into a `MAP_JIT|MAP_FIXED` anonymous mapping. **Unknown**: whether `MAP_JIT` combines with
  `MAP_FIXED` at an address we choose. If not, the JIT pool moves to a per-slot fixed region
  outside the slot, and the snapshot becomes multi-region (section D).
- Image address: section 1.6.
- Audit: `mach_vm_region_recurse` for region kinds, `dladdr` for names (tasks/macos-aslr.md).
- Size: L. Risks: everything in 1.6.

**Abstraction boundary**: `src/arena/os/` with one file per OS and the same free functions in
each (section B): `reserve_fixed`, `release`, `commit`, `decommit`, `protect`, `regions` (page
states for a range, in the neutral encoding), `map_file_cow`, `page_size`, `image_range`,
`build_id`, `classify` (audit target kind + name), `heap_block_starts` (Windows only; returns
None elsewhere). No trait: exactly one implementation per build.

### 1.2 Font pack (pinned region 0x0F00_0000_0000)

File: spikes/blitz-arena/src/common.rs 7-102 (`pack::map`, `FILES`, `pack_font_ctx`);
legacy engine src/fonts.rs 22-24.

- Windows: 49 Windows font files from `%WINDIR%\Fonts` mapped read-only at
  `PACK_BASE + i * 32 MiB` with `CreateFileMappingW`/`MapViewOfFileEx` (74-97); missing files keep
  their slot. Families and script fallbacks hard-coded to Windows names (Arial, Segoe UI,
  Consolas, YaHei, ...).
- Linux: `mmap(PROT_READ, MAP_PRIVATE|MAP_FIXED_NOREPLACE, fd)` at the same addresses. The file
  list becomes per OS. Two options:
  - (A, recommended) A Linux `FILES` table of metric-compatible free fonts resolved through
    fontconfig paths at startup: Liberation Sans/Serif/Mono (Arial, Times, Courier metrics),
    Carlito (Calibri), DejaVu (fallback, symbols), Noto Color Emoji, Noto Sans CJK, Noto Sans
    Devanagari/Bengali/... (per-script fallbacks). Index order stays append-only per OS.
  - (B) Ship a sarko font bundle in the repo/release. Identical pixels on every Linux machine
    and VM (good for gates), but adds tens of MB and licence bookkeeping.
  Recommendation: A for the product, plus the VM installs the same packages so gates are
  reproducible. Revisit B only if distro font drift breaks pixel gates.
- Hazard (also on Windows, worse on Linux): a font package upgrade replaces a file; the next
  process maps the new bytes at the old address while arena data (and slot 0) was built from the
  old ones. `statics_fp = statics.used()` does not catch a same-size change. Fix for all OSes:
  include a pack manifest hash (name, size, mtime, inode/file id per entry) in the statics
  fingerprint and the snapshot header. Also: files over 32 MiB are silently skipped (some Noto
  CJK builds are close); log it.
- macOS: same mechanism; files under /System/Library/Fonts and /System/Library/Fonts/Supplemental
  (Arial, Times New Roman, Courier New exist there; Helvetica/SF as system-ui). `.ttc` collections
  are already supported (msyh.ttc on Windows).
- fontique's `system` feature (vendor/fontique/Cargo.toml) pulls in yeslogic-fontconfig-sys on
  Linux even though sarko uses `system_fonts: false`. Either install libfontconfig1-dev or enable
  `fontconfig-dlopen`. Recommendation: `fontconfig-dlopen` (no build-time dependency; option A
  needs fontconfig at runtime anyway).
- Boundary: `common::pack` keeps the mapping code (calls `arena::os::map_file_readonly_fixed`);
  the file table and family assignment move to `platform::fonts` (one table per OS).
- Size: M. Risk: pixel differences vs Windows are expected; Linux gates compare Linux to Linux.

### 1.3 Global allocator, statics and hazards (portable, re-audit only)

- `Router`, `Arena::enter`, `outside`, user words, per-slot lock (arena_shared.rs): portable.
- blitz-statics.md hazards 1-7: all mechanisms are Rust-level (seal, frozen UA cache, counters,
  seed). Re-run the spike checks on Linux (`cargo run -p blitz-arena` spike, 18 checks) to
  prove it, because Linux randomises libraries per process (finding 3).
- New Linux-only items to check: glibc `getenv` returns pointers into the initial stack
  (randomised); `stderr`/`stdout` FILE pointers live in libc; libstdc++ objects. None may be
  reachable from an arena. The audit catches them as "so" or "stack".

### 1.4 Snapshot format

- Windows: v3 (tasks/snapshot-format.md), Win32 protections stored raw, no platform field,
  validity = magic + version + build_id + code_addr (read_info_from 1130-1184).
- All OSes: v4 (section D): header gains platform tag, page size, image base/slide, 16-byte
  build id, font pack hash; page table stores a neutral protection encoding translated by
  `arena::os`. Snapshots are tied to one build anyway, so a format bump needs no migration:
  old files fail the header check and the tab reloads from its URL (current behaviour).
- Size: S (after the split).

### 1.5 Exe image and the allow-list (invariant 2)

- Windows: exe at 0x140000000 (js-engine.md, "dumpbin: image base 0x140000000"); AppContainer
  relocates it anyway (process-model.md 177-184).
- Linux: non-PIE exe (1.1). Allow-list = exe image range from the program headers (or
  `__executable_start`/`_end`) + pinned regions (font pack, slot 0).
- macOS: 1.6.

### 1.6 macOS: making cross-process revive hold with mandatory PIE

Problem: Mach-O arm64 executables must be PIE and get a random slide per exec; arena data holds
vtable and function pointers into the image (Rust trait objects, Stylo, JSClass pointers in
SpiderMonkey, QuickJS function tables). Options:

| Option | How | Pros | Cons |
|---|---|---|---|
| A. Spawn without ASLR | content processes (and a re-exec of the browser itself) started with `posix_spawn` + private `_POSIX_SPAWN_DISABLE_ASLR` (0x0100); slide 0 | Same model as Windows/Linux; no engine changes | Private flag, unverified on arm64 macOS 15/26, unknown under hardened runtime/notarisation; weaker exploit mitigation in content processes |
| B. Fork server (zygote) | a long-lived ASLR'd zygote forks every content process; children share its slide; header records the slide; revive accepted when slide matches | Public APIs only; works on Linux too | Snapshots survive only as long as the zygote (browser restart = reload from URL); fork without exec is unsafe once CoreFoundation/Metal/ObjC are initialised, so the zygote must touch nothing but sarko core before forking |
| C. Rebase on revive | record the slide; on revive add the delta to every image pointer | Survives restarts | Needs an exact list of where image pointers live inside third-party engines; conservative scanning touches every page (kills lazy revive) and has false positives. Rejected in macos-aslr.md; still rejected |
| D. Keep image pointers out of arenas | indirection tables for function pointers | Principled | Impossible for compiler-generated vtables and SpiderMonkey internals. Rejected |
| E. Pinned code relocation table | map a second copy of the image at a fixed address | | Fights code signing and library validation. Rejected |
| F. Warm hibernation only | same-process revive (the image does not move within a process) | Works today with no tricks | No 0-RAM sleeping tabs (process per tab) and no session restore of live state |

Recommendation: A as the primary design (already in macos-aslr.md), B as the fallback if the
spike shows the flag is ignored on arm64 or breaks under the hardened runtime, F as the always
available degraded mode (detect slide != 0 at startup; disk revive across processes off; tabs
reload instead). The snapshot header records the image slide (or image base) so every mode can
refuse a mismatch cleanly. macOS x86_64: **Assumption** that non-PIE x86_64 executables still
run but `-no_pie` is deprecated in ld64; do not rely on it, use the arm64 design on both arches.
The dyld shared cache slide is per boot (**Assumption**), so pointers into system libraries stay
forbidden exactly as on Windows.

### 1.7 JS engines

**QuickJS** (csrc/shim.c, vendor/quickjs-ng, build.rs, spikes/blitz-arena/build.rs)
- shim.c includes `quickjs.c` and nothing Windows-specific (grep: no `_WIN32`); allocator hooks
  are `arena::js_malloc`... (arena.rs 512-542), portable.
- Both build.rs files define `WIN32_LEAN_AND_MEAN` and `_WIN32_WINNT` unconditionally (harmless on
  Linux) and add MSVC flags only for msvc. gcc or clang build it as is.
- DRY: the two `cc` builds are copies; make the spike's build.rs the only one or share a helper
  file (`#[path]` include of a `build_quickjs.rs`). Not a port blocker.
- Size: S. Phase 0 runs on QuickJS only.

**SpiderMonkey** (spikes/blitz-arena/src/js_sm/, mozjs =0.29.1, mozjs_sys 153.9.0-0)
- Prebuilt library: mozjs_sys build.rs downloads
  `https://github.com/servo/mozjs/releases/download/mozjs-sys-v{version}/libmozjs-{TARGET}.tar.gz`
  (build.rs `archive()` and `download_archive`), and falls back to building from source if the
  download fails. `MOZJS_ARCHIVE` may point at a local file or another base URL. All builds use
  `--disable-jemalloc` (makefile.cargo 7), so `js_malloc` is libc malloc on every OS; Linux
  archives are `strip --strip-debug`ed (symbol tables kept). **Assumption**: archives exist for
  x86_64-unknown-linux-gnu, aarch64-unknown-linux-gnu, aarch64-apple-darwin, x86_64-apple-darwin
  for this version; check with `curl -sfI` on the VM before Phase 1. A source build of mozjs is
  long (an hour or more on 4 vCPU, **Assumption**) and needs python3, clang, m4.
- Why the linker map: SpiderMonkey keeps process-global state (JS_Init state, helper-thread
  state, JIT pool bookkeeping, source cache) in the exe's writable data and in thread-locals.
  sarko runs one "world" per tab and swaps these bytes per tab switch, saving them into the
  arena at freeze (world.rs header, 1-14). To know which bytes belong to SpiderMonkey,
  statics.rs parses the MSVC `/MAP` (symbol, VA, owning object) and keeps every range whose
  owner is `libmozjs_sys-*`, `jsglue*` or `jsapi*` (statics.rs 28-30, 103-140), validates the map
  against a SpiderMonkey function's runtime address (anchor), finds `.data` from the PE headers
  (33-54), and the TLS block via `TEB.ThreadLocalStoragePointer` (`gs:[0x58]`) + `_tls_index`
  (~150-158).
- Linux replacement:
  - Data ranges: the ELF has no per-symbol owning object, so keep a linker map:
    `-Wl,-Map=<path>` per binary, emitted by spikes/blitz-arena/build.rs with
    `cargo:rustc-link-arg-bin=<bin>=-Wl,-Map=...` (a single `-Map` in rustflags would be
    overwritten by every binary). The GNU ld and lld map formats differ; the parser targets the
    linker we pin (bfd in Phase 1). Ranges to keep: `.data`, `.bss` (separate on ELF; MSVC merges
    .bss into .data, which is why statics.rs only reads `.data`), and `.tdata`/`.tbss` symbols
    from mozjs objects. Section addresses from our own program headers via
    `dl_iterate_phdr` (or `/proc/self/exe`).
  - TLS: `dl_iterate_phdr` gives `dlpi_tls_data` (this thread's TLS block of the module; libc
    0.2.191 has the field for Linux, linux_l4re_shared.rs 124) and the `PT_TLS` segment; TLS
    symbol values in the map are offsets into that segment. Works for x86_64 (variant II) and
    aarch64 (variant I) without inline asm.
  - Alternative (later, optional): a linker script `INSERT AFTER .data` that groups all mozjs
    `.data`/`.bss` input sections into one named output section, giving
    `__start_`/`__stop_` symbols and no map parsing at all (statics.rs notes the 80 MB map parse
    as a cost, js-engine.md 157-159). TLS cannot be split out this way (one PT_TLS), so the map
    stays for TLS unless the TLS symbols are few enough to hard-code. Do not start here.
  - Import interception (hooks.rs 1-11, 60-80, `patch_iat` ~319, `install` ~362): no IAT on
    ELF. Use `-Wl,--wrap=malloc,--wrap=calloc,--wrap=realloc,--wrap=free,--wrap=posix_memalign,
    --wrap=aligned_alloc,--wrap=memalign,--wrap=malloc_usable_size,--wrap=mmap,--wrap=munmap,
    --wrap=mprotect,--wrap=madvise,--wrap=exit` so references from every object of the link
    (mozjs, jsglue, other C) go to `__wrap_*`, which call `__real_*` when not in an arena: the
    same semantics as patching the exe's IAT on Windows. The `h_*` hook bodies are shared code;
    only `VirtualAlloc`/`VirtualFree` translate to `mmap`/`mprotect`/`munmap` (SpiderMonkey's
    gc/Memory.cpp and ProcessExecutableMemory.cpp use mmap with PROT_NONE reserve and
    MAP_FIXED commit/decommit on POSIX, **Assumption**, read the mozjs sources in the registry
    before writing the hooks). `_msize` becomes `malloc_usable_size` (Linux) / `malloc_size`
    (macOS).
  - Allocations that escape the wrap: libc-internal callers (`strdup`, `getline`) and
    libstdc++'s `operator new` call malloc inside the shared library. Options: link
    `-static-libstdc++` (then `operator new`'s malloc reference is inside the link and wrapped),
    or define `operator new/delete` in a small C++ file that forwards to the hooks. Decide after
    the first Linux audit of a SpiderMonkey tab shows whether any such pointer is reachable.
  - Exit: Linux's `__libc_start_main` calls `exit` from inside libc when `main` returns, which no
    wrap sees, and C++ destructors registered with `__cxa_atexit` would run on an adopted world.
    Every binary's `main` must end with `std::process::exit(code)` (Rust calls libc `exit` from
    our link, so `--wrap=exit` routes it to `_exit`). Put this in one helper.
  - Crash reporter (world.rs 273-300, `SetUnhandledExceptionFilter`): `sigaction` for SIGSEGV/
    SIGBUS that chains to SpiderMonkey's own handlers (it installs some for wasm/JIT faults).
  - `mapped()`/`jit_code_bytes()` (world.rs 65-72, 95-110) use `VirtualQuery`: route through
    `arena::os::regions`.
  - The saved world is inside the arena, so `Arena::audit` already scans it. On Linux this is
    the key test: any libc/ld.so pointer SpiderMonkey keeps in its statics (getenv strings,
    pthread internals, FILE pointers) shows up immediately (finding 3).
- macOS replacement: ld64 has no `--wrap`. Options: (a) rewrite the mozjs archive once
  (`llvm-objcopy --redefine-sym _malloc=_sarko_sm_malloc ...` on libjs_static.a, libjsglue.a,
  repacked and fed through `MOZJS_ARCHIVE`, which accepts a local path), or (b) fishhook-style
  rebinding of the main image's `__got` entries at runtime (closest to the Windows IAT patch,
  must cope with chained fixups and `__DATA_CONST` protection). Recommendation: (a), it is
  build-time, scoped to mozjs, and needs no runtime patching of a signed image. **Assumption**:
  llvm-objcopy supports `--redefine-sym` for Mach-O archives. Map: `ld -map <path>` (ld64 /
  ld-prime) lists "# Object files" and "# Symbols" with addresses; add the runtime slide
  (`_dyld_get_image_vmaddr_slide(0)`, libc apple/mod.rs 5051). TLS: Mach-O thread-locals are TLV
  descriptors in `__thread_vars`; the per-thread storage is allocated by dyld; call each mozjs
  descriptor's thunk to get the address on the current thread. JIT: `MAP_JIT` +
  `pthread_jit_write_protect_np` (per thread: the world swap must not straddle a W^X state).
- Boundary: `js_sm/os/{windows.rs, elf.rs, macho.rs}` implementing `install_hooks()`,
  `statics_layout(anchor)`, `tls_block()`, `install_crash_reporter()`; hooks bodies and world
  logic stay shared. Move `statics.rs`'s PE parsing into `windows.rs`.
- Size: L (Linux), L (macOS). Risks: prebuilt availability; escaping allocations; mozjs POSIX
  page-call sites not matching the wrap list; Octane parity.

### 1.8 Media (spikes/blitz-arena/src/media/)

- Windows: `player.rs` (810 lines) mixes the portable player core (Cmd/Shared state, A/V sync on
  the audio clock, frame queue, orphan timeout) with Media Foundation source reader, D3D11 hardware
  decode and WASAPI output (imports at 15-25); `mft.rs` (313) runs MF H.264/AAC MFTs for MSE.
  Portable already: `mod.rs` (ops 200-299, painting), `mse.rs` (179, SourceBuffer feeds),
  `fmp4.rs` (306, fragment parser), media.js. `selftest.rs` uses `GetProcessTimes` (58-59).
- Split first: `player.rs` -> `player.rs` (core, portable) + `backend/mf.rs` (current MF/D3D11/
  WASAPI code, with mft.rs moved under it). Interface between them, two traits because each has
  more than one implementation in one build over time: `Decoder` (open(Src) or feed coded samples
  -> decoded video frames BGRA/NV12 + float PCM, seek, flush) and `AudioOut` (start(rate,
  channels), write, clock()).
- Linux: decode with FFmpeg's libavcodec/libavformat loaded with `dlopen` at runtime (what
  Firefox does on Linux): sarko ships no codecs and inherits the distro's patent decisions
  (Fedora's ffmpeg-free lacks H.264; then playback reports canPlayType ""). VA-API through
  libavcodec's hwaccel later. Audio through `cpal` (ALSA backend; PipeWire and PulseAudio expose
  ALSA). Alternative: GStreamer (playbin), rejected for now: plugin availability varies more and
  its threading model is harder to keep outside arenas. Both are new dependencies: run the
  hazard checklist (they live on the player thread, outside arenas, so the main risk is a
  callback into page code).
- macOS: VideoToolbox (`VTDecompressionSession`) for H.264/HEVC (VP9 hardware on recent Apple
  Silicon, **Assumption**), AudioToolbox `AudioConverter` for AAC, libopus for Opus, CoreAudio
  through `cpal`. AVFoundation only if a whole-file player is simpler than our own demux.
- Demux for non-MSE URLs: MF's source reader demuxes MP4/WebM today. On Linux libavformat does
  it; on macOS AVFoundation or our own demuxers. Decide per phase; MSE (the YouTube path) needs
  only fmp4.rs + decoders.
- Size: L per OS. Risks: codec availability, A/V sync drift on cpal clocks.

### 1.9 Images (spikes/blitz-arena/src/imagecodec.rs)

- Windows: WIC per decode for AVIF/HEIF/JPEG XL (1-40), registered as
  `blitz_dom::SARKO_IMAGE_DECODER`; COM objects never outlive the call; pixels copied into the
  caller's arena. AVIF depends on the AV1 Video Extension being installed.
- Linux/macOS: keep `decode(bytes) -> Option<(w, h, rgba)>` and the sniff; implement with
  cross-platform crates: JPEG XL with `jxl-oxide` (pure Rust), AVIF with dav1d (`dav1d` crate,
  C library) or rav1d plus an ISO-BMFF parser. HEIF needs libheif + HEVC (patents); Chromium does
  not decode HEIF either, so skip it outside Windows/macOS. macOS: ImageIO decodes HEIF and
  (macOS 13+, **Assumption**) AVIF; JXL on macOS 14+ (**Assumption**).
- Recommendation: one cross-platform crate path used on every OS for AVIF and JXL (removes the
  Windows AV1-extension dependency too), WIC/ImageIO only for HEIF. Hazard check: dav1d spawns
  worker threads (set threads to 1 or decode outside arenas, which is already the case).
- Size: M.

### 1.10 Rendering, windowing, DPI, clipboard, cursors, IME

- Renderer (render.rs, render_fx.rs): vello 0.12 + wgpu 30 with a window surface from
  `raw-window-handle` (render.rs 193-210), offscreen GPU and CPU (vello_cpu) fallbacks. Backend
  order is Windows-only tuned (419-424); elsewhere `Backends::all()`. Linux: order `[VULKAN, GL]`
  (all backends load extra drivers, render-memory.md). macOS: `[METAL]`. gpu-render.md 111:
  "macOS/Linux untested; vello::util picks the first Rgba8/Bgra8 surface format". Process memory
  for tracing (584-597) is Windows-only with a `(0, 0)` stub: move to `platform::proc`.
- Windowing: `minifb` 0.29.1 (vendor/minifb, one sarko patch in os/windows/mod.rs 229 for wheel
  accumulation) already has X11 and Wayland (os/posix, features `x11`, `wayland`, `dlopen` by
  default) and macOS backends, and implements `HasWindowHandle`/`HasDisplayHandle` on each
  (os/posix/mod.rs 388, os/macos/mod.rs 287). Port the wheel patch to the posix and macOS
  backends (they may already accumulate; check).
- Win32-only chrome bits: chrome/win.rs (dark theme from the registry, DWM dark title bar, window
  placement via `Get/SetWindowPlacement`), anim/mod.rs 305-317 (reduced motion via
  `SystemParametersInfoW`, already cfg'd with a fallback), embed/win.rs `dpi_aware`/`dpi_scale`
  (155-167) used by browser.rs 350-426. Linux: dark theme from the
  `org.freedesktop.appearance color-scheme` portal setting or `GTK_THEME` (**Assumption**: read
  via `gsettings`/D-Bus, add later), placement saved from minifb's position/size, reduced motion
  false, DPI from `SARKO_SCALE`, else `Xft.dpi`/`GDK_SCALE` (X11) or the Wayland output scale
  (minifb does not expose it: **Unknown**). macOS: `NSApp.effectiveAppearance`, backing scale
  factor.
- Clipboard (input.rs 143-205): Win32 `OpenClipboard`/`SetClipboardData` with an owner HWND and a
  fake clipboard for tests. Linux/macOS: `arboard` crate (X11/Wayland/AppKit; not in the lock
  file yet, new dependency, hazard check: it runs a background thread on X11, outside arenas).
- Cursors: `minifb::CursorStyle` is cross-platform; browser.rs 281 has a Windows-specific note.
- IME: not implemented on any OS (input.rs 326 drops `Ime`). When it is, minifb has no IME
  support; that is the point to consider winit for the browser shell (open question E5).
- File dialog (forms/filedlg.rs 19-57): already cfg'd with a non-Windows fallback; Linux later
  via the XDG desktop portal (`org.freedesktop.portal.FileChooser`), macOS `NSOpenPanel`.
- Boundary: `platform::{theme, window, clipboard}` with per-OS files; minifb stays the window
  abstraction.
- Size: M (Linux window+GPU), M (macOS). Risk: Wayland DPI and decorations in minifb.

### 1.11 IPC, process model, sandbox (spikes/blitz-arena/src/ipc/)

- Windows: `ipc/win.rs` (594 lines) is already the seam: anonymous pipes (`pipe`, 229), a
  shared-memory frame section (`Section`, 254-275, `CreateFileMappingW(-1, ...)`), `spawn` with an
  explicit inherited-handle list and mitigation policy (312-360), sandbox levels None /
  restricted token + low integrity + job / AppContainer (285-300), `label_low`,
  `app_container_*`, `self_memory`, `quiet_crashes`. Handle numbers reach the child on the
  command line and become `File`s via `from_raw_handle` (content.rs 117-118, broker.rs 59-60).
  Wire format and messages (ipc/mod.rs) are portable.
- Linux:
  - Pipes: `pipe2(O_CLOEXEC)` or a `socketpair`; the child gets fds via `Command` +
    `pre_exec` `dup2` onto fixed numbers (3, 4, 5); `File::from_raw_fd`.
  - Frame section: `memfd_create` + `ftruncate` + `mmap(MAP_SHARED)`; seal the size
    (`F_SEAL_SHRINK|F_SEAL_GROW`) so a content process cannot truncate under the broker (SIGBUS).
  - Spawn: `posix_spawn` or `Command`; no ASLR concerns (non-PIE exe).
  - Sandbox (one level at a time, each measured like process-model.md "Sandbox findings"):
    `PR_SET_NO_NEW_PRIVS` + seccomp-bpf allowlist (must allow `mmap`/`mprotect` with PROT_EXEC for
    the JIT and revive, `madvise`, `futex`, `clone` for our worker threads), unprivileged user +
    network + PID + mount namespaces (`unshare`; disabled on some distros, e.g. Ubuntu 24.04's
    AppArmor restriction on unprivileged user namespaces, **Assumption**: needs a profile or a
    fallback), Landlock (5.13+) for file access (read: exe, fonts; read/write: the tab's snapshot
    folder), memory cap with `RLIMIT_DATA` (counts private writable mappings, not PROT_NONE
    reservations, so the 4 GiB slot and 2 GiB JIT pool reservations do not trip it;
    **Assumption**, verify) or a cgroup v2 `memory.max`. `RLIMIT_AS` is unusable (the reservations
    count). Crash isolation: `PR_SET_PDEATHSIG(SIGKILL)` in the child so it dies with the broker
    (the job object's kill-on-close).
  - Crates: `landlock` and a seccomp filter crate (`seccompiler`) or hand-built BPF; hazard check
    is trivial (broker/child setup, no arenas involved).
- macOS: pipes/socketpair, `shm_open` + immediate `shm_unlink` (or Mach memory entries) for the
  frame section, `posix_spawn` with `_POSIX_SPAWN_DISABLE_ASLR` (1.6), Seatbelt via
  `sandbox_init` with a custom profile (deprecated API, still what Chromium uses, **Assumption**),
  Mach ports only if file-descriptor passing over a socket is not enough.
- Boundary: `ipc/os/{windows.rs (today's win.rs), unix.rs (pipes, fd passing, memfd/shm,
  spawn), linux.rs (seccomp, namespaces, landlock), macos.rs (seatbelt, spawn flags)}` behind the
  same names win.rs exports today (`pipe`, `Section`, `spawn`, `Sandbox`, `Child`). The
  Sandbox enum gains OS-specific levels; keep `parse` accepting the Windows names.
- Paths: `sarko_content.exe` (proc_mode.rs 24, browser.rs 336) -> `format!("sarko_content{}",
  std::env::consts::EXE_SUFFIX)`. Tab folders under `USERPROFILE\AppData\LocalLow` (proc_mode.rs
  45-52, 356-358, sarko_content.rs 159-173) -> `platform::paths`.
- Size: M (IPC), L (sandbox). Risk: seccomp breaking SpiderMonkey's JIT or glibc's internals.

### 1.12 Networking, file paths, data folder

- src/net.rs: rustls with the bundled `webpki_roots` store (163), reqwest blocking + HTTP/2,
  explicit proxy only (192-220, no system proxy), cache and cookies are plain files (net/cache.rs,
  net/cookies.rs). All portable.
- Identity strings: `DEFAULT_USER_AGENT` says Windows NT 10.0 (net.rs 119),
  `sec-ch-ua-platform: "Windows"` (499), `navigator.platform` falls back to `'Win32'`
  (conform.js 28). Decide per platform (open question E4); keep the three in one place
  (`platform::ua` constants) so they cannot disagree.
- System trust store and system proxy: optional later (`rustls-native-certs`/
  `rustls-platform-verifier` are already in the registry; proxy from `http_proxy`/
  `https_proxy`/`no_proxy` env on Linux, SCDynamicStore on macOS). Not needed for the port.
- Data folder: `engine::data_dir` (engine.rs 1081-1088): `SARKO_DATA` else
  `%LOCALAPPDATA%\sarko-blitz`. Linux: `$XDG_DATA_HOME/sarko` (profile: cookies, IndexedDB,
  sessions) and snapshots under `$XDG_STATE_HOME/sarko` or the same folder (snapshots must not be
  on a noexec mount; `$XDG_CACHE_HOME` is fine too). macOS: `~/Library/Application Support/sarko`.
  sarko_host.rs 36 (`LOCALAPPDATA\sarko-host\<profile>`) and forms/nav.rs 465 (Downloads via
  `USERPROFILE`; Linux `xdg-user-dir DOWNLOAD` or `~/Downloads`) use the same helper.
- bench: Edge path (bench_parts/memory.rs 86), `GetVolumeInformationW` for the exFAT/NTFS label,
  `QueryProcessCycleTime`, Toolhelp process trees. Linux: `statfs` `f_type` for the filesystem,
  `/proc/self/stat` and `getrusage` for CPU, `/proc/<pid>/status` for memory, Chromium or Firefox
  as the comparison browser.
- Size: S-M.

### 1.13 Embedding (spikes/blitz-arena/src/embed/, bin/sarko_host.rs)

- Windows: protocol `create_view { parent_hwnd: u64, rect }` (protocol.rs 42); `embed/win.rs`
  (278) creates a `WS_CHILD` window per view parented to the embedder's HWND (cross-process
  parenting), paints frames with GDI, collects input from the window procedure, and runs the
  message loop (`pump`, `wait`, `wake` via thread messages, 237-265); `create_test_parent`.
  sarko_host.rs replaces the real stdout handle with `SetStdHandle` so stray prints cannot
  corrupt frames (54-60).
- Linux X11: cross-process parenting works (`XReparentWindow`/create a child of the embedder's
  XID); input via XInput on that window; frames via `XPutImage`/XShm. Electron exposes the native
  window as an XID on X11 (`getNativeWindowHandle`). Wayland: no cross-process subsurfaces;
  views must be delivered as shared-memory (later dmabuf) frames to the embedder, which composites
  them (Panes renders them in its own surface). That is S2.3 "frame delivery" (roadmap) and
  tasks/embed.md item 9 (offscreen mode).
- macOS: a child NSView across processes is not possible (tasks/embed.md item 10). Frames via
  IOSurface (shared GPU surface, `CALayer.contents` on the embedder side) or shared memory.
- Protocol change (versioned): `parent_window: { kind: "win32"|"x11"|"offscreen", id }`, keep
  `parent_hwnd` as an alias for v2 clients. Add `frame` events over a shared-memory ring for
  `offscreen`.
- Event loop: `win::pump/wait/wake` becomes `present::EventLoop` per presenter: Win32 messages,
  an X11 connection fd + `eventfd` wake, a plain condvar for offscreen.
- stdout takeover: `dup2(2, 1)` after `dup(1)`.
- Boundary: `embed/present/{win32.rs, x11.rs, offscreen.rs, (later) appkit.rs}` behind one
  `Presenter` trait. A trait is justified here: Linux needs X11 and offscreen in one build.
- Size: L. Risk: Panes on Wayland requires the offscreen path from day one.

### 1.14 Everything else found by grep

`windows_sys` users: anim/mod.rs, anim/selftest.rs (CPU times), bin/bench.rs, bin/browser_parts/
proc_mode.rs, bin/sarko_host.rs, chrome/panel.rs and chrome/win.rs, embed/mod.rs and embed/win.rs,
input.rs (clipboard), ipc/content.rs (`GetModuleHandleW` in the probe, 68), media/selftest.rs,
render.rs. `windows` crate: common.rs (pack), embed/mod.rs, forms/filedlg.rs, imagecodec.rs,
ipc/*, media/mft.rs, media/player.rs. `#[link(name = "kernel32")]`: common.rs, ipc/win.rs,
js_sm/{hooks,statics,world}.rs, main.rs (spike `kernelbase_words` diagnostic, 204-215), src/arena.rs.
`std::os::windows`: sarko_host.rs, common.rs, embed/mod.rs, ipc/{broker,content,win}.rs,
src/arena.rs. Existing `cfg(windows)` gates: forms/filedlg.rs, anim/mod.rs, render.rs only.

Build and scripts:
- `.cargo/config.toml`: only Windows target sections. Add Linux (and later macOS) sections.
- spikes/blitz-arena/Cargo.toml: `windows-sys` in `[dependencies]` (unconditional) and a second
  copy under `cfg(target_os = "windows")`; `windows`/`windows-core` under
  `cfg(target_os = "windows")` already. Merge into one `[target.'cfg(windows)'.dependencies]`;
  add `[target.'cfg(unix)'.dependencies] libc = "0.2"` (0.2.191 already in Cargo.lock).
  Root Cargo.toml has `png` under `cfg(windows)` (corpus tool), harmless.
- `media-wip` is a default feature and compiles Windows-only code: until the Linux backend
  exists, `lib.rs` must select the stub when `not(windows)` too
  (`#[cfg(all(feature = "media-wip", windows))]`).
- scripts/check.sh: `pick()` globs `.exe`; selftest strings are portable. Make the suffix a
  variable. scripts/release-alpha.sh: Windows packaging (zip via PowerShell, `.map` copy); Linux
  release = tar.gz with the binaries and their maps, later.
- Legacy root crate (src/main.rs, src/fonts.rs): `cargo test -p sarko` runs its tests and
  `fonts::tests::fallback_covers_symbols_and_cjk` loads fonts from `%WINDIR%\Fonts`. Give
  `font_dir()` a Linux candidate list (DejaVu/Noto) or `#[cfg_attr(not(windows), ignore)]` that
  one test. The e2e and arena tests are the ones that matter.

---------------------------------------------------------------------------------------------

## A. Phased roadmap

Every phase lands in compiling steps on master; the Windows gates (scripts/check.sh,
CLAUDE.md "Gates") must stay green after every step, and engine/arena steps need a Windows
`bench --quick` comparison (budgets in CLAUDE.md). "Linux gates" means the same commands run on
the Linux VM with `SARKO_DATA` on a scratch folder.

### Phase -1: seams on Windows (no behaviour change)
1. Split `src/arena.rs` into `src/arena/{mod.rs, alloc.rs, shared.rs, snapshot.rs, audit.rs,
   os/windows.rs, tests.rs}` (code-health.md proposal). Update the `#[path]` in lib.rs to
   `src/arena/mod.rs`.
2. Neutral page-state encoding in snapshot.rs (translation in os/windows.rs); header v4 fields
   (platform, page size, image base, build id, pack hash). Format bump: old snapshots reload
   from URL.
3. `spikes/blitz-arena/src/platform/` with `proc` (process memory, CPU times), `paths` (data
   dir, downloads, exe suffix), `fonts` (pack file table), `theme`, `clipboard` (moved from
   input.rs), `ua`. Replace the four process-memory copies and the scattered env lookups.
4. Cargo.toml: Windows deps under `cfg(windows)`; media stub for `not(windows)`;
   rust-toolchain.toml channel without the host triple.
5. Split media `player.rs` into core + `backend/mf.rs` (Decoder/AudioOut traits) when the media
   stream is next touched; not needed before Phase 4.
Exit gate: scripts/check.sh all pass on Windows; `bench --quick` within budget vs the last report;
`cargo check -p blitz-arena --target x86_64-unknown-linux-gnu --no-default-features` is *not*
required yet. Size: M-L.

### Phase 0: Linux x86_64, headless, QuickJS, CPU renderer
1. `src/arena/os/linux.rs` (+ `os/unix.rs` for what macOS will share: mmap reserve/commit/map,
   page size), font pack via mmap, Linux font table.
2. `.cargo/config.toml` Linux section: static relocation model, `-no-pie`,
   `-C linker-features=-lld`, 32 MiB main-thread stack (`-Wl,-z,stacksize` does not apply to the
   main thread on Linux: **Assumption**; run the page thread on a spawned thread with a 32 MiB
   stack or raise `ulimit -s` in the launcher; check what browser.rs does today).
3. cfg-gate the window-only code (chrome/win.rs, embed/win.rs, clipboard) so `browser` builds;
   window code may be `unimplemented!` stubs behind `cfg(not(windows))` until Phase 3, never
   reached by `--selftest`.
4. Build: `cargo build -p blitz-arena --profile fast --no-default-features --bin browser`.
Exit gates (Linux VM):
- `readelf -h target/.../browser` -> `Type: EXEC`.
- `cargo test -p sarko` all pass (arena tests incl. `revive_in_child_process`,
  `v3_protections_and_exec_in_child` ported to `os::protect`, e2e cross-process with differential
  heap confirmation).
- `browser --selftest`: "tab 0 pixels identical to parent: true" and "tab 2 ...: true".
- `browser --selftest --jstest`: all PASS, no FAIL (13 checks).
- `browser --selftest --jsrevive` (QuickJS): PASS.
- `browser --selftest --forms`, `--anim`, `--interaction`, `--chrome`: same results as Windows.
- New: the same selftests run 20 times in a row (libraries move every run) without a failure.
- Audit on the e2e page and on the selftest tabs: no "so" (shared library) hits; heap hits all
  rejected by the differential check.
Size: L.

### Phase 1: SpiderMonkey on Linux x86_64
1. Confirm the prebuilt archive URL exists (`curl -sfI`); else plan a source build on the VM.
2. `js_sm/os/elf.rs`: `--wrap` list in build.rs link args for the SM-enabled bins, per-bin map
   files, ELF map parser, `dlpi_tls_data` TLS, `sigaction` crash reporter, `exit` handling.
3. First run with `SARKO_SM_TESTING=1`, audit the saved world.
Exit gates: `--jstest` all PASS on SpiderMonkey and with `SARKO_JS=quickjs` from the same binary;
`--jsrevive` PASS with `inIon` 1 in the child and the same JIT code bytes before and after;
`cargo test -p sarko` still green; audit of an SM tab (world buffer included) has no "so" hits;
`bench --only js` Octane recorded (expect Windows-like ratio vs QuickJS, ~25x; a large gap means a
config problem, for example JIT disabled).
Size: L.

### Phase 2: process per tab and sandbox on Linux
1. `ipc/os/unix.rs` + `linux.rs`: pipes, memfd section, spawn with fd mapping, exe suffix.
2. Sandbox levels one at a time: none -> no_new_privs + seccomp -> + namespaces -> + Landlock ->
   memory cap. Record each like process-model.md "Sandbox findings" (what still works, init
   time, revive time).
Exit gates: `browser --selftest --process` (SARKO_PROCESS=1) passes including crash isolation
(`Crash` message) and hibernate = process exit + revive in a fresh process; `sarko_content
--selftest` probe shows no network and no home-directory writes at the strictest level; revive
time within 20% of the unsandboxed number.
Size: L.

### Phase 3: window and GPU on Linux
1. minifb X11 and Wayland; browser shell window, DPI (`SARKO_SCALE`, Xft.dpi), clipboard via
   arboard, cursors, theme and placement.
2. wgpu Vulkan backend order; surface format check (gpu-render.md 111).
Exit gates: `PROBE_GPU=1 browser --selftest --probe <url>` on the VM with Mesa lavapipe
(software Vulkan) produces the same PNG as the CPU path within the existing tolerance; on a real
desktop (owner's machine or a GPU VM) the browser runs interactively on X11 and Wayland;
`bench --quick` render suite recorded on Linux (new baseline, not compared with Windows).
Size: M-L.

### Phase 4: media and images on Linux
1. `media/backend/ffmpeg.rs` (dlopen libavcodec/libavformat), `cpal` audio, MSE through the same
   Decoder trait.
2. AVIF/JXL decoders (cross-platform crates), also switched on for Windows if the measured
   result is equal or better.
Exit gates: `browser --selftest --media` same PASS set as Windows (the 3 known MSE failures
excepted until fixed there); a YouTube watch page plays H.264 via MSE with hardware off; idle CPU
with a paused video does not exceed the Windows number.
Size: L.

### Phase 5: embedding on Linux
1. `embed/present/{x11.rs, offscreen.rs}`, protocol `parent_window`, event loop abstraction.
Exit gates: `sarko-host --selftest` 0 failures (X11 under Xvfb and offscreen); `node
spikes/blitz-arena/embed-js/test.mjs` passes against the Linux host.
Size: L.

### Phase 6: Linux aarch64
1. Runtime page size everywhere (`PAGE` constant removed), VA-bits check, aarch64 TLS through
   `dlpi_tls_data` (already arch-neutral), SpiderMonkey arm64 JIT (cache flushing is
   SpiderMonkey's job), `--wrap` list identical.
Exit gates: all Phase 0-2 gates on an arm64 VM (Graviton/Ampere, 4 KiB pages) and, if
available, a 16 KiB-page kernel (Asahi) for the page-size path. `aarch64-unknown-linux-gnu` keeps
bfd as the default linker (**Assumption**: Rust's lld default covers x86_64 only).
Size: M.

### Phase 7: macOS (arm64, then x86_64)
0. Run `spikes/macos-aslr/aslr_check.c` (ad hoc and hardened runtime) and a `MAP_JIT|MAP_FIXED`
   probe added to it. Decision: option A, B or F (section 1.6). No further macOS work before
   this result.
1. `src/arena/os/macos.rs` (shares `os/unix.rs`), font table, QuickJS + CPU headless selftest
   (Phase 0 equivalent, with the chosen ASLR mode).
2. SpiderMonkey (`js_sm/os/macho.rs`, renamed archive, MAP_JIT revive copy).
3. Window/GPU (minifb macOS + Metal), media (VideoToolbox/AudioToolbox/CoreAudio), IPC/Seatbelt,
   embedding through offscreen/IOSurface.
Exit gates: as Phases 0-5, plus: header slide check refuses a snapshot from a slid process
cleanly (tab reloads), and the startup detection disables disk revive when the slide is not 0.
Size: L (each step).

---------------------------------------------------------------------------------------------

## B. cfg and module layout to adopt now

Principles: one module per concern; per-OS files only where the code differs; Linux and macOS
share a `unix.rs` where POSIX is enough; free functions with identical signatures per OS (no
trait) when exactly one implementation exists per build; a trait only where one build needs two
(embed presenters, media decoders). Each `mod.rs` asserts the per-OS signatures so a missing or
drifting function fails `cargo check` on that OS:

```
// src/arena/os/mod.rs
#[cfg(windows)] #[path = "windows.rs"] mod imp;
#[cfg(unix)] #[path = "unix.rs"] mod unix;            // mmap/mprotect/page size: Linux + macOS
#[cfg(target_os = "linux")] #[path = "linux.rs"] mod imp;  // /proc/self/maps, MAP_FIXED_NOREPLACE
#[cfg(target_os = "macos")] #[path = "macos.rs"] mod imp;  // mach_vm_region, MAP_JIT
pub use imp::*;
// Same API on every OS (compile-time check).
const _: unsafe fn(usize, usize) -> std::io::Result<()> = imp::reserve_fixed;
...
```

Tree (new or moved files only):

```
src/arena/mod.rs            public API (Arena, Hibernated, Router, user_word, slot_of, BASE...)
src/arena/alloc.rs          size classes, bump, large blocks, Router internals
src/arena/shared.rs         today's arena_shared.rs
src/arena/snapshot.rs       v4 writer/reader, neutral page states
src/arena/audit.rs          scan + classification via os::classify
src/arena/os/{mod,windows,unix,linux,macos}.rs
src/arena/tests.rs

spikes/blitz-arena/src/platform/mod.rs           API + signature asserts
spikes/blitz-arena/src/platform/{windows,linux,macos}/{proc,paths,theme,clipboard}.rs
                                                 (or flat windows.rs/linux.rs/macos.rs while small)
spikes/blitz-arena/src/platform/fonts.rs         per-OS pack tables (data, cfg'd consts)
spikes/blitz-arena/src/platform/ua.rs            UA / client-hint platform strings
spikes/blitz-arena/src/js_sm/os/{windows,elf,macho}.rs   hooks install, statics layout, TLS, crash
spikes/blitz-arena/src/ipc/os/{windows,unix,linux,macos}.rs  (today's win.rs -> windows.rs)
spikes/blitz-arena/src/embed/present/{mod,win32,x11,offscreen,appkit}.rs
spikes/blitz-arena/src/media/backend/{mod,mf,ffmpeg,apple}.rs  (mft.rs under mf)
```

cfg spelling: `cfg(windows)`, `cfg(unix)`, `cfg(target_os = "linux")`, `cfg(target_os = "macos")`,
`cfg(target_arch = "aarch64")` only where arch matters (none expected outside js_sm TLS). Do not
add `cfg(target_vendor = "apple")` (iOS is out of scope).

Keep big shared files untouched apart from call-site edits: engine.rs (1141), jsdom.rs (1662),
embed/mod.rs (1405) and input.rs (977) are over the 800-line limit; platform code moves out of
them, never in.

Cargo: `[target.'cfg(windows)'.dependencies]` windows-sys + windows + windows-core;
`[target.'cfg(unix)'.dependencies] libc = "0.2"`; later `[target.'cfg(target_os = "linux")'
.dependencies]` landlock/seccomp, `[target.'cfg(target_os = "macos")'.dependencies]` objc2
pieces (objc2 0.6.5 is already in the lock file through fontique). `.cargo/config.toml` per target
triple. rust-toolchain.toml without a host triple; `targets` lists what CI cross-checks.

---------------------------------------------------------------------------------------------

## C. Linux build VM: spec and workflow

### Spec
- Distro: Ubuntu 24.04 LTS x86_64 (glibc 2.39, kernel 6.8, gcc 13, clang 18 in the archive).
  Reason: same image as GitHub's ubuntu-24.04 runners, so a CI job reproduces VM results.
  Debian 13 is the alternative if the owner prefers (newer gcc/clang, kernel 6.12).
- Size: 8 vCPU, 32 GB RAM, 150+ GB local SSD for targets (the Windows VMs had 4 vCPU and hosted
  two builds at most; SpiderMonkey links are memory-hungry). No GPU needed (lavapipe).
- Toolchain: rustup with `1.99.1` (host x86_64-unknown-linux-gnu, profile minimal);
  `rustup target add aarch64-unknown-linux-gnu` for `cargo check` cross-checks only.
- Packages (apt), by phase:
  - Phase 0: `build-essential clang llvm pkg-config git curl python3 binutils
    libfontconfig1 fontconfig fonts-liberation fonts-dejavu-core fonts-noto-core fonts-noto-cjk
    fonts-noto-color-emoji fonts-crosextra-carlito exfatprogs gdb strace` (+ `libfontconfig1-dev`
    if fontique's fontconfig is linked instead of dlopened).
  - Phase 1: `m4` and `python3-venv` only if mozjs must be built from source; `llvm` gives
    llvm-objcopy/llvm-nm for map and symbol checks.
  - Phase 3: `xvfb weston libx11-6 libxcursor1 libxkbcommon0 libxkbcommon-x11-0 libxrandr2
    libxi6 libwayland-client0 libwayland-cursor0 libvulkan1 mesa-vulkan-drivers vulkan-tools`
    (minifb and wgpu dlopen these; no -dev packages needed with dlopen features).
  - Phase 4: `libavcodec-dev libavformat-dev libavutil-dev libswresample-dev` (headers for the
    dlopen bindings; the runtime packages come with them), `libasound2-dev` (cpal ALSA),
    `libdav1d-dev` if dav1d is chosen.
  - Optional: `sccache`, `linux-tools-generic` (perf), `btrfs-progs` (reflink experiments).
- Filesystems for tests: the target dir on ext4; a loop-mounted exFAT image
  (`mkfs.exfat`) for the worst-case snapshot numbers (CLAUDE.md asks for exFAT and NTFS numbers;
  on Linux report exFAT and ext4), and a `noexec` tmpfs to test the JIT revive fallback.

### Workflow (lead on Windows, builds on the VM)
- Goal: no Linux build touches the Windows HDD. The Windows tree is only the source of edits.
- Sync options:
  1. Recommended: extend scripts/vm-build.sh instead of writing a second script. Add an OS
     column to scripts/vm-hosts (`linux` / `windows`); for Linux hosts the remote command runs
     under `bash -lc` in `~/sarko/wt/<stream>` instead of PowerShell. Same upload model as today
     (tar of files changed since the pushed base, deletions list). Line endings: the Windows
     checkout uses `core.autocrlf=true` (only `*.sh` are forced to LF by .gitattributes), so
     uploaded files are CRLF. Normalise on the VM after extracting (`sed -i 's/\r$//'` over the
     uploaded text files only) or build the tar from a temporary index (`GIT_INDEX_FILE=<tmp>
     git add -A; git archive $(git write-tree)` style), which yields LF content without touching
     the real index. The second is cleaner; it writes objects into .git, which is harmless.
  2. rsync over ssh: not bundled with Git for Windows; adds a tool for no gain over 1.
  3. Push a WIP ref to a bare repo on the VM: incremental and exact, but it is a push, which
     CLAUDE.md reserves for the lead with explicit owner approval. Offer, do not default.
- Base checkout on the VM: `git clone github.com/kabeer11000/sarko ~/sarko/repo` (LF), one
  worktree per stream (`git worktree add ~/sarko/wt/<stream> <base>`), like the Windows VMs.
- Target dirs: `CARGO_TARGET_DIR=~/sarko/target/<stream>`, `CARGO_BUILD_JOBS=4` (two builds per
  8-vCPU VM), `--profile fast` for functional gates, `--release` for numbers only. Do not
  share a target dir between streams (Cargo lock contention, CLAUDE.md).
- Gate script: a `scripts/check.sh` that works on both OSes (exe suffix, `cygpath` already
  optional) plus `scripts/vm-gates.sh` as the Linux twin of vm-gates.ps1 printing the same
  `GATE` lines so the lead reads both the same way.
- Foreground builds with timeouts up to 10 minutes, rerun to continue (CLAUDE.md "Building").
- Artifacts worth keeping (bench reports, PNGs from probes) are copied back into tracked
  folders, not left in ~/sarko/target.

### CI matrix (suggestion; owner decides whether CI exists at all, E7)
| job | runner | what |
|---|---|---|
| windows-x64 | windows-2022 | MSVC build, scripts/check.sh (SpiderMonkey + QuickJS) |
| linux-x64 | ubuntu-24.04 | fast build, Phase 0-2 gates, 20x cross-process loop, readelf EXEC check |
| linux-arm64 | ubuntu-24.04-arm (**Assumption**: GitHub arm64 Linux runners) | Phase 6 gates |
| linux-check | ubuntu-24.04 | `cargo check --target aarch64-unknown-linux-gnu` and, later, macOS targets (no link) |
| macos-arm64 | macos-15 (**Assumption**) | aslr_check spike first; Phase 7 gates later |
| macos-x64 | an Intel macOS image while GitHub still offers one (**Assumption**) | Phase 7, low priority |
Bench numbers never come from CI runners (shared, noisy); only from the VM or the owner's machine.

---------------------------------------------------------------------------------------------

## D. Test plan: proving the hibernation invariants per OS

### Snapshot portability (decision: snapshots are OS-, arch- and build-specific)
A snapshot holds raw pointers into one executable image, Rust/C++ struct layouts of one build,
page protections and a page size. It can never be revived by another OS, arch or build, so v4
makes that explicit instead of relying on `build_id` alone. Header (in the slot's `Header`,
arena.rs 43-58, which is also chunk 0 of the file):
- `platform: u32` = os (1 windows, 2 linux, 3 macos) << 16 | arch (1 x86_64, 2 aarch64)
- `page_size: u32` (4096 / 16384 / 65536); page-table entries are in units of this page size
- `image_base: u64` (address the exe is loaded at; on macOS records the slide policy) next to the
  existing `code_addr`
- `build_id: [u8; 16]` (GNU build-id / LC_UUID / PE debug GUID; replaces size+mtime)
- `pack_hash: u64` (font pack manifest) and the statics fingerprint
- page states in a neutral encoding: 0 = not committed, else bits R=1, W=2, X=4, GUARD=8,
  COPY=16 (Windows write-copy view form), translated by `arena::os`.
Any mismatch returns the existing "written by a different build" error (read_info_from 1143) with
the reason, and the tab reloads from its URL. Session files (URL lists, history) stay portable;
only `.snap` files are platform-bound. A profile folder shared between OSes (dual boot, synced
folder) must not mix snapshots: name the snapshot folder per platform (`tabs-linux-x86_64/`).

### Tests that exist and must pass on every OS (ported, not rewritten)
- arena::tests (arena.rs 1330+): alloc/free reuse, large churn, merge/trim, small refill,
  `audit_finds_outside_pointers`, `handles_round_trip`, `v3_skips_zero_and_free_chunks` (40 MB
  arena -> < 4 MB file), `v3_protections_and_exec_in_child` (RX page runs after revive in a child,
  READONLY/NOACCESS preserved), `hibernate_revive_same_process`, `revive_in_child_process`.
- src/e2e.rs: page with live JS state, revive in a child process, audit with differential heap
  confirmation.
- browser `--selftest` (cross-process pixels), `--jstest`, `--jsrevive`, stream selftests,
  `sarko-host --selftest`.

### New tests
1. **Exe placement** (Linux): a test reads our own ELF header (`e_type == ET_EXEC`) and checks
   `code_addr` equals the linked address of `code_anchor` from the map; CI also runs
   `readelf -h`. macOS: the child reports its slide; must be 0 in mode A.
2. **ASLR stress** (Linux): the cross-process selftests and `revive_in_child_process` 50 times
   with `randomize_va_space=2`. Libraries move every run, so any arena pointer into a .so
   crashes or mis-renders within a few runs. Then the same under `setarch -R` (no randomisation):
   if a test passes only there, there is a leak.
3. **Audit classes on Linux**: `audit_finds_outside_pointers` extended to plant (a) a Box on the
   glibc heap, (b) a pointer into libc's data (`&errno` location or a FILE pointer), (c) a pointer
   to the stack; expect heap, so and other hits. On a SpiderMonkey tab: the world buffer is in the
   arena, so a clean audit there proves no libc/ld.so pointer is saved in SpiderMonkey's statics.
   "so" hits are investigated with the stack-scrub method of blitz-statics.md hazard 6
   (`SPIKE_SCRUB_STACK`) before being called garbage.
4. **Reservation does not clobber** (Linux, macOS): map something at a slot address, then
   `Arena::create_in(slot)` must fail, and the existing mapping must be intact.
5. **Snapshot file replaced while mapped** (Linux): revive from A, hibernate again to the same
   path (tmp + rename), keep using the revived arena, then revive the new file in a child: both
   correct. Negative test documents the hazard: truncating the mapped file gives SIGBUS (run in a
   child, expect the signal), so nothing in the code base may ever truncate a snapshot.
6. **noexec revive** (Linux): snapshot with a JIT page on a `noexec` tmpfs: revive must either
   use the copy fallback (code runs) or fail with a clear error; never crash.
7. **Page size** (aarch64 16K, macOS arm64): `v3_protections_and_exec_in_child` with protections
   per OS page; a snapshot written with page size P refuses to open where the page size differs.
8. **Font pack drift**: replace one pack file with a different one of the same size in a scratch
   font folder (`SARKO_FONT_DIR` override for tests) between hibernate and revive: revive must
   refuse (pack hash), not render garbage.
9. **Cross-boot** (Windows and macOS, where library bases change per boot only): hibernate,
   reboot the VM, revive. Linux does not need it (test 2 covers it every run).
10. **SpiderMonkey JIT after revive**: `--jsrevive` on each OS: `inIon` is 1 in the child and no
    new JIT pages are committed (macOS: after the MAP_JIT copy).
11. **macOS modes**: mode A (spawn flag) cross-process revive; mode B (fork server) revive in a
    sibling; mode F: slide != 0 detected, disk revive across processes disabled, same-process
    hibernate still works.

Numbers to record per OS (tasks/bench.md format): hibernate ms, revive ms in process / in child,
snapshot bytes, per-tab arena size, on exFAT and ext4 (Linux) or APFS (macOS), release builds,
machine load noted, medians of repeats.

---------------------------------------------------------------------------------------------

## E. Open questions for the owner

1. **Linker**: keep the "no lld" rule on Linux (bfd via `-C linker-features=-lld`, slower links)
   or allow rust-lld once the readelf/ET_EXEC gate passes? Recommendation: bfd for Phase 0, then
   measure lld.
2. **rust-toolchain.toml**: OK to drop the host triple from the channel (`1.99.1`)? Needed for
   any Linux build.
3. **VM**: Ubuntu 24.04 vs Debian 13; 8 vCPU / 32 GB / local SSD; which cloud region (network
   behaviour of sites differed by region before, build-vm.md). Also: is WSL2 on the C: SSD an
   acceptable stopgap before the VM exists (needs the 20-40 GB free the handoff mentions)?
4. **Platform identity**: should Linux/macOS builds report their real platform in the User-Agent,
   `sec-ch-ua-platform` and `navigator.platform`, or keep the Windows strings for site
   compatibility? Recommendation: real platform, one table, `SARKO_UA` stays as the override.
5. **Browser shell windowing**: stay on minifb (fast to port, no IME) or move the shell to winit
   when IME work starts?
6. **Fonts**: distro fonts resolved via fontconfig (recommended) or a bundled sarko font pack for
   reproducible pixels across machines?
7. **CI**: do you want GitHub Actions at all (Windows, Linux x86_64/arm64, later macOS), or only
   the VM?
8. **Codecs on Linux**: dlopen the system FFmpeg (no codecs shipped, distro-dependent H.264) or
   bundle/require something specific? GStreamer is the alternative.
9. **Sandbox**: is relying on unprivileged user namespaces acceptable (blocked by default on
   Ubuntu 24.04 without an AppArmor profile, **Assumption**), or should the first sandbox level be
   seccomp + Landlock only?
10. **macOS**: is a Mac available for the aslr_check spike (Apple Silicon, ideally also Intel)? If
    the private spawn flag works, is shipping content processes without ASLR acceptable as a
    security trade (Seatbelt-confined), or do you prefer the fork-server mode with snapshots
    valid only for one browser session?
11. **Embedding on Wayland/macOS**: Panes on Linux would need the offscreen (shared-memory) frame
    path from the start; is it acceptable to make offscreen the default presenter outside Win32
    and X11?
12. **Image decoders**: switch AVIF/JXL to cross-platform crates on Windows too (drops the AV1
    Video Extension dependency), keeping WIC only for HEIF?

Sources (lld default and opt-out flags, Rust 1.90):
- [Faster linking times with 1.90.0 stable on Linux using the LLD linker](https://blog.rust-lang.org/2025/09/01/rust-lld-on-1.90.0-stable)
- [rustc book: codegen options](https://doc.rust-lang.org/rustc/codegen-options/index.html)
- [rust-lang/rust PR #140525](https://github.com/rust-lang/rust/pull/140525)
