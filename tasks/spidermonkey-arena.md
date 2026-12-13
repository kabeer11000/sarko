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

---

# S3.2c: SpiderMonkey vs V8, decided with numbers (2026-12-13)

Spike: `spikes/spidermonkey-arena`, now **release** builds, and now on the shared
`src/arena.rs` (snapshot v3) via `#[path]`; its copied arena.rs is deleted.

## How to run
```
cd spikes/spidermonkey-arena
cargo build --release                       # prebuilt mozjs, as in S3.2b
E=target/x86_64-pc-windows-msvc/release/sm-arena.exe
$E run [--jit] [--heap N] [--dir D] [--keep] [--same]   # cross-process revive; N = grow(N), 55 ~ 30 MB, 110 ~ 60 MB GC heap
$E bench <js-dir> <workload> [--jitless]    # SMA_ARENA=1: inside an arena; SMA_THREADS=1: SpiderMonkey's own pool
sh bench/run3.sh ../../.verify/qjit-js 5 > r.txt && python bench/median.py r.txt   # QuickJS, V8, SpiderMonkey interleaved
sh bench/hib.sh 3 > h.txt && python bench/hibmed.py h.txt                        # hibernation, SM and V8, E: and C:
fromsource\build.cmd                        # SpiderMonkey from source (cmd, not Git Bash); see "Deferred" below
```
QuickJS harness: `target/qjs/qjsbench.exe`, built from `spikes/v8-arena/bench/qjsbench.c`
(gcc -O2, same command as tasks/v8-arena.md). V8: `spikes/v8-arena` release build, unedited.
`src/bench.rs` here mirrors the V8 harness step for step (same scripts, prelude, Octane driver,
React app, three.js steps, one workload per process, peak working set from the OS).

### Changes to the spike
- `src/arena.rs` copy deleted; `#[path = "../../../src/arena.rs"]`. Entry points the shared
  arena lacks are listed in "src/arena.rs gaps" below; the spike supplies them locally.
- `hooks.rs`: a global spin lock (`locked`) plus `LockedRouter` around `arena::Router`, and
  `alloc_in/free_in/realloc_in` built on `with_slot` + Router. Needed because SpiderMonkey's
  helper tasks run on our worker inside the tab's arena while the page thread allocates.
- **Bug fixed** (latent in S3.2b, seen with 30-60 MB heaps, 7 crashes in 36 runs):
  SpiderMonkey's GC passes *random* address hints to VirtualAlloc. When a hint fell inside the
  slot range (0x1000_0000_0000 + 256 GiB) the hook did not carve it, so the chunk was reserved
  in another slot's address range, outside the arena, and the child crashed with a write fault
  there. Now every reservation from a thread with a target slot is carved, whatever the hint.
  0 crashes in the 36 runs after the fix.

