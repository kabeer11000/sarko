# Animations: CSS transitions, CSS animations, Web Animations

Stream: animations. Branch `agent/animations`. Trigger: panes.kabeers.network, whose page body
stays invisible because its `.rise` entrance animations (opacity 0, `backwards` fill) never
advanced.

## What was wrong
Blitz (via Stylo's servo animation module) already implements CSS animations and transitions:
`resolve_stylist` ticks every element's animation set at the document's frame time, restyles
only animated nodes (`RESTYLE_SELF` on nodes whose set needs ticks), and restyle damage keeps
transform/opacity changes paint-only (servo damage: `REPAINT` / `REBUILD_STACKING_CONTEXT` /
`RECALCULATE_OVERFLOW`, never `RELAYOUT`). But sarko resolved every document with
`resolve_at_time_origin()`: the document clock never moved, so every animation stayed at
t = 0 forever, and nothing asked for another frame.

## Design
Code: `spikes/blitz-arena/src/anim/mod.rs` (clock, events, setting), `anim/anim.js` (page
side), `anim/selftest.rs` (test + bench). Hooks: `engine.rs` (Root field, resolve call,
frame request, pause on sleep/wake), `input.rs` (one line: event-time resolves advance the
clock too), `jsdom.rs` (one line: evaluate anim.js), `bin/browser.rs` (`--anim`, reduced
motion init, probe paints per frame). Vendor: `vendor/blitz-dom` (marked `sarko patch:`):
`sarko_animations()`, `sarko_needs_frames()`, `sarko_refresh_media()`,
`SARKO_REDUCED_MOTION`.

### Clock and hibernation semantics
- The timeline is the document's own `frame_time - time_origin` (inside `BaseDocument`, so
  inside the tab arena). No process clock is stored in the arena.
- `anim::resolve(tab, doc)` advances the frame time by the wall time since that tab's
  previous resolve, then `resolve_at_frame_time()`. A process-global (system heap) records
  only "which tab resolved last, and when"; any other tab starts with dt = 0.
- Hence: background tabs are paused (they are not resolved), and **a hibernated tab is paused**:
  `sleep` and `wake` call `anim::pause(tab)`, so the first frame after revive (same or other
  process) resolves at exactly the hibernated frame time and the animation continues from
  there. Animation events are diffed against state kept in the arena (`Root::anim`), so revive
  does not re-fire `animationstart`.
- Idle pages: the clock keeps advancing by wall time while the tab is active, so a transition
  triggered after 10 s of idle starts at the frame where its style change is seen (not 10 s in
  the past).

### Frames on demand
`render_content` sets `content_dirty` again only if `doc.sarko_needs_frames()` (a running or
delayed CSS animation/transition). Paused, finished (incl. `fill: forwards`) and absent
animations request nothing: no idle CPU. Unlike Blitz's `is_animating`, a canvas alone does not
count. The browser loop paces frames (60 fps target / vsync present).

### Events, getAnimations, element.animate (anim.js)
- After each painted frame `anim::after_frame` snapshots the document's animation sets and
  diffs them with the previous frame: `animationstart/iteration/end/cancel`,
  `transitionrun/start/end/cancel` with `elapsedTime` and `pseudoElement`. Page JS gets them via
  `__sarko_anim(timeline ms, json)`; called only on frames where the document has animations.
  JS runs after the paint, so it never sees a half-resolved tree.
- `document.timeline.currentTime` = the document time of the last frame.
- `getAnimations()` (element and document): CSSAnimation/CSSTransition objects tracked from the
  events, plus Web Animations.
- `element.animate(keyframes, options)`: keyframes (array or property-indexed, offsets,
  per-keyframe easing) compile to an `@keyframes __sarko_waN` rule in one sarko `<style>` and
  an entry in the element's inline `animation` list, so Stylo interpolates, ticks and
  hibernates it like a CSS animation. Every play/pause/seek/reverse re-issues the entry under a
  fresh name with a delay that encodes the current position (Stylo starts a paused animation
  with a negative delay at the right progress). `finished` resolves on the Rust
  `animationend` for its name; `cancel()` rejects it with AbortError and fires `cancel`.
  Supported: duration, delay, endDelay, iterations (incl. Infinity), direction, fill, easing,
  id, play/pause/cancel/finish/reverse, currentTime get/set, startTime, playState, pending,
  onfinish/oncancel + listeners, ready, effect.getKeyframes/getTiming/getComputedTiming/
  updateTiming, commitStyles (last keyframe), persist.
  `// ponytail:` limits: playbackRate other than +-1; composite modes; effect-level easing on
  3+ keyframes is applied per segment (CSS semantics), not over the whole iteration; page code
  that also sets the element's inline `animation` is overwritten; pseudoElement targets.

### prefers-reduced-motion
Process setting `anim::set_reduced_motion(app, on)` (re-evaluates media queries in every live
tab). Default like Chromium on Windows: reduce when "Show animations in Windows" is off
(`SPI_GETCLIENTAREAANIMATION`); `SARKO_REDUCED_MOTION=0|1` overrides. Pages decide what to do
with it (panes.kabeers.network shortens all animations to 0.01 ms); sarko still runs
animations, as browsers do.

### Hibernation invariants checked
- Nothing new inside the arena points outside: `Track` holds Strings/Vec allocated inside the
  arena (after_frame runs in `a.enter`), JS state is in the QuickJS heap (arena).
- `Track` is a Vec, not a HashMap (std RandomState would hash differently after revive).
- Process globals: the clock (system heap, no arena data depends on it) and
  `SARKO_REDUCED_MOTION` (copied into a document's media data when its device is rebuilt; a
  revived document keeps its old value until the next device change, like a window size).

## Tests
- `browser --selftest --anim` (deterministic manual clock, legacy CPU raster): see Results.
- Unit tests for the event diff: `cargo test -p blitz-arena --lib anim`.
- `ANIM_BENCH=1 browser --selftest --anim`: frame time and CPU numbers below.

## Results
(filled in below)

## Not done / next
- `sarko_content` (process per tab) renders when the broker asks; the broker does not yet
  know a tab is animating (needs a "wants frames" flag in the Frame reply).
- `requestAnimationFrame` is still a 16 ms timer, not aligned with frames (backlog item:
  event loop semantics).
- `getComputedStyle` returns inline style only (prelude), so JS cannot read animated values.
- Compositor-style fast path (re-raster only the animated layer): Blitz already skips
  relayout for transform/opacity; paint is still a full repaint per frame. Belongs with the
  render stream's damage tracking / layer caching.
