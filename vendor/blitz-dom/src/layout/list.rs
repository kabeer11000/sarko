use blitz_traits::node_id::NodeId;
use parley::FontFamily;
use parley_web::{CaseTransform, InlineBuilder};
use style::computed_values::list_style_type::T as ListStyleType;
use style::computed_values::list_style_position::T as ListStylePosition;
use stylo_taffy::CopyStyleGetters;

use crate::{
    BaseDocument,
    node::{ListItemLayout, ListItemLayoutPosition, Marker},
    text::parley::stylo_to_parley,
};

pub(super) const BULLET_FONT_FAMILY: &str = "Bullet, monospace, sans-serif";

/// sarko patch: set the list item data of `node_id` from the marker the counter walk
/// (layout/counters.rs) computed for it; clears it for anything else.
pub(super) fn set_list_item_marker(doc: &mut BaseDocument, node_id: NodeId) {
    let marker = doc.scratch.counters.markers.get(&node_id).cloned().flatten();
    let layout = marker.map(|marker| list_item_layout(doc, node_id, marker));
    if let Some(element_data) = doc.nodes[node_id].element_data_mut() {
        element_data.list_item_data = layout.map(Box::new);
    }
}

fn list_item_layout(doc: &mut BaseDocument, child_id: NodeId, marker: Marker) -> ListItemLayout {
    let node = &doc.nodes[child_id];
    let styles = node.primary_styles().unwrap().clone();
    let list_style_type = styles.get_list_style_type();
    let list_style_position = styles.clone_list_style_position();

    let mut strut_baseline = 0.0;
    let position = match list_style_position {
        ListStylePosition::Inside => ListItemLayoutPosition::Inside,
        ListStylePosition::Outside => {
            let mut parley_style = stylo_to_parley::style(child_id, &styles);
            // The UA stylesheet gives `::marker` `white-space: pre` (CSS Lists 3
            // §3.1). Without it the builder collapses the trailing space of
            // "1. " away and an outside marker ends flush against the item text.
            parley_style.white_space_collapse = parley::WhiteSpaceCollapse::Preserve;

            let mut font_ctx = doc.font_ctx.lock().unwrap();
            let runs = doc.layout_ctx.style_run_builder(&mut font_ctx, doc.viewport.scale(), true);
            let mut strut = InlineBuilder::new(runs, &mut doc.inline_scratch, parley_style.clone(), CaseTransform::NONE, String::new());
            strut.push_generated_text(child_id, "x");
            let mut strut_layout = parley::Layout::<crate::node::TextBrush>::new();
            strut.build_into(&mut strut_layout);
            strut_layout.break_all_lines(None);
            strut_baseline = strut_layout.lines().next().map_or(0.0, |line| line.metrics().baseline);

            if let Some(font_family) = font_for_bullet_style(list_style_type) {
                parley_style.font_family = font_family;
            }

            let runs = doc
                .layout_ctx
                .style_run_builder(&mut font_ctx, doc.viewport.scale(), true);
            let mut builder = InlineBuilder::new(
                runs,
                &mut doc.inline_scratch,
                parley_style,
                CaseTransform::NONE,
                String::new(),
            );
            match &marker {
                Marker::Char(char) => {
                    let mut buf = [0u8; 4];
                    builder.push_generated_text(child_id, char.encode_utf8(&mut buf));
                }
                Marker::String(str) => builder.push_generated_text(child_id, str),
            };

            let mut layout = parley::Layout::new();
            builder.build_into(&mut layout);
            let width = layout.calculate_content_widths().max;
            layout.break_all_lines(Some(width));

            ListItemLayoutPosition::Outside(Box::new(layout))
        }
    };

    ListItemLayout {
        marker,
        position,
        content_box_subpixel_offset: taffy::Point::ZERO,
        strut_baseline,
    }
}

// Override the font to our specific bullet font when rendering bullets
fn font_for_bullet_style(list_style_type: &ListStyleType) -> Option<FontFamily<'static>> {
    if list_style_type.0.is_bullet() {
        return Some(BULLET_FONT_FAMILY.into());
    }

    None
}
