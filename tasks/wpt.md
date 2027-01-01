# Stream: WPT toward 95% and real-site compatibility

## Web Audio: offline and real-time (2026-12-31)

webaudio/ (240 files, Linux VM, 4 jobs): **694 / 1471 -> 4098 / 4220** subtests. 34 old
"passes" changed name or now fail: ctor tests whose subtest names held the old error text, and
audit summary lines that said "ran successfully" when nothing ran.

- `src/webstd/webaudio.js` (lazy, on first use): interfaces and argument checks.
  `src/webstd/webaudio/`: graph, AudioParam timelines, DSP, decodeAudioData (symphonia, run
  outside the arena) and `output.rs`. Ops 1250..=1269.
- Real time: the page thread renders 128-frame blocks on a 10 ms timer until 60 ms is queued
  (up to 200 ms after underruns). The timer stops when nothing is scheduled or audible; the
  clock then moves when read. A context is suspended until a user gesture
  (`SARKO_AUTOPLAY=1`, set by the WPT runner, lifts that). Finished and dropped nodes are freed.
  No allocation per block.
- One output function, `webstd::webaudio::output::play(stream, rate, channels, interleaved)`:
  Windows WASAPI in this process; **content processes have no device, so process-per-tab mode is
  silent until the broker side is added at the top of `play`**. Linux and macOS have no backend.
- Checks: `cargo test -p blitz-arena --lib webaudio`;
  `SARKO_WPT_MANIFEST=sarko-webaudio.txt browser --selftest --wpt` (pumping, ended, idle clock,
  suspend, decode). https://highpass.alexmichael.net loads with 0 JS errors (not heard or
  clicked through).

Not done: AudioWorklet, ScriptProcessorNode, media element/stream nodes, renderSizeHint
(36 subtests), streaming offline rendering and OfflineAudioContext.close(), playbackStats,
HRTF (rendered as equal-power), detached-frame behaviour. convolution-mono-mono: the error is
now at the last sample where the reference is 0, so its ratio is infinite (3 subtests).
Ceilings: a page task longer than the queue underruns; decodeAudioData blocks the page and
resamples linearly; WaveShaper oversampling is linear. **Not heard on any device, and Windows
output is only compile-checked.** `bench` not run.

### Sound from tab processes (2027-01-01)
The sandbox has no audio device. `output.rs` keeps its streams in both processes; in a content
process a stream's device is `Broker`: blocks go as media op 233 (media/proxy.rs `audio`), the
broker plays them (`play_for`, keyed by process, at most 32 streams each, checked input). What is
queued is counted in the page process and asked 4 times a second. Check: `--process` "/tone".
highpass.alexmichael.net (GTX 1070): audio clock at real time, 60 fps driving, about 30 in its
menu; while it loads (shader compiles, 10 fps) the clock lags, so sound can stutter: the graph is
rendered on the page thread. Next: render it on its own thread.
`createMediaElementSource` exists, but the element plays straight to the speakers and the node is
silent (`ponytail:` in webaudio.js): gain and effects do not reach it. Needs a PCM tap per player.

## Editing: typing beside links, inline paragraphs, inline hosts (2027-01-01, branch wpt-editing-3)

Linux VM, `--profile fast`, 8 jobs; before = 12c37c53. No passing subtest lost.

| folder | before | after |
|---|---|---|
| editing/other | 15633 / 16760 | 15970 / 16760 |
| editing/run, whitespaces, plaintext-only | unchanged | unchanged |
| input-events | 2768 / 3366 | unchanged |
| selection | 34209 / 34577 | unchanged |

- Typing at the edge of a link keeps the formatting wrapping its content (a link alone in its
  parent moves inside it, as the tentative tests expect; otherwise the typed text gets copies).
- insertParagraph in a `<p>`/`<div>` styled inline puts each half in its own `<div>`.
- delete / forwarddelete that empties an inline editing host on its own line leaves a `<br>`.

Gates: `--jstest` (1 FAIL "navigator device APIs", as before), `--interaction` 47/0, `--forms`
(2 FAIL `/boot`, `/boot-away`, same on the base build), sarko-selftest editing.html 4/4.
Not run: plain `--selftest`, `--jsrevive`, `bench`, `cargo test`, Windows build.

Left: typing after replacing a selection inside a link (about 60), after deleting the character
following a formatted link (32), after joining paragraphs (32); inline-host `<br>` insert and
paste padding (about 48; some trailing-linebreak subtests contradict themselves);
plaintext-only insertHTML / insertText (about 130); whitespaces/chrome-compat (about 210).
## Editing: designMode, frames, undo/redo (2026-12-31, branch wpt-editing-2)

Linux VM, `--profile fast`, 8 jobs; before = ab056e2c. No passing subtest lost.

| folder | before | after |
|---|---|---|
| editing | 114613 / 117882 | 114896 / 117933 |
| - editing/other | 15410 / 16760 | 15633 / 16760 |
| - editing/run | 95533 / 96758 | 95591 / 96809 |
| selection | 36053 / 36795 | 36184 / 36795 |
| input-events | 2769 / 3368 | 2770 / 3368 |
| uievents | 409 / 485 | 409 / 485 |

Root causes:
- `document.designMode = 'on'` never reached the native editing side (`design_mode` had no
  writer): no command or key edited a designMode document (op 899).
- A top-document `Range` given an iframe's node kept reporting (document, 0): the forwarding
  missed AbstractRange's getters.
- `focus()` inside a frame did not focus the `<iframe>`, so keys never reached iframe editors.
- With those fixed, deletions reached `<head>` for the first time: `<head>` and its metadata are
  now left alone.
- Undo/redo for contenteditable and designMode (src/editing/history.rs): one step per command,
  typed runs merge (a space starts a new step), Ctrl+Z / Ctrl+Y / Ctrl+Shift+Z,
  `execCommand('undo'/'redo')`, historyUndo / historyRedo events. A step whose nodes script
  replaced does nothing. 200 steps, kept in the tab arena.

Check: `sarko-selftest/editing.html` (3/3; listed in sarko-selftest.txt).
Gates: `--selftest` default, `--jstest` (1 FAIL "navigator device APIs", as before),
`--interaction`, `--forms`, `--jsrevive` pass. Not run: `bench`, `cargo test`, `--anim`,
`--media`, `--process`, sarko-host, reftests, Windows build.

Left (largest first, src/editing/exec unless said):
- insertParagraph inside inline `white-space` blocks (about 190), typing around links: the
  style of the link must not carry over, and new text goes outside it (about 250 with the
  DesignMode variants), trailing line break of inline hosts (123).
- editing/run: adjacent `<b>`/`<i>` merge with `<strong>`/`<em>`, typed text gets `<span style>`
  where tests want `<b>`/`<font>` (multitest), contenteditable=false handling in delete.
- designMode: `hostOf` (selection.js) reports body, the spec's host is the root element.
- Undo entries for edits made by drag and drop; `beforeinput` for script `execCommand('undo')`.

## Focus and input events (2026-12-31, branch wpt-input)

Linux VM, `--profile fast`, 4 jobs; before = /mnt/nvme/sarko/tf/full.json.

| folder | before | after |
|---|---|---|
| input-events | 2758 / 3366 | 2767 / 3366 |
| html/interaction/focus | 368 / 824 | 391 / 824 |
| editing | 113908 / 117017 | 113918 / 117017 |
| uievents | 409 / 485 | 409 / 485 |

No passing subtest lost.

