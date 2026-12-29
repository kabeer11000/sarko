# WPT html/semantics (stream: wpt-html)

Goal: raise WPT `html/semantics` (13,422 of 18,374 subtests failing on master 8cb15b3e-era,
C:/sarko-build/wpt-master/th.json), root causes first, natively where the engine owns state.

## Ranking (master, failing subtests per directory)
| failing / total | directory |
|---|---|
| 3452 / 3452 | popovers (3 files: invoking-attribute 1402, attribute-all-elements 1101, invoking-attribute-hint 700) |
| 1526 / 2057 | forms/the-input-element |
| 1279 / 1459 | embedded-content/the-img-element (srcset/sizes parsing 600+) |
| 795 / 1263 | scripting-1/the-script-element |
| 707 / 1347 | scripting-1/the-template-element |
| 616 / 731 | forms/textfieldselection |
| 453 / 571 | forms/the-select-element |
| 392 / 449 | interactive-elements/the-dialog-element |
| 310 / 812 | the-button-element/command-and-commandfor |
| 296 / 923 | forms/constraints |

Root causes found: the Popover API did not exist (no showPopover, no :popover-open, no
ToggleEvent), <dialog> was a stub (show/showModal set the attribute), no commandfor, and the
form controls write the value attribute (no dirty value flag, no sanitization, no selection).

