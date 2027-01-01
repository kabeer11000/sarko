# container queries, balanced text, opening animations (2027-01-02)

Sites built with current CSS tools use these; sarko ignored all three.

- **Container queries** (`@container`, `cqw`...): `vendor/blitz-dom/src/layout/container_query.rs`.
  Style, lay out, compare each container's size with the one its contents were styled for, restyle
  the contents of those that changed, lay out again: one pass per nesting level, 16 at most
  (deeper settles in the next frames). Pages without containers pay one empty-map check.
  The sizes live in the document (arena), so they are in the snapshot. The first sized pass
  starts no transitions (`TraversalFlags::FirstContainerSize`).
- **`text-wrap: balance`**: `balanced_advance` in `layout/inline/layout.rs`, parley's `sarko_fit`.
  2 to 6 lines; greedy beside floats, with forced breaks, and in `line-clamp` text.
- **`@starting-style`**: `starting_style()` in `vendor/stylo/matching.rs`.
- `::first-line` parses and computes but is not painted.
- `getComputedStyle(el, "::x")` works for pseudo-elements without a box (webstd op 53).

Idle and scrolling: `offthread::page` walked every element on each painted frame to find the boxes
that scroll by themselves. The style pass lists them now (`sarko_scroll_boxes`). The image prefetch
walk no longer repeats while only an animation moves. Wikipedia page process at idle, live page,
3 runs each: release 18.9 / 28.6 / 35.2 ms/s, now 13.0 / 13.7 / 10.4.

WPT against alpha-20270101-2: container-queries 956 of 1106 subtests (new folder, from upstream
master and not the pinned commit); cssom 6992 -> 7009; css-text reftests 1204 -> 1209; css-contain
282 -> 291; flexbox, multicol, pseudo, selectors, sizing unchanged; dom 78975 -> 78992.
`block-ellipsis-020` is worse: it passed because its `::first-line` rule used to be dropped.
`scrollend-event-fired-after-snap` swings between failing and timing out on the same build.

Open: shadow DOM and `::part` containers, containers in foreignObject, `attr()` in style queries,
`CSS.cqw()`, and the findings in live-look.md. Selftests: `--jstest` (container, balance and
starting-style checks), `cargo test -p blitz-arena --lib offthread`.

## aspect-ratio (same batch)

Notion's hero was an 82 px strip (Edge: 690 at that width), and not for want of container queries: a flex or grid
box with `aspect-ratio` and an automatic width got its height from its contents. Fixed in
`vendor/taffy/src/compute/common/aspect_ratio.rs`, used by grid, flex, block and flex items, with
the matching rule for text blocks in `layout/inline/layout.rs` (there the ratio also overrode an
explicit height and `max-height`). 47 of 50 cases equal Edge. Reftests against the release:
css-grid 1333 -> 1340, css-flexbox 932 -> 935, css-sizing 137 -> 138, normal-flow, visudet,
css-position and multicol unchanged, none worse.
