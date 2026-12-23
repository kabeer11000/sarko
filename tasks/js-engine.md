# JS engine: SpiderMonkey as the Blitz browser's JS engine (wave 3, P0)

Stream `jsengine`, branch `agent/jsengine`. Builds and gates run on the build VM (SSD numbers).

## Architecture
- SpiderMonkey is the only JS engine (QuickJS removed 2026-12-15, see "QuickJS removed").
- `spikes/blitz-arena/src/js.rs`: the page side: `Arg`/`Ret`, the host registration
  (`set_host`, `set_module_host`, `set_bindings`), the shared dispatcher (`dispatch`, `log`,
  `module_*`, `bind_call`) and free functions (`js::eval`, `js::call`, new context in a slot,
  module load / import() completion, `revived`, `freeze`, heap size, realms, name) that call
  `js_sm::SpiderMonkey` directly.
- `spikes/blitz-arena/src/js_sm/`: the SpiderMonkey engine.
  - `mod.rs`: contexts (one global per context; contexts of a slot share one JSRuntime), eval,
    call, `__n` as a JSNative calling `js::dispatch`, error reporting (message + stack, as in
    the shim), promise jobs (internal job queue + script environment preparer for uncaught job
    errors), ES modules (load hook, synchronous graph from the host's prefetch, import() parked
    by id, import.meta.url), Math.random reseed on revive.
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
    tab's world is adopted. Background tasks (GC sweep/decommit, off-thread Ion, source
    compression) run on three worker threads we own, inside the arena of the world that queued
    them, and may outlive the engine entry; they are drained before a world switch or creation,
    at freeze, and before any arena snapshot, reset, unmap or audit (`arena::set_quiesce`):
    nothing is in flight while a tab switches, navigates or hibernates.
  - With process per tab there is one world per process and swapping never happens; the
    browser today hosts several tabs per process, which this supports at the cost of a 49 KB
    copy per tab switch.
- `src/arena.rs` + `src/arena_shared.rs`: per-slot allocator lock taken by every allocator
  entry point (Router, the SpiderMonkey hooks), `alloc_in` / `free_in` / `realloc_in` (any thread),
  `reserve_in(slot, len, align)` / `Arena::reserve` (reserve-only carve, always past revived
  views). The arena's own page calls go to KernelBase directly so the engine hooks never see
  them. Snapshot format unchanged (v3).
- `spikes/blitz-arena/src/jsrevive.rs`: `browser --selftest --jsrevive`, cross-process revive
  of a JS-heavy session (jstest page + hot function, react.dev); it checks the child runs the parent's Ion code (`inIon()`, testing functions
  enabled by `SARKO_SM_TESTING=1`) and commits no new JIT pages.