## Done
### Popover, dialog, commandfor (html/popover.js + src/html/mod.rs)
- Spec-step JS (events are built in page JS; the algorithms fire synchronous cancelable
  events between steps, so they live next to the event code, like forms.js):
  popover attribute + IDL, showPopover/hidePopover/togglePopover, popover stacks (auto, hint,
  hint stack parent), topmost popover ancestor, hide popover stack until, toggle task trackers
  (coalesced toggle events), ToggleEvent, CommandEvent, popoverTargetElement /
  popoverTargetAction / commandForElement / command (element reflection with explicitly set
  elements), button/input activation (popover target attribute activation behavior, command
  steps; forms.js calls it after its form owner steps), dialog show/showModal/close/
  requestClose/returnValue/closedBy, dialog setup/cleanup steps, close watchers (Escape after
  the page's keydown), popover and dialog light dismiss (trusted pointerdown/pointerup).
- Engine (ops 1180-1181, proposed range 1180-1199 "html semantics"): op 1180 sets the
  :popover-open / :modal ElementState bits (vendor/blitz-dom `sarko_set_state`, selector
  matching patched in stylo/dom.rs; clones drop the bits), op 1181 the number of watched
  elements. Hooks: `jsdom::remove_child` / `insert_children` (removing steps, dialog
  insertion steps) and set/remove attribute (`html::before_attr` + `attr_changed`: `popover`
  of a watched element, `open` of a dialog or details, `name` of a details, with whether the
  attribute existed before) call `__sarko_html_hook`; any other attribute costs one length
  comparison.
- details: coalesced `toggle` events and name groups (exclusive accordions) from the same
  attribute hook.
- focus(): inert elements (the `inert` attribute on them or an ancestor) are not focusable
  (input/focus.rs).
- blitz-dom crash fixed on the way (commit 03cce0da): a display:none block child of a box
  with anonymous blocks stayed a layout child with stale inline layout data; laying it out
  panicked in layout_style(). Repro: hover a button in body, then hide a block sibling.
- UA CSS: the popover rules outside Gecko's pref media query (default.css, sarko patch).
- Hibernation: all state is in the JS heap / JsState (tab arena); no globals.
- Not done (ponytail): top layer paint order (popovers render with position:fixed in tree
  order), modal inertness ("blocked by a modal dialog"), insertion steps of a parsed
  `<dialog open>` (it gets its close watcher on first requestClose; removed and reinserted
  open dialogs are handled), history-action user activation (approximated), anchor
  positioning, interestfor.

### Numbers (popover/dialog/commandfor/details step)
Base = lead's master build (db07e52c era), same machine, `--wpt html/semantics/`:
- base 4956/18743, after 9072/18667 (+4170 subtests): popovers +3616 (4 -> 3627/3866),
  interactive-elements +265 (dialog 86 -> 278/444, details 31/47), the-button-element +225
  (commandfor 503 -> 728/812), embedded-content +41, forms +20, interestfor +3.
- Regression check (each regressed file rerun alone on both exes): lazy-loading-in-scroller
  tests flip on both exes (flaky); interestfor-iframe-popover.tentative.html is 0/6 on both
  but OK -> TIMEOUT (hidePopover used to throw at once; interestfor itself is missing).
  No subtest regressions.

### Form controls (src/html/forms.rs + dates.rs, ops 1182-1194)
- The HTML value model natively: value modes (value / default / default-on / filename), value
  sanitization for every input type (date/month/week/time/datetime-local/number/range/color/
  email/url microsyntaxes in dates.rs, unit test `html::dates::tests`), "update an input
  element's type" (from the `type` attribute hook), checkedness with the dirty checkedness
  flag (IDL setter, radio groups, user toggles, reset), form reset per control,
  valueAsNumber / valueAsDate, stepUp / stepDown, badInput for typed numbers.
- One store per control (reconciled with sp-react and forms-sel on master, 2026-12-23):
  text controls (textarea; text/search/url/tel/email/password/number inputs) keep value,
  dirty value flag, "user edited" and selection in their Blitz editor (`TextInputData`;
  forms/textsel.rs owns the selection APIs, forms ops 418/420-425). The other value-mode
  inputs (date, range, color, ...) keep value + dirty flag, and every input its checkedness +
  dirty checkedness flag, in blitz-dom `ElementData::sarko_control` (SarkoControl). The type
  change steps move the value between the two stores. sp-react's `dirty_checkedness` and
  its setChecked op (419) are gone; its click() legacy-pre-activation is kept on op 1189.
  Free in my range: 1185-1187, 1193, 1198-1199 (1184 is badInput now).
- forms.js keeps the IDL glue: value/checked/valueAs*/stepUp/showPicker; validity
  tooLong/tooShort only for user-edited values; form submission reads the native value
  (forms/submit.rs `text_value`, `checked`).
- `<meter>` IDL (boundaries and actual value), showPicker() (mutability, transient user
  activation; no picker UI), navigator.userActivation (sticky/transient activation from
  trusted input events, popover.js).
- Scripts: the script block's type from `type`/`language` per "prepare the script element"
  (JavaScript MIME type essence match), and scripts inserted through the DOM while a parser
  script runs now run at once; only document.write'n scripts wait (op 1195 flags the write).

- Fragment-parsed scripts (innerHTML, insertAdjacentHTML, setHTMLUnsafe) are "already
  started" and never run; clones copy the flag. setHTMLUnsafe(html, {runScripts: true})
  (whatwg/html#12495) leaves them runnable (op 1196); Document.parseHTMLUnsafe marks its
  scripts started (scripting disabled, op 1197). currentScript is null for shadow-tree
  scripts and nested executions restore the previous value (prelude.js stack).

### Final numbers (base = lead build 2026-12-22, same machine, 6 jobs)
- html/semantics: base 4956/18743 -> 11064/18810 (+6108 passes; +6155 subtests gained,
  every remaining "regression" below). Per directory: popovers +3677, forms +1674,
  interactive-elements +270, scripting-1 +260, the-button-element +226, embedded-content +44,
  interestfor +3, selectors +1.
- dom/, shadow-dom/, custom-elements/, html/interaction/, html/editing/, html/webappapis/:
  base 22684 -> 22840 passes (+156; setHTMLUnsafe runScripts +4, Document-prototype-currentScript
  +2, dom/nodes insertion-removing-steps +12, reference-target +137, ...).
- Remaining subtest "regressions", each rerun alone on both exes:
  - setHTMLUnsafe-runScripts "sanitizer can remove scripts" (x2): passed on base only because
    DOM-inserted scripts were deferred; needs the Sanitizer API (removeElements).
  - Document.currentScript.html: depends on how fast `some.nonexistant.test` fails DNS
    (~11 s on this machine); whichever exe runs second gets the cached failure. Base run
    first: base 3, new 4.
  - opening-the-input-stream/013, 016, spurious-frame-callbacks-optimization,
    sequential-focus-navigation-starting-point, img relevant-mutations, form-submission-0/
    url-encoded, string-compilation-other-document, pseudo-classes/focus, span-limits,
    video-loading-load-deferred, lazy-load iframe/img tests: same results or flaky on both.
  - form-target-blank-useractivation.html: 0/3 on both, OK -> TIMEOUT: transient activation
    now works, so the test waits for a target=_blank window sarko does not open.
  - interestfor-iframe-popover.tentative.html: 0/6 on both, OK -> TIMEOUT (see above).

## Next (not started)
- img: srcset/sizes parsing and source selection, currentSrc, naturalWidth/Height, decode()
  (~1500 subtests in embedded-content/the-img-element). Stylo already has
  `SourceSizeList::parse/evaluate`; Blitz loads `src` only (layout/load_image), so the
  selected URL has to drive the request.
- :valid/:invalid/:user-valid state bits from native validity (selectors/pseudo-classes).
- select element (453): HTMLOptionsCollection, selectedness algorithm, appearance:base-select.
- template-for / streamAppendHTMLUnsafe (tentative, ~550), JSON/text modules (import
  attributes in the SpiderMonkey options, ~210).

## How to reproduce
```
SARKO_DATA=<scratch> SARKO_NO_DISK_CACHE=1 SARKO_WPT_OUT=out.json browser.exe --selftest --wpt html/semantics/ --wpt-jobs 4
# compare two reports per subtest: scripts/wpt/report.py, or load both JSONs and diff
# (test, subtest) -> status.
```
JS-only changes: `SARKO_BOOT_JS_DIR=<worktree>/spikes/blitz-arena/src` with a built exe.

## Form submission, forms in frames (2026-12-29, not committed)
html/semantics/forms/form-submission-0: 130 -> 337 of 363 subtests (Windows, 4 jobs).
- A form POSTed into a frame did nothing (target="name" opened a new tab, a form inside a frame
  was dropped). Now the frame loads the POST (`sarko_post_iframe`, PendingFetch.post); _top and
  _parent from a child of the top document navigate the tab.
- The `formdata` event fires (FormData(form) and submission); a changed list is what is sent.
- `input.files = fileList` reaches the engine (op 426), so those files are submitted.
- multipart file names are escaped without newline normalization; urlencoded and text/plain
  normalize them.
- A text/plain or JSON document in a frame was parsed as HTML (scripts ran); it is shown as text,
  as in a tab (`engine::shown_html`).
- A disconnected form does not submit.
- Runner: the server answers FileAPI/file/resources/echo-content-escaped.py.
Left: planned-navigation replacement (double-submit tests), lone surrogates through the
formdata event, SubmitEvent/FormDataEvent constructor checks, form.submit shadowed by a control
named "submit", a POST whose target names no frame from inside a frame stays in that frame,
the-label-element (clicks and `labels`), form owner (form-control-infrastructure).
