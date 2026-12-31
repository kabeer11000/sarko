# Speedometer gap (sarko 5.5, Edge 19.4) -- plan, 2027-01-01

Source: a code review plus a Linux profile (software drawing). Gains marked "guess" are
unmeasured. Nothing here has been tried yet.

## Ruled out
- JIT tiers: interpreter, baseline, Ion at SpiderMonkey defaults (js_sm/mod.rs sets only GC and
  async stacks). Threshold and nursery tuning gave no gain before.
- Core DOM members (bindings/generated/dom.rs) are already JSJitInfo natives.

## Slow by design (seen in code)
- Only members in webidl/dom.webidl are native; createElement, ownerDocument, cloneNode,
  innerHTML, nodeValue, childNodes, isConnected and event dispatch are JS.
- conform-last.js wraps shim accessors and required-argument operations in a second JS layer.
  prelude.js exempts createElement, but platform.js replaces the function, so it is wrapped again.
- Once childNodes/children is read, each later change to that parent refills the whole list
  (platform.js, jsdom.rs): quadratic when appending.

## Order of work (run the no-build tests on the owner's laptop)
1. Compare like with like: sarko was 1 iteration with a process per suite, windowed; Edge was
   3 iterations, headless, on a busy machine. `edge.mjs --speedometer 1 <suite>` against
   `SARKO_SPEEDOMETER_ITER=3`. Guess: real gap 2.5-3x.
2. Wrapper layer off (copy src, disable len/brand in conform-last.js, SARKO_BOOT_JS_DIR).
   Under 3% means it is not the problem. Then native createElement, wrapper creation,
   ownerDocument, nodeValue, childNodes, innerHTML, events. Guess: 10-30% on some suites.
3. Page faults: `SARKO_SM_GC=21=8` with `SARKO_ARENA_DECOMMIT=0`. Guess: 3-8%, more memory.
4. JIT write protection off (`SARKO_SM_JIT=27=0`): +7.7% measured earlier. Weakens security;
   owner's decision.
5. Style/layout/parsing per suite (`SARKO_PROF_GATE=steps` on the five worst).
6. SpiderMonkey PGO/LTO: about 5% overall at best; large effort. Not before 1-4.

Together 2-4 might give 1.2-1.5x (about 7-8). Not 19.

Known smaller lead: React-Stockcharts re-serializes and re-parses every SVG chart on each
redraw (vendor/blitz-dom/src/node/serialize.rs), about 20% of that suite.