## Building
- `rust-toolchain.toml` leaves the host to rustup: on Windows that is MSVC, which the prebuilt
  mozjs (an MSVC library) needs; `mozjs` is a plain dependency of blitz-arena. Plain `cargo build -p blitz-arena --release --bin
  browser` builds it; VS 2022 Build Tools (C++ workload + Windows SDK) are required (VMs:
  `scripts/vm-setup.ps1`; the owner's machine has 14.44 + SDK 10.0.26100 in Program Files (x86)).
  The first build downloads the prebuilt `libmozjs` archive (~90 MB) from servo/mozjs releases.
- `.cargo/config.toml` links the MSVC target without ASLR (`/DYNAMICBASE:NO /HIGHENTROPYVA:NO`),
  with a 32 MiB stack and `/MAP`. MSVC bins are `target/<profile>/deps/<name>.exe` (no hash) and
  the map `deps/<name>.map`; the backend reads the map at startup (next to the exe as
  `<name>.map`, or in `deps/`) unless `<exe>.smlayout` (its parsed result, written on the first
  run) matches the exe. Ship both together: a map from another build is rejected.
- Script time limit: `js::with_time_limit(ms, || ...)` per engine entry; default 10 s
  (js_sm/watchdog.rs: interrupt callback + timer thread calling
  `JS_RequestInterruptCallback`).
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

## Wave 3b (SpiderMonkey default), measured on sarko-vm1/vm3 (SSD), 2026-12-13
- Gates, MSVC release build of the merged tree (SM default): vm-gates build ok, selftest tab0/tab2
  identical ok, jstest 12/12, media 20/20; `--jsrevive` PASS (child runs parent Ion code, JIT
  132 KB before/after); sarko-host `--selftest` 0 failures; QuickJS from the same exe
  (`SARKO_JS=quickjs`) selftest + jstest 12/12. dumpbin: image base 0x140000000, no dynamic
  base. GNU QuickJS-only `cargo check` (browser, sarko-host, bench) clean. `cargo test -p sarko`
  (MSVC) 28 passed; one earlier run failed e2e::page_state_survives_process_restart (flaky,
  owned by the e2eflake stream).
- Octane in a tab (release, SM): DeltaBlue 23472, NavierStokes 26310, RayTrace 42919,
  Richards 17499.
- **Per-slot lock cost** (GNU release QuickJS, `bench --only js`, mine vs master 2227e8b
  interleaved, 3 runs each on vm3, medians): DeltaBlue 601 vs 608, NavierStokes 1878 vs 1879,
  RayTrace 1284 vs 1289, Richards 607 vs 638 (-4.9%); geomean about -1.5%, inside the -5%
  budget. Kept as is.
- **Memory** (`bench --only mem --quick`, fixture mix): per-tab private SM 23.5 MB vs QuickJS
  17.6 MB; 20 tabs live private 617 vs 497 MB. The owner's 5-tab real-site session showed
  1.0 GB vs 330 MB. Changes: nursery capped at 4 MiB per tab (SpiderMonkey's default max is
  64 MiB, sized for one runtime per process), no empty chunks retained
  (JSGC_MIN_EMPTY_CHUNK_COUNT 0), decommitted pages inside revived copy-on-write views are no
  longer zero-filled at decommit (that dirtied every freed page; they are zeroed on reuse), and
  the linker map is streamed instead of read whole (82 MB). The fixture mix allocates too little
  to show the nursery change; re-measure the owner's session (not done: VMs shut down).
- **YouTube home** (fast build, both engines behave the same, 1 JS error each): first blocker was
  `classList is not iterable` (prelude.js ClassList lacked Symbol.iterator; fixed, plus
  value/keys/values/entries). Next blocker: ShadyDOM polyfill (webcomponents-sd.js `yc` -> `u`)
  reads `__shady` of null, i.e. a DOM traversal op returns null where a node is expected.
  ytInitialData, ytcfg, Polymer and `<ytd-app>` exist; 0 `ytd-rich-item-renderer`. This is a
  DOM gap (jsdom/platform.js), not an engine one.

## QuickJS removed (Q0, stream drop-quickjs, 2026-12-15)
Owner decision 2026-12-14: SpiderMonkey only. What went and why:
- `src/js_quickjs.rs`, `csrc/shim.c` (all of it was QuickJS), `vendor/quickjs-ng` (56 files,
  100k lines), the cc build of both crates (build.rs files keep only the Linux `-no-pie` link).
  The arena's QuickJS malloc hooks (`js_malloc`/`calloc`/`free`/`realloc`) went;
  `js_usable_size` stays (SpiderMonkey's `_msize` hook).
- `SARKO_JS`, `select_js_engine`, `js::set_backend` and the `JsBackend` trait: with one engine
  the trait was indirection only. `js.rs` moved to spikes/blitz-arena/src (its only user) and
  calls `js_sm::SpiderMonkey`'s methods directly; the dispatcher/bindings/module registries
  are unchanged. `mozjs` is a plain dependency (feature `spidermonkey` gone; default features
  `media-wip`). `.cargo/config.toml` lost the windows-gnu section; rust-toolchain.toml and
  README lost the GNU/QuickJS build.
- web/intl.js (the Intl polyfill QuickJS needed; SpiderMonkey has ICU Intl) and its loader in
  web.js. jsrevive's -1 (no Intl / no inIon) branches.
- The legacy own-engine browser in the root crate (src/main.rs, page, dom, html, css, style,
  layout, paint, fonts; nothing built or ran it: no script, bench or doc used the `sarko` bin)
  and its QuickJS e2e test (src/e2e.rs). The root crate is now a library (`src/lib.rs`: arena +
  net) whose tests keep the cross-process hibernation proof without a JS engine
  (`arena::tests::revive_in_child_process`, the v3/v4 child tests). Cross-process JS revive
  coverage is blitz-arena's `--jsrevive`, `--selftest` and the stream selftests.
- Already on SpiderMonkey, only comments changed: workers (web/worker.rs: `js::new_context` on
  the tab's slot = another global on the tab's runtime), iframes (`new_realm`), embed heap
  bytes.
- Left as is: spikes/qjit and spikes/v8-arena/bench/qjsbench.c compile against the removed
  vendor/quickjs-ng by hand (archived evaluations; restore the folder from git history to rerun
  them). scripts/vm-setup.ps1 still installs the GNU host for the old Windows VMs (off).
- Measured (VM-built release exes, run locally on E: exFAT; master = c273d14 built the same
  way; `bench --quick --no-c --no-net --only mem,hib`, medians of 3 alternating runs):
  browser.exe 71.66 -> 70.55 MB. Per-tab arena (N=5/20) 24.52/24.53 -> 24.54/24.52 MB,
  per-page arena and snapshot sizes within +-0.5% (timers snapshot 8.69 -> 9.00 MB, +3.6%,
  run-to-run spread). Child boot 17-25 -> 15-20 ms. Hibernate/revive times were lower on
  every page (HDD noise dominates; not claimed as a gain). WPT full: 7993/8357 on both builds,
  per-subtest results identical (only blob: URL ports differ). jstest 44 PASS on both.
  Gates: `cargo test -p sarko` 25 passed / 5 ignored; `--selftest` (tab 0/2 cross-process
  pixel-identical), `--jsrevive` PASS (inIon 1, Intl identical), `--media` 16+5, `--forms`
  43+6, `--dnd` 30+4, `--iframes` 7+5, `--anim` 29+4, `--interaction` 0 failed,
  `SARKO_PROCESS=1 --process` PASS (scratch under SARKO_DATA on E:), `sarko-host --selftest`
  0 failures.

## Remaining gaps
- (done) `Arena::used()` now excludes uncommitted space inside the bump region (reserve-only
  JIT pool and GC batches), via a VirtualQuery walk.
- (done) Watchdog for SpiderMonkey, see "Building".
- (done 2026-12-23, perf-js) Background work outlives entries: drained only on world switch,
  freeze, and through the arena's quiesce hook before snapshot/reset/unmap/audit; three
  helper threads (tasks/perf-js.md round 6).
- **Several tabs per process**: works through world swapping (49 KB copy, drain per switch).
  Process per tab (sarko_content, process stream) needs no swap. The patched-mozjs route for
  shared JS_Init is still in spidermonkey-arena.md "Deferred".
- **Linker map at runtime** -- DONE (revive-fast, 2026-12-15): parsing the 80 MB map cost
  430-700 ms per process (seconds with the map out of the file cache) and sat on every revive
  into a new process (the first JS entry). The parsed layout (a few hundred bytes) is now cached
  beside the exe as `<exe>.smlayout`, keyed by the PE TimeDateStamp + SizeOfImage and the anchor
  symbol's address (the anchor check still holds: the cache records the map's anchor). Read
  0.2-0.6 ms. A stale cache (new link) is rejected and rewritten; a read-only exe folder means
  no cache (parse every time). `engine::prewarm` also runs `js_sm::prewarm` (hooks, layout,
  helper worker) at process start, so a spare process has it done before the tab arrives.
  Measured (release, E: exFAT, loaded machine): process-mode revive (map + wake) 449-493 ms ->
  2.9-10 ms; `sarko_content --selftest` warm revive to live median 322-411 ms -> 3.9-6.7 ms, to
  first frame 351-451 -> 33-56 ms; jsrevive child wake (map 0.3 + hooks 2-2.5 ms, of which JS_Init
  0.3, world load 0.04, `__sarko_lifecycle resume` ~2 ms); bench hib child wall 221-2073 ->
  82-214 ms.
- **Testing functions** (`inIon` etc.) are on globals only with `SARKO_SM_TESTING=1` (selftest).
- **Not evaluated**: wasm (process-wide code tables), workers on SpiderMonkey beyond the shared
  runtime (contexts are extra globals in the tab's runtime). The Windows GNU target is not
  supported (the prebuilt mozjs is MSVC-only).
- **ICU4X patch**: vendor/icu_capi and vendor/mozjs_icu_collator relax `~2.1.1` pins. They
  compile against ICU4X 2.4 with deprecation warnings only. Drop the patch when mozjs moves
  to ICU4X >= 2.4.

## mdn cross-process revive crash (Q1, sm-revive, 2026-12-14)
- Symptom: `bench --quick --only hib --sites mdn`, child column: access violation in the child,
  stack printed as `fmt::v11::detail::...` / `mozilla::TimeStamp::Shutdown`, so it was filed as
  SpiderMonkey/ICU state. Those names are nearest exports (release exe, no PDB) and wrong.
- Diagnosis: the crash reporter (js_sm/world.rs) now also prints raw frame addresses
  (`CRASH frames ...`); resolve them against the exe's linker map (symbol with the greatest
  address <= frame). Faulting IP: `usvg::tree::Group::layer_bounding_box+0x1a`, reading
  0xfe443e0 (parent's system heap), from the first paint: background image -> anyrender_svg
  `render_group` -> usvg. Not a JS engine bug: usvg fills bounding-box caches lazily on first
  paint, and paint runs outside arenas (details and fix: blitz-statics.md, 2026-12-14 section).
- A second, real world bug, found by the new Intl check in `--jsrevive` (crashed the child in
  about half the runs, also latent on mdn): ICU's `UnifiedCache` keys hash
  `typeid(T).name()`. MSVC's `type_info::name()` caches the undecorated name in the `spare`
  word of the RTTI type descriptor (`??_R0?AV...@8`, in .data, owned by libmozjs_sys), and
  allocates it with vcruntime's own malloc (not through our IAT hooks): system heap. The
  descriptor was part of the swapped world, so a tab's world carried the parent's heap pointer
  into the child (crash: strlen in `LocaleCacheKey<SharedCalendar>::hashCode`, from
  `toLocaleDateString` -> DateTimePatternGenerator -> Calendar). Fix (statics.rs): `??_R0`
  symbols are not world state; they stay process-wide and every process fills its own cache.
  Five such descriptors were cached (RelativeDateTimeCacheData, SharedNumberFormat,
  SharedCalendar, SharedDateFormatSymbols, SharedPluralRules).
- World audit (statics.rs `Layout::audit`, run at `freeze` when `SARKO_SM_AUDIT=1`): every word
  of the saved world that points into this process's private memory outside arenas is printed
  with its static's address (resolve against the map) and counted; `--jsrevive` sets the
  variable and fails on any hit. Before the fix it found exactly the five descriptors above.
- ICU4C otherwise lives entirely in libmozjs_sys (statics in the world, data `icudt78_dat` in
  the image, allocations through the hooked malloc); ICU4X (Rust icu_* crates) uses baked data.
  `--jsrevive` now checks Intl after a cross-process revive: DateTimeFormat / NumberFormat /
  Collator created before hibernation and fresh ones, toLocaleString, toLocaleDateString,
  localeCompare, time zones, RelativeTimeFormat, PluralRules, ListFormat; the child's output
  must equal the parent's.
- Bench: `bench` prints the whole stderr of a failed child (the report keeps the short tail).
  `--no-c` runs the hibernation suite on E: only.
- Results (2026-12-15, VM release build, local Windows run, other agents' benches running):
  `bench --quick --only hib --sites mdn --no-c` child revive 10/10 (0-8 px differing, max
  channel diff 1); `--jsrevive` 10/10 PASS, world audit 0 hits, Intl identical; before the RTTI
  fix the Intl check crashed the child in 2 of 3 runs. All quick sites (`--sites example,hn,
  wikipedia,lobsters,mdn,rustlang,python,gnu,w3c,github,docsrs,ddg --no-c`): every child
  revives and paints; python and github differ in the parent too (live content), gnu did not
  load. `--jstest` 44 PASS, 0 FAIL (same as master); `--selftest` tabs 0 and 2 pixel-identical
  cross-process, HN differs by design. QuickJS gates not run (QuickJS is being dropped).

## How to reproduce (VM)
```
bash /e/Software/sarko/scripts/linux-vm/run.sh <stream> 'cargo xwin build --target x86_64-pc-windows-msvc -p blitz-arena --release --bin browser'
# fetch browser.exe + browser.map (tasks/agents-vm.md), then, with SARKO_DATA set to a scratch folder:
browser.exe --selftest [--jstest|--jsrevive|--probe <url>]
bench.exe --only js --no-edge                                   # release build
```

## BotGuard / attestation environment (started 2026-12-14)
Context: YouTube's SABR player gets only UMP policy parts (no media) without a BotGuard
proof-of-origin token; Google Search's enablejs gate is the same family
(tasks/networking.md sections 5 and later). Rule: no identity spoofing beyond the
Chromium-compatible UA; make the environment standards-correct.
- `spikes/blitz-arena/tests/envcheck.js`: 44 environment checks (native-function toString,
  navigator interface, @@toStringTag, globals, timing, canvas, iframe, crypto, Intl...). Run:
  `PROBE_EVAL="$(cat spikes/blitz-arena/tests/envcheck.js)" browser --selftest --probe <url>`,
  lines `ENV <name> ok|BAD <detail>` on stderr.
- `spikes/blitz-arena/src/conform.js` (last boot script, jsdom::ensure_ctx): WebIDL-style
  @@toStringTag on interface prototypes, a Navigator interface with prototype accessors
  (webdriver false, hardwareConcurrency, empty PluginArray/MimeTypeArray, vendor ''),
  native-code `Function.prototype.toString` for every platform function reachable at boot,
  non-enumerable `__*` plumbing, screen.colorDepth/pixelDepth/avail*, performance.timeOrigin.
- Result on example.com: SpiderMonkey 40/44 checks ok (before: most failed), QuickJS 38/44.
  Remaining:
  1. `document.cookie` is an own property, not an accessor on Document.prototype
     (platform.js / forms stream).
  2. `__sarko_body`, `__sarko_forms` are defined after conform.js runs (forms stream); hide
     them where they are defined or call conform's hide step again.
  3. `iframe.contentWindow` is null (iframes not implemented; web-apis stream).
  4. `crypto.subtle` missing.
  QuickJS also lacks WebAssembly and reports `[object global]` for window.
- Not yet done: running BotGuard itself on SpiderMonkey and diffing the values it reads (needs
  the watch page's BotGuard script and a trace of property reads, e.g. a Proxy-wrapped
  window in a test page), Error.stack format (SpiderMonkey's `fn@url:line:col` differs from
  Chromium's `    at fn (url:line:col)`; standards do not define it), timing resolution.

### YouTube trace, 2026-12-14 (watch?v=5C_HPTJg5ek, SpiderMonkey)
What the "seeking breaks playback" report really was: googlevideo serves media only while UMP
part 58 (STREAM_PROTECTION_STATUS) says 2 (pending, a grace window of about 26-30 s of play);
then it answers 3 (ATTESTATION_REQUIRED, `0803100a`) with no media. A seek just reaches the end
of the window sooner. Fixed along the way:
- MSE playback now stalls (readyState 1, `waiting`) on missing media instead of running the
  clock (media/player.rs `update_stall`, mft.rs deferred seek target).
- fetch(Request) read the Request's public properties; YouTube's fetch-integrity probe (kevlar
  `BJQ`: a data: Request with url/method redefined on the instance) then POSTed an empty body
  to /youtubei/v1/player (400). Request now keeps internal slots (platform.js).
- navigator.userAgent was `...sarko/0.1` while every request sent the Chromium UA; it is now
  `net::user_agent()` in pages, frames and workers (conform.js, web/worker.rs).
What runs fine (instrumented with SARKO_NET_OVERRIDE, see below): BotGuard loads, its VM
program runs (kevlar state machine dC 3 -> 8 -> 2, but 8-10 s on SpiderMonkey vs under 1 s in
Chrome), the snapshot is taken, WAA GenerateIT returns an integrity token, and the player mints
content PoTokens (`ty` with the minter ready) on every `spsumpreject`. The server still rejects
them: the BotGuard verdict on our environment is negative. Same result with a Firefox UA
(SARKO_UA), so the UA alone is not the signal.
Next: diff what the BotGuard program reads against Chrome/Firefox (Proxy-wrapped globals in the
VM realm, canvas/WebGL readback values, timing), and measure why the VM takes 8-10 s.
Tools: `SARKO_NET_LOG=1` (every request on stderr), `SARKO_NET_OVERRIDE="<url substring>=<file>"`
(serve an instrumented copy of a site script; in Git Bash set `MSYS2_ENV_CONV_EXCL=SARKO_NET_OVERRIDE`
and avoid a leading `/` in the pattern), `PROBE_SECS=<n>` (probe length), `SARKO_UA`.
