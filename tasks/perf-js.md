# perf-js: the JS-to-DOM boundary and SpiderMonkey configuration

Stream `perf-js` (branch perf-js, worktree C:/sarko-wt/perf-js; builds on the Linux VM, benchmarks
on the owner's PC). Goal (owner): "so fast it's scary"; beat Edge. Scope: native op dispatcher and
generated bindings, argument/string conversion, wrappers, event dispatch in boot JS, and the
SpiderMonkey JIT/GC settings. Not here: style/layout (perf-load), page-script stencil cache and
script loader (caches), background tabs (tab-economy).

## How to measure
- A/B with medians: `python -I scripts/perf/ab-bench.py <runs> '<regex over report.json paths>'
  base=<bench.exe> new=<bench.exe> -- <bench args>` (alternates builds per round; a build spec
  may carry env, `name=<exe>:SARKO_SM_GC=2=16777216`).
  - Speedometer: filter `'^speedometer\.(score|suites\.[^.]+\.total_ms)$'`, args `--only speedometer --quick`,
    with `SARKO_SPEEDOMETER=E:/Software/sarko/target-agents/corpus-data/speedometer`.
  - JS/DOM: filter `'^(js|dom)\.'`, args `--only js,dom --no-net --quick`.
- Profiles: `SARKO_PROF=<dir> bench --only speedometer --quick`, then
  `python -I scripts/perf/prof.py <that build's bench.map> <dir>/<suite>.txt 60`. Keep every
  build in its own folder: a map from another build mis-symbolizes silently.
- JS stacks: run one suite's child directly (serve the Speedometer copy with
  `python -I -m http.server 8731`, then `bench --child-speedometer <profile> "http://127.0.0.1:8731/index.html?startAutomatically&iterationCount=1&suites=<suite>" 120 x`);
  `SARKO_JS_SAMPLE=<ms>` prints JS stacks, `SARKO_BOOT_JS_DIR` loads instrumented boot JS.
- Engine knobs for experiments (js_sm/mod.rs `tuning`): `SARKO_SM_GC=<JSGCParamKey>=<u32>,...`,
  `SARKO_SM_JIT=<JSJitCompilerOption>=<u32>,...` (numeric ids from jsapi). Diagnostics: the
  Speedometer child reports `sm_drain` (page-thread waits for background SpiderMonkey work).

## Findings (2026-12-23)
1. **Window named access was ~45-50% of the Complex-DOM suites** (profiles of Angular- and
   React-Complex-DOM: `ScriptedProxyHandler::get` -> `named()` -> document querySelector).
   Logged in one Angular run: ~1350 misses, ~600 our own `__eh` reads from the on<type>
   getters on window, the rest zone.js `__zone_symbol__ON_PROPERTY<type>` probes per event;
   the per-name cache was keyed by `tree_gen`, so every DOM change emptied it.
   - perf-load fixed the scan cost and the `__eh` misses first (980f227a: handler WeakMap, one
     `[name=x]` query plus a tag test, ~16 us per miss); cherry-picked here.
   - perf-js adds on top: blitz-dom `sarko_named_gen` (sarko patch in document.rs, mutator.rs,
     query_selector.rs), bumped only when an HTML embed/form/img/object with a `name` enters or
     leaves the document or its `name` changes; op 921 returns it and the JS cache keys on it, so
     a miss after the first per name is a Map lookup. Check: js.html "named access by name
     follows insert, rename and removal". Hibernation: a plain counter in the document (tab
     arena); the JS cache is in the JS heap.
2. **Background drain per entry is not a cost**: 4-24 waits, 2-10 ms per suite over all 20
   suites (`sm_drain`). The "drain only on switch/freeze" upgrade is not worth its risk now.
3. **SpiderMonkey settings vs Firefox**: warm-up thresholds (baseline interp 10, baseline 100,
   Ion 1500, trial inlining 500) are SpiderMonkey's defaults, the same as Firefox; Spectre
   mitigations default to off in this SpiderMonkey 153 build. Differences: nursery capped at 4 MiB
   per tab (Firefox 64 MiB), one helper thread, JIT code write protection on (Firefox also keeps
   W^X on; turning it off is an owner decision, measured only).
