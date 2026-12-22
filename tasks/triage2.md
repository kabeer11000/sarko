# triage2: WPT web-animations, input-events, uievents (2026-12-15)

Branch `triage2`. Goal: raise WPT pass counts with root-cause fixes, no regressions.

## Resume here (merged and gated 2026-12-22)
- State: master 60ab984e merged (50c2f390: Compression Streams owns 1150-1159, so input
  focus()/blur() moved to ops 1170/1171; run_frame clears want_frame before
  __sarko_wa_update), then quality-gates (which contains compat) merged (92397f77) so master
  can fast-forward compat -> quality-gates -> triage2; triage2's new node id reads use
  compat's `__sarko_id` (waapi.js op 1161, prelude focus/blur).
- Gates on the release build: --selftest 4/4 pixels identical, --jstest 48/0,
  --interaction 0 failed, --forms 43/0, --jsrevive PASS, --anim 29/0, --cdp 47/0.
- WPT (expanded tree) vs tests/wpt/expect: web-animations 3225/3617 (4 regressions, the
  documented ones below, +1238), input-events 2438/3366 (4 regressions, the documented
  get-target-ranges ones, +1012; cut-paste textarea passes), uievents 304/681 (0, +133),
  compression 298/319 (0; op renumber did not break it). base-master 55807c81 for reference:
  2195, 1430, 185.