Done (src/input unless said):
- `autofocus` never ran (blitz-dom's feature is off). A rendering step of the top document.
- `focus()` did not scroll; now does, `preventScroll` honoured. Two js.html checks that need the
  page at the top pass `preventScroll`.
- Tab: positive tabindex order, hidden / inert / disabled skipped, keydown dispatched on the
  first Tab too (Blitz's tree-order default is cancelled in bridge.rs).
- Keys with nothing focused target the body, not `<html>`.
- ArrowUp/Down step `<input type=number>`; Ctrl+Backspace/Delete in text controls report
  delete* input types; a contenteditable deletion that changes nothing fires no `input`.
- `getTargetRanges()` hides ranges of a shadow tree from outside; `tabIndex` on SVG and frame.
- Check: `SARKO_WPT_MANIFEST=sarko-input.txt` (5/5).

Gates: `--selftest` default, `--jstest` (1 FAIL "navigator device APIs", as before),
`--interaction` 47, `--forms` 53, `--jsrevive` pass. Not run: `bench`, `cargo test`, `--anim`,
`--media`, `--process`, sarko-host, reftests, Windows build.

Cost: the autofocus search is one tree walk after load, and one after script sets the attribute
or parses markup naming it; none after the first focus. `focus()` flushes layout (not measured).
Missed by that: the attribute on a detached element inserted a frame or more later, and cloned
templates; closing it needs an insertion flag in blitz-dom's mutator.

Skipped:
- focusgroup (about 250) and focusreset (about 45): tentative proposals.
- Undo/redo in contenteditable (Ctrl+Z does nothing): needs an undo stack. Highest real-site
  value of what is left.
- Rich cut/paste (no text/html from a contenteditable cut); `getSelection()` of a text control.
- Target ranges and DOM results of deletions across blocks, lists and table cells (most of the
  input-events rest): src/editing.
- `getTargetRanges()` empty after dispatch: two WPT files ask for opposite things.
- Focus fixup when the focused element is disabled or hidden; autofocus and keys inside frames;
  autofocus tests using `window.open` (no other-window objects); `summary.tabIndex` (no own
  interface class).

## idlharness: dom, cssom, cssom-view (2026-12-31)

Windows, release, 1 job; before = the tree at 14:29, after = the tree with this change (other
sessions' work in progress is in both). 07bfd6dd holds an early state of conform-last.js and
idl-lengths.js; the rest is not committed.

| set | before | after |
|---|---|---|
| idlharness, 36 files | 4256 / 5594 | **4756** / 5594, none lost |
| the three files' failures | 776 | 309 |
| css/cssom + cssom-view (509 files) | 6025 / 7153 | 6340, none lost |
| dom/ | - | +204, none lost (before the img.x/y edit) |
| selection, html/dom, custom-elements | - | +29, +1, 0, none lost |

Done:
- Brand checks on boot-script members of the interfaces in dom, cssom, cssom-view and
  selection IDL (conform-last.js, lists from tools/webidl-gen/lengths.mjs): no `this`, the
  prototype or a plain object throws "Illegal invocation". Objects of another realm pass; a
  wrong interface is not caught. A boot script that calls such a member with a plain object
  as `this` breaks: take the function at boot (platform.js inertDocument `own`).
- Real behaviour: MutationRecord is an interface, TreeWalker/range/doctype/AbortController
  members are on prototypes, signal.onabort, img.x/y, NodeFilter, StyleSheet base,
  CSSPageDescriptors (margins), and `@page` with its margin rules is parsed (stylo patch:
  insertRule('@page ...') threw SyntaxError).
- Check: sarko-selftest/idl-shape.html (10/10).

Cost of the brand checks alone (same tree built with them off; not yet weighed against the gain):
- Per-tab arena +1.0 MB on example.com and HN (20.6 -> 21.6, 19.0 -> 20.0 MB, +5%),
  +0.2 MB on Wikipedia. Budget is +10%.
- Document boot +2 ms (30 iframes, median of 5: 53.5 -> 57.4 ms each).
- Style set+get +3%, clientWidth unchanged (against the 14:29 build). `bench` not run.
  Likely cause: one closure per accessor built at every boot. Next: build them natively.
- Without the brand checks about 300 of the 500 gained subtests would go back (estimate).

The last embedded-content run lost 4 lazy-loading subtests; relevant-mutations times out on
both builds (3 of 8 before, 2 of 8 after), the other 3 flip between runs as noted below.
Skipped on purpose (a stub would pass the test and mislead a site):
- GeometryUtils getBoxQuads/convert*, CSSPseudoElement, XSLTProcessor, scrollParent,
  currentCSSZoom, `@page` size/page-orientation/marks/bleed (Stylo parses them for Gecko only),
  media list and `media` setters (lists are copies), ProcessingInstruction.sheet, MathMLElement,
  createCDATASection, customElementRegistry.
Left, larger:
- Event and CustomEvent attributes as prototype accessors (41): every writer of ev.target,
  isTrusted etc. must change; hot path.
- Made documents inheriting Document.prototype (about 75), NodeList/HTMLCollection/MediaList
  that are not Array subclasses, NodeRange.

## Smooth scrolling and scroll events (2026-12-31, not committed)

Windows, release, 1 job, before = 688d5754, after = the same tree with this change. 1009 files
(filter cssom-view, scroll, dom/events/, uievents, pointerevents, intersection-observer,
resize-observer): **4121 -> 4286** of 5700 subtests, none lost.

- `scroll-behavior` and `behavior: 'smooth'` animate (300 ms ease in/out), one scroll per box;
  scroll promises settle when the scroll ends, with `interrupted`.
- `scroll` / `scrollend` from script or keyboard scrolls were delivered only at the next user
  input. They now fire in the rendering steps (input::scroll_steps), and the viewport's `scroll`
  fires at the document, so `window` listeners get it.
- Driven by `jsdom::run_frame` on the shown tab only, on wall time (frame clocks stop on idle
  pages). `next_js_due` asks for a frame only while a scroll or its events are pending.
- Only scroll events are dispatched there. Other queued UA events still wait for input; one of
  them, a `gotpointercapture` for a capture that should have failed (set on an iframe's body
  from the outer document), is why pointercapture_in_frame passes one subtest.
- Ceilings: fixed duration whatever the distance; a hidden tab's scroll finishes when shown;
  smooth horizontal viewport scrolls share the existing limit (paint resets x to 0).
- Left: keyboard abort of a smooth scroll through test_driver, scroll events on layout clamping,
  scroll-snap scrollend, wheel/touch driven scrollend tests, once-per-frame coalescing.
- Gates: `--selftest`, `--jstest`, `--chrome`, `--interaction`, `--jsrevive` pass. Not run: other
  selftests, `bench` (idle CPU not measured), `cargo test`, sarko-host, reftests.

## SVG images without a natural size (2026-12-31, not committed)

Windows, release, 1 job, before = tree at 67aef763 (20:45 build of 2026-12-30), after = the same
tree with this change (and the other uncommitted work present at build time).

- the-img-element testharness (118 files): naturalWidth-naturalHeight-width-height +63, 1704 ->
  1708 overall; the lazy-loading tests flip in both directions on every run.
- Reftests matching svg,image,img,replaced,object-fit: +3 (object-fit with sizeless SVG,
  background-size-contain-svg-view), none lost.
- An SVG image with no width, height or viewBox is 300x150, not usvg's 100x100 or content box,
  and is painted in CSS px. usvg ignores `default_size` when the attributes are absent, so
  `sarko_resized` (vendor/blitz-dom/src/node/svg.rs) adds them before parsing. Zero or negative
  root width/height no longer makes the image broken.
- Ceiling: such an image's `%` content follows 300x150 even when CSS sizes it otherwise.
  Inline `<svg>` is unchanged.
- Left in that file (18): a block image with only a viewBox ratio ignores its margins (730px,
  should be 720).
- css/css-backgrounds reftests (599): +1 (the one counted above), none lost.
- Not run: the `--selftest` gates, `cargo test` (root and blitz-dom), bench, sarko-host.

Failure ranking from this pass (no saved full run was on disk; dom, html/semantics, css/,
html infrastructure/dom/syntax/webappapis were rerun on the 2026-12-30 build, JSON in
C:/sarko-build/wpt-agent/out/base):
template-for about 600+ (414 in one file), idlharness about 750 in three files, smooth
scrolling about 110 (real sites), GeometryUtils getBoxQuads/convert* about 200 (Gecko only),
namespaced attributes about 190, processing instructions from the HTML parser about 220,
`:heading`/headingoffset about 170, `sizes=auto` and `sizes` 2d about 170, interestfor about 150.

## File URLs and cookie control characters (2026-12-30, not committed)

Windows, full MANIFEST.txt run before: 360231 / 382719 (94.12%). Rerun of url, cookies and
html/infrastructure/urls (150 files): +143, none lost.

- vendor/url: a file URL keeps its host next to a drive letter and keeps leading empty path
  segments (+79). Set-Cookie with a control character other than tab is ignored (+64).
- Cookie tests share the profile's jar: rerun them with a fresh SARKO_DATA, or earlier runs'
  cookies make them fail.
- Not done: processing instructions from the HTML parser (about 220). lit-html marks its parts
  with `<?lit$...>` and reads them back as comments, so check real sites before changing that.
- `--jstest` has 2 FAIL ("content var(none) makes no box", "attr() ignores case on HTML"),
  also with the build from before this change.

## VM round 4: select state, editing whitespace (2026-12-30, not committed)

Linux VM, `--profile fast`, MANIFEST.txt (9854 files), 12 jobs, about 24 min a run.

| run | passing / total |
|---|---|
| before (ced2b288) | 359878 / 382891 (93.99%) |
| after (ced2b288 + 54a1cf91 + this) | 359984 / 382820; 360058 with the 23 losing files rerun alone |

No real loss: the 23 files that lost subtests in the loaded run score the same on both builds
at 1 job (texture-switch-performance flips). `/html/syntax/charset/*-inheritance` show as
lost and gained because their subtest names carry the server port.

Done:
- `<option>` selectedness is kept apart from the `selected` attribute
  (`sarko_set_selectedness`), so form reset restores the original selection and
  `selectedIndex = -1` really selects nothing. `new Option` honours defaultSelected/selected.
- Image buttons report the click coordinates (form data and dialog returnValue).
- delete/forwardDelete leave the caret in a text node; a typed space ending its text node is an
  NBSP (editing/whitespaces/chrome-compat, about +110).
- `adoptNode` rejects documents and shadow roots, `<a>`/`<area>` stringifier, `submit` is composed.
- Check: `sarko-selftest/form-reset.html` (4/4).

style-change-events (7 of 19 alone): not a regression from a80378a6 (`hold_paint` is not called
by the headless runner); it flips between 6 and 7 run to run. 7 failures are by design (the
group-effect members on AnimationEffect); the rest: a transition starts although a script
animation covers the property (anim/Stylo, not investigated further).

Gates: `--selftest` default, `--forms`, `--jstest` (1 FAIL "navigator device APIs", as before),
`--interaction`, `--anim`, `--jsrevive` pass. Reftests for select, forms, widgets and appearance
(329 files) and for pages using select (95 files): 188 and 66 pass on both builds, no file
changed. Not run: other reftests, bench, `cargo test`, `--media`,
`--process`, sarko-host, Windows build.

Found, not fixed: keyboard editing in frames. `execCommand`-style editing on Enter runs only on
the top page (input/keyboard.rs `edit_key`), and `focus()` inside a frame does not focus the
`<iframe>` in its parent, so test_driver keys never reach a framed document. Whether a real
click then typing in an iframe contenteditable (rich text editors) works is not checked.

Largest remaining: idlharness about 1370 (missing members, brand checks), template-for about
950, scoped custom element registries about 500, canvas display-p3, input-events target ranges,
`sizes=auto` about 100, SVG natural size 81, processing instructions from the HTML parser,
namespaced attributes about 200.

## VM round 3: full run on 3b12b36e, web API fixes (2026-12-30, not committed)

Linux VM, `--profile fast`, MANIFEST.txt (9854 files), 16 jobs, about 18 min a run. Flaky files
(timeouts under load) rerun at 1 job on both binaries and merged.

| run | subtests passing | rate |
|---|---|---|
| before (master 3b12b36e) | 359221 / 382840 | 93.83% |
| after | 359900 / 382906 | 93.99% |

95% needs about 3860 more. Against the round 2 figure, on the 9618 common files master itself
went from 340508 / 364213 to 347240 / 370750; no real regression there except possibly
web-animations/interfaces/KeyframeEffect/style-change-events.html (7 of 19 alone, was 9;
timing dependent, maybe the loading-repaint perf change; not investigated).

One file is below baseline in the merged run, dom/nodes/ParentNode-querySelectorAll-scope-change
(a clone of an XML node serialized as HTML); fixed after the full run, checked on the dom,
domparsing, shadow-dom and custom-elements subset (not another full run).

Done:
- Range accepts nodes of another document (it is re-rooted there and forwards).
- Made documents: ownerDocument (also of clones), createAttribute, createEvent,
  createNodeIterator; outerHTML in XML documents is the XML serialization.
- Image maps: hit testing and activation of `area` (vendor/blitz-dom/src/node/image_map.rs).
- elementFromPoint / elementsFromPoint retarget across shadow trees.
- offsetParent / offsetLeft against a positioned inline; scrollIntoView follows the writing mode.
- innerText (capitalize, tables, SVG, select, invisible boxes, replaced elements, details).
- `<form method=dialog>` closes the dialog (it did nothing before).
- PointerEvent altitude/azimuth, body/frameset window handlers, title.text, `new Audio(src)`,
  select.selectedOptions, output, progress, meter.

Checked: `--selftest` default, `--forms`, `--interaction`, `--anim`, `--jsrevive` pass;
`--jstest` 1 FAIL "navigator device APIs" (as before); `cargo test -p sarko`, blitz-dom
image_map and inner_text join tests pass.
Not run: reftests, bench, `--media`, `--process`, sarko-host, Windows build.

Left open: image submit buttons report 0,0 to a dialog; select reset (selectedness is stored in
attributes); sideways-lr scrolling. Large areas outside the web API files: canvas display-p3
(about 1400), editing and input-events (src/editing), iframe size not applied to the child
viewport in the headless runner. Within them: template-for / streaming (about 950), scoped
custom element registries (about 500), namespaced attributes.

## VM round 2: full run, batch3 leftovers, DOM/forms/scroll fixes (2026-12-29 night, not committed)

Linux VM, `--profile fast`, bee995e2, testharness MANIFEST.txt (9618 files), 4 jobs.
Before (bee995e2 + the three batch3 extras): 335468 / 359659 (93.27%). After, with the files that
lost subtests in the loaded run rerun and merged: 341205 / 364594 (93.58%). About 5400 of the
gain is three shadow-dom/reference-target reflection files that timed out before and finished
now (load dependent, not caused by these changes); the fixes themselves are about 250 subtests.

Done: scroll-margin / scroll-padding (Stylo + scroll_into_view), label.control and .labels,
output.form, form attribute only when connected, document.title per HTML, textContent = undefined,
dataset dash names, summary.click(), got/lostpointercapture are PointerEvents, empty inline
elements have a client rect, ARIA element reflection, classList[i], CustomElementRegistry
prototype, inline start/end in rtl scrollIntoView.

Not run: reftests (the scroll-* properties now parse), `bench`, `cargo test`, `--selftest`
default / `--anim` / `--jsrevive` / `--media` / `--process`, sarko-host, Windows build,
webidl-gen --check. `--jstest` (1 FAIL "navigator device APIs", as before), `--forms`,
`--interaction` pass (forms/interaction before the last two small setter edits).

Largest remaining (subtests): canvas 1670 (display-p3), editing/other 1350, editing/run 1230,
scripting-1 950 (template-for), forms 920, dom/nodes 900 (namespaced attributes, createDocument),
cssom-view 800 (smooth scroll, getBoxQuads), input-events 600, cssom 540 (@page).

## Modal dialogs make the rest inert (2026-12-29, NOT BUILT OR RUN, not committed)

The VM was unreachable (AWS session expired; `aws login` needed), so nothing was compiled or
tested. Treat as a patch to verify.

Cause: blitz-dom generates no `::backdrop` box and nothing made the page inert, so every click
outside a modal dialog (HTML and SVG) reached the page.

Change: `BaseDocument::sarko_blocked_by_modal` (document.rs); hit testing retargets to the
topmost modal dialog, focus() and Tab skip blocked elements (input/focus.rs).

Verify: `cargo check`, then `SARKO_WPT_MANIFEST=sarko-svg.txt browser --selftest --wpt`
(sarko-selftest/modal-hit.html), `--jstest`, `--interaction`, `--forms`, and before/after on
html/semantics/interactive-elements, popovers, dom/events, uievents, pointerevents, focus, inert.

Left open:
- `::backdrop` is not painted (the UA dimming and any page backdrop style are missing), and
  `-moz-top-layer` does not lift the dialog: a z-indexed header paints over it. Highest
  real-site value of what is left here.
- `::backdrop { display: none }` should hit the root element (likely keeps the-dialog-element/
  inert-svg-hittest failing).
- The `inert` attribute on HTML elements does not affect hit testing or Tab order (SVG only).

## css-values: if(), frame viewports (2026-12-29, not committed)

Linux VM, `--profile fast`, upstream 924ba05a, the 350 testharness URLs and 374 reftests of
css/css-values and css/css-variables (select.py narrowed to them; support files copied from an
upstream checkout on the VM, they are not in tests/wpt).

| suite | before | after |
|---|---|---|
| testharness | 6748 / 10979 | **7087** / 10979 |
| reftests | 322 / 374 | 322 / 374 |

Done:
- `if()` (vendor/stylo/substitution/if_.rs): style() (with ranges), media(), supports(), else,
  not/and/or; custom-property cycles through conditions (properties/cascade.rs); attr() taint of
  the condition carries to the result.
- A frame's viewport is its content box, not the border box (`100vw` in an iframe with the UA
  2px border was 4px too wide, and pointer events were off by the border).
- Check: `SARKO_WPT_MANIFEST=sarko-cssv.txt browser --selftest --wpt` (24/24).

attr() taint (second round; attr data must never reach or choose a URL):
- image-set(): a tainted resolution or type() (also an empty if() branch) rejects the function.
- An empty tainted substitution is recorded; explicit taint survives re-substitution; a keyword
  or initial value chosen by tainted data is tainted.
- A newly tainted value with the same text is no longer dropped as "unchanged"
  (custom_properties_map.rs, cascade.rs). Animations and transitions: interpolation and
  composition OR the taint, and an animated custom property is tainted if any keyframe of it is
  (servo/animation.rs).
- attr-security-if 22/22, -image-set 16/16, -animation 13/14, testharness 7087 / 10979 with
  nothing lost against the first round. flex-basis-on-row/-column differ between runs.
- Full manifests after this round: testharness 334409 / 359719, reftests 14708 / 18969; the
  losses against the first round are timing or port dependent files.
- The two left show no attr data: stacked neutral keyframes use the base value, not the animation
  below (-animation), and @starting-style does not transition custom properties (-discrete).
- Not covered (the spec does not taint it): `@container style()` choosing a rule by a tainted
  custom property.

Not done, by size:
- calc-size() and interpolate-size (about 2800 of the remaining failures): Stylo has neither; needs a
  new size value through computed values, interpolation and Taffy. Not enabled partially.
- calc-mix() (176), random-item() (about 50), object-position x-start (68), ident(), inherit():
  tentative or without a second browser; random-in-custom-function 63.
- viewport-units-scrollbars (34+): vw without the root scrollbar.
- viewport-units-invalidation (24): a script read in a frame just after the parent resized it
  does not flush the parent's layout first (webstd/mod.rs `forced` has no parent link).
- if(): a media() query does not re-run on resize alone (if-media-invalidation), supports() in
  quirks mode, two cycle cases.
- css-variables animationend tests time out on both builds (animation starts late headless).

Full repo manifests (9618 testharness files, 18969 reftests, 16 jobs): testharness 334404 /
359715, reftests 14705 / 18969. Files not fully passing were rerun with the base build, losers
again at 1 job: nothing lost (css-masking clip-path-animation-fragmented times out now and then
on both builds).

Gates (Linux, this tree): default `--selftest`, `--jstest` (150 PASS, the same 1 FAIL
"navigator device APIs"), `--forms` 53, `--iframes` 47, `--interaction` 46, `--anim` 37,
`--jsrevive`, `--popups` 24. Not run: `--media`, `--process`, `sarko-host`, `bench`,
`cargo test`, Windows build.

## window.open across tabs, about:blank / srcdoc URLs (2026-12-29, not committed)

Linux VM, `--profile fast`, upstream 924ba05a, the 1471 URLs of the section below, 8 jobs;
"before" is that section's tree.

| directory | before | after |
|---|---|---|
| html/browsers | 649 / 1749 | **768** / 1865 |
| dom | 12043 / 14124 | 12054 / 14124 |
| domparsing | 524 / 2470 | 522 / 2470 |

The 7 files that looked worse were rerun at 1 job with this build and with a build of the tree
without this change: identical counts and names (ports apart), so no subtest is lost to it. The
domparsing -2 (parsed-document-origin) and document_domain -1 happen without the change too.

Done:
- src/popups/ (table outside every arena, keyed by a u32 window id), src/popups.js. window.open
  returns a handle that is only the id: closed, close, focus, location (set from anywhere, read
  when same-origin), postMessage both ways with event.source identity, window.opener, named
  windows (also form targets). A message wakes a hibernated receiver and goes through its realm's
  ordinary mail. The table is written to session.txt ("window ..." lines), so handles work after
  a restart.
- target=_blank links and forms now imply noopener (unless rel=opener): opener is real now.
- about:blank and srcdoc documents report that as location.href / document.URL; the parent's URL
  stays their base URL and origin (`BaseDocument::sarko_about`, set in blitz-dom iframe.rs; a
  fetch cannot be told apart by the parser hook).

Cannot work (each tab is its own arena and JS runtime, and may be asleep):
- Any use of the other window's objects: `popup.document` (throws SecurityError even when
  same-origin), `popup.document.write`, `opener.someCallback()`, shared object references.
- Transferring a MessagePort to another tab (DataCloneError).
- Process mode (SARKO_PROCESS=1): the table is per content process, so windows do not reach each
  other. Not tried. Next: keep the table in the broker.
- `popup.location` while the popup navigates shows the last finished document.

Gates (Linux): `--selftest --popups` 20 PASS (with a restart in a new process), default
`--selftest`, `--jstest` (150 PASS, the same 1 FAIL), `--forms` 46, `--iframes` 39,
`--interaction` 46, `--anim` 33, `--jsrevive`, `--cache` 22, `--dnd` 37, `--sleep`,
`--pagestate`, `sarko-host --selftest`; `cargo xwin check --bin browser` for Windows. Not run:
`--media`, `--process`, `bench`, `cargo test`, reftests, Windows runs. popups::tick runs every
tick and returns after two locks when no window was opened.

## domparsing, html/browsers, sheet.disabled (2026-12-28, not committed)

Linux VM, `--profile fast`, upstream 924ba05a; domparsing, html/browsers and dom (select.py
narrowed to them, 1471 testharness URLs, 8 jobs, losing files rerun at 1 job; a full 1 job run
of the set takes about 2 hours).

| directory | before | after |
|---|---|---|
| domparsing | 283 / 2470 | **524** / 2470 |
| html/browsers | 448 / 1689 | **649** / 1749 |
| dom | 12042 / 14124 | 12043 / 14124 |

No subtest lost. Linux gates: default `--selftest`, `--jstest` (150 PASS, 1 FAIL "navigator device
APIs", also before), `--forms` 53, `--interaction` 46, `--anim` 37, `--jsrevive`. Not run:
`--media`, `--process`, `sarko-host`, `bench`, `cargo test`, reftests, other testharness
directories, Windows build.

Done:
- `{before,after,replaceWith,append,prepend}HTMLUnsafe`; insertAdjacentHTML and
  createContextualFragment share one fragment parser (webstd/shadow.js `parseFragment`); the
  fragment's scripts now run when inserted.
- XMLSerializer per DOM Parsing (webstd/xmlserializer.js); before it returned outerHTML or
  textContent (empty for a document).
- DOMParser: `<parsererror>` for XML that is not well-formed (roxmltree; unknown entities are
  let through), results are Document and not XMLDocument.
- `Origin` interface (op 914: registrable domain).
- `sheet.disabled` never reached Stylo (the JS passed the flag in the wrong argument);
  `<style>.disabled` is the sheet's flag.
- onbeforeunload cancels for any non-null return of a BeforeUnloadEvent only; window.opener is
  replaceable; `closed` is true for a removed frame's window; blob: frames have their maker's
  origin.
- Check: `SARKO_WPT_MANIFEST=<list naming /sarko-selftest/domparsing.html>` (7/7).

Remaining, each a larger change:
- `stream*HTML[Unsafe]` (about 900 subtests): needs a resumable parser in blitz-html.
- Safe `setHTML`/`appendHTML`/... (about 250): needs the Sanitizer API (security sensitive).
- window.open (open-features, popups, about 300): the returned window is a stub; needs real
  auxiliary browsing contexts.
- about:blank frames report the parent's URL as location.href/document.URL (their base URL is
  stored as the document URL). Real sites compare against 'about:blank'; also blocks the
  no-browsing-context Location tests (42).
- DOMParser URL of a navigated or cross-realm parser; same-hash scrolling in frames.
- Server-only tests (MANIFEST-server.txt) were not run.

## CSS anchor positioning (2026-12-28, not committed)

Linux VM, `--profile fast`, 444915c8 against this tree, upstream 924ba05a. The four directories
are selected with select.py narrowed to them (1568 testharness URLs, 3371 reftests).

| directory | testharness (1 job) | reftests (8 jobs) |
|---|---|---|
| css-anchor-position | 1896 -> **11601** / 13655 | 15 -> **87** / 247 |
| css-position | 1307 / 1606, same | 152 / 261, same |
| css-grid | 10770 / 16051, same | 1332 / 1836, same |
| css-flexbox | 4516 / 4941, same | 932 / 1027, same |

At 8 jobs css-grid testharness swings by thousands (13163, 13392; 100-subtest abspos files go
0/100 alone on both builds): compare these directories at 1 job.

Lost, all css-anchor-position, each passing before only because nothing was positioned or parsed:
- anchor-invalid-fallback -4: getComputedStyle of min/max-* shows `anchor-size()` on a box that
  is not absolutely positioned (should be the initial value; resolved_style.rs).
- anchor-scope-shadow-names -3, anchor-name-in-shadow-002 -1: names are not tree-scoped.
- anchor-position-multicol-001 -1: anchors inside columns are in flow coordinates.
- position-try-order-include-base-002 -1: position-try-order.
- anchor-scroll-js-expose -1 (now TIMEOUT) and reftest position-area-change: no scroll
  compensation.

Gates (Linux): `--selftest`, `--jstest` (150 PASS, 1 FAIL "navigator device APIs", same on the
base), `--forms`, `--interaction`, `--anim`, `--jsrevive`, `cargo test -p sarko` (48 passed),
sarko-anchor.txt 9/9. Not run: `bench`, `--media`, `--process`, `sarko-host`, Windows build,
other WPT directories.

Stylo already parsed everything behind `layout.css.anchor-positioning.enabled` (now on).
Resolution is in layout: Taffy's out-of-flow loop asks `LayoutContainingBlock::anchor_position`
(compute/oof.rs), and vendor/blitz-dom/src/layout/anchor.rs answers with px insets and sizes as a
style override (`stylo_taffy::AnchoredStyle`). Nothing is stored past the layout pass; the tree
is walked for anchor names only when an out-of-flow box uses anchor positioning.

Covered: anchor(), anchor-size() (also in calc()), position-area, anchor-center, anchor-name /
anchor-scope / position-anchor, position-try-fallbacks and flip-block /
inline / x / y.

Next cluster, each a larger change: non-atomic inline
anchors (needs rects from inline layout); scroll compensation and position-visibility
(relayout or paint offsets on scroll); vertical writing modes; popover implicit anchors.

### Second round: @position-try and invalid anchor-size() (2026-12-28, not committed)

Against 6ca735f0, same selection:

| directory | testharness (1 job) | reftests (8 jobs) |
|---|---|---|
| css-anchor-position | 11601 -> **11901** / 13655 | 87 -> **89** / 247 |
| css-position, css-grid, css-flexbox | same | same |

The css-grid and css-flexbox testharness totals also vary between runs of one build at 1 job
(grid 12602 and 10770 on 6ca735f0), so compare runs made back to back.

- `@position-try` rules, `flip-start` and `position-try-order`: every option is cascaded by
  Stylo's `resolve_position_try`; the hand-written tactic flipping is gone. A stylesheet change
  lays out boxes with fallbacks again.
- `getComputedStyle` of `min-*`/`max-*` substitutes `anchor-size()` with the anchor's size or the
  fallback, else the initial value (layout/anchor/resolved.rs).
- Lost: reftest anchor-scroll-position-try-012 (scroll compensation).

Remaining: resolved insets show the box's own style, not the applied option; `CSSPositionTryRule`
is not in the CSSOM; the last successful option is not remembered; scroll following and
`position-visibility` (need relayout or paint offsets on scroll, with a perf measurement);
`@container anchored()`; tree-scoped names.
`sheet.disabled = true` does not restyle (any rule, also on 6ca735f0), which fails the last
subtest of at-position-try-invalidation.

Gates after this round (Linux): `--selftest`, `--jstest` (150 PASS, the same 1 FAIL), `--forms`,
`--interaction`, `--anim`, `--jsrevive`, `cargo test -p sarko` (48 passed), sarko-anchor.txt
12/12. Not run: `bench`, `--media`, `--process`, `sarko-host`, Windows build.

## Regression check of b06d2c50, SVG DOM, table part backgrounds (2026-12-28, not committed)

6cecaded against b06d2c50, Linux VM, `--profile fast`, same manifest and job count. Full
testharness (22495 files: tracked without sarko-web* plus the 13369 never imported): 587833 /
701067 -> 598420 / 702361 (85.2%). css/ + html/ reftests: 14648 -> 14647 of 18969. 152 files
and 3 reftests differed; alone, all but these are flaky (font-load races, timeouts):

| regression | cause | state |
|---|---|---|
| `<img>` `load` lost: the event fired (or was dropped) before the script ahead of the image had run | b06d2c50 lowering the off-thread compile threshold exposed it (image events never waited for a pending parser script) | fixed, jsdom.rs `image_events` |
| inert/inert-svg-hittest: a rect in an inert `<svg>` was hit | b06d2c50 SVG hit testing | fixed, svg_hit.rs |
| the-dialog-element/inert-svg-hittest: behind a modal dialog with no backdrop | same; modal dialogs make nothing inert for hit testing | open (documented below already) |

Fixed or added after that:
- SVG DOM (webstd/svgdom.js): SVGAnimated* for every element, SVGLength/Angle/Number/Rect/
  PreserveAspectRatio/Transform and the lists, getBBox, getCTM, getScreenCTM (native,
  svg_hit.rs), createSVG*, ownerSVGElement, DOMPoint.matrixTransform, text length. svg/ in one
  area run: 10497 -> 12601; svg/types 66 -> about 1060 of 1130.
- `pushState` could not rewrite to another username/password, or a path on non-http documents
  (now "can have its URL rewritten"); assigning the current `location.hash` scrolled again.
- Background images of table rows, columns and their groups (css reftests +36, none lost).

svg/animations tests now end in TIMEOUT instead of failing early (they wait for SMIL events;
no subtest passed before). Not done: SMIL, per-glyph SVG text methods, getScreenCTM under CSS
transforms on the `<svg>` or its ancestors, getBBox of percentage geometry, isPointInFill/Stroke.

Gates (Linux): `--selftest`, `--jstest` (148 PASS, 1 FAIL "navigator device APIs", also on the
base), `--forms`, `--interaction`, `--anim`, `--jsrevive`, sarko-svg.txt. `--media` and
`--process` fail the same way without these changes. Not run: Windows build, `bench`,
`cargo test`, `sarko-host`, sarko-web* suites.

## Full testharness with untracked directories, SVG hit testing (2026-12-28, not committed)

Linux VM, `--profile fast`, 14 jobs. Upstream 924ba05a (tests/wpt/UPSTREAM). Untracked
directories were never imported before: scripts/wpt/select.py with every other top-level
directory (not webgl, webgpu) selects 13369 files that run off the static server.

| set | before | after |
|---|---|---|
| untracked (13369 files) | 281272 / 373039 (75.4%) | **292818 / 374099 (78.3%)** |
| tracked, no sarko-web* (9214 files) | not finished on Linux | 311092 / 335502 (92.7%) |

So testharness as a whole is about 604k / 710k (85%); 95% needs about 70000 more, nearly all in
the untracked directories.

Done:
- SVG hit testing (vendor/blitz-dom/src/node/svg_hit.rs): clicks, hover and elementFromPoint
  reach elements inside `<svg>` (shapes, `<use>`, text, `pointer-events`, `clip-path: url()`);
  before, only the `<svg>` itself was ever hit. Check: `SARKO_WPT_MANIFEST=sarko-svg.txt` (9/9,
  before 5/9). pointer-events-fill-stroke-hittest 4302 -> 8910 / 8910.
- Stylo: `shape-outside`, `shape-margin`, `shape-image-threshold`, `offset-anchor/distance/
  position/rotate` are parsed, computed and animated (layout ignores them);
  `layout.css.svg-properties.enabled`. css-shapes +5586, css/motion +1612.
- Crash: an outside list marker that shapes to no line panicked in draw_marker (telemetry
  "src/render.rs:1613"; no page reproducing it was found). The "node/node.rs:251" panic
  (layout data of a text node) was already fixed by 8a862b30.
- Linux build was broken at HEAD: `data_refs` / `functions` in src/arena_os/unix.rs were private
  to arena_rebase.rs.

Lost: html/.../the-dialog-element/inert-svg-hittest, 1 subtest: it passed because nothing in
SVG was hit. Modal dialogs do not make the rest of the page inert for hit testing (a backdrop
normally covers it). Other differences between runs are web-font load races (Ahem; css-grid,
flexbox) or port numbers in subtest names.

Not run: reftests, `--selftest` and the other gates, `bench`, `cargo test`, Windows build.

Untracked failures by size (after the SVG and Stylo work, approximate): css-anchor-position
11800 (parsing and layout; parse-only would break sites that feature-detect), svg 3700
(idlharness and SVGAnimated* DOM interfaces, used by chart libraries), css-values 4100
(calc-size, if()), css-gaps 3700 (new), mathml 3000, css-grid 2700, domparsing 2200
(appendHTML/setHTMLUnsafe/streaming, new), css-masking 2100, css-shapes 1300, scroll-animations
1700, css-transitions 1350, html/browsers 1400 (history, navigation), css-typed-om 1300,
webrtc 1150 and webcodecs 1050 (missing). Tracked, unchanged: Web Audio is missing entirely.

## Interface shape, DOM events, Observable, small missing APIs (2026-12-28, not committed)

Full testharness manifest, same 9618 files, HEAD build against this tree (8 jobs):
- without sarko-webgl/sarko-webgpu: 311096 / 336583 (92.43%) -> **312358 / 336562 (92.81%)**.
  95% needs about 7400 more.
- with them: 336193 / 366346 (91.77%) -> 335181 / 366287 (91.51%). Not comparable: the GPU suites
  swing by thousands with job count and order ("WebGPU device failed to initialize", webgl
  blit/clear tests). At 1 job the whole suites gave webgl 11708 -> 10400, webgpu 444 -> 444;
  every webgl file that dropped passes the same or better alone (the blit/clear set: 3594 ->
  4269). The baselines of sarko-web* were not updated.

Known losses: 4 idlharness subtests (createNodeIterator is now an own property of made
documents, selection.js docMethods / platform.js inertDocument; move it to the prototype).
Not confirmed flaky: unsafe-hashes/style_attribute_allowed timed out once in a rerun;
style-change-events fails a different subtest each run. Reftest subset (766) unchanged; it ran
before the :target and load-at-#fragment changes and again after: identical.

Checks: `--selftest`, `--jstest` (no FAIL), `--forms`, `--interaction`, `--anim`, `--jsrevive`,
`--media`, `--process` pass. Not run: full reftests, `bench` (the conform pass adds boot work,
unmeasured), `cargo test`, `sarko-host`, Linux tests.

Causes fixed:
- js_sm/conform.rs: interface members are enumerable and numeric constants read-only on every
  interface (ECMAScript prototypes exposed under interface names are left alone).
- webstd/observable.js (new): Observable, Subscriber, operators, EventTarget.when.
- Events: stop flags clear after dispatch; init*Event is a no-op during dispatch.
- Interfaces: NamedNodeMap, DOMImplementation, NodeIterator (no pre-removing steps),
  SecurityPolicyViolationEvent, QuotaExceededError; DOMException and FileReader have the WebIDL
  prototype shape.
- :focus-visible (was never matched) with FocusOptions.focusVisible; :target (was never
  matched); a document loaded at #fragment now scrolls to it.
- WebGL blitFramebuffer: LINEAR filter, sRGB conversion, clipping to the read buffer.
- Reflection: option.label setter, nonce as a slot, canvas/img/input width and height.
- Body and Blob textStream(); createNodeIterator on made documents; assorted DOM constants,
  CharacterData element siblings, unscopables.

Next clusters (base run counts): webaudio (OfflineAudioContext missing, 470+), display-p3
canvas (940+, reference PNGs not imported), template-for and HTML-parser processing
instructions (html5ever patch), scoped custom element registries (500), input-events
getTargetRanges (600), smooth scrolling (75), idlharness brand checks and Event attributes as
prototype accessors, namespaced attributes (case.html 110), createDocument ownerDocument (85).
## Layout cluster round: list markers, generated content, table border (2026-12-28, not committed)

css/ + html/ reftests (full runs, same VM build): 14662 -> **14703** of 18969 (77.3% -> 77.5%),
+48 and -7. The 95% target is not close: the failures are fragmented, with no single layout root
cause worth more than about 100 tests, and no shared harness, font or anti-aliasing cause (only
about 52 failures differ by 16 or less per channel).

Fixed:
- `::marker`: styled (including outside and inside markers, `content`, text-transform, dynamic
  restyle), and markers of `display: list-item` pseudo-elements.
- Generated content: `content: url()` boxes in ::before / ::after (also next to counters), and
  their relayout when the image arrives (stale damage flag on pseudo-element children).
- `<table border>` and `ol/ul/li type` presentational hints.
- Empty trailing columns with a percentage width in a table without a width, or `min-width: 0`,
  no longer add border-spacing (the border hint exposed this).

Lost, not fixed:
- cross-fade-natural-size, before-after-pseudo-element-scrolling, marker-animate-002 passed only
  because test and reference both rendered nothing. They need cross-fade(), scrolling of a
  pseudo-element and Web Animations on ::marker. Their PASS stays in the baseline.
- Four clip-path / background-color animation tests time out at random in both builds.

Checks: selftests default, `--jstest` 148, `--forms`, `--anim`, `--interaction`, `--jsrevive`,
`--media`, `--process` pass. Testharness html/dom, dom/nodes and tabular-data: no losses.
`cargo test -p blitz-dom --lib`: 146 pass, 3 `inline::edge_tests` fail on a debug assertion in
parley_engine (inline edges are not U+FFFC; files not touched here, not run on the base build).
Not run: `bench`, `sarko-host`, `cargo test -p sarko`.

Next clusters (failing reftests): grid-lanes 371 (diffuse), writing modes 366, containment 198,
subgrid 165, line-clamp 133, css-text 459 across many causes, view transitions 184, multicol 181,
`::first-line` about 70 (not implemented; needs a relayout of line 0), run-in 60 (no shipping
browser supports it). `layout/construct.rs` is over 800 lines and needs splitting.

## DOM, editing, forms, innerText, table text (2026-12-28, not committed)

Reftests (full run): 14662 / 18969 (recorded before: 14636); content-visibility-084 and two
clip-path animation tests failed in that run and are flaky (their PASS stays in the baseline).
Testharness subtests gained against the previous build: dom/nodes +812, html/semantics/forms +195,
innertext +150, editing +76, element-scroll +23. Full testharness run: 322131 / 351820 (includes
many tests the baselines do not list).

- Processing instructions are real nodes (nodeType 7, serialised, pseudo-attributes);
  createElement / createDocument / createDocumentType validate as DOM says.
- input type=color sanitises any CSS colour (with `alpha`, `colorspace`); queryCommandEnabled is
  false inside <select>; innerText handles pre-line and inline replaced elements.
- scroll methods return a resolved promise; drawImage normalises negative sizes.
- Table cell text keeps the column's fractional x (outermost table wins, sticky cells stay
  snapped). CSS2/tables 299 / 373. A wider variant gained 17 more but lost other table tests.

