# JS engine: SpiderMonkey as the Blitz browser's JS engine (wave 3, P0)

Stream `jsengine`, branch `agent/jsengine`. Builds and gates run on the build VM (SSD numbers).

## Architecture
- `src/js.rs` is engine-neutral: `Arg`/`Ret`, the host registration (`set_host`,
  `set_module_host`), the shared dispatcher (`dispatch`, `log`, `module_*`) and a `JsBackend`
  trait (new context in a slot, eval, call global function with (number, string), module
  load / import() completion, `revived`, `freeze`, heap size, name). The free functions
  (`js::eval`, `js::call`, ...) forward to the process's backend (`set_backend`, once, before
  the first context; default QuickJS). One backend per process; a snapshot can only be revived
  by the backend that wrote it.
- `src/js_quickjs.rs`: the QuickJS backend (csrc/shim.c), unchanged behaviour.
- `spikes/blitz-arena/src/js_sm/` (feature `spidermonkey`): the SpiderMonkey backend.
  - `mod.rs`: contexts (one global per context; contexts of a slot share one JSRuntime), eval,
    call, `__n` as a JSNative calling `js::dispatch`, error reporting (message + stack, as in
    the shim), promise jobs (internal job queue + script environment preparer for uncaught job
    errors), ES modules (load hook, synchronous graph from the host's prefetch, import() parked
    by id like the QuickJS shim, import.meta.url), Math.random reseed on revive.
  - `hooks.rs`: IAT hooks on the exe (malloc family, VirtualAlloc/VirtualFree, CRT exit).
    C heap goes to the current arena; GC chunks are carved from the slot with
    `arena::reserve_in` (16 MiB batches of 1 MiB chunks, released chunks recycled); the 2 GiB
    JIT code pool is reserved per tab *inside its slot* (reserve-only: costs no memory and no
    snapshot bytes until code is committed), so JIT code hibernates with the tab and needs no
    sidecar. CRT `exit` becomes TerminateProcess (SpiderMonkey's static destructors must not
    run on an adopted world).
  - `statics.rs`: SpiderMonkey's process state located through the linker map (`/MAP`, map
    validated against a SpiderMonkey symbol's runtime address): ~49 KB of `.data` + the
    page thread's TLS words, saved to / loaded from a flat buffer.
  - `world.rs`: one SpiderMonkey *world* per tab. Each tab runs its own JS_Init inside its arena
    on pristine statics, so every process singleton it creates (helper-thread state, source
    cache, JIT pool bookkeeping) lives in the tab. The live statics + TLS words are swapped when
    another tab's JS runs; at `freeze` (before hibernate) the world is saved into the arena; on
    the first entry after a revive (any process) a fresh JS_Init on pristine statics redoes the
    OS registrations (unwind table of the pool, whose pages are already in the slot), then the
    tab's world is adopted. Background tasks (GC sweep/decommit, off-thread Ion) run on one
    worker thread we own, inside the live world's arena, and are drained at the end of every
    engine entry: nothing is in flight while a tab switches, navigates (arena reset) or
    hibernates.
  - With process per tab there is one world per process and swapping never happens; the
    browser today hosts several tabs per process, which this supports at the cost of a 49 KB
    copy per tab switch.
- `src/arena.rs` + `src/arena_shared.rs`: per-slot allocator lock taken by every allocator
  entry point (Router, QuickJS hooks), `alloc_in` / `free_in` / `realloc_in` (any thread),
  `reserve_in(slot, len, align)` / `Arena::reserve` (reserve-only carve, always past revived
  views). The arena's own page calls go to KernelBase directly so the engine hooks never see
  them. Snapshot format unchanged (v3).
- `spikes/blitz-arena/src/jsrevive.rs`: `browser --selftest --jsrevive`, cross-process revive
  of a JS-heavy session (jstest page + hot function, react.dev) for either engine; with
  SpiderMonkey it checks the child runs the parent's Ion code (`inIon()`, testing functions
  enabled by `SARKO_SM_TESTING=1`) and commits no new JIT pages.

## How to switch engines
- Default build (GNU toolchain): QuickJS only, as before.
- SpiderMonkey build (MSVC toolchain, the prebuilt mozjs is an MSVC library; VS Build Tools
  installed on the VM by `scripts/vm-setup.ps1`):
  ```
  cargo +1.99.1-x86_64-pc-windows-msvc build -p blitz-arena --profile fast --features spidermonkey --target x86_64-pc-windows-msvc --bin browser
  target/x86_64-pc-windows-msvc/fast/browser.exe --selftest --jstest
  ```
  The first build downloads the prebuilt `libmozjs` archive (~90 MB) from servo/mozjs releases.
  `.cargo/config.toml` links the MSVC target without ASLR, with a 32 MiB stack and `/MAP` (the
  map must stay next to the exe or in `deps/`).
