# Performance rules for every stream (owner, 2026-12-23)

sarko is written from scratch, so every hot path is written for minimum compute and RAM. Use
every trick that a page cannot observe. Binding for all agents, alongside CLAUDE.md.

## Hot paths
- No allocation, no copy, no string conversion per call on hot paths (per frame, per DOM call, per
  node in a traversal, per event). Borrow, intern, reuse buffers.
- Anything computed twice with the same inputs is cached. Every cache states: its key, how it is
  invalidated, its size bound, and where it lives (in the tab arena = hibernates with the page; outside =
  must be rebuildable after revive, never holds arena pointers; invariant 4/5).
- Skip work nobody sees: no frame when nothing changed, no layout/paint offscreen or in hidden tabs,
  no decode beyond the displayed size. Results a page can query (sizes, positions, timers, events)
  stay exact: compute lazily on demand, never approximate.
- Prefer O(1)/O(log n) indexes over walks; prune walks (subtree filters, dirty bits).
- Hidden/background work follows what Chrome and Edge already do (timer clamping, rAF pause), so
  sites already tolerate it. Anything beyond that needs a test showing no site-visible change.

## Proof
- Every change that touches a hot path reports base vs new medians (release builds, alternating,
  5+ runs) and the Edge number for the same case when one exists. Budgets in CLAUDE.md.
- Every new cache or discard path gets a cross-process revive check (`--jsrevive` or the stream's
  selftest).
- Memory claims are measured (private bytes / working set / arena MB), not estimated.

## Not without owner approval
- Content blocking (ads/trackers), changing what sites receive, or any spoofed value.