Selftests: default, `--jstest` 143, `--forms` 53, `--interaction` 46, `--anim` 37, `--jsrevive`,
`--media` 27, `--process` 30, `sarko-host` pass. Not run: `bench`, `cargo test`.

Seen while comparing, in the base build too: a `loading=lazy` image can load before first layout
(move-element-and-scroll is a race), video loading=lazy tests crash at random, charset
inheritance tests fail only under full-run load.

Looked at, not done: position-relative-table-* (inline-block baseline of an empty-cell table),
abspos inside an inline containing block, inline static position, ::marker, display-p3 canvas
(reference PNGs not imported), template-for, idlharness enumerability and brand checks.

## Animation events, scriptless handler attributes, display:contents, paint order (2026-12-27, not committed)

css/ + html/ reftests (full runs): 14593 -> **14636** of 18969 (+46, -3; the 3 and about a dozen
other clip-path / background-color animation tests time out at random in the base build too and
stay PASS in the baseline).

- Events of an animation shorter than a frame were lost after the page had been idle (the reported
  "second animation" bug was this: 1ms animations after the first). The frame time stopped with
  the frames, so a forced style flush created the animation in the past (`anim::catch_up` in
  tick_js once loaded), and one finished by its first frame was never recorded (`anim::note`).
  All 39 webkit-animation-event subtests pass. Check: `SARKO_WPT_MANIFEST=sarko-anim.txt` (5/5,
  base 1/5).
