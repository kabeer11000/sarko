//! Where running CSS animations paint (tasks/perf-load.md, idle). A frame due only to running
//! CSS animations or transitions (nothing else changed since the last paint) only needs to show
//! the boxes those animations change. `frame_damage` returns them as one rectangle when every
//! animated property only repaints its element (opacity, transforms, colors), else `Full`.
//! The browser skips painting such a frame while the rectangle lies outside the viewport (the
//! Guardian animated a button glow below the fold, repainting the page 60 times a second);
//! the animations still run and fire their events.

use blitz_dom::{BaseDocument, NodeId};
use style::animation::{AnimationState, KeyframesIterationState};
use style::properties::PropertyDeclarationId;
use style::selector_parser::PseudoElement;

/// Where this frame's running animations paint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Damage {
    /// x0, y0, x1, y1 in CSS px, viewport coordinates.
    Rect([f64; 4]),
    /// Unknown or not limited to the animated boxes: paint the whole frame.
    Full,
}

impl Damage {
    pub fn union(self, other: Damage) -> Damage {
        match (self, other) {
            (Damage::Rect(a), Damage::Rect(b)) => Damage::Rect([a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]),
            _ => Damage::Full,
        }
    }

    /// Whether it touches the viewport `w` x `h` (CSS px).
    pub fn visible(self, w: f64, h: f64) -> bool {
        match self {
            Damage::Rect(r) => r[0] < w && r[1] < h && r[2] > 0.0 && r[3] > 0.0 && r[2] > r[0] && r[3] > r[1],
            Damage::Full => true,
        }
    }
}

/// Animation-only frames of a host that paints them through `App::animation_frame_visible`
/// (`App::anim_frames`; browser.rs). Other hosts leave `split` off and repaint every animation
/// frame as before (render_content sets content_dirty).
#[derive(Default)]
pub struct Frames {
    pub split: bool,
    /// A frame is due only for running animations.
    pub due: bool,
    /// Every running animation loops forever and no transition runs (anim/throttle.rs).
    pub endless: bool,
    /// They are small and slow too (`calm`).
    pub calm: bool,
    /// Where the animations painted in the last frame, painted or skipped (tab id, damage);
    /// None: not known.
    pub(crate) last: Option<(u64, Damage)>,
    /// The next paint may replace only this (old and new animated boxes; render_tab).
    pub(crate) partial: Option<Damage>,
    /// The active tab's process sent a frame in which only its composited element moved
    /// (App::take_remote_animation); and the next paint may replace only that.
    pub(crate) remote_due: bool,
    pub(crate) remote_only: bool,
}

/// Properties whose animation repaints only inside what `subtree_rect` measures (the subtree's
/// transformed border boxes grown by the shadows, outline and filter of the current style):
/// no layout change.
const PAINT_ONLY: [&str; 24] = [
    "opacity", "transform", "translate", "rotate", "scale", "color", "background-color", "border-top-color", "border-right-color",
    "border-bottom-color", "border-left-color", "fill", "stroke", "fill-opacity", "stroke-opacity", "stop-color", "stop-opacity",
    "visibility", "text-decoration-color", "outline-color", "box-shadow", "text-shadow", "filter", "background-position",
];

/// Subtrees larger than this are not measured (the frame is painted whole).
const MAX_NODES: usize = 256;

fn paint_only(id: PropertyDeclarationId) -> bool {
    match id {
        PropertyDeclarationId::Longhand(l) => PAINT_ONLY.contains(&l.name()),
        PropertyDeclarationId::Custom(_) => false,
    }
}

/// The boxes this frame's running CSS animations and transitions paint, or `Full`.
pub fn frame_damage(doc: &BaseDocument) -> Damage {
    let sets = doc.sarko_animations().sets.read();
    let live = |s: &AnimationState| matches!(s, AnimationState::Running | AnimationState::Pending);
    let mut out: Option<Damage> = None;
    for (key, set) in sets.iter() {
        if !set.needs_animation_ticks() {
            continue;
        }
        for a in set.animations.iter().filter(|a| live(&a.state)) {
            if !a.sarko_properties_changed().iter().all(paint_only) {
                return Damage::Full;
            }
        }
        if set.transitions.iter().filter(|t| live(&t.state)).any(|t| !paint_only(t.property_animation.property_id())) {
            return Damage::Full;
        }
        let element = NodeId::from_u64(key.node.id() as u64);
        let node = match &key.pseudo_element {
            None => Some(element),
            Some(PseudoElement::Before) => doc.get_node(element).and_then(|n| n.before()),
            Some(PseudoElement::After) => doc.get_node(element).and_then(|n| n.after()),
            Some(_) => return Damage::Full,
        };
        let Some(node) = node else { continue }; // no box: paints nothing
        let Some(r) = subtree_rect(doc, node) else { return Damage::Full };
        out = Some(out.map_or(r, |o| o.union(r)));
    }
    // Frames are due for something else (a sub-document): paint it whole.
    out.unwrap_or(Damage::Full)
}

