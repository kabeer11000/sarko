//! sarko patch: backgrounds and borders of non-atomic inline boxes (e.g. `<span>` or `<code>`
//! with a background, border or padding), painted behind the text of an inline formatting
//! context, one fragment per line (CSS 2.1 section 10.8.1, css-break-3 `box-decoration-break:
//! slice`: only the fragment holding an edge gets that side's border and padding).
//!
//! A fragment spans consecutive glyph runs, atomic inlines and edges (in visual order) of the box
//! and its descendants on the line. Its border box starts after the margin part of the inline-start edge and ends
//! before that of the inline-end edge (parley lays the edges out as InlineBoxKind boxes). The
//! block extent is the box's content area (the ascent and descent of its own first glyph run on
//! the line, else of any run in it) grown by its block-axis padding and border.
//!
//! ponytail: border radii are not cut at sliced sides, and background positioning uses each
//! fragment as its own box rather than the whole box laid end to end.

use anyrender::PaintScene;
use blitz_dom::{CopyStyleGetters as _, Node, NodeId, node::TextBrush};
use kurbo::Affine;
use parley::{InlineBoxKind, Line, PositionedLayoutItem};
use smallvec::SmallVec;
use style::properties::ComputedValues;
use taffy::Layout;

use super::ElementCx;
use crate::color::{Color, ToColorColor as _};

/// One inline box's fragment on a line, in layout units relative to the line's content origin.
struct Fragment {
    node: NodeId,
    x0: f32,
    x1: f32,
    /// The left and right ends of the border box, when this fragment holds the edge on that side.
    left: Option<f32>,
    right: Option<f32>,
    /// Baseline, ascent and descent of the content area: (own run, any run in the box).
    own_metrics: Option<(f32, f32, f32)>,
    any_metrics: Option<(f32, f32, f32)>,
    /// Whether the line's items so far all belong to the box since the fragment started (bidi
    /// reordering can split a box into several fragments on one line).
    open: bool,
    /// Whether anything but the box's own edges is in the fragment yet.
    has_content: bool,
}

/// Whether `style` is that of an inline box (not `display: contents`) that paints a background or
/// a border, or has an outline.
fn has_box_decorations(style: &ComputedValues) -> bool {
    use style::values::computed::image::Image;
    use style::values::specified::box_::{DisplayInside, DisplayOutside};
    let display = style.get_box().display;
    if display.outside() != DisplayOutside::Inline || display.inside() != DisplayInside::Flow {
        return false;
    }
    let current = style.clone_color();
    let bg = style.get_background();
    if bg.background_color.resolve_to_absolute(&current).as_srgb_color() != Color::TRANSPARENT {
        return true;
    }
    if bg.background_image.0.iter().any(|image| !matches!(image, Image::None)) {
        return true;
    }
    let b = style.get_border();
    let side = |width: &style::values::computed::BorderSideWidth, style: style::values::computed::BorderStyle| {
        width.0.to_f32_px() > 0.0 && !style.none_or_hidden()
    };
    let outline = style.get_outline();
    let outlined = matches!(outline.outline_style, style::values::computed::OutlineStyle::BorderStyle(s) if !s.none_or_hidden())
        && outline.outline_width.0.to_f64_px() > 0.0;
    outlined
        || side(&b.border_top_width, b.border_top_style)
        || side(&b.border_right_width, b.border_right_style)
        || side(&b.border_bottom_width, b.border_bottom_style)
        || side(&b.border_left_width, b.border_left_style)
}

/// `v` (layout units, drawn at scene offset `offset`) moved to the nearest device pixel boundary,
/// as block box edges are. Also used by the per-run painter (text/parley.rs) so both paths draw
/// the same pixels.
pub(crate) fn snap_to_device(v: f64, offset: f64) -> f64 {
    (v + offset).round() - offset
}