- In a SpiderMonkey build, `SARKO_JS=quickjs` selects QuickJS at runtime.
- Dependency conflict: mozjs_sys 153.9 pins ICU4X `~2.1` (icu_capi, mozjs_icu_collator) while
  parley 0.14 needs ICU4X ^2.4, and Cargo unifies one 2.x. `vendor/icu_capi` and
  `vendor/mozjs_icu_collator` are the crates.io sources with the requirements relaxed to
  `^2.1.1` (and icu_capi's optional icu_experimental removed), wired via `[patch.crates-io]`.
  Every change is marked `sarko patch:`.

## Measurements (build VM, SSD, 4 vCPU, 2026-12-13; one run each)
Gates, `fast` profile, MSVC build with the feature on, both engines from the same exe
(`SARKO_JS=quickjs` for QuickJS):
| check | SpiderMonkey | QuickJS |
|---|---|---|
| `--selftest --jstest` | 12/12, hibernate 22.1 ms, revive 0.44 ms | 12/12, 14.6 ms, 0.28 ms |
| `--selftest` tab 0 / tab 2 identical across processes | true / true (tab 1 HN differs by design) | true / true |
| `--selftest` tab 0 hibernate; revive in process / in child | 10.6 ms; 0.39 / 0.46 ms | 4.3 ms; 0.27 / 0.25 ms |
| `--selftest --jsrevive` | PASS: child's first call runs Ion (`inIon` 1), JIT code 132 KB before and after (no recompile), 35 ms for `hot(2e6)`; react.dev tab revived and runs script | n/a |
`cargo test -p sarko` (GNU): 25 passed, 4 ignored (child-side helpers). Default GNU
`cargo check -p blitz-arena` clean for browser, bench, sarko-host.

Octane subset in a tab (`bench --only js --no-edge`, release, MSVC build):
| test | SpiderMonkey | QuickJS | ratio |
|---|---:|---:|---:|
| Richards | 11568 | 455 | 25.4x |
| DeltaBlue | 15928 | 482 | 33.0x |
| RayTrace | 28757 | 819 | 35.1x |
| NavierStokes | 24041 | 938 | 25.6x |
| geomean | 18892 | 641 | **29.5x** (exit criterion >= 10x) |

YouTube home (`browser --selftest --probe https://www.youtube.com/`, release):
| | SpiderMonkey | QuickJS |
|---|---|---|
| scripts run | 43 | 44 |
| js errors (log level 2 lines) | 5 | 32 |
| JS heap | 3.3 MB (JSGC_BYTES: GC heap only) | 64.4 MB (all malloc) |
| page text / ink | 24 words / 2694 | 24 words / 2694 |
Neither renders the feed. The engines fail at different points: on SpiderMonkey the
webcomponents polyfill throws early (`items is undefined` in its iterator path), so less
app code runs afterwards, and the heap numbers measure different things. Next step:
compare the first failing op of each (DOM-op gaps, not engine bugs).

Arena "used" (bump top) for a SpiderMonkey tab includes the 2 GiB reserve-only JIT pool
(e.g. example.com 2067 MB vs 5.6 MB). The pool is never committed beyond the code in it.
Snapshots skip it (v3 stores no uncommitted chunks), and `snapshot_layout` now skips whole
unreadable runs (example.com hibernate with SpiderMonkey went from 16.6 to 10.6 ms). Use the snapshot file size, not `used()`, to compare engines.

## Remaining gaps
- **Per-tab memory display**: `Arena::used()` counts the reserved pool (see above). Bench
  memory suites that read `used()` overstate SpiderMonkey tabs. Fix: count committed pages, or
  subtract `reserve_in` totals (a header field would need a v3 header change).
- **Watchdog**: QuickJS interrupts scripts after 5 s; the SpiderMonkey backend has no interrupt
  callback yet, so a runaway script hangs the tab. Plan: `JS_AddInterruptCallback` plus a timer
  thread calling `JS_RequestInterruptCallback` (thread-safe) when an entry passes its deadline.
- **Background work is drained at the end of every entry** (world.rs): off-thread Ion and
  background sweeping cannot outlive a call. This is safe for arena reset, close and tab
  switches, which the engine does without telling the backend. Upgrade path: a `js::discard(slot)`
  hook before `Arena::reset`/drop, then drain only on switch or freeze.
- **Several tabs per process**: works through world swapping (49 KB copy, drain per switch).
  Process per tab (sarko_content, process stream) needs no swap. The patched-mozjs route for
  shared JS_Init is still in spidermonkey-arena.md "Deferred".
- **Per-slot lock cost for QuickJS**: every arena allocation now takes an uncontended
  per-slot spin lock. Not yet measured on the GNU build against the previous bench report.
  Run `bench --only js` there before merging; the budget is -5%.
- **Linker map at runtime**: statics.rs parses the 80 MB map once per process (well under a
  second in release). A build-time table needs a post-link step; a cache keyed by exe
  size+mtime would also do.
- **Testing functions** (`inIon` etc.) are on globals only with `SARKO_SM_TESTING=1` (selftest).
- **Not evaluated**: wasm (process-wide code tables), workers on SpiderMonkey beyond the shared
  runtime (contexts are extra globals in the tab's runtime), Intl-heavy pages after revive,
  GNU target (the prebuilt mozjs is MSVC-only; the GNU build stays QuickJS-only).
- **ICU4X patch**: vendor/icu_capi and vendor/mozjs_icu_collator relax `~2.1.1` pins. They
  compile against ICU4X 2.4 with deprecation warnings only. Drop the patch when mozjs moves
  to ICU4X >= 2.4.

## How to reproduce (VM)
```
bash ../../sarko/scripts/vmb.sh jsengine 'cargo +1.99.1-x86_64-pc-windows-msvc build -p blitz-arena --features spidermonkey --target x86_64-pc-windows-msvc --profile fast --bin browser'
# then, with SARKO_DATA set to a scratch folder:
browser.exe --selftest [--jstest|--jsrevive|--probe <url>]      # SARKO_JS=quickjs for QuickJS
bench.exe --only js --no-edge                                   # release build
```
