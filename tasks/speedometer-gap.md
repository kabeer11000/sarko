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

## Results (2027-01-01, owner's Windows laptop, experiments 1-4)

Setup: `bench.exe --child-speedometer` (release build of 06:00, so without the later merges; boot
JS from the working tree via SARKO_BOOT_JS_DIR), offscreen GPU; Edge headless through a copy of
edge.mjs. Both: a fresh process per suite, 3 iterations, 3 alternating rounds, all 20 suites.
Score = 1000 / geomean of suite totals. No cargo/rustc during runs; the owner's sarko was open;
CPU load median 6%, max 54%. No page errors.

**Like for like: sarko 5.98 (5.93-6.01), Edge 14.63 (14.31-14.73). Edge is 2.45x faster.**
Worst: Lit-Complex 4.2x, jQuery 3.8x, Stockcharts 3.7x, WebComponents 3.2x. Best: CodeMirror 1.4x.

| switch | score change (3 rounds) | verdict |
|---|---|---|
| conform-last.js len/brand wrappers off | +0.5% (-1.9 to +0.7) | not the problem; do not build for speed |
| SARKO_SM_GC=21=8 + ARENA_DECOMMIT=0 | -14% (-16 to -13); jQuery 4x slower, ES6-Complex 2.3x | do not build |
| SARKO_SM_GC=21=8 alone (*) | 0% (-1.1 to 0) | no gain |
| SARKO_ARENA_DECOMMIT=0 alone (*) | -11% (-12 to -11); jQuery 4x slower, peak 436 to 541 MB | keep decommit on |
| SARKO_SM_JIT=27=0 (no JIT write protection) | +2.3% (+0.8 to +3.4) | small; not worth the security cost |

(*) Separate run, 18 suites (Stockcharts and Perf-Dashboard cut for time), base 6.75 on that set.
Unexplained: ES6-Complex is +134% with both GC switches, +28% with decommit off alone and -1% with
the GC parameter alone. jQuery's slowdown with decommit off is worth a look: its innerHTML churn
depends on how freed large blocks are handled.

Not measured: experiments 5 and 6; native createElement/ownerDocument/childNodes/innerHTML/events
(only the wrapper layer was switched; constructor wrappers and prelude.js inline checks stayed);
a real window; Edge memory; the 09:44 build.

Scripts and raw lines: C:/sarko-build/speedo-exp (run.ps1, split.ps1, *.jsonl).

## HTMLCollection indices without per-element properties (2027-01-02)

The collection is now a script Proxy (platform.js `traps`): indices are answered by the traps, not
defined one accessor per element. Per 500 elements (browser --probe, idx.html, 3 alternating runs):
create 0.153 -> 0.055 ms, create + read all 0.25 -> 0.12 ms, reread 0.093 -> 0.055 ms. Slower:
`length` in a loop condition 0.14 -> 0.16 ms, Array.from 0.16-0.23 -> 0.18-0.20 ms. TodoMVC-jQuery
(bench, boot JS swapped, 5 alternating rounds, median): 608 -> 561 ms (an earlier run without the
`length` shortcut: 651 -> 574). Other suites not measured. Also fixes stale `in` / keys right after
a DOM change.

## Next (second-model review of code and results, 2027-01-01; no builds run)

Matching Edge's sync time alone would give about 11.9; matching its async time (style, layout,
paint) alone about 6.9. So script/DOM comes first. The three below add up to roughly +8-14%
(estimates), not the whole gap. Lit's largest loss is async (84 vs 25 ms), cause unknown.

1. Measure first, no build: return `[]` for `getElementsByTagName('*')` in the jQuery suite only
   (SARKO_BOOT_JS_DIR). Upper bound for filling its indices and names lazily (platform.js:525-550;
   jQuery calls it before every list re-render). Guess: +1-2% overall.
2. Fresh iframe, 100 clicks on an empty listener, both browsers, events made in the parent and in
   the frame. Preact's 100 checkbox clicks cost 12.5 ms sync, Edge 1.1. Lead: dispatch/invoke
   (prelude.js), events.js and D.make are JS and run cold per frame; parent-made events are read
   through cross-compartment wrappers. +5-12% if confirmed; large effort.
3. Inline SVG: parse only when painted (vendor/blitz-dom/src/layout/construct.rs:532); forced
   layouts reparse it. Count them with SARKO_FORCED_LOG=1. About +1%.

The large-block change (tasks/alloc-large-blocks.md) is safe if the VirtualQuery loop stays as
fallback and a test covers a range spanning a view and private memory. Its gain at the default
setting is unproven: take a profile on defaults before building it.

## Batch 5: chart SVG, large blocks, inputs, wrappers (2027-01-02)

Equal-weight profile of all 20 suites first: Rust 49.5%, JIT code 23%, mozjs 13.7%; layout and style
17.8%, DOM ops about 22%.

- Inline SVG (blitz-dom node/svg.rs): a forced layout parses only the root tag when it gives the
  size; the next normal resolve parses the rest. Stockcharts about 489 -> 246 ms (ten forced
  layouts per step each reparsed the chart).
- Large blocks (arena_os/windows.rs, js_sm/hooks/windows.rs): commit and decommit go straight to
  Windows when no snapshot view lies above the address; see alloc-large-blocks.md.
- `input.value = x` no longer lays the text out at once (parley editor.rs, blitz-dom mutator.rs).
- Plain HTML and text wrappers are made natively (bindings/sm.rs, dom.rs; platform.js D.make).

Against a build that already had the SVG change, best of 2, quiet machine: jQuery -32%, ES6 -14%,
Backbone -12%, ES5 -9%, WebComponents -7%, others within 5%. Score 6.24-6.38 against 5.85-6.29.
No clean "before the whole batch" run exists. Edge: 14.63.

Checks: default, jstest 188, forms, interaction, jsrevive, sleep, process 90, anim, chrome, media,
popups, pagestate, async-scroll, partial, sarko-host 108; lib tests blitz-arena 213, blitz-dom 153,
sarko 58. Reftests old vs new identical per test in svg, html/rendering, html/semantics,
shadow-dom and css-ui, -images, -sizing, -overflow, -pseudo, -masking. WPT equal or better in dom/nodes,
shadow-dom, custom-elements, the-input-element, cssom-view. bench hib,mem within earlier reports;
idle CPU is too noisy to call (20 live tabs 7.9 ms/s, earlier reports 4.9-8.3). Full WPT not run.

Next: node table growth copies (about 9% of jQuery), `transition: all` expansion in Stylo,
attribute and append hooks in JS, calls across compartments (32% inclusive).
