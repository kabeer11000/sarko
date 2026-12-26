use blitz_traits::node_id::NodeId;
use markup5ever::local_name;
use parley::{
    FloatedBox, FontContext, InlineBox, InlineBoxKind, LayoutContext, WhiteSpaceCollapse,
};
use style::{
    computed_values::position::T as PositionProperty,
    values::{
        computed::{Display, Float},
        specified::box_::{DisplayInside, DisplayOutside},
    },
};
use stylo_taffy::CopyStyleGetters;

use crate::{
    NodeData,
    node::NodeFlags,
    layout::list::BULLET_FONT_FAMILY,
    layout::replaced::is_inline_box_element,
    node::{
        FirstLetter, InlineLayoutBox, InlineLayoutBoxKind, ListItemLayout, ListItemLayoutPosition, Marker,
        TextBrush, TextLayout,
    },
    text::parley::stylo_to_parley,
};
use parley_web::{CaseTransform, InlineBuilder, InlineBuilderScratch};

type Builder<'a> = InlineBuilder<'a, TextBrush, NodeId>;

/// sarko patch: the `ellipsis` of `text-overflow` and `block-ellipsis`
const ELLIPSIS: &str = "\u{2026}";

impl crate::Node {
    /// sarko patch: the margin, border and padding (CSS px) of this inline box, percentages
    /// resolved against `cb_width` (the containing block width), and whether it is right-to-left
    /// (its inline-start edge is on the right). Also used to paint inline boxes (blitz-paint).
    pub fn inline_box_insets(
        &self,
        cb_width: Option<f32>,
    ) -> (taffy::Rect<f32>, taffy::Rect<f32>, taffy::Rect<f32>, bool) {
        use taffy::{CoreStyle as _, ResolveOrZero as _};
        let mut style = self.layout_style();
        // sarko patch: the edges of a split inline belong to its line fragments
        style.flags.remove(stylo_taffy::StyleFlags::IS_SPLIT_INLINE);
        let resolve = crate::layout::resolve_calc_value;
        (
            style.margin().resolve_or_zero(cb_width, resolve),
            style.border().resolve_or_zero(cb_width, resolve),
            style.padding().resolve_or_zero(cb_width, resolve),
            self.inline_flow_is_rtl(),
        )
    }

    /// sarko patch: whether the inline content around this inline box runs right to left, which
    /// decides on which physical side its first (start) and last (end) edges sit: its own
    /// direction when it opens a bidi embedding or isolate, else that of the box around it.
    /// ponytail: the edges of a box split across lines stay with the first and last fragments
    /// in logical order even where CSS puts them by the box's own direction.
    fn inline_flow_is_rtl(&self) -> bool {
        use style::computed_values::{direction::T as Direction, unicode_bidi::T as UnicodeBidi};
        let mut node = self;
        loop {
            let Some(style) = node.primary_styles() else { return false };
            let display = style.get_box().display;
            let inline = display.outside() == DisplayOutside::Inline
                && display.inside() == DisplayInside::Flow;
            if !inline || style.get_text().unicode_bidi != UnicodeBidi::Normal {
                return style.get_inherited_box().direction == Direction::Rtl;
            }
            match node.parent.map(|p| node.with(p)) {
                Some(parent) => node = parent,
                None => return style.get_inherited_box().direction == Direction::Rtl,
            }
        }
    }
}

/// sarko patch: the inline-start and inline-end edges (margin, border and padding, in CSS px) of
/// the inline box `node`, percentages resolved against `cb_width` (the containing block width).
pub(crate) fn inline_edges(node: &crate::Node, cb_width: Option<f32>) -> (f32, f32) {
    let (margin, border, padding, rtl) = node.inline_box_insets(cb_width);
    let left = margin.left + border.left + padding.left;
    let right = margin.right + border.right + padding.right;
    if rtl { (right, left) } else { (left, right) }
}

