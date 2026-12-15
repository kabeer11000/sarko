# dom-perf: DOM and style hot paths (Speedometer 3.1)

## Resume here (paused 2026-12-16, owner pause)

State: nothing implemented yet. The worktree (E:/Software/sarko-wt/dom-perf, branch dom-perf off
master a857479a) was created and the code survey had just started when work was paused. No
builds or measurements were run, so there is no "before" baseline from this stream yet.

Next steps, in order:
1. Baseline: `bench --only speedometer` (5 iterations, median, note machine load) and
   `bench --only dom` on a release build of master (VM build, see tasks/agents-vm.md).
2. querySelector/All (28-33% of samples in Complex-DOM suites). Code:
   `vendor/blitz-dom/src/query_selector.rs` (`query_selector_in`, `query_selector_all_in`,
   each parses the selector string and calls `style::dom_apis::query_selector` over the
   document), called from `spikes/blitz-arena/src/bindings/dom.rs` (`query_selector`,
   `query_selector_all`, around line 415). Plan: per-document parsed-selector cache (if kept in
   the arena it must be plain data valid after revive; otherwise keep it outside and rebuild),
   walk only the scope element's subtree, early exit for querySelector, `#id` fast path via an
   id map maintained on attribute changes, `.class` / tag fast paths.
3. Style damage: `style::matching::accumulate_damage_for` -> full `ComputedValues` `PartialEq`
   (52% of render_content in ES6-Complex-DOM). Compare per-style-struct Arc pointers first /
   per-property damage (vendor/stylo).
4. Restyle breadth: class toggle on one item restyles far beyond its subtree; use Stylo's
   invalidation (class/attribute dependency maps, sibling invalidation) in blitz-dom's
   attribute/class mutation path instead of marking large parts dirty.
5. Non-finishing suites (React-Redux, NewsSite-Next, Perf-Dashboard; details in
   tasks/speedometer.md) and the React-Redux 860 MB arena growth after 100 todos.

Gates for this stream: --selftest, --jstest (no FAIL), --jsrevive, --anim, --interaction,
--forms, WPT compare for dom/, css/selectors, css/cssom (0 regressions).

Note: this worktree is on exFAT; `git config --global --add safe.directory
E:/Software/sarko-wt/dom-perf` was added so git accepts it.
