# ASLR on, and one hibernation design for every OS

## Status 2026-12-24: Windows runs with ASLR (high entropy), snapshots survive a moved base
- Link: `/DYNAMICBASE /HIGHENTROPYVA` (.cargo/config.toml); sarko_content dropped `/FIXED`.
- Rebase (F, eager): `Hibernated::map` compares the snapshot's `code_addr` with ours; if they
  differ it adds the delta to every word in the old image range (aligned in data pages, every
  byte offset in executable pages). arena_rebase.rs; stats in `arena::REBASE_STATS`.
- SpiderMonkey statics layout: cache/embed format SM2 stores offsets from the image base; the
  map is read with the "Preferred load address" delta. World buffers keep each byte at its
  image address mod 8, so pointers in them stay aligned for the rebase.
- Found by the gates: ASLR also randomises the main thread's stack per process, and
  SpiderMonkey keeps an absolute native stack base in each JSContext (no API to reset it), so
  about half of the cross-process revives ran with a stale stack limit (every call throws). The
  page thread now runs on a stack pinned at PAGE_STACK (0x0E00_0000_0000) on Windows too: the main
  thread switches rsp and the TEB stack bounds for the whole run (common::on_page_thread).
- Forced-move test (stands in for a reboot): `SARKO_CHILD_EXE=<copy of browser.exe, cp -p, with
  its .map> browser --selftest --jsrevive`. Windows loads the copy at another base.
  - Result: 4/4 PASS. The child (base 0x7ff7_5033_0000, parent 0x7ff6_1fd1_0000) rebased
    about 204k pointers in 34-38 ms. Ion code ran (inIon 1, hot() 999912), Intl output was
    identical, WebAssembly worked, and react.dev had js errors 0.
  - Session restore: about 40 ms with the rebase, against 8-11 ms when the base is unchanged.
- Same base (the normal case within a boot): child-only reruns on one snapshot set 8/8 OK.
  - All gates pass: jstest, interaction, forms 44/0, anim 31/0, process, stencil, cargo test
    -p sarko 33/0, and the selftest with pixels identical.
  - `bench --quick --only hib`: revive and child revive equal or faster than the no-ASLR
    alpha-20261224-2; snapshot size +0.3-3.6%.
  - Occasional "child wall" outliers of about 700 ms (child boot stays 10 ms, so the cause is
    outside the revive; open).
- **Reboot survival, system DLLs (fixed 2026-12-24; this predates ASLR).** System DLL bases
  change at every boot.
  - The jsrevive audit found live DLL pointers in tab arenas:
    - SpiderMonkey's world held mozglue `StaticDynamicallyLinkedFunctionPtr` caches
      (GetSystemTimePreciseAsFileTime, QueryInterruptTime: module handle plus function).
    - The heap held about 10 more (the VCRUNTIME140 handle, GetLastError x3, ucrtbase data, and others).
  - A poison test (overwrite each DLL word after revive) crashed on 6 of the 10. Every reboot
    would have broken them, with or without ASLR.
  - Fixes:
    1. The world layout excludes `StaticDynamicallyLinkedFunctionPtr` statics and their
       `?$TSS0` init guards (per process, never saved).
    2. The world audit now counts DLL pointers, so the jsrevive gate fails on new ones.
    3. Snapshots record every loaded module (name, base, size, PE timestamp) in the table,
       after the page runs; older files read as no modules.
    4. A revive rebases each module that moved and has the same timestamp and size, in the
       same pass as the exe. A module with another version (Windows Update) is counted in
       `REBASE_STATS[2]` and not moved.
- **Reboot stand-in gate** (scripts/check.sh and release-alpha.sh):
  `SARKO_CHILD_EXE=<copy> SARKO_TEST_DLL_SHIFT=1000000000 browser --selftest --jsrevive`.
  - The parent records every DLL 64 GB higher and moves its arena pointers to match. A missed
    pointer is then a non-canonical address and crashes.
  - Exe and DLLs moved: PASS, about 204.5k pointers in 38-40 ms. DLLs alone: 13-14 pointers,
    PASS 3/3.
- **Cost of the module table:** one module enumeration per process, warmed at prewarm.
  - Child revive in `bench --only hib`: noise-level changes, with simple at 0.15 against 0.11-0.14 ms.
  - Hibernate on C: 2.1 against 1.9 ms.
