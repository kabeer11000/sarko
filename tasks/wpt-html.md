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
  order), modal inertness ("blocked by a modal dialog"), dialog insertion steps (a parsed
  `<dialog open>` gets its close watcher on first requestClose), history-action user
  activation (approximated), anchor positioning.

### Numbers (popover/dialog/commandfor/details step)
Base = lead's master build (db07e52c era), same machine, `--wpt html/semantics/`:
- base 4956/18743, after 9072/18667 (+4170 subtests): popovers +3616 (4 -> 3627/3866),
  interactive-elements +265 (dialog 86 -> 278/444, details 31/47), the-button-element +225
  (commandfor 503 -> 728/812), embedded-content +41, forms +20, interestfor +3.
- Regression check (each regressed file rerun alone on both exes): lazy-loading-in-scroller
  tests flip on both exes (flaky); interestfor-iframe-popover.tentative.html is 0/6 on both
  but OK -> TIMEOUT (hidePopover used to throw at once; interestfor itself is missing).
  No subtest regressions.

## How to reproduce
```
SARKO_DATA=<scratch> SARKO_NO_DISK_CACHE=1 SARKO_WPT_OUT=out.json browser.exe --selftest --wpt html/semantics/ --wpt-jobs 4
python C:/sarko-build/wpt-html-rank.py out.json /html/semantics/ 2     # MSYS_NO_PATHCONV=1
```
JS-only changes: `SARKO_BOOT_JS_DIR=<worktree>/spikes/blitz-arena/src` with a built exe.