- A page without a `<script>` ignored `onload`, `onclick` and other handler attributes: no JS
  context was made (jsdom.rs `has_handler_attribute`). Check: sarko-layout/onload-no-script.html.
- Text of a `display: contents` element took the parent's font and colour (inline/build.rs).
- An absolute box hoisted past a static parent painted over later positioned table rows
  (paint_tree.rs: tree order within the anchor child).

`--selftest`, `--jstest` 143, `--anim` 37, `--interaction` 46, `--forms` 53 pass. `cargo test -p
blitz-dom` on the VM: 146 pass, 3 `inline::edge_tests` panic in parley_engine ("An inline object
must be U+FFFC"; not on a path changed here, base not run). Testharness: dom, web-animations, cssom, custom-elements, shadow-dom, uievents,
pointerevents reran on the final build, html with a slightly different runner: no loss except two
"does NOT trigger a style change event" subtests that pass by frame timing
(KeyframeEffect.getComputedTiming, DocumentTimeline.currentTime). Not run: `bench`, `--media`, `--process`,
`--jsrevive`, `sarko-host`.

Next candidates: aspect-ratio automatic minimum size (taffy block, about 11), `::marker` styles
(23+), `image-orientation: none` (19), grid-lanes subgrid.

## Ranking of what fails, and what 95% needs (2026-12-27, HEAD f32e99e7)

Reftests (full run): 14593 / 18969 = 76.9%; 95% is 18021, so **3428 more**. Testharness (baselines
with the day's runs on top): 302922 / 329134 = 92.0%; 95% needs **9755 more** (the 89.5% quoted
before is the 24-directory subset).

Reftests by directory (failing): css-grid 506, css-text 459, css-overflow 332, view-transitions 202,
multicol 182, fonts 167, pseudo 167, transforms 154, backgrounds 138, position 129, html/rendering
128, display 115, images 107, ruby 101, borders 99, flexbox 96, contain 93, CSS2/tables 90, anchor
position 77, masking 77, CSS2/normal-flow 59, motion 56.

Reftests by shared cause (first match on path or source, so approximate): grid-lanes 377, tables 319,
@font-face pages 276 (mixed causes), vertical writing modes 254, abspos/sticky/fixed 231, multicol
227, view transitions 202, generated content 197, line-clamp:auto 147, line breaking 136, floats 130,
bidi 128, ruby 113, transforms (mostly 3D) 107, scroll markers 101, font features/palettes 96,
corner-shape/border-shape 94, anchor positioning 78, SVG 70, ::marker 67, motion path 58, other 614.
Missing resources are not a cause (33 tests). About 140 of the 161 "identical pixels" failures are
mismatch tests (the feature does nothing), not rounding.

To reach 95% on reftests, nearly every large feature is needed: grid-lanes (with subgrid), view
transitions, anchor positioning, line-clamp:auto, scroll markers, corner/border-shape, motion path
and ruby alone are about 1200; the other 2200 are layout/text fidelity spread over css-text, fonts,
multicol, tables, position and pseudo-elements. Real sites use most: position (sticky, paint order),
display:contents, ::marker, text-overflow, white-space/line breaking, background-clip:text, 3D
transforms, font features, ::selection, view transitions.

Testharness by directory (failing): dom/nodes 1948, html/canvas 1632, forms 1470, editing 2660,
scripting 992, cssom-view 842, webaudio 788, embedded-content 743, dom 644, input-events 608, cssom
565, custom-elements 856, focus 465, IndexedDB 463, media-source 372, pointerevents 365,
compression 319 (stale baseline, really ~20).

Testharness by shared cause: display-p3 canvas ~940; processing-instruction attributes ~890 and
template-for ~420 (new specs no site uses yet); idlharness ~1700 (scattered missing members); one
native document per tab (createDocument) ~350; form submission files needing the Python server
~250; 915 files that do not finish.

## `:nth-child(of S)`, resolved insets, checkVisibility, webkit event handlers (2026-12-27, not committed)

css/ + html/ reftests 14531 -> 14596 by the baselines (+65, 63 of them css/selectors; the full run
measured 14593 of 18969 with shadow-dom, load flakes included). Testharness (html, dom, cssom,
cssom-view, custom-elements, shadow-dom, selection, uievents, pointerevents) +255 subtests.

- `:nth-child(An+B of S)` was off (stylo pref). blitz-dom `snapshot_node_impl` restyles the parent's
  descendants when an attribute or state changes under a parent with such a rule.
- Sticky percentage insets resolve against the scroll container's content box (+144).
- `Element.checkVisibility` returned true always.
- `onwebkitanimationstart/iteration/end`, `onwebkittransitionend`; input `indeterminate` is cloned
  (root of the clone only).

Lost: webkit-animation-end/start-event "listener should trigger for an animation" (2). The file now
gets far enough to start a second animation with the same keyframes on a new element, whose events
never arrive (pre-existing: the base build times out the same way later in the file), and the
harness timeout cuts off the rest. Next: that bug (src/anim).

`--selftest`, `--jstest` (137 PASS), `--forms`, `--interaction`, `--anim` pass. Not run:
`--jsrevive`, `--media`, `--process`, `sarko-host`, `bench`, `cargo test`.

Looked at and left: display-p3 canvas (~940 subtests) fails because the test PNGs are not imported;
form-submission enctype files need the Python server; idlharness misses are scattered missing APIs.
Candidates: constructable stylesheet gaps (~40, real sites), `::marker` styles (~30 reftests),
static position of inline-level absolute boxes in block context (~10).
## WebIDL layout: History, Location, offset*, WebGL, window attributes (2026-12-27, not committed)

History members on History.prototype; a Location interface with unforgeable own members (also
document.location); offset*, innerText, outerText on HTMLElement; WebGL members on both context
prototypes; innerWidth/Height, outerWidth/Height, scroll and page offsets [Replaceable] (boot
scripts read N(OP.viewport) or the getter kept at boot). `--jstest` 142, `--jsrevive` pass; WPT
+4 subtests (innerText, document.open), 0 lost that HEAD passes reliably. Not done: brand checks
on offset* and Window getters (idlharness), the other [Replaceable] attributes (screenX, screen).

## Vertical text, collapsed borders, tab stops, bidi, canvas images; DOM reflection (2026-12-27, not committed)

| | HEAD 9ef04d72 | now | gained | lost |
|---|---|---|---|---|
| css/ and html/ reftests (18965) | 14009 | **14531** (76.6%) | 561 | 39 |
| testharness subtests, 24 directories (194119; `css/` only cssom, cssom-view) | 168248 | **173510** (89.4%) | 5575 | 313 |

Full runs at 7 jobs, HEAD built and run the same day. After the full runs only the directories a
later fix touched ran again (transforms, zoom, backgrounds, tables, cssom-view), and their results
replace the older ones. Of the 313 subtests, 200 are only renamed (scrollWidthHeight-negative-margin-002, now
600/600) and 83 are request-bad-port, a timeout under load that passes alone.

Layout and paint:

- Vertical writing modes: blitz-dom's `writing-mode` feature is on. A document gets the vertical
  paths only once it has a vertical box (`sarko_vertical`, layout/writing_mode.rs), so horizontal
  pages lay out as before. Lines are laid out horizontally and turned a quarter when painted
  (`VerticalLines`). Not done: `text-orientation: upright`, `text-combine-upright`, orthogonal
  grid/subgrid items, vertical textareas.
- Collapsed borders follow CSS 2.2 section 17.6.2: per edge, widest wins, then style, then element
  (layout/table_borders.rs), half in each cell; painted in blitz-paint render/table_borders.rs.
  Before, every cell drew the border of the first cell.
- Automatic table columns: `minmax(min-content, width)` from any row, percentages against a
  definite table width, spanning first-row cells of a fixed table shared out, `rowspan=0`, row
  spans end with their row group. table.rs was split (table_collect.rs).
- Tab stops (css-text-3 section 4.2): tabs painted as a missing glyph. A preserved tab is an inline
  box of kind `Tab` whose width the line breaker sets. ponytail: not a bidi segment separator,
  justified lines stretch before the last tab, not in textareas (they use the parley editor).
- `unicode-bidi`: embeddings, isolates and overrides are control characters in the layout text,
  only in contexts that have right-to-left text or an override (built twice then).
- Decorations of a block reach the text of the in-flow blocks inside it (`<a><div>text</div></a>`
  had no underline), stopping at floats, absolute boxes and atomic inlines.
- The canvas background image covers the canvas, positioned in the root box, without the root's transform; a body's stopped at
  the body box. SVG backgrounds repeat (up to 500 tiles), a raster repeats under the border, and an
  SVG image paints the background colour of its root's `style`.
- Outlines: on inline boxes too, and one with a negative offset over the background.
  `overflow-clip-margin` works. An SVG with one dimension and no `viewBox` has no ratio.
- The CPU renderer blends a page over opaque white from the start: text rounds once, as in a box
  with a background.

DOM:

- bindings/reflect.js: the generated reflection table replaces hand-written accessors it is better
  than; `autocomplete`, `formAction`, `writingSuggestions`, document colours.
- `createElementNS`/`createDocument`/`createAttribute` validate names; XMLDocument; elements in
  other namespaces are `Element`. Event handler attributes: window handlers on body and frameset,
  null in template contents (not in `DOMParser` documents, whose nodes report the page as owner), the IDL getter compiles the attribute.
- Frames: `.xhtml`/`.xml` parse as XML, the frame's encoding is its `characterSet`.

Lost on purpose or accepted: tab tests that passed because both sides painted the same box
(bidi-tab, tab-bidi, text-align-justify-tabs, tab-stop-with-float rtl), hanging-punctuation (the
reference uses a negative margin, which works now), ruby-bidi, notch outlines, orthogonal
grid/subgrid and vertical multicol static positions (they passed while vertical text was ignored).

Next, by size: `::marker` styles and `content` (nothing of the pseudo-element is used; about 30
tests and Tailwind's `marker:`), row baselines of table cells (needs a second pass after the grid;
9 + inline-table), negative end margins of inline boxes (the breaker wraps before them), table text
at fractional positions (table-anonymous-objects, 55), borders of `visibility: collapse` rows,
row/column background images, grid-lanes subgrid, `word-space-transform`, canvas p3, processing
instruction attributes (about 1100 subtests, new spec).

Review fixes (same day): `<col span>` capped at 1000 and a table at 10000 columns, no collapsed
borders above a few million edges; a cell's `width` sizes its column only (`stylo_taffy`
wrapper: a cell is laid out at auto width), so narrow tables shrink; SVG tiles are cut to the
visible clip before the 500-tile limit; srcdoc frames of an XHTML page are HTML; an `on<type>`
attribute replaces the handler set from script and keeps its place (prelude.js `dropHandler`).
Rerun of the directories these touch (tables, borders, backgrounds, multicol, writing-modes, transforms;
3026 reftests): 2383 -> 2387 passes, none lost; scripting/events and cssom-view: +1 subtest, none lost.

