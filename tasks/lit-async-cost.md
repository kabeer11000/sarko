# Lit-Complex-DOM: why the async part is slow (code reading, nothing run, 2027-01-01)

Medians of 3 rounds (C:/sarko-build/speedo-exp/results.jsonl, base vs edge), ms sync / async:
- Lit-Complex: Adding 15.2/54.7 vs 1.9/16.0; Completing 16.6/10.1 vs 1.7/6.5; Deleting 11.6/19.0 vs 2.0/2.4.
- ES6-Complex (same kind of big DOM, no shadow roots): Adding async 8.6 vs 10.1. Sarko is not slower there.

## Proven from code: "async" is not only style, layout and paint
benchmark-runner.mjs:526-563 (default `raf` invoker, :302): the async window opens when the
sync function returns, so it holds every microtask. Lit renders in a microtask. So all of Lit's
update is in "async": 100 shadow roots, template clones, adoptedStyleSheets, removals.

## Candidates (cost of each is a GUESS until profiled)
1. Per-host shadow emulation during that update. Op 913 (spikes/blitz-arena/src/shadow/html.rs:452-473)
   runs per root: makes one `<style>` element per adopted sheet, then `distribute`
   (shadow/mod.rs:258-323: two query_selector_all, scope_styles, set_text per sheet).
2. Empty sheets. Proven: only the carrier gets text (shadow/styles.rs:128-154), yet every copy
   gets a real Stylo sheet and a `load` event (vendor/blitz-dom/src/document.rs:1836-1846,
   add_stylesheet_for_node :1954-2002). About 2 per todo item are added to a page that already
   has 421 `<style>` tags. Empty ones do not force a cascade rebuild (stylesheet_set.rs:247, :281).
3. Selector cost. Proven: every scoped content rule gets NOT_SLOTTED on its subject
   (shadow/styles.rs:63, :412-413), a `:not()` with descendant combinators that walks ancestors
   for each element tried. Browsers have no such test.
4. DOM work in JS (tasks/speedometer-gap.md:12-17): cloneNode/childNodes are shims, and a read
   childNodes list is refilled on every later change (quadratic). Fits Deleting 19 vs 2.4.
5. Cascade rebuild on delete: removing a non-empty (carrier) sheet rebuilds all author data
   (stylesheet_set.rs:247). It should happen about once per flush, so probably a few ms only.

Ruled out by reading: removing a `<style>` no longer dirties all origins (mutator.rs:1806-1811);
undamaged subtrees are skipped in construction and damage (resolve.rs:315-326, damage.rs:73-78).

## Smallest change for the top fixable candidate (2)
In `flush_pending_styles` (document.rs:1818): skip a `<style sarko-adopted>` that has no children
and no entry in `nodes_to_stylesheet`. An heir that later gets text is queued again by the
mutator, and a sheet being emptied still has an entry, so both keep working. No sheet, no `load`
event (none is due for an adopted sheet). About 3 lines; `sheet` readers of these hidden
elements: not checked. Expected gain unknown, likely small. Do not build before the profile.

## Measurement that confirms or kills this
Run one suite as run.ps1 does (`bench.exe --child-speedometer ... TodoMVC-Lit-Complex-DOM`), with
`SARKO_PROF=<existing dir> SARKO_PROF_GATE=async`, iterationCount 10 or more for enough samples,
then `scripts/perf/prof.py` with that exe's linker map. Read inclusive shares of:
- resolve_at_frame_time (style/layout): if small, the gap is script/DOM, not rendering.
- shadow::html::native / Shadow::distribute / scope_styles: candidate 1.
- process_style_element + Stylist::flush + CascadeData::rebuild: candidates 2 and 5.
- matches_selector under traverse_dom: candidate 3.
- render/paint frames, and the rest (JS, JIT frames may not unwind): candidate 4.
Limits: samples the main thread only (style pool workers show as a wait).
Repeat with `SARKO_PROF_GATE=sync` for the 16 ms Completing sync (Edge 1.7).
Cheap A/B for candidate 3: build with NOT_SLOTTED = "" (Lit has few slots); compare async.