- Not done yet:
  - E: offsets recorded at hibernate.
  - G: background file rebase after a reboot.
  - A real reboot test.
  - Hash-keyed tables: no failure seen in the forced-move runs, but not proven.
  - Font files (guarded 2026-12-24): the pinned pack maps Windows font files, so a font
    update would leave old snapshots pointing into changed files. `common::statics_fp` now
    folds in the pack fingerprint (each file's name, size and modified time). A snapshot
    made under other font files is refused in `adopt`, and the tab reloads with its page
    state.
- **Page state floor (2026-12-24):**
  - Every sleep captures the page state in jsdom::on_freeze, after the page's own freeze
    handlers. webstd/pagestate.js hands it over through op 1230: scroll, edited form fields
    (matched by id, else name, else position; not passwords or files) and sessionStorage,
    capped at 256 KB.
  - session.txt keeps it as a 4th field. A tab that loads from its URL instead of reviving
    gets it back once loaded (session::apply_restore). The cases are a sarko update, an
    unresolved DLL pointer, a damaged or missing file, or a stamp mismatch.
  - Gate: `--selftest --pagestate` (check.sh): the snapshot is deleted, and the child must
    show the edits. PASS.
- **Content processes kept one exe base (2026-12-24):**
  - The process selftest failed 3 of 3 on "tab 1 restored in a new broker". Every content
    process had loaded sarko_content.exe at a new base. Windows drops an exe's relocated
    image section once nothing maps it, so each revive in a new process rebased, costing
    about 30 ms instead of 3.
  - The broker now pins the section (ipc::os::pin_image, LoadLibraryEx with
    DONT_RESOLVE_DLL_REFERENCES): 3/3 PASS, no rebases.
  - The same eviction can move browser.exe between browser runs. That is the G
    (background file rebase) case.
  - Open: on a rebased revive, Wikipedia's animated watch-star dot differed by 118-662 pixels
    from the frame before hibernation. Check that animation time ignores the rebase duration.
- **G, background file rebase (2026-12-24):**
  - Session restore calls `Hibernated::rebase_later` for every hibernated tab except the
    active one. A helper thread rebases each file in place: one file at a time, footer
    cleared first and written last, header `code_addr` and module table rewritten to this
    process's images, fsync.
  - A revive of that slot waits for the job and takes the recorded bases, so the values do
    not move twice.
  - Plain deltas only: a snapshot pointing into an updated DLL is left to the revive.
  - jsrevive with exe and DLLs moved: tab 1 (react.dev) rebased in the background in
    116-150 ms, then revived without a rebase. PASS.
  - Only the tab active at restore still pays the eager rebase (about 50-60 ms on js.html),
    behind a cold restore.
- **Moved-child mode for every cross-process selftest:** `common::child_exe()`
  (`SARKO_CHILD_EXE`) is used by the jsrevive, selftest, forms, anim, media, chrome, iframes,
  dnd, gpu-apis and pagestate children. `--selftest` with a moved child: pixels identical.
- **DLL updates (Windows Update), 2026-12-24:**
  - At start-up a helper thread writes each new DLL version's export list to
    `<data>/dll-exports/<name>-<stamp>-<size>.exports2`: "rva name" per export, plus
    "!rw:<len>" per writable section and, for ucrtbase, "!iob0..2" (stdin/stdout/stderr as
    `__acrt_iob_func` returns them; not exported, but SpiderMonkey's GC statistics keep
    `stderr` in the arena).
  - On a revive, a recorded module whose version differs is remapped:
    - its base (a module handle) maps to the new base;
    - a named export (or "!iob") maps to the same name in the new version;
    - an unresolved address in code or read-only data is left as it is: stale stack garbage
      (return addresses in freed blocks and padding). Poisoning those with a non-canonical
      address leaves the tab working (3/3 runs);
    - an unresolved address in a writable section fails the revive with InvalidData and the
      tab reloads from its URL (with its page state). So does any unresolved address when the
      old export list is missing.
  - Stand-in: `SARKO_TEST_DLL_UPDATE=1` records every module as another version.
    - jsrevive: 44 updated DLLs, 6 pointers remapped (stderr, WaitOnAddress, GetLastError x3,
      a module handle), 0 lost: PASS. Gate in scripts/check.sh.
    - Before: 10-14 lost; the live ones were stderr (ucrtbase +0x138cf0) and WaitOnAddress
      (an export, already remapped).
  - Ceiling: a live pointer into an updated DLL's read-only data or code that is not an export
    would misbehave after the update. If that shows up: record pointer offsets at hibernate
    (approach E) instead of scanning.
- **Small integers taken for exe pointers (fixed 2026-12-26):**
  - Symptom: a revive after the exe moved panicked at blitz-dom node.rs:1204 (a child id that no
    longer resolves), 3/3 with parent base 0x7ff6fe5b0000 and child base 0x7ff6bcf50000.
  - Cause: padding keeps the high half of a pointer that was there before. When the exe spans
    0x7ff7_0000_0000, a u32 with such padding reads as {small integer, 0x7ff7}: an address inside
    the exe. The rebase added the delta to it.
  - Measured in the failing snapshots (tab 0): 344-365 such words with a low half under 64K. In
    one array of 799 SlotMap slots (176-byte stride, `version: u32` plus 4 bytes of padding),
    81-84 had 0x7ff7 in the padding. Their versions changed, so their ids stopped resolving.
  - Only the base the snapshot was written at matters, not the child's.
  - Fix (arena_rebase.rs `in_body`): a word in a data page that points inside a function, past its
    first byte, is not moved. The function table is the exe's own .pdata (`os::functions`).
    Live data does not point there. In a failing snapshot 1619 data words did; the ones looked at
    were such integers and stale return addresses. JIT pages are not filtered.
  - When the 4 GB line falls outside a function (read-only data, say), the two cannot be told
    apart: the revive is refused and the tab reloads with its page state (`ambiguous`). By image
    size that is about 1% of bases on Windows. Linux and macOS have no function table yet, so
    every exe that spans a line is refused there (about 2%).
  - Result, jsrevive PASS: that pair 3/3, reversed 2/2, 0x7ff6ffb00000 to 0x7ff612340000 2/2.
    Rebase 67-99 ms, against 65-70 ms before (one machine, not a benchmark).
  - Check: unit tests in arena_rebase.rs (`cargo test -p sarko`, in scripts/check.sh).
  - Reproduce: copy browser.exe and browser.map twice, `editbin /REBASE:BASE=<addr>
    /DYNAMICBASE:NO` each, give both the same PE TimeDateStamp, then run the first with
    `SARKO_CHILD_EXE=<second> --selftest --jsrevive`.
  - One-byte fields beside stale padding (fixed 2026-12-27, `stale_data`):
    - Symptom: the reboot stand-in crashed 3/3 while painting borders (`draw_border_frame`, a jump
      table indexed by 0xbf). The JS frames in the crash line were stale stack words.
    - Cause: stylo's `Border` ends in one-byte enums. {right 1, bottom 1, left 1} beside padding that
      held an old exe pointer reads as 0x7ff6_7001_0101, an address in read-only data, where
      `in_body` does not look. The delta changed the third byte: 0x01 + 0xbe = 0xbf.
    - No single change caused it. The released build has such words too (0x7ff766000000 10 times),
      but not in a `Border`; what the padding holds depends on the build's layout and stack use.
    - Fix: a word in the exe's data ranges whose low three bytes are all under 32 moves only if the
      exe refers to that address (`os::data_refs`: every rel32 in .text at every byte offset, and the
      base relocations). In the crashing tab 98% of the 229k words into exe data were referred to, and
      none of the 31 small ones. ICU's data (.rodata) is exempt: live pointers go anywhere inside it.
    - Cost: 24.8 ms once per process, only after the base moved (22k addresses, about 90 KB kept). A
      cold disk was not measured. If that shows: write the list to disk like the DLL export lists.
    - Proof: a control build with only this filter off crashed 4/4, with it on 9/9 PASS over three base
      pairs. In a revived child the three `Border` words kept their bytes.
    - Not covered: other small values in the third byte or above (a u16 or u32 of 32 or more), words
      in ICU's range, exes for other OSes and arm64. A live pointer computed into the middle of a
      table whose low three bytes are all small would not move; none was seen.
  - Remaining: any other u32 with stale padding whose value lands on read-only data still moves
    (negative floats at some bases), and DLL ranges are not filtered. Neither has been seen to
    fail. Pointer offsets recorded at hibernate by type, or cleared padding, would close both.

Goal (owner, 2026-12-24): run sarko with ASLR enabled on Windows, Linux, macOS, Android
and iOS while keeping revive within +10-20% of today's time. Users must not notice.
This doc replaces the "spawn without ASLR" plan in macos-aslr.md and platform-ports.md 1.6.
That plan also fails on iOS and Android, where we do not control how our process is spawned.

Today `.cargo/config.toml` links with `/DYNAMICBASE:NO /HIGHENTROPYVA:NO`, so the exe always
loads at 0x140000000. Arenas store raw pointers into the image, and a snapshot is refused
when `code_addr` differs (arena_snapshot.rs `read_info_from`).

## What a snapshot actually holds (measured 2026-12-24, lead build, `--selftest --jsrevive`)
Scripts: `scripts/aslr/` (census.py, census2.py, jit.py, cow.py, sym.py; run with `python -I`).

| | js.html tab | react.dev tab |
|---|---|---|
| Stored snapshot | 49.3 MB, 12048 pages | 61.0 MB, 14896 pages |
| 8-aligned words pointing into the image | 203770 | 219542 |
| Pages holding at least one | 4376 (36%) | 4609 (31%) |
| Same, without the 4 sentinels below | | 22065 words, 2058 pages (14%) |
| JIT code (executable pages) | | 1.8 MB, 1316 aligned + 463 unaligned imm64 image addresses |

The census also counts free blocks, so it overstates. A real table would skip them, as
`Arena::audit` does.

- 90% of the words are four "empty" sentinels:
  - SpiderMonkey `emptyElementsHeader` (91.8k) and `emptyObjectSlotsHeaders` (90.9k): every
    object without elements or slots points at them.
  - `thin_vec::EMPTY_HEADER` (12.9k).
  - `js::gc::ArenaCellSet::Empty` (1.8k).
- The rest are spread across 5.6k targets:
  - C++ vtables (ICU `UnicodeString`, Ion MIR).
  - Rust vtables and string literals (`anon.*`).
  - `JSClass` (`PlainObject::class_` 287), native function pointers and `.data` statics.
- JIT code reaches the image only through 64-bit immediates. The arena (0x1000_0000_0000)
  is more than 2 GB from any image, so rel32 calls are impossible and a byte-granular scan
  of executable pages finds them all.
- Copy-on-write patch cost (Windows, warm file cache, cow.py): 4.3 us per page.
  - All 4609 pages: 20 ms.
  - Without the sentinels (2058 pages): 9 ms.
  - Today's revive is sub-ms to 3 ms, and wake to first frame is 11-25 ms. **Patching
    eagerly on every revive breaks the budget, so the design has to make a moved base rare,
    and make it cheap or invisible when it does happen.**
- Windows ASLR keeps an exe's base across launches while its image section is cached. Three
  python.exe launches all loaded at 0x7ff7be320000. The base changes on reboot or when the
  exe changes; an exe change invalidates snapshots through `build_id` anyway.

## What breaks when the image moves
1. Aligned data words into the image: vtables, function pointers, `&'static` data, JSClass,
   JSJitInfo, sentinels, and PrivateValue slots (raw bits).
2. imm64 operands in JIT code and IC stubs, including the JitRuntime trampolines.
3. **Hashes of image addresses:**
   - SpiderMonkey tables keyed by `JSClass*` (BaseShape, initial shape and prop-map sets)
     store the key hash in each slot. After a move, lookups miss and duplicates get created.
   - Expected effect: extra shapes and slower ICs, not corruption. This is unverified, and
     tables that remove entries by lookup could keep stale entries.
   - Rust looks safe so far: string_cache static atoms are tagged indices, not addresses, and
     TypeId is a hash. This needs a grep pass for maps keyed by `*const`/`fn` pointers.
4. Pointers into system libraries were already forbidden (invariant 2), so they are unaffected.
5. Fixed arena and pinned addresses: 0x1000_0000_0000 and the 0x0F00_0000_0000 font pack.
   - These fit 47-bit user address spaces (Windows, Linux x64, macOS).
   - They do not fit iOS (about 64 GB of user VA by default), and not Android kernels with
     39-bit VA (512 GB). Those need a per-platform base and slot size, reserved early at startup.
6. False positives in a conservative scan: an integer or double that happens to fall inside
   the image range.
   - Today's base 0x140000000 is a plausible integer: 5.4e9 could be a timestamp or a byte count.
   - A high-entropy ASLR base (0x7FFx_xxxx_xxxx, 1.4e14; as a double, a subnormal) almost
     never appears as real data. **ASLR makes the scan safer than it is today.**

## Approaches

| # | Approach | Revive cost | Platforms | Verdict |
|---|---|---|---|---|
| A | Same-base fast path: the header records the image base; revive does nothing when it matches | 0 | All | **Core.** The common case on Windows, and on every OS with B/C/D below |
| B | Windows per-boot base: rely on the OS keeping the exe base while its section is cached | 0 (after reboot: see F) | Windows | **Core.** Measured above |
| C | Zygote / fork server: content processes fork from one ASLR'd parent and share its slide | 0 within a browser run | Linux, Android | Good for Linux. On macOS, fork without exec is unsafe once system frameworks are loaded |
| D | Load the engine library at a chosen address that is random per install or per boot (`android_dlopen_ext` + `ANDROID_DLEXT_RESERVED_ADDRESS`, a public NDK API) | 0 | Android (Linux: custom loader) | **Strong for Android.** Same security model as Windows per-boot ASLR |
| E | Relocation table recorded at hibernate: the `arena-write` thread already reads every page, so it also records the offsets of image words (aligned data words, plus every byte offset in executable pages). Stored in the snapshot as about 0.3-0.9 MB, under 1.5% of the snapshot | none at hibernate (the scan rides on the write) | All | **Core.** Makes F, G and H precise and cheap |
| F | Eager rebase at revive: add `new_base - old_base` at every table entry; only those pages fault | about 9-20 ms on react.dev | All | Fallback only. Over budget for an interactive revive |
| G | Background file rebase: after a restart that moved the base, an idle thread rewrites each hibernated tab's snapshot file to the new base before the user opens it (journaled, crash-safe). The active tab at startup uses F, hidden behind the cold-disk restore | 0 for every tab already rebased | All | **Core.** Makes a moved base invisible after reboot or relaunch |
| H | Lazy rebase: map the slot no-access and patch each page on its first touch (VEH / SIGSEGV / Mach handler), using E | O(1) at revive; about 5-10 us per first touch, spread out | All | Only if a platform rebases on every cross-process revive (macOS process-per-tab). Risk: the kernel reading protected pages inside syscalls fails (EFAULT) instead of faulting; Linux userfaultfd avoids this |
| I | Pin the four sentinels at a fixed pinned address (statics slot 0) | Halves the pages to patch | All | **Do it.** Needs a SpiderMonkey source build (we link a prebuilt archive) plus a vendored thin_vec patch |
| J | Discard JIT code and regenerate trampolines when the base moved | The page warms up its JIT again | All | Simpler than patching JIT. E already covers JIT patching; pick after the experiment |
| K | Spawn without ASLR (`_POSIX_SPAWN_DISABLE_ASLR`) | 0 | macOS only | Dropped: it is not ASLR, the flag is private, and it fails on iOS and Android |
| L | Indirection tables, or a second copy of the image at a fixed address | | | Rejected (compiler-made vtables; code signing) |
| M | Rehash SpiderMonkey's pointer-keyed tables after a rebase | microseconds | All | Needed if experiment 2 shows that 3 matters |

## Recommendation: A + B/C/D + E + G (F as the fallback), then I
- **Windows:** `/DYNAMICBASE /HIGHENTROPYVA`.
  - Within a boot the base never moves, so revive cost is 0.
  - After a reboot, G rebases the files in the background and F covers the first tab.
- **Linux:** PIE, plus a zygote for content processes.
  - The base moves only when the browser restarts, and G handles that.
- **Android:** `libsarko.so` loaded with D at a per-install random address.
  - Relocation only if that address is taken (then E + F/G).
  - The arena base must fit 39-bit VA.
- **macOS:** single-process tabs by default.
  - The base is fixed per launch, so G handles a relaunch.
  - Process-per-tab is the only mode that needs H.
- **iOS:** single process, and no JIT, so E needs no executable-page scan.
  - Arena base and slot size must fit the small address space.
  - App Store rule: outside the EU and Japan, iOS browsers must use WebKit. sarko can ship
    there only through BrowserEngineKit, which has its own process model.
  - iOS kills background apps often, which is exactly where instant revive pays off.

Expected user-visible effect:
- Revive within a boot or session: unchanged, because the fast path does nothing.
- First revive of a tab right after a reboot or relaunch: unchanged if G got to it first.
- First revive of a tab G has not reached yet: +9 ms (with I) to +20 ms (without), on top
  of a cold-disk read.

## Experiments, in order (each small and gated)
1. **Windows ASLR build:** link with `/DYNAMICBASE /HIGHENTROPYVA` and look for anything that
   assumes 0x140000000:
   - `<exe>.smlayout` statics layout
   - world.rs
   - the release statics embed
   - `/FIXED` on sarko_content
   - audit allow-lists

   Gates: selftest, jstest and jsrevive, with the base unchanged across processes.
2. **Forced move:** `editbin /REBASE` a copy of the ASLR exe to a different fixed base, then
   revive the first exe's snapshots in it, using E + F.
   - Measure revive time, jsrevive and pixels.
   - Count duplicate shapes, to test whether 3 matters.
3. **Table format and G:** journal format, crash test (kill mid-rebase), and HDD timing on E:.
4. **Sentinel pin (I):** cost of a SpiderMonkey source build. If it is too high, skip I and
   accept +9 ms on the rare path.
5. **Platform spikes, each needing hardware:**
   - Android `android_dlopen_ext` reserved address
   - iOS VA reservation
   - macOS per-launch slide check (the old aslr_check.c, inverted)

## Not doing
Constant re-randomisation within a session, rebasing the arena itself (arena-internal
pointers are most of the words, so a per-platform fixed reservation is far cheaper), and
system-library pointers (still forbidden).

## Requirement: snapshots survive reboots and months (owner, 2026-12-24)
- **Reboots:** the image base moves, but G (background file rebase) plus F (eager rebase of
  the first tab) cover it. The OS mapping details (font pack and arena reservations) must
  also be available again after a reboot. They are fixed addresses reserved at startup, so a
  failed reservation means the tab reloads from its URL. Track that failure rate.
- **Months:** the real enemy is updates, not time.
  - Today `build_id` rejects every snapshot written by another exe, so each alpha update
    turns all hibernated tabs into reloads.
  - A raw memory image cannot be revived by different code: struct layouts, vtables and
    SpiderMonkey's heap format all change.
  - Options, best first:
    1. **Keep old engines.** The updater keeps every exe that still owns a snapshot under
       `<data>/engines/<build_id>/`, and revives old tabs in a content process running that
       exe (process mode already exists). The engine is garbage-collected when its last
       snapshot goes. Cost: about 90 MB of disk per kept build.
       - Sub-option: the tab migrates to the current engine on its next real navigation.
    2. **Portable state saved next to every snapshot** (cheap, at hibernate): URL, history
       entries, scroll positions, form field values, sessionStorage and the last frame
       (already kept for wake).
       - When nothing can revive the image, reload from this, so the user sees their form
         text and scroll position back.
       - This is the floor for every failure path (reboot reservation failures, a corrupt
         file, an OS upgrade that changes memory layout).
    3. **Content-addressed snapshot format:** only if 1 turns out too heavy.
  - Also pin across months:
    - Snapshot format version: v5 readers stay in every build that can still meet v5 files.
    - Font pack contents: an OS font update must not shift the pinned pack. Keep a copy of
      the pack per kept engine, or reload.
    - Cookies and storage, which live outside the arena already.
- **Tests:** an "aging" gate that revives snapshots written by the previous release
  (download the last alpha, hibernate, upgrade, revive), and a reboot simulation (forced
  base change, experiment 2 above).

Remaining after review (2026-12-26): a 4 GB line is accepted only when a function covers it for 64
bytes, so u32 values of 64 or more beside stale padding can still be moved at the ~1% of bases whose
line is inside code. Clearing the padding, or recording pointer offsets at hibernate, would close it.

Seen 2026-12-26: the simulated DLL update fails about 1 run in 8: one stale word (inside a freed NT
heap block) points into a system DLL's writable section, so it counts as lost and the revive is refused.
The tab reloads; nothing crashes. check.sh retries that step. Recording pointer offsets at hibernate
would remove it.