Own checks: sarko-layout/tabs-decorations.html, svg-image-background.html, collapsed-table-scrolled.html.

Gates on the final build: `--selftest`, `--jstest` (134 PASS), `--forms` 53, `--anim` 37,
`--interaction` 46, own suite 10/10, `--jsrevive` 6 of 7 runs (one crash, HEAD 7 of
7: tasks/backlog.md); after the review fixes `--jstest` 137, `--faults` 6, `--media` 27, `--process` 29,
`--jsrevive` 10 of 10. On the build before the last two fixes (clientWidth of collapsed tables,
culling of their borders): `--pagestate`, `--media` 27, `--process` 29 (needs SARKO_PROCESS=1 and
sarko_content), `sarko-host --selftest`. Earlier in the day: `cargo test` of sarko 53 and
blitz-dom 146; blitz-paint 28 on the final code. Not run: parley and parley_web unit tests (not workspace members),
`bench` memory, idle CPU and network suites.

`bench --quick --no-net --only hib,load,js` against HEAD: snapshots +1 to 3%, JS +1%; arena +1 to 5%,
timers page +9%. The table page, which has collapsed borders, painted 73% slower at first, because every cell
and border was painted, in view or not. With culling, warm paint is 7.6 -> 9.0 and 7.9 -> 8.6 ms (+18%,
+10%): the budget is 15%. Then only the rows in view are looked at (`partition_point`): warm paint is
14% and 10% under HEAD (minimum of 8 runs, loaded machine).

