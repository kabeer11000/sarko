//! sarko patch: table captions. Each is laid out at the grid's width, stacked above the grid
//! (below it with `caption-side: bottom`); the table's height includes them.

use style::computed_values::caption_side::T as CaptionSide;
use taffy::{LayoutInput, LayoutOutput, LayoutPartialTree as _, ResolveOrZero, RunMode};

use crate::layout::{LayoutPassState, resolve_calc_value};

use super::table::TableContext;

/// The widest min-content margin box among the captions: a table is at least this wide
pub(crate) fn captions_min_width(
    doc: &mut LayoutPassState<'_>,
    context: &TableContext,
    inputs: LayoutInput,
) -> f32 {
    let mut min_width = 0f32;
    for &caption in &context.captions {
        let Some(styles) = doc.nodes[caption].primary_styles() else {
            continue;
        };
        let style = stylo_taffy::to_taffy_style(&styles);
        drop(styles);
        let margin = style
            .margin
            .resolve_or_zero(inputs.parent_size.width, resolve_calc_value);
        let mut child_inputs = inputs;
        child_inputs.run_mode = RunMode::ComputeSize;
        child_inputs.known_dimensions = taffy::Size::NONE;
        child_inputs.available_space = taffy::Size {
            width: taffy::AvailableSpace::MinContent,
            height: taffy::AvailableSpace::MaxContent,
        };
        let child = doc.compute_child_layout(crate::taffy_node_id(caption), child_inputs);
        min_width = min_width.max(child.size.width + margin.left + margin.right);
    }
    min_width
}

/// Lay out the captions of the table whose grid came out as `output`: move the cells below the
/// top captions and add the captions' height to the table's.
pub(crate) fn layout_captions(
    doc: &mut LayoutPassState<'_>,
    context: &TableContext,
    inputs: LayoutInput,
    output: &mut LayoutOutput,
) {
    let width = output.size.width;
    let perform = inputs.run_mode == RunMode::PerformLayout;
    let (mut top, mut bottom) = (0.0, 0.0);
    for side in [CaptionSide::Top, CaptionSide::Bottom] {
        for (index, &caption) in context.captions.iter().enumerate() {
            let Some(styles) = doc.nodes[caption].primary_styles() else {
                continue;
            };
            if styles.slow_clone_caption_side() != side {
                continue;
            }
            let style = stylo_taffy::to_taffy_style(&styles);
            drop(styles);
            let margin = style.margin.resolve_or_zero(Some(width), resolve_calc_value);
            let caption_width = (width - margin.left - margin.right).max(0.0);
            let node_id = crate::taffy_node_id(caption);
            let mut child_inputs = inputs;
            child_inputs.known_dimensions = taffy::Size {
                width: Some(caption_width),
                height: None,
            };
            child_inputs.parent_size = taffy::Size {
                width: Some(width),
                height: None,
            };
            child_inputs.available_space = taffy::Size {
                width: taffy::AvailableSpace::Definite(caption_width),
                height: taffy::AvailableSpace::MaxContent,
            };
            let child = doc.compute_child_layout(node_id, child_inputs);
            let y = match side {
                CaptionSide::Top => top,
                CaptionSide::Bottom => output.size.height + bottom,
            } + margin.top;
            if perform {
                let mut layout = taffy::Layout::with_order((context.cells.len() + index) as u32);
                layout.location = taffy::Point { x: margin.left, y };
                layout.size = child.size;
                layout.padding = style.padding.resolve_or_zero(Some(width), resolve_calc_value);
                layout.border = style.border.resolve_or_zero(Some(width), resolve_calc_value);
                layout.margin = margin;
                layout.scrollable_overflow_rect = child.scrollable_overflow_rect;
                doc.set_unrounded_layout(node_id, &layout);
            }
            let outer = margin.top + child.size.height + margin.bottom;
            match side {
                CaptionSide::Top => top += outer,
                CaptionSide::Bottom => bottom += outer,
            }
        }
    }
    if perform {
        if top > 0.0 {
            // The grid was just laid out, so the offset does not accumulate
            for cell in &context.cells {
                let node_id = crate::taffy_node_id(cell.node_id);
                let mut layout = *doc.node_from_id_mut(node_id).unrounded_layout_mut();
                layout.location.y += top;
                doc.set_unrounded_layout(node_id, &layout);
            }
        }
        *context.caption_inset.borrow_mut() = (top, bottom);
    }
    output.size.height += top + bottom;
}