impl ElementCx<'_, '_> {
    /// Paint the backgrounds and borders of the inline boxes in this inline formatting context
    /// root. `base` maps the content box (device px) to the scene, `turn` the lines to the content
    /// box: a translation, or a quarter turn in vertical writing modes.
    pub(super) fn draw_inline_boxes<'a>(
        &self,
        scene: &mut impl PaintScene,
        lines: impl Iterator<Item = Line<'a, TextBrush>>,
        base: Affine,
        turn: Affine,
    ) {
        let doc = self.context.dom;
        // The boxes of an anonymous block's content are children of its parent (pseudo-elements
        // are anonymous nodes too, but own their content).
        let is_wrapper = self.style.pseudo() == Some(style::selector_parser::PseudoElement::ServoAnonymousBox);
        let mut root = match is_wrapper {
            true => self.node.parent.unwrap_or(self.node.id),
            false => self.node.id,
        };
        // sarko patch: a split inline around an anonymous block is painted on its lines too.
        while is_wrapper && doc.get_node(root).is_some_and(|n| n.is_split_inline()) {
            let Some(parent) = doc.get_node(root).and_then(|n| n.parent) else { break };
            root = parent;
        }
        let scale = self.scale as f32;
        // Percentages of inline box insets resolve against the root's content width.
        let vertical = self.node.vertical_lines();
        let cb_width = Some(vertical.map_or((self.frame.content_box().width() / self.scale) as f32, |v| v.size.height));
        let mut fragments: SmallVec<[Fragment; 8]> = SmallVec::new();
        // The decorated ancestors (up to the root) of the last item's node, innermost first.
        let mut chain: SmallVec<[NodeId; 8]> = SmallVec::new();
        let mut chain_of: Option<NodeId> = None;

        for line in lines {
            fragments.clear();
            // Baseline, ascent, descent and font size of the line's first glyph run, for boxes
            // with no text of their own.
            let mut line_run: Option<(f32, f32, f32, f32)> = None;
            for item in line.items() {
                let (start, x0, x1, edge, metrics) = match &item {
                    PositionedLayoutItem::GlyphRun(run) => {
                        let m = run.run().font_metrics();
                        let x0 = run.offset();
                        line_run.get_or_insert((run.baseline(), m.ascent, m.descent, run.run().font_size()));
                        let metrics = (run.baseline(), m.ascent, m.descent);
                        (run.style().brush.id, x0, x0 + run.advance(), None, Some(metrics))
                    }
                    PositionedLayoutItem::InlineBox(b) => {
                        let node = NodeId::from_u64(b.id);
                        let (start, edge) = match b.kind {
                            // An atomic inline is content of the boxes around it.
                            InlineBoxKind::Atomic => match doc.get_node(node).and_then(|n| n.parent) {
                                Some(parent) => (parent, None),
                                None => continue,
                            },
                            // A tab is content of the box the item before it is in.
                            // ponytail: its own box, once its id names its text node.
                            InlineBoxKind::Tab => match chain_of {
                                Some(before) => (before, None),
                                None => continue,
                            },
                            kind => (node, Some(kind)),
                        };
                        (start, b.x, b.x + b.width, edge, None)
                    }
                };
                if chain_of != Some(start) {
                    chain.clear();
                    let mut id = Some(start);
                    while let Some(node_id) = id.filter(|&id| id != root) {
                        let Some(node) = doc.get_node(node_id) else { break };
                        if node.primary_styles().is_some_and(|s| has_box_decorations(&s)) {
                            chain.push(node_id);
                        }
                        id = node.parent;
                    }
                    chain_of = Some(start);
                }
                // A fragment ends at the first item outside its box.
                for fragment in fragments.iter_mut().filter(|f| f.open) {
                    fragment.open = chain.contains(&fragment.node);
                }
                // Outermost first, so a box is listed (and painted) before the boxes inside it.
                for &node_id in chain.iter().rev() {
                    let index = match fragments.iter().position(|f| f.open && f.node == node_id) {
                        Some(index) => index,
                        None => {
                            fragments.push(Fragment {
                                node: node_id,
                                x0,
                                x1,
                                left: None,
                                right: None,
                                own_metrics: None,
                                any_metrics: None,
                                open: true,
                                has_content: false,
                            });
                            fragments.len() - 1
                        }
                    };
                    let fragment = &mut fragments[index];
                    fragment.x0 = fragment.x0.min(x0);
                    fragment.x1 = fragment.x1.max(x1);
                    if fragment.any_metrics.is_none() {
                        fragment.any_metrics = metrics;
                    }
                    // An edge of the box that opens its fragment is its left side, one that
                    // closes it (nothing of the box follows on the line) its right side, whatever
                    // bidi reordering did; the edge's margin is on its outer side.
                    if node_id != start || edge.is_none() {
                        fragment.has_content = true;
                        fragment.right = None;
                        if node_id == start && fragment.own_metrics.is_none() {
                            fragment.own_metrics = metrics;
                        }
                        continue;
                    }
                    let Some(node) = doc.get_node(node_id) else { continue };
                    let (margin, border, padding, _) = node.inline_box_insets(cb_width);
                    // A box with nothing on its left has no left edge: the edge is its right one
                    let has_left = margin.left != 0.0 || border.left != 0.0 || padding.left != 0.0;
                    if !fragment.has_content && fragment.left.is_none() && has_left {
                        fragment.left = Some(x0 + margin.left * scale);
                    } else {
                        fragment.right = Some(x1 - margin.right * scale);
                    }
                }
            }
            let line_metrics = line.metrics();
            for fragment in &fragments {
                let Some(node) = doc.get_node(fragment.node) else { continue };
                self.draw_inline_fragment(scene, node, fragment, line_metrics.baseline, line_run, cb_width, base, turn, vertical);
            }
        }
    }

    fn draw_inline_fragment(
        &self,
        scene: &mut impl PaintScene,
        node: &Node,
        fragment: &Fragment,
        line_baseline: f32,
        line_run: Option<(f32, f32, f32, f32)>,
        cb_width: Option<f32>,
        base: Affine,
        turn: Affine,
        vertical: Option<blitz_dom::VerticalLines>,
    ) {
        let scale = self.scale as f32;
        let (_, mut border, mut padding, _) = node.inline_box_insets(cb_width);
        let (baseline, ascent, descent) = match fragment.own_metrics.or(fragment.any_metrics) {
            Some(metrics) => metrics,
            // An empty box: its strut, from a run on the line scaled to the box's font size.
            None => {
                let size = node.primary_styles().map_or(16.0, |s| s.get_font().font_size.used_size.0.px()) * scale;
                match line_run {
                    Some((_, ascent, descent, run_size)) if run_size > 0.0 => {
                        (line_baseline, ascent * size / run_size, descent * size / run_size)
                    }
                    _ => (line_baseline, size * 0.8, size * 0.2),
                }
            }
        };
        // Box edges are snapped to device pixels, as block boxes are (text keeps its subpixel
        // position).
        let transform = match vertical {
            Some(_) => base,
            None => base * turn,
        };
        let offset = transform.translation();
        let snap = |v: f32, o: f64| snap_to_device(v as f64, o) as f32;
        let x0 = fragment.left.unwrap_or(fragment.x0);
        let x1 = fragment.right.unwrap_or(fragment.x1);
        // Sides without their edge on this line are sliced off.
        if fragment.left.is_none() {
            border.left = 0.0;
            padding.left = 0.0;
        }
        if fragment.right.is_none() {
            border.right = 0.0;
            padding.right = 0.0;
        }
        let top = baseline - ascent - (padding.top + border.top) * scale;
        let bottom = baseline + descent + (padding.bottom + border.bottom) * scale;
        let (x0, top, x1, bottom) = match vertical {
            None => (x0, top, x1, bottom),
            Some(vertical) => {
                border = vertical.physical_rect(border);
                padding = vertical.physical_rect(padding);
                let r = turn.transform_rect_bbox(kurbo::Rect::new(x0 as f64, top as f64, x1 as f64, bottom as f64));
                (r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32)
            }
        };
        let (x0, x1) = (snap(x0, offset.x), snap(x1, offset.x));
        let (top, bottom) = (snap(top, offset.y), snap(bottom, offset.y));
        let layout = Layout {
            size: taffy::Size {
                width: ((x1 - x0) / scale).max(0.0),
                height: ((bottom - top) / scale).max(0.0),
            },
            border,
            padding,
            ..Layout::new()
        };
        let transform = transform * Affine::translate((x0 as f64, top as f64));
        let cx = self.context.element_cx(node, layout, transform, None);
        cx.draw_background(scene);
        cx.draw_border(scene);
        // ponytail: a ring per line, not one around all the lines of the box.
        cx.draw_outline(scene);
    }
}
