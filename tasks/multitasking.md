# Multitasking: tab lifecycle, keep-alive and background policy

Status: plan (2026-12-13). Builds on process per tab (process-model.md), the arena snapshot
(snapshot-format.md) and SpiderMonkey worlds (js-engine.md). Owner: process stream, with
engine hooks from webstd (event loop) and media.

## Tab states
Every tab is in exactly one state. Transitions are cheap because a tab's whole state is one
arena.

| state | page code | memory | wake cost | used for |
|---|---|---|---|---|
| Active | runs, frames at vsync | resident | 0 | focused tab, visible panes |
| Visible-idle | runs, no frames unless dirty | resident | 0 | split views, other windows |
| Background | throttled: timers >= 1 s, no rAF, no layout/paint | resident | 0 | recently used tabs |
| Frozen | page thread parked at a quiescent point; no tasks run | resident | < 1 ms | tabs idle > 1 min |
| Warm-hibernated | snapshot written; arena remapped as a file-backed copy-on-write view of the snapshot | clean pages, reclaimable by the OS at no cost | ~1 ms if still in RAM, revive time if evicted | default after ~5 min or on memory pressure |
| Hibernated | snapshot on disk, process gone (process per tab) | 0 | revive (3-8 ms into a spare process; 60-90 ms cold) | long idle, closed session |
| Discarded | no snapshot (or invalid) | 0 | full reload | crash, snapshot version change |

Warm-hibernated is the sarko-specific trick: after writing the snapshot, remap the arena from
the snapshot file (what revive already does). Dirty private pages become clean file-backed
pages; Windows moves them to the standby list and drops them only under pressure. Waking is
free when nothing was evicted and degrades smoothly to a normal revive when it was.

## Keep-alive (tabs that must stay live)
A tab is never frozen or hibernated while any of these hold, unless memory is critical and
the user allowed it:
- User pinned it as "keep loaded" (per tab and per site, stored in the profile; Panes can set
  it per Space).
- Playing audio or video with sound, an active call (WebRTC later), screen capture.
- Open WebSocket/EventSource the user opted into (chat, trading) -- otherwise sockets are
  closed with 1001 at hibernate (already implemented) and reopened on wake.
- Active download or upload, an in-progress form POST, unsaved form input (warn, do not
  hibernate silently), a beforeunload handler with user edits.
- DevTools-lite open on the tab.
Embedders get the same list through the embedding API (`set_keep_alive(tab, reason)`,
`lifecycle_policy(...)`) and an event when a tab changes state.

## Background policy
- Timers: background tabs clamp setTimeout/setInterval to 1 s, then to 1 min after 5 min
  (Chromium-like intensive throttling); rAF stops; IntersectionObserver/ResizeObserver pause.
- Frozen tabs fire `freeze`; on wake `resume` and `visibilitychange` (Page Lifecycle API);
  hibernate fires `pagehide` (persisted = true) and wake fires `pageshow` (persisted = true),
  so sites can save state.
- Content processes of background tabs get Windows EcoQoS / low priority and their GPU
  resources (textures, glyph caches) are released; they are rebuilt on wake (invariant 4).

## Who decides: the memory and CPU budget manager (broker)
- Inputs: system memory pressure (QueryMemoryResourceNotification / commit charge), per-tab
  private bytes, last-active time, keep-alive reasons, user settings (aggressive / balanced /
  keep everything).
- Score = idle time x memory, minus keep-alive; act on the highest scores first:
  background -> frozen -> warm-hibernated -> hibernated.
- Never touches the active tab or visible panes.

## Fast switching
- Predictive wake: hovering a tab, Ctrl+Tab ordering, or a Panes "space switch" pre-revives
  the likely next tab into a spare process.
- One spare content process is kept warm (statics mapped, renderer ready).
- Last frame per tab is saved with the snapshot (backlog: "saved last frame") and shown
  instantly while the tab revives.
- bfcache: navigating away warm-hibernates the previous page instead of discarding it, so
  Back is a revive (networking stream note).

## Background work for sleeping tabs (later)
- Scheduled wake: a hibernated tab may ask to be woken (alarms, periodic sync) -- the broker
  revives it headless, runs its task with a time budget, re-hibernates.
- Push and notifications: handled by the broker on the tab's behalf; the tab is revived only
  when the user opens the notification. Service workers would run in their own small arena.

## Process grouping (see process-model.md)
Same-site tabs share a content process; cross-site tabs get their own unless over a process
cap or under memory pressure. A shared process exits when its last live tab hibernates.
SpiderMonkey shared-runtime patches (spidermonkey-arena.md, Deferred) become worth doing if
many same-site tabs per process is common.

## Work items
1. Lifecycle state machine in the broker + per-tab state in the chrome UI and diagnostics.
2. Freeze/resume at quiescent points (engine + JS event loop hook) and Page Lifecycle events.
3. Warm hibernation (remap after write) and measurement of wake times hot/cold, E: and C:.
4. Keep-alive reasons API + UI (pin "keep loaded", audio indicator).
5. Timer throttling and EcoQoS for background processes; idle CPU bench case with 20 tabs.
6. Budget manager with memory-pressure input; bench: 50 tabs on 8 GB.
7. Predictive wake, spare process, saved last frame.
8. bfcache via warm hibernation.
9. Scheduled wake / push (later).