/// sarko patch: if `ibox` is an inline box edge, size it (its margin, border and padding along
/// the line, `cb_width` resolving percentages, no height) and return true.
pub(crate) fn size_edge_box(
    ibox: &mut InlineBox,
    nodes: &crate::NodeTree,
    cb_width: Option<f32>,
    scale: f32,
) -> bool {
    if ibox.kind == InlineBoxKind::Atomic {
        return false;
    }
    let (start, end) = inline_edges(&nodes[NodeId::from_u64(ibox.id)], cb_width);
    let width = match ibox.kind {
        InlineBoxKind::StartEdge => start,
        _ => end,
    };
    // ponytail: negative edges (negative margins) count as 0: the greedy line breaker would
    // otherwise wrap before an end edge that pulls content back.
    ibox.width = width.max(0.0) * scale;
    ibox.height = 0.0;
    ibox.baseline = None;
    true
}

/// sarko patch: what the inline builder passes down the tree.
#[derive(Clone, Copy)]
struct Ctx {
    /// The `::first-letter` box (layout/first_letter.rs).
    first_letter: Option<FirstLetter>,
    /// Whether inline boxes get edges (`inline_edges`).
    edges: bool,
}

/// sarko patch: an inline box edge for parley (sized at layout, `inline_edges`).
fn edge_box(node_id: NodeId, kind: InlineBoxKind) -> InlineBox {
    InlineBox {
        id: node_id.as_u64(),
        index: 0,
        width: 0.0,
        height: 0.0,
        baseline: None,
        vertical_align: Default::default(),
        kind,
    }
}

/// sarko patch: CSS Overflow 4 `line-clamp` of a block container: `Some((max lines, auto))`, where
/// `auto` also clamps at the lines that fit its block size. `-webkit-line-clamp` (the legacy
/// syntax) applies only to `display: -webkit-box; -webkit-box-orient: vertical` boxes.
pub(crate) fn line_clamp(style: &style::properties::ComputedValues) -> Option<(Option<usize>, bool)> {
    use style::values::generics::{Optional, box_::MaxLinesKeyword};
    let clamp = &style.get_box().line_clamp;
    let legacy_box = || {
        style.clone_display().inside() == DisplayInside::WebkitBox
            && style.get_box()._moz_box_orient == style::values::computed::BoxOrient::Vertical
    };
    if clamp.max_lines.is_none() || (clamp.webkit_legacy && !legacy_box()) {
        return None;
    }
    let lines = match &clamp.max_lines.lines {
        Optional::Some(lines) => Some(lines.0.max(1) as usize),
        Optional::None => None,
    };
    Some((lines, clamp.max_lines.kw == MaxLinesKeyword::Auto))
}