/// Whether all that runs is animations with `animation-iteration-count: infinite`.
pub(crate) fn endless(doc: &BaseDocument) -> bool {
    let live = |s: &AnimationState| matches!(s, AnimationState::Running | AnimationState::Pending);
    let sets = doc.sarko_animations().sets.read();
    sets.values().filter(|set| set.needs_animation_ticks()).all(|set| {
        set.animations.iter().filter(|a| live(&a.state)).all(|a| matches!(a.iteration_state, KeyframesIterationState::Infinite(_))) && !set.transitions.iter().any(|t| live(&t.state))
    })
}

/// Frames per second of `calm` animations.
pub const CALM_FPS: f64 = 20.0;

/// Animations that look the same at `CALM_FPS`: endless, two seconds or longer a round, in one small
/// box `d` (Wikipedia's pulsing dot redrew the page 60 times a second). A spinner is faster.
pub(crate) fn calm(doc: &BaseDocument, d: Damage) -> bool {
    let small = matches!(d, Damage::Rect(r) if r[2] - r[0] <= 64.0 && r[3] - r[1] <= 64.0);
    small && endless(doc) && doc.sarko_animations().sets.read().values().all(|set| set.animations.iter().all(|a| a.duration >= 2.0))
}

/// The one element the compositor can animate by itself (render/anim_layer.rs): the only
/// running animation or transition on the page, of transform and opacity only, with how far
/// (CSS px) its subtree paints outside its boxes. None: paint the frame as before.
pub(crate) fn composited(doc: &BaseDocument) -> Option<(NodeId, f64)> {
    const COMPOSITED: [&str; 5] = ["opacity", "transform", "translate", "rotate", "scale"];
    let ok = |id: PropertyDeclarationId| matches!(id, PropertyDeclarationId::Longhand(l) if COMPOSITED.contains(&l.name()));
    let live = |s: &AnimationState| matches!(s, AnimationState::Running | AnimationState::Pending);
    let sets = doc.sarko_animations().sets.read();
    let mut found = None;
    for (key, set) in sets.iter().filter(|(_, set)| set.needs_animation_ticks()) {
        let animated = set.animations.iter().any(|a| live(&a.state)) || set.transitions.iter().any(|t| live(&t.state));
        if !animated {
            continue;
        }
        let all_ok = set.animations.iter().filter(|a| live(&a.state)).all(|a| a.sarko_properties_changed().iter().all(ok))
            && set.transitions.iter().filter(|t| live(&t.state)).all(|t| ok(t.property_animation.property_id()));
        let element = NodeId::from_u64(key.node.id() as u64);
        let node = match &key.pseudo_element {
            None => Some(element),
            Some(PseudoElement::Before) => doc.get_node(element).and_then(|n| n.before()),
            Some(PseudoElement::After) => doc.get_node(element).and_then(|n| n.after()),
            Some(_) => None,
        };
        if !all_ok || found.is_some() {
            return None;
        }
        found = Some(node?);
    }
    let root = found?;
    let (mut grow, mut stack, mut seen) = (0.0f64, vec![root], 0);
    while let Some(id) = stack.pop() {
        seen += 1;
        if seen > MAX_NODES {
            return None;
        }
        let Some(n) = doc.get_node(id) else { continue };
        if n.element_data().is_none() {
            continue;
        }
        let Some(s) = n.primary_styles() else { continue };
        grow = grow.max(outside_paint(&s)?);
        stack.extend(n.children.iter().copied());
        stack.extend(n.before().into_iter().chain(n.after()));
    }
    Some((root, grow))
}