## Ellipsis on shrink-to-fit labels, split-inline edges, atomic breaks, canvas background (2026-12-26, not committed)

css/ + html/ reftests: 13959 -> 14004 measured (css 13703/18478, html 301/487); 64 new passes.

- Instagram "Log in" showed as "Log ...": `text-overflow` compared the text against the
  pixel-snapped box width (blitz-paint render.rs now uses the unrounded one).
- A split inline with only block content lost its empty edge fragments, and an empty inline with
  only an end edge painted it as a start edge.
- An atomic inline always allowed a break, even next to WJ/ZWJ/NNBSP (parley builder.rs).
- No canvas background from a root without a box, a body without a box, or past containment.
  CSS2 root-box-003 now fails (it expects the older rule).
- Own checks: sarko-layout/ellipsis-subpixel.html, split-edges.html (7/7).

Not run (cut short for a crash report): `--selftest` and the other selftests, `bench`, `cargo test`.
The animation reftests and two corner-shape variants vary with load; kept as PASS.

Found: the `writing-mode` feature of blitz-dom was off in the browser (on since 2026-12-27).

## line-clamp over block children, empty list item markers (2026-12-26, not committed)

css/ + html/ reftests: 13821 -> 13959 of 18965, no real regressions (clip-path and
background-color animations and content-visibility-006 vary between runs; the last passes alone).

