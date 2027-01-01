//! The Stylo preferences Blitz enables.

use std::sync::Once;

pub(crate) fn init_stylo_prefs() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        style_config::set_pref!("layout.css.flexbox-balance.enabled", true);
        style_config::set_pref!("layout.css.background-clip.text.enabled", true);
        style_config::set_pref!("layout.css.webkit-text-fill-color.enabled", true);
        style_config::set_pref!("layout.css.columns.enabled", true);
        style_config::set_pref!("layout.css.marker.restricted", true);
        style_config::set_pref!("layout.css.basic-shape-shape.enabled", true);
        style_config::set_pref!("layout.css.tree-counting-functions.enabled", true);
        style_config::set_pref!("layout.css.progress-function.enabled", true);
        style_config::set_pref!("layout.css.font-variations.enabled", true);
        style_config::set_pref!("layout.css.text-indent-keywords.enabled", true);
        // sarko patch: CSS Grid 3 grid lanes (laid out by the vendored Taffy grid, tasks/wpt-grid.md)
        style_config::set_pref!("layout.css.display-grid-lanes.enabled", true);
        // sarko patch: CSS Grid 2 subgrid (taffy grid/subgrid.rs)
        style_config::set_pref!("layout.css.grid-template-subgrid-value.enabled", true);
        // sarko patch: CSS Overflow 4 line-clamp and the legacy -webkit-box / -webkit-line-clamp
        // (display: -webkit-box lays out as a block container)
        style_config::set_pref!("layout.css.line-clamp.enabled", true);
        style_config::set_pref!("layout.css.display-webkit-box.enabled", true);
        style_config::set_pref!("layout.css.word-break.break-word.enabled", true);
        // sarko patch: :has() (Selectors 4) in style sheets and querySelector/matches/closest;
        // the element's relative-selector flags are kept (stylo/dom.rs), so Stylo's :has
        // invalidation applies. Without it `div:has(p)` was a SyntaxError and such rules were
        // dropped (Chromium has shipped :has since 105).
        style_config::set_pref!("layout.css.has-selector.enabled", true);
        // sarko patch: `@scope`; without it whole design systems are dropped (Notion)
        style_config::set_pref!("layout.css.at-scope.enabled", true);
        // sarko patch: container queries (layout/container_query.rs)
        style_config::set_pref!("layout.css.container-queries.enabled", true);
        style_config::set_pref!("layout.css.style-queries.enabled", true);
        // sarko patch: `::first-line` parses, so that it does not drop the rule it is listed in
        // ponytail: it has a computed style but is not painted.
        style_config::set_pref!("layout.css.first-line.enabled", true);
        // sarko patch: `@starting-style` (stylo matching.rs)
        style_config::set_pref!("layout.css.starting-style-at-rules.enabled", true);
        // sarko patch: `text-wrap: balance` (layout/inline/layout.rs)
        style_config::set_pref!("layout.css.text-wrap-style.balance.enabled", true);
        // sarko patch: `:nth-child(An+B of S)` (Selectors 4; mutator.rs keeps the NTH_OF flag).
        style_config::set_pref!("layout.css.nth-child-of.enabled", true);
        #[cfg(feature = "writing-mode")]
        {
            style_config::set_pref!("layout.css.writing-mode.enabled", true);
            style_config::set_pref!("layout.css.writing-mode.sideways.enabled", true);
        }

        // Properties that were previously enabled by the `layout.unimplemented` pref
        style_config::set_pref!("layout.css.appearance.enabled", true);
        style_config::set_pref!("layout.css.backdrop-filter.enabled", true);
        style_config::set_pref!("layout.css.contain.enabled", true);
        style_config::set_pref!("layout.css.content.alt-text.enabled", true);
        style_config::set_pref!("layout.css.corner-shape.enabled", true);
        style_config::set_pref!("layout.css.counters.enabled", true);
        style_config::set_pref!("layout.css.font-size-adjust.enabled", true);
        style_config::set_pref!("layout.css.forced-color-adjust.enabled", true);
        style_config::set_pref!("layout.css.masking.enabled", true);
        style_config::set_pref!("layout.css.math-properties.enabled", true);
        style_config::set_pref!("layout.css.motion-path.enabled", true);
        style_config::set_pref!("layout.css.overscroll-behavior.enabled", true);
        style_config::set_pref!("layout.css.scroll-behavior.enabled", true);
        style_config::set_pref!("layout.css.scrollbar-styling.enabled", true);
        style_config::set_pref!("layout.css.text-decoration-inset.enabled", true);
        style_config::set_pref!("layout.css.text-overflow.enabled", true);
        style_config::set_pref!("layout.css.text-underline-position.enabled", true);
        style_config::set_pref!("layout.css.view-transitions.enabled", true);
        style_config::set_pref!("layout.css.writing-mode.text-orientation.enabled", true);
        style_config::set_pref!("layout.css.zoom.enabled", true);
        // sarko patch: `transform-box`, read for elements inside `<svg>` (node/serialize.rs)
        style_config::set_pref!("layout.css.transform-box.enabled", true);
        // sarko patch: the SVG properties, `pointer-events: visibleFill` and the other SVG values
        style_config::set_pref!("layout.css.svg-properties.enabled", true);
        // sarko patch: CSS Anchor Positioning (layout/anchor.rs)
        style_config::set_pref!("layout.css.anchor-positioning.enabled", true);
        // sarko patch: margin rules inside `@page`, for the CSSOM (CSSMarginRule)
        style_config::set_pref!("layout.css.margin-rules.enabled", true);
        style_config::set_pref!("layout.threads", -1);
    });
}
