use blitz_traits::node_id::NodeId;
use markup5ever::local_name;
use parley::{FloatedBox, FontContext, InlineBox, LayoutContext, WhiteSpaceCollapse};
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
    build_inline_children(&mut builder, boxes, nodes, root_node, first_letter);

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
    text_layout.block_ellipsis_marker = marker(style.filter(|style| line_clamp(style).is_some()).and_then(|style| {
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
        first_letter: Option<FirstLetter>,
    ) {
        if let Some(before_id) = node.before() {
            build_inline_layout_recursive(builder, boxes, nodes, before_id, first_letter);
        }
        for &child_id in node.children.iter() {
            build_inline_layout_recursive(builder, boxes, nodes, child_id, first_letter);
        }
        if let Some(after_id) = node.after() {
            build_inline_layout_recursive(builder, boxes, nodes, after_id, first_letter);
        }
    }

    fn build_inline_layout_recursive(
        builder: &mut Builder,
        boxes: &mut Vec<InlineLayoutBox>,
        nodes: &crate::NodeTree,
        node_id: NodeId,
        first_letter: Option<FirstLetter>,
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
                        build_inline_children(builder, boxes, nodes, node, first_letter);
                        builder.pop_span();
                    }
                    (DisplayOutside::Inline, DisplayInside::Flow)
                        if !is_inline_box_element(tag_name) =>
                    {
                        if *tag_name == local_name!("br") {
                            // TODO: update span id for br spans
                            builder.push_line_break(node_id);
                        } else if node.before().is_some()
                            || !node.children.is_empty()
                            || node.after().is_some()
                        {
                            let style = style
                                .map(|s| stylo_to_parley::style(node.id, s))
                                .unwrap_or_else(|| parley::TextStyle {
                                    white_space_collapse: WhiteSpaceCollapse::Collapse,
                                    ..Default::default()
                                });
                            builder.push_span(style, text_transform);
                            build_inline_children(builder, boxes, nodes, node, first_letter);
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
                let split = first_letter
                    .filter(|f| f.text == node_id)
                    .and_then(|f| Some((f.pe, data.content.get(f.len as usize..)?)));
                match split {
                    Some((pe, rest)) => {
                        build_inline_layout_recursive(builder, boxes, nodes, pe, None);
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