/// The union of the transformed border boxes of `root`'s subtree (pseudo-elements included),
/// each grown by what it paints outside its box (shadows, outline, filter). None for backdrop
/// and url() filters, and for subtrees over MAX_NODES.
/// ponytail: text overflowing its element's box is not measured (AA margin of 1 px only);
/// add text fragment rects if animated text overflows visibly.
fn subtree_rect(doc: &BaseDocument, root: NodeId) -> Option<Damage> {
    let mut out = Damage::Rect([f64::MAX, f64::MAX, f64::MIN, f64::MIN]);
    let mut stack = vec![root];
    let mut seen = 0;
    while let Some(id) = stack.pop() {
        seen += 1;
        if seen > MAX_NODES {
            return None;
        }
        let Some(n) = doc.get_node(id) else { continue };
        if n.element_data().is_none() {
            continue;
        }
        let grow = match n.primary_styles() {
            Some(s) => outside_paint(&s)?,
            None => continue, // display: none (or not styled yet): paints nothing
        };
        if let Some(b) = doc.get_client_bounding_rect(id).filter(|b| b.width > 0.0 || b.height > 0.0) {
            out = out.union(Damage::Rect([b.x - grow, b.y - grow, b.x + b.width + grow, b.y + b.height + grow]));
        }
        stack.extend(n.children.iter().copied());
        stack.extend(n.before().into_iter().chain(n.after()));
    }
    Some(out)
}

/// How far (CSS px) an element paints outside its border box; None for backdrop filters (they
/// depend on everything behind) and url() filters.
fn outside_paint(s: &style::properties::ComputedValues) -> Option<f64> {
    use style::values::generics::effects::GenericFilter as F;
    let fx = s.get_effects();
    if !fx.backdrop_filter.0.is_empty() {
        return None;
    }
    // A filter applies to everything the element paints: its growth adds (3 sigma of a blur).
    let mut filter = 0.0f64;
    for f in fx.filter.0.iter() {
        match f {
            F::Blur(r) => filter += 3.0 * r.px() as f64,
            F::DropShadow(sh) => filter += sh.horizontal.px().abs().max(sh.vertical.px().abs()) as f64 + 3.0 * sh.blur.px() as f64,
            F::Url(_) => return None,
            _ => {}
        }
    }
    let mut grow = 1.0f64; // antialiasing
    for sh in fx.box_shadow.0.iter().filter(|sh| !sh.inset) {
        let off = sh.base.horizontal.px().abs().max(sh.base.vertical.px().abs()) as f64;
        grow = grow.max(off + sh.base.blur.px() as f64 + (sh.spread.px() as f64).max(0.0) + 1.0);
    }
    for sh in s.get_inherited_text().text_shadow.0.iter() {
        let off = sh.horizontal.px().abs().max(sh.vertical.px().abs()) as f64;
        grow = grow.max(off + sh.blur.px() as f64 + 1.0);
    }
    let o = s.get_outline();
    grow = grow.max(o.outline_width.0.to_f64_px() + o.outline_offset.to_f64_px().max(0.0) + 1.0);
    Some(grow + filter)
}

#[cfg(test)]
mod tests {
    use super::Damage;

    #[test]
    fn out_of_view_damage_is_invisible_until_it_crosses_the_viewport() {
        let below = Damage::Rect([500.0, 3500.0, 800.0, 3700.0]);
        assert!(!below.visible(1200.0, 750.0));
        assert!(!Damage::Rect([-300.0, 10.0, -10.0, 50.0]).visible(1200.0, 750.0));
        assert!(!Damage::Rect([f64::MAX, f64::MAX, f64::MIN, f64::MIN]).visible(1200.0, 750.0)); // nothing measured
        // Moving into view (the old position is unioned in): visible.
        assert!(below.union(Damage::Rect([500.0, 700.0, 800.0, 900.0])).visible(1200.0, 750.0));
        assert!(Damage::Full.visible(1.0, 1.0));
        assert_eq!(below.union(Damage::Full), Damage::Full);
    }
}

/// sarko patch in vendor/blitz-dom: a box layout reaches before styling must not abort the
/// browser (release panic in layout_style()).
#[test]
fn unstyled_node_has_a_layout_style() {
    let doc = blitz_html::HtmlDocument::from_html("<p>x</p>", blitz_dom::DocumentConfig::default());
    let p = doc.query_selector("p").unwrap().expect("p");
    let node = doc.get_node(p).unwrap();
    assert!(node.primary_styles().is_none());
    let _ = node.layout_style();
}
