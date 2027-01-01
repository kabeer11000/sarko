# Cost of one checkbox.click() (2027-01-01, code reading only; nothing run or measured)

Correction to speedometer-gap.md item 2: click events are NOT parent-made. benchmark-runner.mjs:136 calls
`node.click()` (one cross-compartment call); the method and `new PointerEvent` run in the frame. D.make
(platform.js:946) and B.path's reflector (bindings/sm.rs:473) do not re-make wrappers that already exist.

## Measured (2027-01-01, release build, windowless probe, microseconds per call, 2 runs)
| call | first 100 | after 3000 |
|---|---|---|
| new Event | 7 | 0.4 |
| new MouseEvent | 11-16 | 2-3 |
| dispatch prebuilt, detached | 9-13 | 0.4-0.6 |
| dispatch prebuilt, attached | 19-28 | 3-5 |
| div.click() | 43-71 | 7 |
| checkbox.click() | 78-81 | 20 |

The cost is cold code: the JavaScript-implemented event path is 7-20x slower before it warms up,
and each Speedometer suite runs in a fresh frame. Edge's 100 checkbox clicks took about 7.5 us
each from cold. So shortening the JS helps in proportion; the large gain needs event
construction and dispatch in native code.

## Path (Preact TodoMVC: 3 dispatches per click; depth ~10 with window, guess)
1. forms.js:353 `click`: typeOf (101), isDisabled (110: JS walk to the root), new PointerEvent.
2. events.js:189 ctor chain + prelude.js:288 Event: ~31 dictionary fields, performance.now(), 10 modifier names (events.js:197).
3. forms.js:361 `dispatchEvent`: isDisabled again, typeOf, checkedOf, setCheckedness (341, native op 1189).
4. prelude.js:343 `dispatch` (click): B.path (sm.rs:554, native walk + array), copy ids (354), N(922), capture and bubble loops (377-379).
   - per ancestor: one wrapper lookup, one `__sarko_id` read, two `live()` tests; `invoke` (231) only where listeners exist.
5. At window, forms.js:711 `onClick`: MouseEvent.button, closest(INTERACTIVE), closest(a,...,input), parentNode.closest('input'),
   then `control` (744): isDisabled (3rd JS walk), typeOf, el.form -> formOf (111-117: 4th JS walk), parentElement.closest(a[href]) (739).
6. forms.js:374: isConnected (native), `input`: Event + dispatch again; window capture userSel (257-264): typeOf.
7. `change`: Event + dispatch again; document capture (641): userValid.add + N(1199); Preact's listener on the input (app code).

## Already cheap
Nodes with no listener never reach `invoke` (prelude.js:376). No capture listeners and no shadow root cost nothing extra
beyond the `live()` tests. conform-last.js wrappers: measured +0.5% overall, ignore.

## Avoidable, ranked by likely cost (all guesses)
1. `onClick` for a checkbox/radio does nothing at all, yet runs 3 closest() calls and 2 JS ancestor walks (step 5).
2. isDisabled in steps 1 and 3: two JS walks, 2-3 DOM calls per ancestor.
3. PointerEvent construction: `MODS.filter` builds 10 strings, a closure and an array on every MouseEvent; field loops.
4. dispatch: `path` and `keys` are two copies of the same ids (354, 358); `path` is only used for length/last (365). Three times per click.
5. userSel's typeOf for a checkbox (minor).
Items 1-2 are roughly 80-100 native calls per click. At tens of ns each that is a few us of the ~125 us measured,
more in a fresh realm (100 clicks never reach Ion, guess). So do NOT expect these to close 12.5 vs 1.1 ms; the rest is
unattributed (JS tier, app handler, the three dispatches). Measure before building more.

## Smallest safe change (forms.js only, no native work)
- onClick, after the defaultPrevented/button test: return if `t.localName === 'input'` and typeOf(t) is checkbox or radio.
  Same behaviour: no label, submit, reset, popover or link action applies to them (line 740 already excludes the link).
  Only difference: a script-built input nested inside another input (line 733).
- isDisabled: `el.hasAttribute('disabled') || !!el.parentElement?.closest('fieldset[disabled]')`. Same result as today
  (first-legend exception is missing both before and after); one native walk instead of a JS loop.
- Leave prelude.js dispatch, event order, activation and timeStamp alone, so dom/events has no reason to move.
  Items 3-4 only if the measurement shows construction or dispatch is large.

## Confirm (no build: SARKO_BOOT_JS_DIR copy of the boot JS, release binary, fresh process per run)
- Page: fresh iframe, checkbox 8 elements deep, empty `change` listener, 100 clicks from the parent, one timed block.
  Rows: (a) checkbox, (b) same depth `div.click()` (one dispatch, no activation), (c) checkbox dispatching a
  prebuilt MouseEvent (no PointerEvent construction). Both browsers; median of 5 alternating rounds.
- Before/after patched forms.js on the page and on TodoMVC-Preact sync time (3 rounds). Under 5% of (a): drop it.
- Then WPT dom/events, html/semantics/forms, html/semantics/popovers and `browser --selftest --jstest`: same pass counts.