- NEW regression, not yet fixed: html/interaction/focus 347/824 (base-master 263) but
  tabindex-focus-flag.html loses 9 subtests ("should not be focusable": input type=hidden,
  #summary-out, #summary-second, tabindex=invalid on a/A/text/DIV/SUMMARY/IMG). They passed
  before only because focus() was asynchronous. Cause: input/focus.rs focusable check
  `e.is_focussable || e.attr(tabindex).is_some()`. Fix: tabindex counts only when it parses as
  an HTML integer; input type=hidden is not focusable; a summary only when it is the first
  summary child of a details. (preventScroll.html and
  sequential-focus-navigation-starting-point also show in `report.py compare` but fail the
  same on base-master.)
- Then: update the baselines (`report.py update` for the four dirs) and conformance.md
  numbers, and report to the lead for merge.

Numbers: tasks/conformance.md (baselines) and the table at the end of this file.

## Web Animations on Stylo (anim/effect.js, anim/waapi.js, anim/mod.rs)
Before: element.animate() compiled to an inline `animation` entry re-issued under a fresh
name on every play/pause/seek; no AnimationEffect/KeyframeEffect timing model, no pending
tasks, no playbackRate, the timeline only moved when Rust painted a frame (never in the WPT
worker), so finished/ready promises and events timed out.

Now:
- **Timing model in JS, spec step by step** (Web Animations 1): effect timing validation and
  computed timing (phases, active time, overall/simple progress, current iteration,
  directed and transformed progress with the before flag), easing functions (cubic-bezier
  with linear extrapolation, steps with jump positions, linear()), keyframe processing
  (sequence and property-indexed forms, offsets/easing/composite lists, validation,
  computed offsets, values serialized by Stylo), Animation (current/start time, hold time,
  pending play/pause tasks, pending playback rate, play/pause/finish/cancel/reverse/
  updatePlaybackRate, updating the finished state, finish notification, ready/finished
  promises), AnimationPlaybackEvent with the pending animation event queue, replaced
  animation removal, persist, commitStyles, getAnimations (Element, Document, ShadowRoot),
  DocumentTimeline(originTime).
- **Effect values from Stylo, invisible to the page.** Each effect's keyframes are an
  @keyframes rule in an author sheet that no DOM node owns (op 1160,
  `BaseDocument::sarko_set_anim_sheet`). Each target element carries sampler declarations
  (`animation-*` longhands: a paused 1000 s animation per effect (long: Stylo solves keyframe
  easing curves to a precision relative to the interval) whose negative delay encodes the
  transformed progress, fill forwards, so "not in effect" is a positive delay) in a new
  `ElementData::sarko_anim` block that Blitz returns as Stylo's SMIL override (op 1161).
  Stylo interpolates (per-keyframe easing included) and composites (`animation-composition`
  per keyframe for composite add/accumulate). No style attribute or <style> mutation, so no
  MutationObserver records and nothing in document.styleSheets.
- **Clock**: the document timeline is the requestAnimationFrame clock (frame timestamp on the
  performance timeline). jsdom.rs `run_frame` calls `__sarko_wa_update` (update animations:
  pending tasks, finished state, replaced animations) before `__sarko_raf`; promise jobs run
  between the two calls (the spec's microtask checkpoint), then the queued animation events
  are dispatched, then rAF callbacks. Frames are requested (op 60) only while an animation
  runs or is pending, so idle pages cost nothing. Hibernation: time spent frozen is taken
  out of the timeline (freeze/resume), so a revived tab continues where it was.
- CSS animations/transitions are unchanged (anim.js events + CSSAnimation objects, listed
  first by getAnimations()).
- ponytail limits (in waapi.js): transformed progress outside [0, 1] is clamped (Stylo
  samples within an iteration), no iterationComposite, no pseudo-element targets, effect
  composite add/accumulate combine with the base value rather than the lower effects, replaced
  animation detection compares CSS names (shorthands do not replace longhands), a
  CSS-stylesheet `animation` on an element that also has Web Animations is overridden (the
  sampler is a SMIL-level `animation` list).
- anim selftest: the WAAPI part seeks with currentTime / finish() (the timeline is no
  longer the manual clock).

## Input (input/focus.rs, input/bridge.rs, vendor/blitz-dom)
- **focus()/blur() are synchronous** (ops 1170/1171): the focusing steps run inside the call
  (Blitz `set_focus_to` + flushing its queued blur/focusout/focus/focusin through the
  Bridge), so activeElement and focus events are current when focus() returns. Before, a
  request was queued until the next `tick_input` and lost entirely when made during initial
  script execution (most input-events and uievents/keyboard tests focus their target there).
  focus() on a non-focusable element (no tabindex, not focusable by default, disabled,
  disconnected) does nothing.
- **Boundary events under a still pointer**: Blitz re-resolves hover after each layout
  (`refresh_hover`); it now remembers the previous hover node (`sarko_hover_from`) and
  `EventDriver::sarko_flush_hover_change` dispatches pointerout/mouseout/leave and
  pointerover/mouseover/enter. When the hovered element is removed, its surviving ancestor
  gets over events (`sarko_hover_removed`). sarko flushes before every input event and once a
  frame from `tick_input` when the document changed.
- beforeinput (cancelable) for text controls before Blitz's edit; the input event carries the
  announced inputType/data (insertLineBreak in textarea, deleteContentBackward/Forward).
- window.event (prelude invoke).
- KeyboardEvent.location from the code (Left/Right/Numpad); testdriver keys carry their
  WebDriver `code` (ShiftLeft, KeyA, Digit1, ...).

## Op numbers
animations 1160-1169 (1160 keyframes sheet, 1161 sampler declarations; 1140-1149 is sitefix's fonts), input 1170-1179
(1170 focus, 1171 blur; renumbered from 1150 at the master merge: compression owns 1150-1159). Registration in CLAUDE.md is for the lead (see report).

- window.event; EventModifierInit modifier* flags in getModifierState(); DOM_KEY_LOCATION_*
  on KeyboardEvent and its prototype; UA UI events are composed (not enter/leave/capture);
  auxclick for non-primary buttons (shim: Blitz synthesizes click for the main button only);
  InputEvent.getTargetRanges() (init targetRanges; user edits in editing hosts pass the
  selection, or for a deletion at a caret the range Selection.modify extends over).
- jsdom.rs run_frame: `want_frame` is cleared before the rAF call and OR-ed with its result,
  so a frame requested by promise jobs that run inside the call is not lost (it stopped
  Web Animations whose play() came from a `ready.then`).

## Results (2026-12-15, release build, 8 jobs, subtests pass/total)
| dir | before | after |
|---|---|---|
| web-animations | 2190/4393 | 3225/3617 |
| input-events | 1430/3366 | 2435/3366 |
| uievents | 175/632 | 302/670 |

web-animations' total dropped: the animation-types tests create subtests only for
properties KeyframeEffect accepts (the old shim read every property, so Stylo-unsupported
ones counted as failures); the drop is ~780 subtests of unsupported properties.
Compare vs the old baselines: web-animations +1238 new passes, 4 regressions; input-events
+ uievents +1140, 5 regressions. The regressions:
- effect-value-step-easing-reversed-direction "left limit in the after phase": keyframe
  step easing needs the before flag, which Stylo's sampler cannot get.
  Fix: sample step easings in JS (pass the eased progress, keyframe easing linear) when the
  before flag matters; animations stream.
- commitStyles "relative line-height" / "transforms as a transform list": the committed
  value is the computed value (15px, matrix()); the old shim copied the last keyframe text.
- style-change-events "commitStyles produces expected style change events": commitStyles
  flushes style (the transition to the inline opacity starts), then writes the committed
  value, which cancels that transition before the next frame. sarko derives transition
  events by diffing Stylo's animation sets once per frame (anim/mod.rs `after_frame`), so a
  transition created and cancelled between two frames never reports transitionrun. Fix:
  diff (and queue, not dispatch) after every style flush, not only after the frame's
  resolve. Not small; left for the animations stream. A headless frame loop in the WPT
  worker was tried and dropped: it made 26 "does NOT trigger" subtests see transitions and
  broke uievents layout_change mouseover.
- input-events-cut-paste: fixed. Text controls now fire cut + beforeinput deleteByCut
  (input/bridge.rs shim; the keydown JSON carries `textSel`, the editor's selection, because
  selectionStart/End are still stubs in forms.js) and paste + beforeinput insertFromPaste
  (`__sarko_text_paste`, called by input/keyboard.rs before Blitz's paste); the input events
  carry the inputType. In editing hosts beforeinput/input insertFromPaste have data null and
  the content in dataTransfer (selection.js userEdit). Still open: dataTransfer text/html for
  rich paste.
- get-target-ranges-backspace Shift/Alt/Meta + Backspace at `   abc[] def`, and
  deleting-range-across-editing-host-boundaries: passed only because no beforeinput fired
  at all; now beforeinput fires, then Selection.modify / delete (editing stream) do nothing.
  Left for the editing stream (Selection.modify by word/line, whitespace collapsing).

## Next
- Range shapes for deletions (478 failing getTargetRanges subtests): Selection.modify across
  block boundaries and whitespace (editing stream).
- input only when the command acted (needs execCommand to report it).
- iterationComposite, overshooting easings, pseudo-element targets, CSS animations as
  Animation subclasses, effect values responding to base-style changes (responsive/).
- textInput / TextEvent, layerX, selectionStart/End wired to Blitz's editor.
