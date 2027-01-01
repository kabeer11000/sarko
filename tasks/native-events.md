# Native events: design (2027-01-01, code reading only; nothing built, run or measured here)

Extends bindings.md "Events as native bindings". Costs come from event-dispatch-cost.md. [V] = read in the
source or a task file, [I] = inferred or guessed.

## Verdict
1. First, shorten the JS path (stage 0): hours, no build, useful even if native follows. Guess: 78 -> 55-65 us per click.
2. Then native event objects (stage 1), the smallest native step; dispatch cannot be native before it.
3. Do not warm the event code per realm. The whole native move is worth about +6% Speedometer [I], not parity with Edge.

## Cheaper routes checked
- **JIT hints are already on** [V: JitOptions.cpp:229, BaselineJIT.cpp:509]. A function compiled by baseline in one
  realm skips the 100-call wait in later realms of the same runtime. Inline caches are still rebuilt per realm.
- **Lower JIT thresholds: measured, no gain** [V: perf-js.md round 3]. Compiling earlier cost what it saved.
- **Running ~100 fake events at realm boot**: costs about what it saves (~8 ms) in every frame, used or not [I].
  Speedometer would look better only because frame loading is not timed. Rejected.
- **Off-thread baseline compiling: untested, one line.** perf-js.md says it is unavailable, but
  `JS_SetOffthreadBaselineCompilationEnabled` exists and mozjs exports it [V: jsapi.h:813, jsapi.rs:18978]; off by
  default [V: Runtime.cpp:137]. Call it next to `tuning(cx)` in js_sm/mod.rs. Ceiling: a few % (IC attach plus
  baseline compile was ~10% on YouTube). Risk: compile tasks alive at freeze; needs `--jsrevive` with SARKO_SM_AUDIT=1.
- **Eager baseline on boot scripts** (`eagerBaselineStrategy_`): skips functions that were compiled lazily
  [V: Stencil.cpp:2811-2827], which is most of prelude.js [I]. Not worth trying first.

## Where state lives
**Event object**: a new static `EVENT_CLASS` (JSClass, like NODE_CLASS); all state in reserved slots, no Rust box.
- Slots: flags (bubbles, cancelable, composed, canceled, stop, stopNow, passive, dispatching, uninit, trusted, phase,
  modifier keys), type, timeStamp, target, currentTarget, origin, path array, path flags; then view, detail, mouse, pointer fields.
- SpiderMonkey traces reserved slots itself: no trace hook, finalizer or extra root. Cells are in the GC heap, so in
  the tab arena; the class and JSJitInfo pointers are image words, which the rebase already handles for NODE_CLASS [V: aslr.md].
- This replaces the "arena pointer to a record" in bindings.md: a record would need tracing, barriers and a finalizer.
- `class_matches` (sm.rs:118) needs a PROTO_EVENT arm; its default arm means "any node". Do not reuse CLASS_OPS:
  `group_trace` reads slot 0 as a node id. `sm.rs slot()` reads fixed slots only; use JS_GetReservedSlot past 16.

**Listener list**: reserved slot 2 on the node's reflector (2 -> 3 slots, about +16 bytes per reflector [I]).
- Value: a dense JS array of `LISTENER_CLASS` objects (slots: type atom, callback, flags capture/once/passive/removed).
- Connected nodes' reflectors are roots and detached trees are grouped [V: RealmDom::trace, group], so lists live
  exactly as long as script can reach the node. Today's `listeners` Map holds callbacks by node id and nothing deletes
  entries [V: no delete found], so a removed node's callbacks stay alive until the realm goes; slots fix that.
- Window: one traced `Heap` in RealmDom (SIMPLE_GLOBAL_CLASS has no spare slot). XHR, AbortSignal etc. keep `__ls` until stage 5.
- No process globals, no seeds, no arena-header word. `__sarko_listens` becomes a slot read.

**During dispatch**: everything on the stack is `rooted!`, never a raw pointer across a callback. Any listener may GC,
remove the frame (`free_realm` nulls `host` and clears `dom`) or change the list, so: snapshot the list into a rooted
vector, test `removed` before each call, re-read `(*ctx).host` after each call, hold no `Dom` borrow across one.
A failed call with no pending exception is the watchdog: return false at once. Wrap the native in catch_unwind.
Snapshots happen only with no page code running, so no half-finished dispatch is ever saved; held events are plain heap objects.

