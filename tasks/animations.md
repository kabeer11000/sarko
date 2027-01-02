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
- `getAnimations()` (element and document): flushes style and lists Stylo's sets (op 1162), so
  it works before the first frame (2026-12-30: it returned [] then, random reftest timeouts in
  css-backgrounds/animations). Each CSSAnimation/CSSTransition object is made by the first of
  getAnimations(); plus Web Animations (see "Script control" below).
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
Build VM sarko-vm4 (4 vCPU, SSD, no GPU), 2026-12-13/14.

`browser --selftest --anim` (fast profile): all pass. It checks: CSS animation values at t=0 and
t=500 (linear opacity, transform painted at the moved position), animationstart /
animationiteration / animationend with elapsedTime, transition value at 250/1000 ms and
transitionrun/start/end/cancel, element.animate() value/currentTime/pause/play/finished
promise/cancel (AbortError), no page events for internal WAAPI names, getAnimations() for a
filling CSS animation, a width animation relayouts, hover transition through
`App::pointer_move`, prefers-reduced-motion toggling, no frames once everything finished, and a
cross-process revive mid-animation (child: same opacity, pixel-identical frame, continues +400
ms correctly, no re-fired animationstart).

`ANIM_BENCH=1 browser --selftest --anim` (release, CPU renderer offscreen, 1100x706 content,
300 animated boxes in tests/anim-bench.html; frame = style + layout + paint + present, median
of 60; browser loop = 2 s of a 16 ms-sleep loop that paints only when `content_dirty`):

| mode | frame median | resolve mean | loop frames / 2 s | process CPU | arena before -> after |
|---|---|---|---|---|---|
| idle (no animation) | 3.65 ms (forced) | 0.11 ms | 1 | 0 ms = 0.0% | 2.9 -> 2.9 MB |
| paint (transform + opacity) | 8.13 ms | 2.60 ms | 82 | 250 ms = 12.4% | 7.6 -> 7.6 MB |
| layout (width) | 5.71 ms | 2.16 ms | 91 | 156 ms = 7.8% | 7.0 -> 7.0 MB |
| paint, legacy in-arena raster | 11.93 ms | 2.68 ms | 71 | 406 ms = 20.3% | 189.9 -> 400.4 MB |

- Idle: zero frames, zero CPU. Animating: CPU proportional to frames, nothing in between.
- Arena does not grow while animating on the real renderer path. The legacy path
  (`renderer: None`: `--probe`, older selftests) grows ~3 MB per frame: its per-frame RGBA
  buffer (1100 x 706 x 4) is allocated inside the arena and not reused by the arena allocator
  (arena free-list issue, backlog "arena free-list coalescing"); before this change the probe
  painted once, now it paints every frame. Not fixed here (arena.rs is not this stream's).
- Transform/opacity animations do not relayout (Stylo damage), but every animated node is
  restyled and the whole viewport repainted each frame; 300 rotating boxes cost 2.6 ms of
  style (bigger than the width case, which restyles the same nodes; rotation also rebuilds
  stacking contexts) and ~5 ms of CPU paint. A compositor/layer path is the next step and
  belongs with render.rs damage tracking.

panes.kabeers.network (`--selftest --probe`, legacy CPU raster): the hero is now visible and
animates (heading, text, buttons, card); before, everything under `.rise` stayed at opacity 0.
Remaining visual issue there, not from animations: the body's `--grain` background is an SVG
data URL using `feTurbulence`, which Blitz's SVG renderer does not support (draws a black
180 px tile, once, at the top left). Backlog: SVG completeness.

Gates (fast profile unless noted): `cargo test -p sarko --release` 28 passed; `cargo test -p blitz-arena --lib anim` (event diff unit
tests) pass; `browser --selftest`: tab 0 and tab 2 pixel-identical across processes (HN differs
by design); `--selftest --jstest` 12/12; `--selftest --interaction` 0 failed (input.rs changed
one line).

Reproduce:
```
browser.exe --selftest --anim                  # SARKO_DATA=<scratch>; SARKO_ANIM_DEBUG=1 logs events
ANIM_BENCH=1 browser.exe --selftest --anim     # release build for numbers
PROBE_PNG=out.png browser.exe --selftest --probe https://panes.kabeers.network/
```

## Not done / next
- `sarko_content` (process per tab) renders when the broker asks; the broker does not yet
  know a tab is animating (needs a "wants frames" flag in the Frame reply).
- `requestAnimationFrame` is still a 16 ms timer, not aligned with frames (backlog item:
  event loop semantics).
- `getComputedStyle` returns inline style only (prelude), so JS cannot read animated values.
- Compositor-style fast path (re-raster only the animated layer): Blitz already skips
  relayout for transform/opacity; paint is still a full repaint per frame. Belongs with the
  render stream's damage tracking / layer caching.

## Script control, events (2027-01-02)
Ops 1163 (`control`) and 1164 (`timing`), `anim/css.js`, `Animation::sarko_control` in
vendor/stylo/servo/animation.rs.
- pause, play, seek, finish, reverse, cancel, playbackRate of CSSAnimation and CSSTransition
  objects work. Until script touches one, Stylo is the truth and JS copies it on each read; then
  the JS object is, and each change is pushed. A call is one step (`hooks.change`): an internal
  read in the middle of `finish()` used to copy the old time back.
- Events follow the phase tables of css-animations-2 (before, active, after), so seeking sends
  them too, and a paused animation sends `animationstart`.
- A finished CSS animation stays in Stylo's set until the style no longer names it. It was
  dropped, so the next change of any animation property started it again.
- A transition shorter than a frame that a style flush had started sent no events, and its
  `finished` never settled (`Seen::fresh`).
- An element removed while it animates gets its cancel event (the target was looked up through
  an event that had to bubble to the window).
- `animationstart` of a page's own elements waits for the parser-blocking scripts
  (`jsdom::parser_waits`): the page is shown before they load, and their listeners came late.
- Cost: 5,000 finished animations beside one endless spinner: 235 -> 310 ms/s in the page
  process (520 before `stamp`). The rest is Stylo and Blitz walking all sets each frame.
- WPT css-animations 999 -> 1044 and css-transitions 1322 -> 1366 (of 1583 and 1662). These two
  folders were never imported, so the 95 % total did not count them.

Open: changed effects (updateTiming, setKeyframes) are not pushed to Stylo; an ended transition
cannot be played again; `event.animation`; `pending` is false before the first frame;
getKeyframes() without the default easing and the implied 0 % / 100 % frames; zero-duration
animations are skipped; `animation-range`; events are not sorted by scheduled time;
style-change-events.html fails at random, on old builds too.
