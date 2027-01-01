//! sarko patch: the height a flex or grid container gets from its width through `aspect-ratio`
//! <https://www.w3.org/TR/css-sizing-4/#aspect-ratio-automatic>

use crate::tree::{LayoutInput, LayoutOutput, RunMode, SizingMode};
use crate::util::{MaybeMath, MaybeResolve, ResolveOrZero};
use crate::{BoxSizing, CalcHandle, CoreStyle, RequestedAxis, Size};

/// The border-box height `aspect-ratio` gives a box
#[derive(Clone, Copy)]
pub(crate) struct RatioHeight {
    pub height: f32,
    /// The automatic minimum size applies: the box is as tall as its contents, up to this height
    pub floor_limit: Option<f32>,
}

impl RatioHeight {
    /// For a box whose parent decided its width (as of a stretched block-level box) and whose own
    /// height is automatic; `None` when the ratio does not decide the height
    pub(crate) fn of(
        style: &impl CoreStyle,
        inputs: &LayoutInput,
        calc: impl Fn(CalcHandle, f32) -> f32,
    ) -> Option<Self> {
        let ratio = style.aspect_ratio()?;
        let Size { width: Some(width), height: None } = inputs.known_dimensions else { return None };
        let only_width = inputs.run_mode == RunMode::ComputeSize && inputs.axis == RequestedAxis::Horizontal;
        let parent_size = inputs.parent_size;
        if only_width
            || inputs.sizing_mode == SizingMode::ContentSize
            || style.size().maybe_resolve(parent_size, &calc).height.is_some()
        {
            return None;
        }
        let edges = (style.padding().resolve_or_zero(parent_size.width, &calc)
            + style.border().resolve_or_zero(parent_size.width, &calc))
        .sum_axes();
        // The ratio is that of the box `box-sizing` names
        let outside = if style.box_sizing() == BoxSizing::ContentBox { edges } else { Size::ZERO };
        let min = style.min_size().maybe_resolve(parent_size, &calc).height.maybe_add(outside.height);
        let max = style.max_size().maybe_resolve(parent_size, &calc).height.maybe_add(outside.height);
        let height = (width - outside.width).max(0.0) / ratio + outside.height;
        let floored = style.min_size().height.is_auto() && !style.overflow().y.is_scroll_container();
        Some(Self {
            height: height.maybe_clamp(min, max).max(edges.height),
            floor_limit: floored.then(|| max.unwrap_or(f32::INFINITY)),
        })
    }

    /// Lay the box out (`layout`) at this height
    pub(crate) fn lay_out(
        self,
        inputs: LayoutInput,
        mut layout: impl FnMut(LayoutInput) -> LayoutOutput,
    ) -> LayoutOutput {
        let mut height = self.height;
        if let Some(limit) = self.floor_limit {
            // `ContentSize`: as tall as the contents are, the ratio aside
            let measure =
                LayoutInput { run_mode: RunMode::ComputeSize, sizing_mode: SizingMode::ContentSize, ..inputs };
            height = height.max(layout(measure).size.height.min(limit));
        }
        let mut inputs = inputs;
        inputs.known_dimensions.height = Some(height);
        inputs.known_dimensions_are_definite.height = true;
        layout(inputs)
    }
}