## 1. Release benchmark: QuickJS vs V8 vs SpiderMonkey (same machine, same session)
Medians of **5** runs, one process per run, the 5 configurations interleaved per workload so
load drift hits all alike (`bench/run3.sh`). Machine load during the run: CPU median 27%,
peaks 96% (other agents building concurrently), so absolute numbers are noisy (React/QuickJS
ran ~1.8x slower than in the V8 agent's run) but ratios between engines are fair.
Octane = score (higher is better); others = ms (lower is better); WS = peak working set.
V8 = single-threaded platform (its production config). SpiderMonkey = prebuilt mozjs 153,
helper tasks on one embedder worker (its production config; SpiderMonkey's own thread pool,
`SMA_THREADS=1`, scored the same within 1-8% on richards/deltablue/crypto). SM "jitless" =
`JS::DisableJitBackend()` = C++ interpreter only, no baseline interpreter and **no inline
caches**, which is why it is slower than QuickJS.

| workload | QuickJS | V8 JIT | V8 jitless | SM JIT | SM jitless | SM JIT / V8 JIT | peak WS MB QJS / V8 / V8jl / SM / SMjl |
|---|---:|---:|---:|---:|---:|---:|---:|
| richards | 400 | 34081 | 760 | 12144 | 178 | 0.36 | 5 / 22 / 14 / 17 / 11 |
| deltablue | 361 | 51506 | 919 | 15300 | 173 | 0.30 | 6 / 36 / 18 / 35 / 14 |
| raytrace | 917 | 79105 | 2373 | 32412 | 584 | 0.41 | 6 / 38 / 18 / 30 / 17 |
| splay | 2163 | 21212 | 2445 | 15440 | 1552 | 0.73 | 188 / 581 / 313 / 339 / 240 |
| navier-stokes | 1305 | 42802 | 1087 | 26336 | 698 | 0.62 | 8 / 27 / 21 / 17 / 13 |
| crypto | 622 | 37467 | 761 | 18633 | 410 | 0.50 | 6 / 27 / 16 / 23 / 12 |
| **Octane geomean** | **784** | **40962** | **1223** | **18903** | **447** | **0.46** | |
| vs QuickJS | 1x | 52x | 1.6x | **24x** | 0.57x | | |
| React 18 + server load (ms) | 9.7 | 7.0 | 7.0 | 8.7 | 5.4 | 1.2x slower | 6 / 13 / 13 / 13 / 11 |
| renderToString 1000 rows, 1st (ms) | 52.0 | 23.7 | 23.1 | **14.7** | 58.3 | 1.6x faster | 9 / 23 / 18 / 19 / 13 |
| renderToString x30 warm (ms) | 2260 | 156 | 596 | 161 | 2346 | 1.03x slower | 11 / 44 / 42 / 62 / 54 |
| three.min.js compile only (ms) | 126 | 32.2 | 27.3 | 32.0 | 32.9 | equal | 14 / 17 / 17 / 18 / 17 |
| three.min.js parse + run (ms) | 86.3 | 39.4 | 38.5 | 39.1 | **32.8** | equal | 13 / 19 / 17 / 18 / 14 |

Raw lines: `target/bench1.txt` (not committed). Ranges per cell are printed by median.py.
- **Compute (Octane): V8 wins clearly, 2.2x on the geomean** (1.4-3.3x per test). SM JIT is still
  24x QuickJS, well past the stage exit criterion (>= 10x).
- **Framework code: a tie.** Warm React SSR 156 vs 161 ms; first render SM is faster (14.7 vs
  23.7 ms: SM's baseline interpreter warms up faster than V8's single-threaded Sparkplug/Maglev
  pipeline); bundle parse/compile equal.
- **No-JIT mode: V8 jitless is usable (1.6x QuickJS), SM jitless is not (0.57x).** With JIT
  disabled SM loses its ICs. If a no-JIT tier matters (e.g. W^X-locked or low-memory tabs),
  SM would need the portable baseline interpreter (`--enable-portable-baseline-interp`, a
  from-source build), not measured.
- **Memory:** SM JIT peaks at 0.6-1.0x V8 JIT's working set on Octane (splay 339 vs 581 MB),
  more on warm React (62 vs 44 MB). Baseline: SM ~11-17 MB, V8 ~13-22 MB, QuickJS 5-6 MB.
- Octane tuning: SM ran with its defaults (Spectre mitigations off by default, W^X on, as in
  Firefox). Not investigated further; the gap is consistent with SM's own Octane history on
  richards/deltablue.

Arena cost for SM (`SMA_ARENA=1`: IAT hooks, JS_Init and everything in the slot), median of 3,
interleaved: richards JIT 10573 vs 6927 plain, splay 14326 vs 13405, React warm 76 vs 82 ms,
three.js run 38.0 vs 38.0 ms; jitless the same within 9%. All within the noise of this
machine; peak WS +1-7 MB. Arena bump top is about 2x the GC heap (splay: 659 MB) because each
1 MiB GC chunk is carved with 1 MiB alignment slack (see the arena gaps below); the slack is
never touched, so it costs no working set and no snapshot bytes.

## 2. Hibernation, release build (`bench/hib.sh`, 3 runs per case, SM and V8)
"heap" is `grow(N)` in the tab script. GC heap = `JSGC_BYTES` (SM) or V8 used heap.
**Warning: the timings were taken while 6+ other cargo builds ran (CPU median 30%, heavy disk
traffic on E:). They are not usable as absolute numbers.** The same case ranged 130-1500 ms
(hibernate) and 4-975 ms (revive) for SM, and 26-1300 ms / 2-3800 ms for V8. The table shows
the min of 3, the best estimate of the unloaded cost. Sizes are deterministic and are the
reliable result. The C: scratch dir (`%TEMP%/sarko-sm-hib`) was deleted.

| case | GC heap | snapshot file | arena top | hibernate E: / C: (min) | revive E: / C: (min) | revive-to-first-call (min) |
|---|---:|---:|---:|---:|---:|---:|
| SM jitless idle | 0.4 MB | **3.7 MB** | 12 MB | 128 / 51 ms | 4.4 / 54 ms | 5.3 ms |
| SM JIT idle | 0.4 MB | **3.4 MB** | 12 MB | 144 / 222 ms | 5.6 / 80 ms | 7.0 ms |
| SM jitless, grow(55) | 29 MB | **44 MB** | 84 MB | 516 / 225 ms | 53 / 30 ms | 30 ms |
| SM JIT, grow(55) | 29 MB | **42 MB** | 83 MB | 207 / 374 ms | 3.7 / 3.2 ms | 4.5 ms |
| SM jitless, grow(110) | 58 MB | **80 MB** | 150 MB | 363 / 522 ms | 3.2 / 5.7 ms | 4.1 ms |
| SM JIT, grow(110) | 58 MB | **79 MB** | 149 MB | 229 / 71 ms | 3.4 / 5.4 ms | 4.7 ms |
| V8 jitless idle | 1.4 MB | 7.6 MB | 651 MB | 34 / 26 ms | 5.9 / 2.0 ms | + 0.8 ms adopt |
| V8 JIT idle | 0.8 MB | 6.6 MB | 1162 MB | 142 / 22 ms | 1.6 / 2.0 ms | + 0.8 ms adopt |
| V8 jitless, grow(25) | 28 MB | 75 MB | 745 MB | 115 / 119 ms | 4.1 / 6.4 ms | + 0.5 ms adopt |
| V8 JIT, grow(25) | 16 MB | 50 MB | 1222 MB | 317 / 58 ms | 2806 / 4.7 ms | + 0.5 ms adopt |
| V8 jitless, grow(50) | 60 MB | 145 MB | 840 MB | 236 / 178 ms | 1959 / 15 ms | + 0.6 ms adopt |
| V8 JIT, grow(50) | 31 MB | 77 MB | 1258 MB | 97 / 110 ms | 5.9 / 6.0 ms | + 0.6 ms adopt |

- The first run of the session (16:4x, before the heavy builds) was quieter. SM idle gave:
  - hibernate 13.6 ms (jitless) / 14.8 ms (JIT);
  - revive 0.58 / 0.66 ms;
  - revive-to-first-call 1.2 / 1.9 ms;
  - snapshot 3.7 / 3.4 MB.

  These match S3.2b and the V8 S3.2 table. **Re-measure on an idle machine before quoting
  any timing.**
- **Snapshot size per MB of heap: SM is about 1.35x its GC heap, V8 about 2.4-2.6x.**
  - At about 30 MB of heap, SM writes 42-44 MB; V8 writes 75 MB jitless.
  - At about 60 MB of heap, SM writes 79-80 MB; V8 writes 145 MB jitless.
  - Idle: SM 3.4-3.7 MB, V8 6.6-7.6 MB.
- Revive-to-first-call (SM) is the sum of:
  - mapping the snapshot;
  - the child's own JS_Init (0.2-0.4 ms);
  - adopting 49 KB of statics/TLS plus the JIT pages (0.0-0.2 ms);
  - one trivial call (`ping()`).

  In the JIT case the child runs the parent's Ion code with no recompilation: `ion=true` on the
  first probe, and the JIT pages are unchanged.
- A SM tab's address space is its working heap (arena top 12-150 MB). V8 reserves 0.65-1.26 GB.

## src/arena.rs gaps (supplied locally by the spike; src/arena.rs not edited)

Update (wave 3, tasks/js-engine.md): 1 and 2 are now in src/arena.rs (`alloc_in`/`free_in`/
`realloc_in` under a per-slot lock taken by every allocator entry point; `reserve_in` /
`Arena::reserve`). The spike still uses its local copies.
1. **Cross-thread allocation.** SM's GC sweeping and Ion compiles allocate and free in the
   tab's arena from a helper thread while the page thread allocates. The spike wraps `Router`
   in a global spin lock (`hooks::locked`, `LockedRouter`). A future V8 worker pool needs the
   same. Shape for src/arena.rs:
   - `pub fn alloc_in(slot, size, align) -> *mut u8`;
   - `pub fn free_in(ptr)`;
   - `pub fn realloc_in(ptr, align, size)`;
   - all three, and `Router`, taking a per-slot lock stored in `Header`.
2. **Reserve-only aligned carve**: `Arena::reserve(len, align) -> addr`, the same as V8 S3.2
   remaining issue 2. Today a 1 MiB-aligned GC chunk costs 2 MiB of bump space and its commit
   charge.
3. The old copy's `DATA_BYTES` is gone. The v3 file size stands in for it.

## 3. Recommendation
**SpiderMonkey is the content-process JS backend: prebuilt mozjs, one process per tab** (this
matches the lead's integration plan). The deciding numbers:
- **Hibernation**
  - Snapshots are about 1.35x the GC heap; V8's are about 2.5x. Idle: 3.4-3.7 MB vs
    6.6-7.6 MB. 60 MB heap: 79-80 MB vs 145 MB.
  - A tab's address space is MBs, not V8's 0.65-1.26 GB.
  - JIT code survives a cross-process revive.
  - On a quiet machine: revive about 0.6 ms plus about 1 ms to the first call, the same class
    as V8.
- **Speed**
  - SM JIT is 24x QuickJS on Octane (V8 is 52x). Both are above the stage exit (>= 10x).
  - Warm React SSR is a tie: 161 vs 156 ms.
  - SM is faster on the first React render: 14.7 vs 23.7 ms.
  - Bundle parse and compile are equal.
- **Engineering**
  - No Oilpan cage or IsolateGroup.
  - 49 KB of statics are adopted wholesale.
  - Helper threads are owned by the embedder.
  - A credible path to several tabs per process (next section). V8 has no such path.

What V8 would buy:
- 2.2x on compute-bound JS (Octane geomean).
- A usable jitless mode: 1.6x QuickJS, against SM's 0.57x.

Pick V8 instead only if peak compute matters more than snapshot size and tab density.

## Deferred: several runtimes per process
Status: **designed, patches written, UNTESTED** (never compiled or run). The lead stopped the
from-source build before the C++ compile. Process-per-tab with prebuilt mozjs is the current
plan. This section is meant to let a later wave pick it up without rediscovery.

### Why
- Today each tab is a process: about 11-17 MB baseline working set per SM process, plus one
  JS_Init and one OS process per tab.
- With several runtimes per process, one JS_Init and its process state (self-hosted code
  cache, ICU data, helper workers, the exe image) are shared by many tabs.
- Each tab stays its own arena, hibernated and revived on its own.
- Expected gains:
  - lower per-tab memory: the per-process baseline is paid once;
  - cheaper tab creation (no process spawn);
  - revive into an already warm process: no JS_Init, no statics adoption, only 4 TLS words
    and 2 thread overrides.
- S3.2b showed this layout already works jitless and JIT, through GCs, except for the
  blockers below.

### Patch files (in the repo, UNTESTED)
`spikes/spidermonkey-arena/patches/`, base mozjs_sys 153.9.0-0 (crate root, `patch -p1`):
- `00-configure-skip-atlmfc.patch`: build only (see the recipe below).
- `01-per-tab-jit-pool.patch`: blocker 1.
- `02-per-tab-source-cache.patch`: blocker 3.

The patched tree itself is `spikes/spidermonkey-arena/mozjs-sys`. It is git-ignored; recreate
it by copying the registry crate and applying the patches. Every change is marked
`sarko patch:`.

The embedder side is written but never compiled. It is in `spikes/spidermonkey-arena/src/`:
- `tabs.rs`, cargo feature `patched`;
- the worker routing in `main.rs` (`ROUTE_BY_ADDRESS`, `tabs::TaskScope`).

Source locations below are relative to `mozjs_sys-153.9.0-0/mozjs/js/src`.

### Blocker 1: process-wide JIT code pool (MEDIUM)
- **Where**
  - `jit/ProcessExecutableMemory.cpp:894`: `MOZ_RUNINIT static ProcessExecutableMemory
    execMemory;`, one 2044 MiB reservation per process plus one page bitmap for all runtimes.
  - The class is at :686. The reservation is made in `ReserveProcessExecutableMemory` (:306,
    Windows).
  - The Windows unwind record is written by `RegisterExecutableMemory` (:199), using
    `RtlAddGrowableFunctionTable`.
  - Every user goes through the free functions at :896-1000:
    - `AllocateExecutableMemory` / `DeallocateExecutableMemory`;
    - `LikelyAvailableExecutableMemory`, `CanLikelyAllocateMoreExecutableMemory`;
    - `AddressIsInExecutableMemory`, used to choose rel32 jumps in `jit/x64/Assembler-x64.cpp:131`;
    - `ReprotectRegion` (W^X).
  - The JIT allocator calls them from `ExecutableAllocator::systemAlloc`
    (`jit/ExecutableAllocator.cpp:322`); wasm calls them from `wasm/WasmCode.cpp:77` and
    `wasm/WasmBuiltins.cpp:2353`.
  - The pool is initialised from `JitContext.cpp:144` (in JS_Init).
- **Today (process per tab)**
  - The spike pins the pool at `0x2000_0000_0000`.
  - It saves the committed pages to a `.exec` sidecar.
  - The child copies the pages back and adopts the bitmap.
  - Two runtimes in one process would collide in that pool.
- **Patch (01)**
  - Rename the static to `sProcessExecMemory`.
  - Add `static thread_local ProcessExecutableMemory* sThreadExecMemory`.
  - `#define execMemory (sThreadExecMemory ? *sThreadExecMemory : sProcessExecMemory)`, so
    every free function uses the thread's pool.
  - Add a runtime page limit `maxPages_` (`init(maxBytes)`, `maxBytes()`). `allocate` and
    `containsAddress` use it instead of `MaxCodePages` / `MaxCodeBytesPerProcess`.
  - New `extern "C"` entry points:
    - `sarko_NewExecutableMemory(bytes)`: a pool object made with `js_malloc`. It reserves
      through VirtualAlloc, which the IAT hook carves into the calling thread's slot. The spike
      uses 64 MiB.
    - `sarko_SetThreadExecutableMemory(pool) -> previous`.
    - `sarko_ReregisterExecutableMemory(pool)`: calls `RtlAddGrowableFunctionTable` again for
      the record page after a revive. It sets the page to RW, falling back to WRITECOPY for
      copy-on-write views.
- **Effect**
  - Each tab's JIT code and bitmap live in its arena and ship in its snapshot.
  - No pinned pool, no `.exec` sidecar, nothing shared.
  - W^X `ReprotectRegion` uses VirtualAlloc(MEM_COMMIT), which the existing hook already maps
    to WRITECOPY forms inside copy-on-write views.
- **Caveats**
  - wasm builtin thunks (`WasmBuiltins.cpp:2353`) are created once per process. They would
    land in whichever pool is current; give them the process pool explicitly.
  - Off-thread wasm compiles allocate code on helper threads. The worker must set the override
    (TaskScope does).
  - `LikelyAvailableExecutableMemory` now reports per pool, so wasm tiering heuristics see
    64 MiB instead of 2 GiB.

### Blocker 2: background task routing (LOW-MEDIUM, no patch planned)
- **Where**
  - `vm/HelperThreads.cpp:61`: `gHelperThreadState` (process global).
  - `GlobalHelperThreadState::dispatch` at :262 picks the highest-priority task from global
    worklists. That task may belong to any runtime.
  - `AutoHelperTaskQueue::dispatchQueuedTasks` (:695) calls the embedder callback with an
    opaque `JS::HelperThreadTask*` (`vm/HelperThreadTask.h:74`). It carries no runtime.
  - `JS::SetHelperThreadTaskCallback` is at :134.
- **Proposed: route by address.**
  - Task objects live inside their runtime: GCParallelTask members of GCRuntime, IonCompileTask
    in the compile's LifoAlloc, and so on. All are allocated on the tab thread inside the
    arena.
  - So `slot_of(task)` names the tab. The worker runs the task with `with_slot(slot)` and that
    tab's overrides (`tabs::TaskScope`).
  - Written in `main.rs` behind `ROUTE_BY_ADDRESS`. It counts tasks whose object is in the slot
    vs elsewhere (`TASKS_IN_SLOT` / `TASKS_ELSEWHERE`, printed by `print_counters`). **Not run
    yet**: the first check of the prototype is that "elsewhere" stays 0.
- **Hibernate quiescence**
  - Tasks still queued in SM's global worklists cannot be seen by the embedder.
  - Option A: pass a high thread count to the callback, so every submitted task is dispatched
    to the embedder at once. The embedder then queues and drains per slot. Check parallel
    marking first: its tasks wait on each other, so running them serially on one worker could
    deadlock.
  - Option B: a per-runtime `WaitForAllHelperThreads`.
- **Fallback patch if routing by address fails**: add `virtual JSRuntime* runtime()` to
  `HelperThreadTask` (about 10 subclasses, about 40 lines), and pass it to the callback.

### Blocker 3: script source text cache (HIGH without a patch)
- **Where**
  - `vm/SharedImmutableStringsCache.h:38`: `static SharedImmutableStringsCache singleton_`;
    `getSingleton()` at :163.
  - Users in `vm/JSScript.cpp`:
    - :1572 `setUncompressedSourceHelper`;
    - :1658 `initializeWithUnretrievableCompressedSource`;
    - :1699 `assignSource`;
    - :1805 `SourceCompressionTaskEntry::workEncodingSpecific`;
    - :2162 `GetOrCreateStringZ` (filenames).
  - Purge in `gc/GC.cpp:2716` (main runtimes only); init in `vm/Initialization.cpp:191`.
- **Failure today**
  - With JS_Init outside the arena, a tab's ScriptSources point into the process cache's
    system-heap table, and the table's storage grows inside whichever tab inserts.
  - The child's first full GC crashes in `MutexImpl::lock` (S3.2b blocker 4).
  - Sources must not be discarded instead: lazy functions re-parse from source.
- **Patch (02)**
  - `getSingleton()` returns a `thread_local` override when it is set.
  - Add `createStandalone()`, made with `js_malloc` and the class's private constructor.
  - New `extern "C"` entry points: `sarko_NewStringsCache()` and
    `sarko_SetThreadStringsCache(cache) -> previous`.
  - Each `StringBox` already records its owning cache (`cache_`), so a free from any thread
    locks the right cache.
  - The GC purge runs on the tab thread, so it purges that tab's cache.

### Blocker 4: thread-local context pointers (LOW, no patch)
- **What**: `TlsContext` (`vm/Runtime.cpp:54`), `TlsGCContext` (`gc/GC.cpp:320`),
  `TlsJitContext` (`jit/JitContext.cpp:43`) and `TlsLightLockHeld` (`gc/LightLock.cpp:23`).
  A JSContext is bound to the thread that created it.
- **Approach**
  - One OS thread per tab. On revive, write the tab's 4 TLS words into that thread's TLS
    block; offsets come from the linker map (`statics.rs`, `restore(.., data=false, tls=true)`).
  - A tab-swapping thread would just rewrite those words.
  - The two new overrides (`sThreadExecMemory`, `sThreadCache`) are SM thread-locals too. Set
    them through the API after the restore.

### Other process state to watch
- `WellKnownParserAtoms` (`frontend/ParserAtom.cpp:1220`) and other JS_Init tables are
  read-only after init. They are identical in every process of the same exe, and tabs only
  reference them by index or exe address. Fine.
- `DateTimeInfo::instance` (time zone cache): process-wide and refreshed lazily. The audit
  should confirm no tab pointer goes into it.
- mozjs (Rust) `JSEngine`: the tab's `Runtime` holds an `Arc` on the system heap of the process
  that built it. Never drop it in another process (leak it, or patch mozjs to hold a plain
  handle).
- wasm: process-wide code lookup tables and builtin thunks. Not evaluated; out of scope until
  wasm is.
- Slot address hints: a thread outside any arena whose random GC hint lands in a *free* slot
  reserves memory there (`hooks.rs` ponytail note). With several tabs per process, drop such
  hints or reserve all slots up front.

### The test that proves it (prototype `sm-arena tabs`, feature `patched`)
1. Build mozjs from source with patches 00-02 (recipe below). Link the spike against the
   produced archive: `MOZJS_ARCHIVE=<path>/libmozjs-x86_64-pc-windows-msvc.tar.gz cargo build
   --release --features patched --target-dir target-patched`.
2. Parent process:
   - JS_Init outside any arena; helper callback with routing by address.
   - Start a **neighbour** runtime on thread 2, outside the arenas, on the process pool and
     cache. It runs JIT-hot code plus a full GC on demand.
   - Create tab A in its own arena. Inside it, create its own cache and 64 MiB pool, select
     them on the thread, then build the runtime and global and run the probe script.
   - Warm the JIT, run a GC, warm again.
   - Check that A's JIT pages are committed in A's pool and the process pool did not grow from
     A, and that the audit finds no heap pointers.
   - Save A's TLS words and hibernate A; the snapshot contains the JIT code.
3. Child process:
   - Its own JS_Init and its own neighbour runtime (running).
   - Revive A. Restore **only** A's TLS words, adopting no statics.
   - Select A's pool and cache; call `sarko_ReregisterExecutableMemory`.
4. Pass criteria in the child:
   - The first probe gives correct values and `ion=true`, with no new JIT pages.
   - Full GC, then 5 rounds of allocation plus GC, then the probe again.
   - The neighbour runs plus GC in between, and A's probe still passes after it.
   - `TASKS_ELSEWHERE == 0` for A's tasks; `CHILD OK`.
5. Then: two arena tabs in one process, hibernated and revived independently, in either order.

### From-source build recipe (Windows), as far as it got
- **Toolchain**
  - Rust `1.99.1-x86_64-pc-windows-msvc`.
  - MSVC 2022 Build Tools 14.44 and Windows SDK 10.0.26100. ATL/MFC are **not installed**; see
    patch 00.
  - LLVM 23 in `C:\Program Files\LLVM` (clang-cl, lld-link, llvm-lib, libclang for bindgen).
  - Python 3: the scoop python3 3.14 passed configure.
  - **moztools 4.0** from servo, no MozillaBuild install: <https://github.com/servo/servo-build-deps/releases/download/msvc-deps/moztools-4.0.zip>
    (143 MB zip, 345 MB and 15.8k files unpacked). It provides `mozmake` and msys2 sh/perl/m4.
- **Workspace**
  - `spikes/spidermonkey-arena/fromsource/` (tracked) depends on `mozjs = "=0.29.1"` with
    `[patch.crates-io] mozjs_sys = { path = "../mozjs-sys" }`.
  - It inherits the spike's `.cargo/config.toml` (target msvc).
  - `MOZJS_CREATE_ARCHIVE=1` writes the archive into its target dir.
- **Env** (`fromsource/build.cmd`; run it from **cmd**, not Git Bash, so two msys runtimes do
  not mix):
  - `MOZTOOLS_PATH=<moztools-4.0>`, `MOZJS_FROM_SOURCE=1`, `MOZJS_CREATE_ARCHIVE=1`;
  - `LIBCLANG_PATH=C:\Program Files\LLVM\bin`, LLVM bin first on PATH;
  - `CC=CXX=clang-cl.exe`, `AR=llvm-lib.exe`;
  - **`CARGO_HOME` without spaces** (build.cmd uses `target\cargo-home`).
- **Workarounds found**
  1. Configure dies with "Cannot find the ATL/MFC headers" (`build/moz.configure/windows.configure`
     `include_path` and `lib_path_for`). It is only a directory check; patch 00 disables it.
     The alternative is installing the VS component "C++ ATL for latest build tools" (needs
     space on C:).
  2. Compile dies with `clang-cl: error: no such file or directory:
     'Administrator/.cargo/registry/.../encoding_c_mem-0.2.6/include'`. `mozjs_sys/build.rs`
     passes the `DEP_*_INCLUDE` dirs in `CPPFLAGS`, which the makefiles split on spaces. Fix: a
     space-free CARGO_HOME. With it, the next attempt failed early with
     `The parameter is incorrect. (os error 87)` and was stopped there, not investigated.
     Suspects: the fresh CARGO_HOME re-download, or the rustup proxy under a different
     CARGO_HOME. A short-path (8.3) rewrite of the include dirs in build.rs is the other fix.
- **Timings and disk**
  - Copying the 170 MB crate onto exFAT took **43 min** (many small files). Use robocopy, or
    keep the tree on NTFS if space allows.
  - Configure: 13 min under load.
  - C++ compile: estimated 20-40 min on 16 cores (about 150 unified files; never reached).
  - Disk estimate: 3-5 GB build dir, about 90 MB archive (the prebuilt one is 91 MB, with a
    390 MB `js_static.lib`).
- Cleanup done after the stop: the temporary CARGO_HOME, moztools and the fromsource build
  output were deleted. The patched source copy `mozjs-sys/` (git-ignored) is kept.
