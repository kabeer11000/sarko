# S3.2b findings: SpiderMonkey in a sarko arena, revived in another process

Spike: `spikes/spidermonkey-arena` (own cargo workspace, `mozjs` 0.29.1 = `mozjs_sys`
153.9.0-0, SpiderMonkey ESR-153 line, **prebuilt** `js_static.lib` downloaded by the build
script from servo/mozjs GitHub releases, x86_64-pc-windows-msvc). Date: 2026-12-13.
Same script and probe as the V8 spike (closures, Map, class instance, counter, `hot(2e6)`).

## Result in one line
**It works, and it is easier than V8.** A SpiderMonkey runtime built in an arena keeps
running in a fresh child process with the interpreter only and with the JIT. In JIT mode the
child runs the parent's **Ion code** before any new compile: `inIon()` is true and no new
JIT pages are allocated. Full GCs and allocation-heavy rounds also pass in the child. The
only workarounds are generic ones: IAT hooks, a pinned JIT pool, a wholesale copy of
SpiderMonkey's 49 KB of statics plus 4 TLS words, and an embedder-owned helper thread.
None of the per-static detective work V8 needed was required. **Several tabs per process
also looks feasible** (see the verdict below). Two process-wide objects block it today
without a SpiderMonkey patch: the shared JIT pool and the shared source-text cache.

## How to run
```
cd spikes/spidermonkey-arena          # rust-toolchain.toml selects 1.99.1-x86_64-pc-windows-msvc
cargo build                           # first build ~5 min (downloads the prebuilt archive)
target/x86_64-pc-windows-msvc/debug/sm-arena.exe run [--jit] [--same]
```
`--same` revives in-process as a control. Child-side switches (env vars, inherited by the
child):
- `SMA_NO_STATICS`, `SMA_NO_TLS`, `SMA_NO_EXEC` turn off one fix each.
- `SMA_INIT_OUTSIDE` runs JS_Init and a second runtime, on another thread, outside any arena
  (the multi-tab layout).
- `SMA_CHILD_CALLBACK` and `SMA_ADOPT_EXEC` give the child its own SpiderMonkey world and
  adopt only the JIT page bitmap.

### Build and infrastructure notes
- No from-source build was needed. `mozjs_sys` downloads `libmozjs-x86_64-pc-windows-msvc.tar.gz`
  when the default features (`jit`, `intl`) are on. `MOZJS_FROM_SOURCE` /
  `MOZJS_ARCHIVE` would override this. A source build on Windows would need MozillaBuild
  (moztools 4.0); not attempted.
- exFAT was not a problem (unlike V8, the build script needs no symlinks). `target/` is
  3.1 GB. The exe is 34 MB.
- The prebuilt lib is built with `--disable-jemalloc`, so `js_malloc` is plain UCRT
  `malloc` through the exe's import table. That is the key enabler: no mozjemalloc to fight.
- Link flags: `/DYNAMICBASE:NO /HIGHENTROPYVA:NO /STACK:32M /MAP`. The linker map lists
  every public **and file-static** symbol with its object file. That gives an exact list of
  SpiderMonkey's statics, including `execMemory` and `gHelperThreadState`, and its
  thread-locals (`TlsContext`, `TlsGCContext`, `TlsJitContext`, `sAlreadyHandlingTrap`).

## How SpiderMonkey memory was routed into the arena (no SpiderMonkey patch)
- **C heap**: IAT hooks on malloc, calloc, realloc, free, _msize, _aligned_malloc and
  _aligned_free (copied from the V8 spike). With JS_Init inside the arena, **0 mallocs**
  land outside the arena in the parent (2.3k jitless, 3.5k JIT).
- **GC chunks**: `gc/Memory.cpp` calls `VirtualAlloc` directly. The hook carves every
  reservation from the slot at 1 MiB alignment (ChunkSize), so the scattershot or random
  allocator accepts it. MEM_RESET is a no-op and decommit becomes zero plus no-access inside
  copy-on-write views. Result: 5 chunks (5 MB), **0 page reservations outside**.
- **JIT code**: `ProcessExecutableMemory` reserves **one 2044 MiB pool per process** in
  JS_Init at a random address and registers unwind info with
  `RtlAddGrowableFunctionTable`. The hook pins it at 0x2000_0000_0000. The committed pages
  (132 KB here) are saved to a `.exec` sidecar and copied back in the child after the
  child's own JS_Init has reserved and registered the pool at the same address. The first
  page, the child's unwind record, is kept.
