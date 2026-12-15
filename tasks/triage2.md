# triage2: WPT web-animations, input-events, uievents (2026-12-15)

Branch `triage2`. Goal: raise WPT pass counts with root-cause fixes, no regressions.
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
  @keyframes rule in an author sheet that no DOM node owns (op 1140,
  `BaseDocument::sarko_set_anim_sheet`). Each target element carries sampler declarations
  (`animation-*` longhands: a paused 1 s animation per effect whose negative delay is the
  transformed progress, fill forwards, so "not in effect" is a positive delay) in a new
  `ElementData::sarko_anim` block that Blitz returns as Stylo's SMIL override (op 1141).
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
- **focus()/blur() are synchronous** (ops 1150/1151): the focusing steps run inside the call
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
animations 1140-1149 (1140 keyframes sheet, 1141 sampler declarations), input 1150-1159
(1150 focus, 1151 blur). Registered in CLAUDE.md.

## Results
(see the end of this file)
