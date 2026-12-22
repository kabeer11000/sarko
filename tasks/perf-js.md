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