- **Helper threads**: `JS::SetHelperThreadTaskCallback` (public API, not in the Rust
  bindings; linked by mangled name) hands every background task to the embedder: GC
  sweeping/decommit, off-thread Ion compiles, Ion free. One Rust worker runs them inside the
  tab's arena (`with_slot`). Before hibernate: `JS_GC` plus waiting for in-flight tasks to
  reach 0.
- **Process state ("adopt the world")**: the parent copies every `.data/.bss` range owned
  by a libmozjs_sys object (49,656 bytes, 2 ranges). It also copies SpiderMonkey's TLS words
  on the main thread (48 bytes). The child calls its own JS_Init (0.2 ms, outside the arena),
  then overwrites those bytes with the parent's. Only 17 of those words point into the
  arena. Rust std statics are not touched, so the V8-spike problem "wholesale adoption
  broke Rust std" does not occur: the map tells us who owns each byte.

## Numbers (debug main crate, dependencies at opt 2; ~1.4 MB JS heap, same as V8 spike)
| | jitless (DisableJitBackend) | JIT (baseline + Ion) |
|---|---|---|
| parent: JS_Init + runtime + global + script | 12-14 ms | 13 ms (one noisy run 1084 ms) |
| probe (`hot(2e6)` + state reads) | 125-138 ms | 26-28 ms (Ion) |
| page reservations carved into the slot | 5 MB GC chunks (5 reservations) | same, + 2 GiB pinned JIT pool outside (132 KB committed) |
| arena used (bump top) = snapshot file | 12.6 MB | 12.8 MB + 132 KB `.exec` |
| hibernate (no holes to write) | 15-22 ms | 13-14 ms |
| **revive** (map view) | **0.3 ms** (1.0 ms cold) | **0.3 ms** |
| child: own JS_Init + adopt statics/TLS/JIT pages | 0.2 ms + <0.1 ms | 0.2 ms + 0.2-0.7 ms |
| first child probe | 125 ms, correct values | 27-32 ms, `ion=true`, JIT pages 132 KB before and after |
| OS threads | 4 -> 5 (our worker) | 4 -> 5 |

Compare V8 (tasks/v8-arena.md): reservations 645 MB / 1156 MB inside the slot, hibernate
10-22 s, revive 4-7 ms. SpiderMonkey's address space per tab is about **100x smaller**
(chunks are allocated on demand, 1 MiB each), so 1 GiB slots would do for small tabs.
QuickJS revive is about 0.1 ms. SpiderMonkey's 0.3 ms plus 0.4 ms of adoption is in the
same class. The JIT probe is about 5x faster than SpiderMonkey's own interpreter here.
Excluded from the timings: map parsing (~1.5 s at runtime in this debug build; production
would emit the address list at build time).

## Blockers, with severity
1. **JIT pool is process-wide** (`execMemory`: one 2 GiB reservation plus a page bitmap per
   process; all runtimes share it). *Fix used:* pin the pool at a fixed address, save the
   committed pages, adopt the bitmap. Without restoring the pages (`SMA_NO_EXEC`) the child
   jumps into empty pages and crashes. **LOW for process-per-tab. MEDIUM for many tabs per
   process:** another runtime in the same process may already own those pages. Real fix: a
   small SpiderMonkey patch giving each runtime its own sub-range of the pool, or a
   per-runtime pool inside the slot (needs a hole-free snapshot format, because the
   reservation is large).
2. **Thread-locals** `TlsContext` / `TlsGCContext` / `TlsJitContext`: a context is bound to
   the thread that created it. Without them (`SMA_NO_TLS`) the first call crashes. *Fix:*
   write the 4 words into the module's TLS block (offsets from the map). **LOW.** It also
   means one runtime per thread at a time. A tab-swapping thread just rewrites them.
3. **Helper-thread state** (`gHelperThreadState`, process-wide, initialised lazily by
   JS_NewContext). If the child keeps its own statics, the first GC that submits a task
   crashes in `GlobalHelperThreadState::dispatch`. *Fix:* adopt it (process-per-tab), or set
   the callback and create any context in the child (multi-tab). **LOW.** For many tabs per
   process the callback does not say which runtime a task belongs to, so the worker cannot
   pick the arena. **MEDIUM**: needs a per-runtime dispatch or a task-to-runtime lookup
   (small patch).