- `line-clamp` / `-webkit-line-clamp` now clamps at lines inside child blocks
  (vendor/blitz-dom/src/layout/clamp.rs): lay out, count the line boxes, cut the block with the
  last kept line, flag what follows out of layout and paint, lay out again. Flags live until the
  container's layout cache is invalidated or its width changes. The block ellipsis now rewraps
  the last kept line to make room (not beside floats).
- An outside marker of a list item without text sat a pixel high (CSS2/lists applies-to).
- Own check: sarko-layout/clamp.html (mutations equal fresh layout); 5/5.
- Not done: `line-clamp: auto` with the clamp point between boxes or in margins/padding (~30),
  floats beside the clamp point, `continue: discard` on multicol, a second layout pass is the
  cost on pages with a clamped block that has block children.

`--selftest`, `--jstest`, `--interaction`, `--forms`, `--anim`, `--jsrevive` pass. Not run:
`bench`, `--media`, `--process`, `sarko-host`, `cargo test`, testharness suites.

## Grid lanes direction, ready-made counter styles, directionality (2026-12-26, not committed)

css/ + html/ reftests: 13535 -> 13822 of 18965 (+289, -2; baselines updated).

- `grid-lanes-direction` and `grid-lanes-pack` were not parsed (stylo longhands, taffy
  `GridLanesFlow`, grid/lanes.rs: fill-reverse mirrors the areas, track-reverse mirrors auto
  placement). The last item of a column lane now reaches the end of a taller container.
  Not done: static position of absolute boxes under the reverse keywords, subgrid.