4. Profile tooling: SARKO_PROF deadlocked Speedometer children (sampler in RtlLookupFunctionEntry
   while the GPU driver DLLs loaded under the loader lock); the child now starts the sampler
   after the GPU open.
5. Other suites (for other streams): jQuery is ~30% innerHTML parsing (Edge is close: 586 vs 689
   ms; `parse_fragment...from_utf8().read_from` goes through html5ever's lossy UTF-8 decoder,
   `.one(StrTendril)` would skip one copy); React-Stockcharts is forced layout (`webstd::fresh`)
   and inline SVG parse (perf-load).
6. Per-call DOM binding costs (bench --only dom, base): tree getters ~38 ns, getAttribute
   ~110 ns, hasAttribute ~70 ns, setAttribute ~270 ns, classList toggle+contains ~3 us (JS
   shim), inline style write ~3.4 us (JS proxy). Candidates for native code.

## Measurements (2026-12-23, owner's PC, release VM cross builds; machine shared with other agents' benches)
Base = master 81c383f1 + 980f227a (perf-load's named-access fix), new = + 11124305.
`bench --only speedometer --quick`, 5 rounds alternating, medians (ms):
| | base | new |
|---|---|---|
| score (20 suites) | 3.05 | 3.52 (+15%) |
| TodoMVC-Angular-Complex-DOM | 244 | 187 |
| TodoMVC-React-Redux | 291 | 213 |
| TodoMVC-Backbone | 263 | 189 |
| TodoMVC-WebComponents | 406 | 327 |
| others | within the run-to-run spread (+-15%) | |
For scale, the original master (before both fixes) vs new over the same 20 suites: score
1.99 -> 2.99, Angular-Complex 1895 -> 223, Preact-Complex 601 -> 99, Svelte-Complex 559 -> 118,
React-Complex 1109 -> 242 ms.
`bench --only js,dom --no-net --quick` base vs new (5 rounds): Octane total 16430 vs 16360
(-0.4%, inside the -5% budget); DOM cases within the run spread (none of their paths changed).

Engine knob A/B on the new build (same method, 5 rounds each):
| variant | Speedometer score | Octane total |
|---|---|---|
| default (nursery max 4 MiB, W^X on) | 3.81 | 16210 |
| nursery max 16 MiB (`SARKO_SM_GC=2=16777216`) | 3.49 | 16600 |
| nursery max 64 MiB (Firefox's value) | 3.82 | 15830 |
| JIT write protection off (`SARKO_SM_JIT=27=0`) | 4.11 (+7.7%, tighter spread) | 15850 |
- Nursery: no gain on either suite, so the 4 MiB per-tab cap stays (memory per tab).
- W^X off: +7.7% Speedometer (startup-heavy JIT compiles, every patch toggles page
  protection), Octane flat. **Owner decision**: it trades a hardening measure (Firefox keeps it
  on) for speed; not enabled. If approved: `JS_SetGlobalJitCompilerOption(cx,
  JSJITCOMPILER_WRITE_PROTECT_CODE, 0)` in js_sm new_context next to the GC parameters, then
  re-run `--jsrevive` (JIT pages are in the tab arena; protection state of revived views).

Gates on 11124305 (browser built with it): `--selftest` cross-process pixel-identical (tabs 0-2),
`--jstest` 58 PASS / 0 FAIL / js errors 0 (new check included), `--jsrevive` PASS with
SARKO_SM_AUDIT=1 (child runs parent Ion code), `--interaction` 37 / 0 failed. WPT dom/nodes
6379 -> 6380 of 10226, 0 regressions. Not run: `cargo test -p sarko` (root crate untouched).

## Round 2 (2026-12-23): profile, events, classList, names
Profile of all 20 suites on master 964047db (SARKO_PROF, 14.9k samples, including page load):
after the named-access fixes the boundary is no longer a hotspot. jsdom ops are 16% inclusive,
almost all forced style/layout (`webstd::fresh` -> `resolve_at_frame_time`, getComputedStyle
reads through the CSSStyleDeclaration proxy) and innerHTML parsing (perf-load's area). JS itself
runs largely in the C++ interpreter and baseline interpreter (`Interpret` 33% inclusive) in a
one-iteration run: cold code, the territory of the caches stream (stencils) rather than this one.

Commits (base = master 964047db, new = 918fab96; release VM builds; machine loaded by other
agents' local rustc builds, CPU 70-99%, so medians of 5 alternating runs with min..max):
| change | bench case | base | new |
|---|---|---|---|
| 8cba1149 events: Event state in private fields (was 7 defineProperty per event); inline-handler attribute lookups only once the document has any on* attribute (blitz-dom `sarko_inline_handlers`, op 922) | event_dispatch (new: 20k new Event + bubbling dispatch, 2 listeners) | 190 (159..221) ms | 101 (100..149) |
| 84e811cf native classList one-token calls (bindings/tokens.rs, op 923; JS path kept while hooks are on) | class_list | 80 (50..93) | 37 (34..55) |
| 918fab96 interned nodeName/tagName/localName (`[SarkoInterned]`, convert.rs `Name`) | node_type_name | 27.4 (21.9..39.8) | 13.2 (6.1..14.9) |
- Speedometer (`--quick`, 6 runs alternating): score 3.71 (3.27..4.05) vs 3.56 (3.32..3.85); a
  focused rerun of the four suites that moved most (ES5, Svelte, Preact, Backbone, 3 iterations
  per run, 6 runs) gave 6.68 vs 6.78. Within noise: these paths are not where Speedometer spends
  its time now (see the profile above).
- Octane total 17160 vs 17400 (+1.4%, noise). No engine change.
- Hibernation: `sarko_inline_handlers` is a document bool, the name cache a Vec of
  (process-independent key, pinned atom) in RealmDom (tab arena; pinned atoms never move);
  `--jsrevive` PASS.
- Gates on 918fab96: `--selftest` pixel-identical (tabs 0-2), `--jstest` 62 PASS / 0 FAIL / 0 js
  errors (new checks: event state hidden + inline handler attribute, classList semantics,
  classList MutationObserver records, interned names), `--jsrevive` PASS (SARKO_SM_AUDIT=1),
  `--interaction` 37 / 0 failed, `--forms` 44 + 7 / 0 failed, webidl-gen `--check` up to date.
  WPT dom/events 393 -> 394, 0 regressions; dom/nodes 6393 -> 6403, 0 regressions
  (Node-parentNode.html times out intermittently on both builds; +10 Element-classlist remove on
  a missing attribute). Not run: `cargo test` for the tokens.rs unit test (blitz-arena lib
  tests are not part of the VM cross build).

## What remains (in order of value)
1. Re-profile Speedometer on the new build (the first profiles were taken with a build whose map
   was overwritten; prof.py needs that build's own map) and pick the next boundary hotspot.
2. Inline style writes (~3.4 us): proxy trap, kebab regex, getAttribute string out, a memo key
   concatenating the whole cssText, setAttribute and a reparse of the style attribute. A native
   "set one property" op (blitz-dom's parsed declaration block as the source, serialized once)
   is the real fix; it touches blitz-dom style attribute handling (coordinate with perf-load).
   Not done: the JS memo makes repeated writes cheap already, and Speedometer does not show it.
3. Event dispatch is still ~5 us per dispatch: path building through `N(OP.parent)` per
   ancestor, `wrap` per path node, `lmap` per key, `'on' + type` per node. A native path op
   returning reflectors in one call would cut most of it.
4. Multi-token classList calls and DOMTokenList reads (`length`, iteration) still use the JS
   tokenizer.
5. One SpiderMonkey helper thread (GC sweeping and off-thread Ion share it); drain waits are
   small today, revisit if Ion compile latency shows in profiles.