4. **SharedImmutableStringsCache** (process singleton; script source text is deduplicated
   across runtimes). With JS_Init outside the arena (`SMA_INIT_OUTSIDE`), a tab's
   ScriptSources point into it (one of the 7-8 heap pointers the audit finds is next to the
   cache's inner object; two others are probably the mozjs JSEngine Arc, harmless). The child's first
   full GC then crashes in `MutexImpl::lock` on the parent's heap address while finalising a
   source. **HIGH for many tabs per process without a patch. LOW for process-per-tab** (JS_Init
   inside the arena puts the cache there too). Fix: a per-runtime cache (small, contained
   patch) or a hook that keeps sources out of the cache.
5. **CRT atexit destructors** of SpiderMonkey statics (wasm `typeIdSet`) run at exit on the
   adopted state and crash. The parent hits this too, because its slot is gone after
   hibernate. *Fix:* `TerminateProcess` at exit (even `ExitProcess` runs them through the
   ucrtbase detach). **LOW.**
6. **Ion code is discarded by a GC.** This is normal SpiderMonkey behaviour, not an arena
   problem: after the child's first full GC the probe runs in baseline and Ion again later.
   So the "JIT code live after revive" benefit holds only until the next major GC. **LOW.**
7. **JIT unwind table**: the child's JS_Init registers its own record for the pinned pool,
   so Windows unwinding through JIT frames works in the child. (In V8 this was an open
   item.) **NONE.**
8. **Prebuilt library forces IAT hooks.** malloc, VirtualAlloc and VirtualFree are hooked
   by import-table patching. MSVCP140-internal allocations bypass the hooks; none showed
   up. **MEDIUM effort** for production. The clean route is a mozjs fork that builds with a
   custom allocator (`--enable-custom-allocator` style) and a GC chunk allocator hook. That
   is a far smaller patch than the V8 equivalent.
9. **Snapshot needs the same build**: statics and TLS offsets come from this exe's map, and
   the arena header already checks the build id. **LOW.**

Not evaluated: wasm (its process-wide code lookup table would need the same treatment as
the JIT pool), workers or SharedArrayBuffer, heaps larger than a few MB, Intl-heavy pages
(ICU4X data lives in Rust statics and re-initialises lazily in the child), and release
builds.

## Many runtimes per process: verdict
**Much more feasible than with V8, but not with the stock library.** Measured: a child
process ran its **own** JS_Init, its own helper-thread callback and an unrelated second
runtime on another thread. The revived tab runtime ran correctly in that process, through
probes, full GCs and alloc+GC rounds, in **jitless** mode and in **JIT** mode (JIT needed
only the 4 KB page bitmap adopted). No SpiderMonkey statics were adopted, only the tab's
TLS words. A SpiderMonkey runtime is almost self-contained: its own GC heap (chunks in the
slot), atoms, self-hosted code, JitRuntime and code.
V8 has a process-wide Oilpan cage, IsolateGroup, read-only heap and JIT page registry. What
remains shared in SpiderMonkey is:
- the JIT pool (blocker 1),
- the helper-task routing (blocker 3),
- the source-text cache (blocker 4), which crashes the realistic layout where JS_Init lives
  outside the tab arenas.

All three are small, local patches in a mozjs fork (estimated hundreds of lines, not a
fork of the engine's architecture). One runtime per OS thread at a time (TLS) is a
constraint, but a cheap one: one page thread per tab, or rewrite 4 TLS words when switching.

## Recommendation vs V8
- **Prefer SpiderMonkey over V8 for the arena direction.** It has tiny per-tab address space
  (MBs, not GBs), no Oilpan cage or IsolateGroup, system malloc in the prebuilt, an
  embedder-owned helper-thread pool (0 engine threads), 0.3 ms revive, and Ion code that
  survives a cross-process revive. It is also the only one of the two where many tabs per
  process is a realistic target.
- **Process-per-tab works today** with the prebuilt mozjs and the techniques here. Many tabs
  per process needs a mozjs fork with three patches: per-runtime source cache, per-runtime JIT
  pool sub-range, and runtime-tagged helper tasks. Plus allocator/chunk hooks to replace the
  IAT patching. A from-source Windows build needs MozillaBuild; disk is fine (89 GB free).
- **Proposed S3.2c:**
  (a) fork mozjs and build from source on Windows;
  (b) the three multi-runtime patches plus an allocator hook;
  (c) emit the static/TLS address list at build time instead of parsing the map;
  (d) a release-build benchmark against QuickJS (the exit criterion of 10x QuickJS is plausible
      given 26 ms Ion vs 125 ms SpiderMonkey interpreter on `hot`);
  (e) wasm process state.
  QuickJS stays the shipping engine until (a)-(d) are done.