- The 134 styles of W3C "Predefined Counter Styles" are UA rules (assets/counter-styles.css).
  Root bug found on the way: a UA rule whose name is longer than 7 bytes was never found,
  because its atom is in the statics arena's table, not the tab's (LayerOrderedMap::get_by_text).
  Any other UA-sheet lookup by dynamic atom has the same hazard.
- `:dir()`, `dir=auto` and `<bdi>` (stylo/directionality.rs); html/ 227 -> 301. Not done:
  flat-tree cases of the dir-shadow tests (slots), `pre`/textarea per-paragraph direction.

Lost: grid-lanes subgrid column-item-percentage-width-001 and auto-track-sizing-001 (they passed
while the direction was ignored). The clip-path and background-color animation reftests time out
in varying numbers (also on the 12-24 preview exe for the one tried); kept as PASS.

Own check: sarko-layout/dir-lanes.html (mutations equal fresh layout), 4/4. `--selftest`,
`--jstest`, `--interaction`, `--forms`, `--anim`, `--jsrevive` pass. Not run: `bench`, `--media`,
`--process`, `sarko-host`, `cargo test`, testharness suites.

## Pass of 2026-12-26 (not committed)

Fixed, chosen for real-site impact:

| change | where | measured |
|---|---|---|
| `position: sticky` did nothing at all; sticky/relative table rows and row groups had no effect | vendor/blitz-dom/src/layout/sticky.rs, paint_tree.rs, blitz-paint background.rs | css-position sticky and table tests |
| CSS `image-set()` backgrounds and masks were not painted | blitz-dom `sarko_used_image`, blitz-paint background.rs | css-images/image-set |
| EXIF orientation ignored (phone photos sideways) | blitz-dom `sarko_decode_oriented`, imagecodec.rs | css-images/image-orientation |
| `backface-visibility: hidden` ignored (flip cards showed both faces) | stylo_to_kurbo.rs `backface_hidden` | css-transforms |
| `outerText` missing (failed all of the innerText getter test); innerText setter did not make `<br>` | src/prelude.js | html/dom innerText files |
| `dispatchEvent(new MouseEvent('click'))` did not toggle checkboxes and radios | forms.js | dom/events, html/semantics/forms |
| `Blob.slice` truncated halves instead of rounding to even | webstd/blob.js | FileAPI/blob |
| a `display:none` body still painted the canvas | blitz-paint render.rs | css-backgrounds |

Totals (full reftest run of css/ and html/; testharness run of dom/, html/, cssom, cssom-view,
FileAPI and the event and observer suites), updated baselines:

- CSS reftests 12844 -> 12937 of 18478 (69.5 -> 70.0%); html reftests 225 -> 240 of 487. The
  old baselines were partly stale, so not all of this is from the table above.
- Against a build without these changes: html/dom/elements 1155 -> 1456 subtests, FileAPI 581 ->
  587, dom 9071 -> 9081; css-images reftests +36 and -6, css-position +19, css-transforms +15.

Gates on the shared tree (which also held the chrome-thread work in progress): `cargo test -p
sarko` 40 passed; `--selftest` plain, `--jstest`, `--interaction`, `--forms`, `--jsrevive`,
`--anim` pass. Not run: `bench --quick`, `--media`, `--process`, `sarko-host --selftest`.

Known trade-off: `image-orientation: none` is not supported (stylo has the property for Gecko
only), so 6 tests that passed by ignoring EXIF now fail.

## Reproduce
`browser --selftest --wpt <dirs> [--wpt-reftest] --wpt-jobs 8` with SARKO_PORTABLE=1, a scratch
SARKO_DATA and SARKO_WPT_OUT; `scripts/wpt/report.py table|compare`. The exe needs its linker map
(`deps/browser.map`) beside it when copied. `SARKO_WPT_PNG=<existing dir>` dumps failures.

Some baselines in tests/wpt/expect are stale (compression is 299/319, not 0; several table and
transform reftests fail on the unchanged build too): judge regressions against a base exe.

## CSS multi-column (2026-12-26, not committed)

`vendor/blitz-dom/src/layout/multicol.rs`: the box lays its content out once as a column-wide
flow (ordinary block/inline layout) and cuts it into slices; `blitz-paint/src/render/columns.rs`
paints the flow once per slice, clipped and translated. Child layouts stay in flow coordinates,
so incremental relayout is the ordinary cached one. Hit testing, getBoundingClientRect,
offsetTop and hoisted boxes map through `Node::column_shifted` / `Multicol::to_flow`.

Done: column-count/width/columns/gap/rule, column-fill, column-span: all (also nested in plain
blocks), balancing, orphans/widows, break-inside avoid, break-before/after column and avoid,
page-break-*, lines splitting across columns, size containment. Stylo: servo prefs for the
Gecko-only break/rule/fill properties, new `orphans`/`widows`, `column`/`avoid-column` breaks.

Numbers (base = exe before the change): css-multicol reftests 113 -> 288 of 469; all css/
12915 -> 13097 of 18478; html/ 227 -> 227; CSS2 5409 -> 5409; css-flexbox 881 -> 881;
cssom testharness 3684 -> 3703 subtests, none lost. (css/css-break is not imported.) Of 17
reftests that stopped passing: 8 in css-multicol (nested-fragmentation rules 2, fieldset 3,
orthogonal flow, ruby, column-height: they passed by rendering no columns),
contain-size-multicol-004, margin-trim multicol-spanner-003, and 7 animation / load-dependent
tests (content-visibility-010/013 and text-overflow-string-013 pass alone).

Own check: `SARKO_WPT_MANIFEST=sarko-multicol.txt browser --selftest --wpt --wpt-reftest`
(mutation equals fresh layout; rect and elementFromPoint follow the columns). `--selftest`,
`--jstest`, `--interaction`, `--forms`, `--anim`, `--jsrevive` pass (the last four before the
final float/containment edits). Not run: `bench`, `cargo test -p sarko` (root crate untouched).

Not done: fragmentation of nested multicol boxes (inner one stays whole), flex/grid/table items
are not cut into, column-height/column-wrap, box-decoration-break: clone, fieldset legend
outside the columns, static position of absolute boxes, percentage heights with spanners,
vertical writing modes, text-drag selection offsets in a paragraph split across columns, dash
pattern of dashed/dotted rules differs from Chrome's.

## Block in inline and SVG transforms (2026-12-26, not committed)

Full css/ + html/ reftests: 13330 -> 13523 of 18965 (+199, -6). css/ 13103 -> 13296, CSS2 5409 ->
5468, css-transforms 487 -> 616, html/ 227 -> 227. Of the 6: 4 clip-path animation timeouts and one
corner-shape variant are load-dependent (kept as PASS in the baseline); block-in-inline-001 shows a
1px gap under an inline background (it only passed because the background filled the whole box).

Block in inline (`NodeFlags::IS_SPLIT_INLINE`): the inline is still one block box (geometry, hit
testing and events unchanged), but its margin/border/padding/size no longer apply to that box; the
lines of its anonymous blocks are wrapped in the inline's span with start/end edges, so fragments
paint like browsers'. Text decorations now reach anonymous blocks from their block container.
Not done: line fragments of nested split inlines do not merge with the outer inline's text
(nested-001/002), percentage heights resolve against the inline's auto box, empty fragments for
::before/::after content, relative position of an inline is not split further.

SVG (node/serialize.rs): elements inside `<svg>` get their computed transform (CSS `transform`,
`translate`, `rotate`, `scale`, `transform-origin`, `transform-box`), which usvg never saw, and
an `<svg>` with a CSS px size and no `viewBox` is no longer stretched to its content's bounds.
Not done: `fill-box` of paths and groups, percent-sized `<svg>` without `viewBox` (still
stretched), the same under CSS `zoom`.

Own checks: `SARKO_WPT_MANIFEST=sarko-layout.txt browser --selftest --wpt --wpt-reftest` (2/2).
`--selftest`, `--jstest`, `--interaction`, `--forms`, `--anim`, `--jsrevive` pass (shared tree
with other work in progress). Not run: `bench --quick`, `--media`, `--process`, `sarko-host`,
`cargo test` (root crate and vendor unit tests), testharness suites.

## Next, by real-site impact
3. Absolutely positioned boxes whose containing block is an inline (about 12).
5. Paint order of an earlier absolute box against a later positioned one when the former is
   hoisted past a static parent (blocks the position-relative-table reftests).
6. line-clamp across nested blocks (244 failing reftests with "line-clamp" in them, many of the
   new `line-clamp: auto`, abspos and float cases). `line_clamp` only clamps a box's own inline
   content (layout/inline/layout.rs); it needs a line count carried through block layout of the
   descendants, hiding what follows, without breaking layout caching.
7. One native document per tab (createDocument, XML documents): most of dom/nodes failures,
   little real-site effect.