pub(crate) fn build_inline_layout_into(
    nodes: &crate::NodeTree,
    layout_ctx: &mut LayoutContext<TextBrush>,
    font_ctx: &mut FontContext,
    inline_scratch: &mut InlineBuilderScratch,
    text_layout: &mut TextLayout,
    scale: f32,
    inline_context_root_node_id: NodeId,
    edges_enabled: bool,
) {
    // Get the inline context's root node's text styles
    let root_node = &nodes[inline_context_root_node_id];
    let root_node_style = root_node.primary_styles().or_else(|| {
        root_node
            .parent
            .and_then(|parent_id| nodes[parent_id].primary_styles())
    });

    let parley_style = root_node_style
        .as_ref()
        .map(|s| stylo_to_parley::style(inline_context_root_node_id, s))
        .unwrap_or_else(|| parley::TextStyle {
            white_space_collapse: WhiteSpaceCollapse::Collapse,
            ..Default::default()
        });

    let text_transform = root_node_style
        .as_deref()
        .map(|s| stylo_to_parley::case_transform(s))
        .unwrap_or(CaseTransform::NONE);

    let runs = layout_ctx.style_run_builder(font_ctx, scale, true);
    let mut builder = InlineBuilder::new(
        runs,
        inline_scratch,
        parley_style,
        text_transform,
        std::mem::take(&mut text_layout.text),
    );
    if let Some(style) = root_node_style.as_deref() {
        builder.set_base_direction(stylo_to_parley::base_direction(
            style.clone_direction(),
            style.clone_unicode_bidi(),
        ));
    }

    // Render position-inside list items
    if let Some(ListItemLayout {
        marker,
        position: ListItemLayoutPosition::Inside,
        ..
    }) = root_node
        .element_data()
        .and_then(|el| el.list_item_data.as_deref())
    {
        match marker {
            // Bullet glyphs live in the bundled bullet font. The position-outside
            // path already asks for it; without the same span here a marker like
            // disclosure-closed (U+25B8) falls back to the element's own font and
            // renders as a missing glyph.
            Marker::Char(char) => {
                builder.push_modified_span(
                    [parley::StyleProperty::FontFamily(BULLET_FONT_FAMILY.into())],
                    CaseTransform::NONE,
                );
                builder.push_generated_text(inline_context_root_node_id, &format!("{char} "));
                builder.pop_span();
            }
            Marker::String(str) => builder.push_generated_text(inline_context_root_node_id, str),
        }
    };
    // The marker is a separate box, so words in the content don't continue from it.
    builder.push_word_boundary();
    let boxes = &mut text_layout.boxes;
    boxes.clear();

    // sarko patch: the `::first-letter` box (layout/first_letter.rs)
    let first_letter = root_node
        .element_data()
        .and_then(|el| el.first_letter.as_deref().copied());
    // sarko patch: inline box edges, unless the document had a context where bidi reordering
    // would move them (resolve.rs). Without them the old rendering applies (innermost background
    // per run, blitz-paint text/parley.rs).
    text_layout.has_inline_edges = edges_enabled;
    let ctx = Ctx {
        first_letter,
        edges: edges_enabled,
    };
    // sarko patch: the lines of an anonymous block of a split inline are inside that inline (and
    // the split inlines around it): open their spans, with the start edge on the first fragment
    // and the end edge on the last.
    let mut split: smallvec::SmallVec<[(NodeId, bool, bool); 4]> = Default::default();
    if root_node.is_anonymous() {
        let mut outer = root_node.parent;
        let (mut first, mut last) = (
            !root_node.flags.contains(NodeFlags::SPLIT_END_EDGE),
            !root_node.flags.contains(NodeFlags::SPLIT_START_EDGE),
        );
        let empty = root_node.children.is_empty();
        let (mut head, mut tail) = (root_node.children.first().copied(), root_node.children.last().copied());
        while let Some(id) = outer.filter(|&id| nodes[id].is_split_inline()) {
            let node = &nodes[id];
            let mut content = node
                .before()
                .into_iter()
                .chain(node.children.iter().copied())
                .chain(node.after())
                .filter(|&c| !matches!(nodes[c].data, NodeData::Comment { .. }) && !nodes[c].is_whitespace_node());
            let start = content.next();
            let end = content.next_back().or(start);
            // Leading and trailing whitespace of this anonymous block is not content.
            if !empty {
                first &= start == head || root_node.children.iter().any(|&c| Some(c) == start);
                last &= end == tail || root_node.children.iter().any(|&c| Some(c) == end);
            }
            split.push((id, first, last));
            (head, tail) = (Some(id), Some(id));
            outer = node.parent;
        }
    }
    for &(id, first, _) in split.iter().rev() {
        let node = &nodes[id];
        let style = node.primary_styles();
        let Some(style) = style.as_deref() else { continue };
        builder.push_span(stylo_to_parley::style(id, style), stylo_to_parley::case_transform(style));
        if first && ctx.edges && inline_edges(node, Some(1.0e6)).0 != 0.0 {
            builder.push_edge(edge_box(id, InlineBoxKind::StartEdge));
        }
    }
    build_inline_children(&mut builder, boxes, nodes, root_node, ctx);
    for &(id, _, last) in split.iter() {
        let node = &nodes[id];
        if node.primary_styles().is_none() {
            continue;
        }
        if last && ctx.edges && inline_edges(node, Some(1.0e6)).1 != 0.0 {
            builder.push_edge(edge_box(id, InlineBoxKind::EndEdge));
        }
        builder.pop_span();
    }

    let (text, offset_map) = builder.build_into(&mut text_layout.layout);
    text_layout.text = text;
    text_layout.offset_map = offset_map;

    // sarko patch: the `text-overflow` end marker and the `line-clamp` block ellipsis, laid out in
    // the container's own style (an anonymous block's lines belong to its parent block container)
    let marker_style = match root_node.is_anonymous() {
        true => root_node.parent.and_then(|parent| nodes[parent].primary_styles()),
        false => root_node_style,
    };
    let mut marker = |text: Option<&str>| {
        let (text, style) = (text?, marker_style.as_deref()?);
        let runs = layout_ctx.style_run_builder(font_ctx, scale, true);
        let mut builder = InlineBuilder::new(
            runs,
            inline_scratch,
            stylo_to_parley::style(inline_context_root_node_id, style),
            CaseTransform::NONE,
            String::new(),
        );
        builder.push_generated_text(inline_context_root_node_id, text);
        let mut layout = parley::Layout::new();
        builder.build_into(&mut layout);
        layout.break_all_lines(None);
        Some(Box::new(layout))
    };
    let style = marker_style.as_deref();
    text_layout.text_overflow_marker = marker(style.and_then(|style| {
        use style::values::specified::text::TextOverflowSide;
        match &style.get_text().text_overflow.second {
            TextOverflowSide::Clip => None,
            TextOverflowSide::Ellipsis => Some(ELLIPSIS),
            TextOverflowSide::String(text) => Some(text.as_ref()),
        }
    }));
    // The clamp may be an ancestor's (layout/clamp.rs)
    let clamping = std::iter::successors(Some(root_node), |node| node.parent.map(|id| &nodes[id]))
        .find_map(|node| node.primary_styles().filter(|style| line_clamp(style).is_some()));
    text_layout.block_ellipsis_marker = marker(clamping.as_deref().and_then(|style| {
        use style::values::generics::box_::BlockEllipsis;
        match &style.get_box().line_clamp.block_ellipsis {
            BlockEllipsis::NoEllipsis => None,
            BlockEllipsis::Ellipsis => Some(ELLIPSIS),
            BlockEllipsis::String(text) => Some(text.as_ref()),
        }
    }));
    return;

    fn build_inline_children(
        builder: &mut Builder,
        boxes: &mut Vec<InlineLayoutBox>,
        nodes: &crate::NodeTree,
        node: &crate::Node,
        ctx: Ctx,
    ) {
        if let Some(before_id) = node.before() {
            build_inline_layout_recursive(builder, boxes, nodes, before_id, ctx);
        }
        for &child_id in node.children.iter() {
            build_inline_layout_recursive(builder, boxes, nodes, child_id, ctx);
        }
        if let Some(after_id) = node.after() {
            build_inline_layout_recursive(builder, boxes, nodes, after_id, ctx);
        }
    }

    fn build_inline_layout_recursive(
        builder: &mut Builder,
        boxes: &mut Vec<InlineLayoutBox>,
        nodes: &crate::NodeTree,
        node_id: NodeId,
        ctx: Ctx,
    ) {
        let node = &nodes[node_id];

        let style = node.primary_styles();
        let style = style.as_ref();

        let text_transform = style
            .map(|s| stylo_to_parley::case_transform(s))
            .unwrap_or(CaseTransform::NONE);

        match &node.data {
            NodeData::Element(element_data) | NodeData::AnonymousBlock(element_data) => {
                // if the input type is hidden, hide it
                if *element_data.name.local == *"input" {
                    if let Some("hidden") = element_data.attr(local_name!("type")) {
                        return;
                    }
                }

                let display = node.display_style().unwrap_or(Display::inline());
                let tag_name = &element_data.name.local;
                match (display.outside(), display.inside()) {
                    (DisplayOutside::None, DisplayInside::None) => {}
                    (DisplayOutside::None, DisplayInside::Contents) => {
                        let properties = style.map(|s| {
                            [
                                parley::StyleProperty::WhiteSpaceCollapse(
                                    stylo_to_parley::white_space_collapse(
                                        s.clone_white_space_collapse(),
                                    ),
                                ),
                                parley::StyleProperty::TextWrapMode(
                                    stylo_to_parley::text_wrap_mode(s.clone_text_wrap_mode()),
                                ),
                                parley::StyleProperty::CollapsedSpace(
                                    stylo_to_parley::collapsed_space(s.clone_text_transform()),
                                ),
                            ]
                        });
                        builder
                            .push_modified_span(properties.into_iter().flatten(), text_transform);
                        build_inline_children(builder, boxes, nodes, node, ctx);
                        builder.pop_span();
                    }
                    (DisplayOutside::Inline, DisplayInside::Flow)
                        if !is_inline_box_element(element_data) =>
                    {
                        // sarko patch: edges (margin, border, padding) take up space in the line.
                        // Any percentage counts as an edge here; it is resolved at layout.
                        let (start_edge, end_edge) = match *tag_name == local_name!("br") || !ctx.edges {
                            true => (0.0, 0.0),
                            false => inline_edges(node, Some(1.0e6)),
                        };
                        if *tag_name == local_name!("br") {
                            // TODO: update span id for br spans
                            builder.push_line_break(node_id);
                        } else if node.before().is_some()
                            || !node.children.is_empty()
                            || node.after().is_some()
                            || start_edge != 0.0
                            || end_edge != 0.0
                        {
                            let style = style
                                .map(|s| stylo_to_parley::style(node.id, s))
                                .unwrap_or_else(|| parley::TextStyle {
                                    white_space_collapse: WhiteSpaceCollapse::Collapse,
                                    ..Default::default()
                                });
                            builder.push_span(style, text_transform);
                            if start_edge != 0.0 {
                                builder.push_edge(edge_box(node_id, InlineBoxKind::StartEdge));
                            }
                            build_inline_children(builder, boxes, nodes, node, ctx);
                            if end_edge != 0.0 {
                                builder.push_edge(edge_box(node_id, InlineBoxKind::EndEdge));
                            }
                            builder.pop_span();
                        }
                    }
                    (_, _) => {
                        let position = style
                            .map(|s| s.clone_position())
                            .unwrap_or(PositionProperty::Static);
                        let float = style.map(|s| s.clone_float()).unwrap_or(Float::None);
                        let (kind, text_index) = if position.is_absolutely_positioned() {
                            (
                                InlineLayoutBoxKind::Absolute,
                                builder.push_out_of_flow_box(node_id),
                            )
                        } else if cfg!(feature = "floats") && float.is_floating() {
                            let floated_box = FloatedBox {
                                id: node_id.as_u64(),
                                index: 0,
                            };
                            (
                                InlineLayoutBoxKind::Floated,
                                builder.push_floated_box(node_id, floated_box),
                            )
                        } else {
                            let inline_box = InlineBox {
                                id: node_id.as_u64(),
                                index: 0,
                                width: 0.0,
                                height: 0.0,
                                baseline: None,
                                vertical_align: style
                                    .map(|s| stylo_to_parley::vertical_align(s))
                                    .unwrap_or_default(),
                                kind: InlineBoxKind::Atomic,
                            };
                            (
                                InlineLayoutBoxKind::Inline,
                                builder.push_inline_box(node_id, inline_box),
                            )
                        };
                        boxes.push(InlineLayoutBox {
                            node_id,
                            text_index,
                            kind,
                        });
                    }
                };
            }
            NodeData::Text(data) => {
                let split = ctx
                    .first_letter
                    .filter(|f| f.text == node_id)
                    .and_then(|f| Some((f.pe, data.content.get(f.len as usize..)?)));
                match split {
                    Some((pe, rest)) => {
                        build_inline_layout_recursive(builder, boxes, nodes, pe, Ctx { first_letter: None, ..ctx });
                        builder.push_text(node_id, rest);
                    }
                    None => builder.push_text(node_id, &data.content),
                }
            }
            NodeData::Comment { .. } => {
                // node.remove_damage(CONSTRUCT_DESCENDENT | CONSTRUCT_FC | CONSTRUCT_BOX);
            }
            NodeData::Document(_) => unreachable!(),
        }
    }
}