## Cross-realm rules
- Every frame realm has its own zone, collected separately [V: mod.rs collect_realms]. **Any object stored in another
  realm's event or listener must go through JS_WrapValue for that object's compartment first**; a raw store is a
  use-after-free at the next single-zone GC. This is the main danger of the work; debug-assert it in one `set_slot` helper.
- Methods reached through a wrapper: reuse `unwrap_this` / `in_realm_of` [V: sm.rs:809, 831]. The event argument: checked unwrap,
  then test the class, so another frame's MouseEvent counts (forms.js:363 tests by shape today).
- Dispatch runs in the target's realm. `window.event` stays per realm: a traced `Heap` in RealmDom.
- Constructors honour new.target through `JS_NewObjectForConstructor` (`class X extends Event` in pages and boot JS).

## What stays in JS
Handler attributes (`onclick`, inline code), AbortSignal removal, `reportError`, the rarer event classes (they extend the
native ones), shadow-tree paths and documents with inline handlers (until stage 5), form submit, popover and link actions.

## Stages (each lands alone; dom/events per-subtest results must not drop, `--jstest` all PASS)
| # | change | us per checkbox click, cold [I] | size | confidence |
|---|---|---|---|---|
| 0 | JS only: the two forms.js cuts in event-dispatch-cost.md; register the event constructors in `argChecked` after moving the "new" and argument checks inline (conform-last.js:169 wraps all but Event and CustomEvent); no `MODS.filter` without modifiers | 78 -> 55-65 | hours | medium |
| 1 | Native Event, UIEvent, MouseEvent, PointerEvent: constructors, accessors, preventDefault/stop*, init*Event | -> 40-50 | 2-3 days | medium |
| 2 | Native addEventListener/removeEventListener on the slot; JS dispatch reads the list through `__sarko_b` | about 0 | 1-2 days | high (enabler) |
| 3 | Native dispatch for nodes: no shadow roots, no inline handlers, path up to 256; otherwise returns "not handled" and JS runs | -> 20-30 | 3-4 days | medium |
| 4 | Native click() and checkbox/radio activation; default actions run after dispatch, not as window listeners (drops the re-append at forms.js:828) | -> 10-15 | 2-3 days | low-medium |
| 5 | Shadow paths, inline handlers, window and other targets; delete the JS dispatch | same | 3+ days | low |

Between stages 3 and 5 two dispatchers exist. Both must use the same slots and lists, and stage 5 must be scheduled, not optional.
Day counts are developer effort and are guesses.

## Stage 1 in detail
- Replaces up to 31 field writes and four chained constructors with one native call. Expect `new MouseEvent` 11-16 -> 1-2 us
  and `new Event` 7 -> about 1. A checkbox click makes one PointerEvent and two Events.
- It also closes a hole: `isTrusted` is a writable own property today [V: prelude.js:299], so a page can forge it.
  Engine code sets it in about 30 places (grep `isTrusted = true`); they move to a hidden native `trust(ev)`.
- Also touches `Symbol.for('sarko.ev')` users: prelude.js setRelated, events.js init*Event and legacy getters, dnd.js.
  Dictionary members are read in WebIDL order, inherited dictionaries first. `__stop`, `__path` etc. stay as hidden
  native accessors so the JS dispatch is unchanged.
- Extra checks: an event held across a cross-process revive (`--jsrevive`), a parent-made event dispatched in a frame, then
  GC of only that frame's zone; page subclass of MouseEvent; WPT uievents and pointerevents; `--interaction`, `--forms`, `--iframes`.

## Expected Speedometer gain [I]
- All stages save about 11 ms per iteration in the 12 TodoMVC suites (100 checkbox and 100 button clicks). Against the
  suite totals in speedo-exp/results.jsonl that is about +6% score; stage 1 alone about +2%, stage 0 about +1-2%.
- Warning: Angular's "complete all" sync step is 17.4 ms against Edge's 15.9 [V: results.jsonl]. A 7 ms event gap does not
  show there, so the probe may overstate the cost inside a suite (3 iterations share one runtime and its JIT hints).

## Decide with a measurement before stage 1
Run stage 0 through SARKO_BOOT_JS_DIR (release build, fresh process, 5 alternating rounds): the click probe, and sync time
of Preact, Svelte and Angular. If the probe drops 15+ us but the suites move under 1%, events are not the lever: stop
here and look at Lit and jQuery instead. Test the off-thread baseline line in the next build that happens anyway.
