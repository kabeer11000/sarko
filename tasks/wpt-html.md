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
- The HTML value model natively: value modes (value / default / default-on / filename), the
  dirty value flag, value sanitization for every input type (date/month/week/time/
  datetime-local/number/range/color/email/url microsyntaxes in dates.rs, unit test
  `html::dates::tests`), "update an input element's type" (from the `type` attribute hook),
  checkedness with the dirty checkedness flag (IDL setter, radio groups, user toggles,
  reset), the textarea API value, form reset per control, valueAsNumber / valueAsDate,
  stepUp / stepDown, and the text control selection APIs (selectionStart/End/Direction,
  setSelectionRange, select(), setRangeText, coalesced `select` events).
- State: blitz-dom `ElementData::sarko_control` (SarkoControl: value once not default,
  dirty, user_edit, checked, dirty_checked, selection), so it lives in the tab arena and the
  cloning steps copy it (selection reset). Blitz patches: the `value` / `checked` attributes
  only drive a non-dirty control; a user edit (keyboard Input event) sets dirty + user_edit;
  an editor created later starts from the explicit value; checkbox/radio toggles keep the
  HTML checkedness. Blitz's editor only displays the value: values set through the DOM are
  pushed into it, and editor text that differs from what was pushed (typing, paste, drop)
  becomes the value.
- forms.js keeps the IDL glue: value/checked/selection/valueAs*/stepUp/showPicker; validity
  tooLong/tooShort only for user-edited values; form submission reads the native value
  (forms/submit.rs `text_value`, `checked`).
- `<meter>` IDL (boundaries and actual value), showPicker() (mutability, transient user
  activation; no picker UI), navigator.userActivation (sticky/transient activation from
  trusted input events, popover.js).
- Scripts: the script block's type from `type`/`language` per "prepare the script element"
  (JavaScript MIME type essence match), and scripts inserted through the DOM while a parser
  script runs now run at once; only document.write'n scripts wait (op 1195 flags the write).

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
python C:/sarko-build/wpt-html-rank.py out.json /html/semantics/ 2     # MSYS_NO_PATHCONV=1
```
JS-only changes: `SARKO_BOOT_JS_DIR=<worktree>/spikes/blitz-arena/src` with a built exe.
