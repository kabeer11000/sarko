//! sarko patch: CSS multi-column layout (css-multicol-1, the fragmentation rules of css-break-3).
//!
//! The box lays its content out once, as a single column-wide flow (ordinary block or inline
//! layout), then cuts that flow into column-high slices. Descendant layouts stay in flow
//! coordinates; [`Multicol::frags`] maps each slice to where it is painted and hit. Child
//! layout is therefore the ordinary cached layout, so an incremental relayout cannot differ
//! from a fresh one.
//!
//! Not done: `column-span: all` below the first level, `column-height`/`column-wrap`,
//! `box-decoration-break: clone`, static positions of absolutely positioned boxes (they stay
//! in flow coordinates), percentage heights of children against the multicol box's height.

use crate::NodeId;
use crate::layout::replaced::is_replaced;
use crate::layout::{LayoutPassState, resolve_calc_value};
use style::values::computed::{
    BreakBetween, BreakWithin, CSSPixelLength, ColumnCount, ColumnFill, ColumnSpan, Overflow,
};
use style::values::generics::length::{LengthPercentageOrAuto, LengthPercentageOrNormal};
use taffy::{
    AvailableSpace, CoreStyle as _, LayoutInput, LayoutOutput, LayoutPartialTree as _, MaybeMath as _,
    MaybeResolve as _, ResolveOrZero as _, RunMode, Size, SizingMode, compute_block_layout,
};

/// Stands for "unbounded" in fragment edges.
const FAR: f32 = 1e7;
const EPS: f32 = 0.01;

/// A slice of the flow and where it goes. All in CSS px relative to the multicol border box.
#[derive(Debug, Clone, Copy)]
pub struct Fragment {
    /// Flow range.
    pub start: f32,
    pub end: f32,
    /// Flow position to painted position.
    pub dx: f32,
    pub dy: f32,
    /// Painted inline range this slice answers hit tests for.
    pub x0: f32,
    pub x1: f32,
}

#[derive(Debug, Clone, Default)]
pub struct Multicol {
    /// In flow order.
    pub frags: Vec<Fragment>,
    /// Column rules between columns with content: (centre x, top, bottom).
    pub rules: Vec<(f32, f32, f32)>,
    /// Size of the border box including overflowing columns.
    pub extent: Size<f32>,
}

impl Multicol {
    fn fragment_of(&self, flow_y: f32) -> Option<&Fragment> {
        let index = self.frags.partition_point(|f| f.start <= flow_y + EPS);
        self.frags.get(index.saturating_sub(1))
    }

    /// The painted offset of a flow point.
    pub fn shift(&self, flow_y: f32) -> (f32, f32) {
        self.fragment_of(flow_y).map_or((0.0, 0.0), |f| (f.dx, f.dy))
    }

    /// The flow point painted at `(x, y)`.
    pub fn to_flow(&self, x: f32, y: f32) -> (f32, f32) {
        self.frags
            .iter()
            .find(|f| x >= f.x0 && x < f.x1 && y >= f.start + f.dy && y < f.end + f.dy)
            .map_or((x, y), |f| (x - f.dx, y - f.dy))
    }

    /// The painted bounds `(x0, y0, x1, y1)` of a flow rectangle which columns may split.
    pub fn painted_rect(&self, x: f32, y: f32, w: f32, h: f32) -> (f32, f32, f32, f32) {
        let mut out: Option<(f32, f32, f32, f32)> = None;
        for f in &self.frags {
            let top = y.max(f.start);
            let bottom = (y + h).min(f.end);
            if bottom < top || (bottom == top && h > 0.0) {
                continue;
            }
            let r = (x + f.dx, top + f.dy, x + w + f.dx, bottom + f.dy);
            out = Some(match out {
                None => r,
                Some(o) => (o.0.min(r.0), o.1.min(r.1), o.2.max(r.2), o.3.max(r.3)),
            });
        }
        out.unwrap_or_else(|| {
            let (dx, dy) = self.shift(y);
            (x + dx, y + dy, x + w + dx, y + h + dy)
        })
    }
}

/// Where the flow may and may not be cut. Ranges are flow `(top, bottom)`.
#[derive(Default)]
struct Breaks {
    /// Monolithic content: line boxes, replaced boxes, floats, ...
    solid: Vec<(f32, f32)>,
    /// Avoided breaks, relaxed when the range is taller than a column.
    soft: Vec<(f32, f32)>,
    forced: Vec<f32>,
    /// Margins between siblings, dropped at an unforced break.
    gaps: Vec<(f32, f32)>,
}

impl Breaks {
    /// Disjoint sorted ranges no column may cut, when avoided ranges taller than `h` are relaxed.
    fn unbreakable(&self, h: f32) -> Vec<(f32, f32)> {
        let mut all: Vec<(f32, f32)> = self.solid.clone();
        all.extend(self.soft.iter().filter(|r| r.1 - r.0 <= h + EPS));
        merge(all)
    }

    /// The columns `(start, end)` of the flow range `[start, end)` at column height `h`. `relax`
    /// cuts avoided ranges which are taller than a column (a column height which is imposed);
    /// balancing grows the columns instead.
    fn columns(&self, start: f32, end: f32, h: f32, relax: bool) -> Vec<(f32, f32)> {
        let h = h.max(1.0);
        let units = self.unbreakable(if relax { h } else { FAR });
        let mut columns = Vec::new();
        let mut at = start;
        while at < end - EPS && columns.len() < 1000 {
            let mut limit = at + h;
            let forced = self.forced.iter().copied().find(|&f| f > at + EPS && f <= limit + EPS && f < end - EPS);
            if let Some(f) = forced {
                limit = f;
            } else if limit >= end - EPS {
                columns.push((at, end));
                break;
            } else {
                let index = units.partition_point(|u| u.0 < limit - EPS);
                if let Some(&(a, b)) = index.checked_sub(1).and_then(|i| units.get(i))
                    && b > limit + EPS
                {
                    limit = if a > at + EPS { a } else { b };
                }
            }
            let gap = self.gaps.iter().find(|g| g.0 > at + EPS && g.0 <= limit + EPS && g.1 >= limit - EPS);
            let (column_end, next) = gap.map_or((limit, limit), |&(a, b)| (a, b));
            columns.push((at, column_end.min(end)));
            at = next.max(at + EPS);
        }
        columns
    }

    /// The smallest column height at which `[start, end)` fits `count` columns.
    fn balance(&self, start: f32, end: f32, count: usize) -> f32 {
        let tallest = |columns: &[(f32, f32)]| columns.iter().map(|c| c.1 - c.0).fold(0.0, f32::max);
        let (mut lo, mut hi) = (0.0f32, end - start);
        let mut best = self.columns(start, end, hi, false);
        if best.len() > count {
            return tallest(&best);
        }
        while hi - lo > 0.1 {
            let mid = (lo + hi) / 2.0;
            let columns = self.columns(start, end, mid, false);
            if columns.len() <= count {
                (hi, best) = (mid, columns);
            } else {
                lo = mid;
            }
        }
        tallest(&best)
    }
}

fn merge(mut ranges: Vec<(f32, f32)>) -> Vec<(f32, f32)> {
    ranges.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out: Vec<(f32, f32)> = Vec::with_capacity(ranges.len());
    for r in ranges {
        match out.last_mut() {
            Some(last) if r.0 < last.1 - EPS => last.1 = last.1.max(r.1),
            _ => out.push(r),
        }
    }
    out
}

/// The column properties of a box, resolved against nothing yet.
struct Columns {
    count: Option<usize>,
    width: Option<f32>,
    gap: Option<style::values::computed::LengthPercentage>,
    em: f32,
    fill_auto: bool,
    rtl: bool,
}

impl Columns {
    fn gap(&self, basis: f32) -> f32 {
        self.gap
            .as_ref()
            .map_or(self.em, |lp| lp.resolve(CSSPixelLength::new(basis)).px())
            .max(0.0)
    }

    /// The pseudo-algorithm of css-multicol-1 3.4: (number of columns, column width).
    fn used(&self, available: f32, gap: f32) -> (usize, f32) {
        let fitting = |w: f32| ((available + gap) / (w + gap)).floor().max(1.0) as usize;
        let n = match (self.count, self.width) {
            (Some(n), None) => n,
            (count, Some(w)) => fitting(w.max(1.0)).min(count.unwrap_or(usize::MAX)),
            (None, None) => 1,
        }
        .clamp(1, 1000);
        (n, ((available + gap) / n as f32 - gap).max(0.0))
    }
}

impl LayoutPassState<'_> {
    pub(crate) fn compute_multicol_layout(&mut self, id: NodeId, inputs: LayoutInput) -> LayoutOutput {
        let node = &self.nodes[id];
        let (columns, pb, size_style, min_style, max_style, content_box) = {
            let style = node.primary_styles().unwrap();
            let column = style.get_column();
            let columns = Columns {
                count: match column.column_count {
                    ColumnCount::Integer(n) => Some(n.0.max(1) as usize),
                    ColumnCount::Auto => None,
                },
                width: match &column.column_width {
                    LengthPercentageOrAuto::LengthPercentage(l) => Some(l.0.px()),
                    LengthPercentageOrAuto::Auto => None,
                },
                gap: match &style.get_position().column_gap {
                    LengthPercentageOrNormal::LengthPercentage(lp) => Some(lp.0.clone()),
                    LengthPercentageOrNormal::Normal => None,
                },
                em: style.get_font().font_size.used_size().px(),
                fill_auto: column.column_fill == ColumnFill::Auto,
                rtl: style.get_inherited_box().direction == style::computed_values::direction::T::Rtl,
            };
            let layout_style = node.layout_style();
            let basis = inputs.parent_size.width;
            let padding = layout_style.padding().resolve_or_zero(basis, resolve_calc_value);
            let border = layout_style.border().resolve_or_zero(basis, resolve_calc_value);
            (
                columns,
                padding + border,
                layout_style.size(),
                layout_style.min_size(),
                layout_style.max_size(),
                layout_style.box_sizing() == taffy::BoxSizing::ContentBox,
            )
        };
        let pb_sum = pb.sum_axes();
        let adjust = if content_box { pb_sum } else { Size::ZERO };
        // Border-box sizes from the style.
        let resolve = |d: Size<taffy::Dimension>| {
            d.maybe_resolve(inputs.parent_size, resolve_calc_value).maybe_add(adjust)
        };
        let (size, min, max) = match inputs.sizing_mode {
            SizingMode::InherentSize => (
                resolve(size_style),
                min_style.maybe_resolve(inputs.parent_size, resolve_calc_value).maybe_add(adjust),
                max_style.maybe_resolve(inputs.parent_size, resolve_calc_value).maybe_add(adjust),
            ),
            SizingMode::ContentSize => (Size::NONE, Size::NONE, Size::NONE),
        };
        let known = inputs.known_dimensions.or(size.maybe_clamp(min, max));

        // Size containment: sized as if it had no content.
        let contained = crate::layout::containment::size_containment(&self.nodes[id]);
        let outer_width = match known.width {
            Some(width) => width,
            None => {
                let intrinsic = self.multicol_intrinsic_width(id, inputs, &columns, pb_sum.width, contained.as_ref().map(|c| c.size.width));
                Some(intrinsic).maybe_clamp(min.width, max.width).unwrap_or(intrinsic)
            }
        }
        .max(pb_sum.width);
        if inputs.run_mode == RunMode::ComputeSize && inputs.axis == taffy::RequestedAxis::Horizontal {
            return LayoutOutput::from_outer_size(Size { width: outer_width, height: 0.0 });
        }

        let content_width = outer_width - pb_sum.width;
        let gap = columns.gap(content_width);
        let (count, column_width) = columns.used(content_width, gap);

        // The flow: everything in one column.
        let inner = LayoutInput {
            run_mode: RunMode::PerformLayout,
            sizing_mode: SizingMode::ContentSize,
            axis: taffy::RequestedAxis::Both,
            // A set height is what percentage heights of the content resolve against.
            known_dimensions: Size { width: Some(column_width + pb_sum.width), height: known.height },
            available_space: Size {
                width: AvailableSpace::Definite(column_width + pb_sum.width),
                height: AvailableSpace::MaxContent,
            },
            vertical_margins_are_collapsible: taffy::Line::FALSE,
            ..inputs
        };
        let mut output = self.multicol_flow(id, inner);

        // Spanners take the whole width; what follows them moves by their change in height.
        let mut spanners = Vec::new();
        self.layout_spanners(id, (0.0, 0.0), &SpannerRow { inner, width: content_width, left: pb.left }, &mut spanners);

        let mut breaks = Breaks::default();
        let flow_end = self.collect_breaks(id, 0.0, pb.top, &mut breaks).max(pb.top);
        breaks.forced.sort_by(f32::total_cmp);
        breaks.gaps = merge(std::mem::take(&mut breaks.gaps));

        let height_limit = known.height.map(|h| (h - pb_sum.height).max(0.0));
        let height_cap = height_limit.or(max.height.map(|h| (h - pb_sum.height).max(0.0)));

        let mut multicol = Multicol::default();
        let mut y = pb.top; // painted position of the next row
        let mut right = content_width;
        let mut row = |multicol: &mut Multicol, breaks: &Breaks, start: f32, end: f32, last: bool, y: &mut f32| {
            if end <= start + EPS {
                return;
            }
            let left_over = |cap: f32| (cap - (*y - pb.top)).max(0.0);
            let cap = height_cap.map(left_over).filter(|_| last);
            let (h, imposed) = if columns.fill_auto && (cap.is_some() || height_cap.is_none() && last) {
                (cap.unwrap_or(end - start), cap.is_some())
            } else {
                let balanced = breaks.balance(start, end, count);
                match cap {
                    Some(cap) if balanced > cap => (cap, true),
                    _ => (balanced, false),
                }
            };
            let slices = breaks.columns(start, end, h, imposed);
            let tallest = slices.iter().map(|s| s.1 - s.0).fold(0.0, f32::max);
            // A box of set height gives its last row all that is left.
            let row_height = height_limit.filter(|_| last).map_or(tallest.min(h.max(1.0)).max(0.0), left_over);
            for (i, &(from, to)) in slices.iter().enumerate() {
                let step = i as f32 * (column_width + gap);
                let x = if columns.rtl { content_width - column_width - step } else { step };
                multicol.frags.push(Fragment {
                    start: from,
                    end: to,
                    dx: x,
                    dy: *y - from,
                    x0: pb.left + x - gap / 2.0,
                    x1: pb.left + x + column_width + gap / 2.0,
                });
                if i > 0 {
                    let towards_previous = if columns.rtl { column_width + gap / 2.0 } else { -gap / 2.0 };
                    multicol.rules.push((pb.left + x + towards_previous, *y, *y + row_height));
                }
                right = right.max(x + column_width);
            }
            *y += row_height;
        };

        let mut start = pb.top;
        let mut previous: Option<&Spanner> = None;
        for spanner in &spanners {
            let end = spanner.top - spanner.margin_top;
            // Spanners with no column content between them: their margins collapsed, as in the
            // flow.
            match previous {
                Some(p) if end <= start + EPS => y += spanner.top - (p.top + p.height) - p.margin_bottom,
                _ => {
                    row(&mut multicol, &breaks, start, end, false, &mut y);
                    y += spanner.margin_top;
                }
            }
            previous = Some(spanner);
            multicol.frags.push(Fragment {
                // The margins are empty: outlines and shadows may paint into them.
                start: spanner.top - spanner.margin_top.max(0.0),
                end: spanner.top + spanner.height + spanner.margin_bottom.max(0.0),
                dx: 0.0,
                dy: y - spanner.top,
                x0: -FAR,
                x1: FAR,
            });
            y += spanner.height + spanner.margin_bottom;
            start = spanner.top + spanner.height + spanner.margin_bottom;
        }
        row(&mut multicol, &breaks, start, flow_end, true, &mut y);
        // A flow of no height still has boxes to paint (positioned ones, outlines).
        if multicol.frags.is_empty() {
            multicol.frags.push(Fragment { start: pb.top, end: FAR, dx: 0.0, dy: 0.0, x0: -FAR, x1: FAR });
        }

        // Content overflowing above the first slice or below the last paints with it.
        if let Some(first) = multicol.frags.first_mut() {
            first.start = -FAR;
        }
        if let Some(last) = multicol.frags.last_mut() {
            last.end = FAR;
        }

        let content_height = y - pb.top;
        let height = known
            .height
            .unwrap_or_else(|| {
                let auto = contained.filter(|c| !c.inline_only).map_or(content_height, |c| c.size.height) + pb_sum.height;
                Some(auto).maybe_clamp(min.height, max.height).unwrap_or(auto)
            })
            .max(pb_sum.height);
        let size = Size { width: outer_width, height };
        multicol.extent = Size {
            width: (pb_sum.width + right).max(outer_width),
            height: (y + pb.bottom).max(height),
        };

        output.size = size;
        output.scrollable_overflow_rect = taffy::ScrollableOverflow::new(
            taffy::Rect { left: 0.0, top: 0.0, right: multicol.extent.width, bottom: multicol.extent.height },
            output.scrollable_overflow_rect.is_reversed(),
        );
        output.top_margin = taffy::CollapsibleMarginSet::ZERO;
        output.bottom_margin = taffy::CollapsibleMarginSet::ZERO;
        output.margins_can_collapse_through = false;
        let border = self.nodes[id].layout_style().border().resolve_or_zero(inputs.parent_size.width, resolve_calc_value);
        output.oof_positioning_area = Some(taffy::OofPositioningArea {
            size: size - border.sum_axes(),
            offset: taffy::Point { x: border.left, y: border.top },
        });
        if inputs.run_mode == RunMode::PerformLayout {
            self.nodes[id].layout_data_mut().multicol = Some(Box::new(multicol));
        }
        output
    }

    fn multicol_flow(&mut self, id: NodeId, inputs: LayoutInput) -> LayoutOutput {
        if self.nodes[id].flags.is_inline_root() {
            self.compute_inline_layout(id, inputs, None)
        } else {
            compute_block_layout(self, crate::taffy_node_id(id), inputs, None)
        }
    }

    /// Shrink-to-fit width (border box) of a multicol box of automatic width.
    fn multicol_intrinsic_width(
        &mut self,
        id: NodeId,
        inputs: LayoutInput,
        columns: &Columns,
        pbw: f32,
        contained: Option<f32>,
    ) -> f32 {
        let gap = columns.gap(0.0);
        let mut measure = |space: AvailableSpace| {
            if let Some(width) = contained {
                return (width, 0.0);
            }
            let inner = LayoutInput {
                run_mode: RunMode::ComputeSize,
                sizing_mode: SizingMode::ContentSize,
                axis: taffy::RequestedAxis::Horizontal,
                known_dimensions: Size::NONE,
                available_space: Size { width: space, height: AvailableSpace::MaxContent },
                vertical_margins_are_collapsible: taffy::Line::FALSE,
                ..inputs
            };
            let spanners = self.spanner_split(id);
            if spanners.0.is_empty() {
                return ((self.multicol_flow(id, inner).size.width - pbw).max(0.0), 0.0);
            }
            // With spanners, the column contents and the spanners are measured apart.
            let mut widest = |children: &[NodeId]| {
                children.iter().fold(0.0f32, |widest, &child| {
                    let margin = self.nodes[child].layout_style().margin().resolve_or_zero(None::<f32>, resolve_calc_value);
                    let size = self.compute_child_layout(crate::taffy_node_id(child), LayoutInput {
                        sizing_mode: SizingMode::InherentSize,
                        ..inner
                    });
                    widest.max(size.size.width + margin.left + margin.right)
                })
            };
            (widest(&spanners.1), widest(&spanners.0))
        };
        let row = |w: f32| {
            let n = columns.count.unwrap_or(1) as f32;
            n * w + (n - 1.0) * gap
        };
        let mut min = || {
            let (content, spanner) = measure(AvailableSpace::MinContent);
            columns.width.map_or_else(|| row(content), |w| w.min(content)).max(spanner)
        };
        pbw + match inputs.available_space.width {
            AvailableSpace::MinContent => min(),
            space => {
                let min = min();
                let (content, spanner) = measure(AvailableSpace::MaxContent);
                let max = row(content.max(columns.width.unwrap_or(0.0))).max(spanner);
                match space {
                    AvailableSpace::Definite(limit) => (limit - pbw).min(max).max(min),
                    _ => max,
                }
            }
        }
    }

    /// The spanners below `id` and the boxes beside them, for intrinsic sizes. Both are empty
    /// when there is no spanner.
    fn spanner_split(&self, id: NodeId) -> (Vec<NodeId>, Vec<NodeId>) {
        let mut split = (Vec::new(), Vec::new());
        if self.nodes[id].flags.is_inline_root() {
            return split;
        }
        for &child in self.nodes[id].layout_children.borrow().as_deref().unwrap_or(&[]) {
            match self.spanning(child) {
                Spanning::Itself => split.0.push(child),
                Spanning::Passes => {
                    let (spanners, others) = self.spanner_split(child);
                    if spanners.is_empty() {
                        split.1.push(child);
                    } else {
                        split.0.extend(spanners);
                        split.1.extend(others);
                    }
                }
                Spanning::No => split.1.push(child),
                Spanning::Skip => {}
            }
        }
        if split.0.is_empty() {
            split.1.clear();
        }
        split
    }

    fn spanning(&self, id: NodeId) -> Spanning {
        let node = &self.nodes[id];
        if node.element_data().is_none() || node.is_out_of_flow() {
            return Spanning::Skip;
        }
        let Some(style) = node.primary_styles() else { return Spanning::Skip };
        if style.get_box().float.is_floating() {
            Spanning::No
        } else if style.get_column().column_span == ColumnSpan::All {
            Spanning::Itself
        // Only blocks of the same formatting context pass a spanner up.
        } else if !style.get_column().is_multicol()
            && style.get_box().overflow_y == Overflow::Visible
            // Transforms, filters and containment make a box spanners stay inside.
            && style.get_box().transform.0.is_empty()
            && style.get_effects().filter.0.is_empty()
            && style.get_box().contain.is_empty()
            && node.taffy_display() == taffy::Display::Block
            && !node.flags.is_table_root()
        {
            Spanning::Passes
        } else {
            Spanning::No
        }
    }

    /// Lay the `column-span: all` boxes of the flow below `id` out across all columns, moving
    /// what follows them (and growing the blocks around them) by their change in height.
    /// `(x, y)` is the flow position of `id`. Returns that change.
    fn layout_spanners(&mut self, id: NodeId, (x, y): (f32, f32), row: &SpannerRow, out: &mut Vec<Spanner>) -> f32 {
        let mut moved = 0.0;
        if self.nodes[id].flags.is_inline_root() {
            return moved;
        }
        let children = self.nodes[id].layout_children.borrow().clone().unwrap_or_default();
        for child in children {
            let spanning = self.spanning(child);
            if matches!(spanning, Spanning::Skip) {
                continue;
            }
            if moved != 0.0 {
                self.nodes[child].unrounded_layout_mut().location.y += moved;
            }
            let mut layout = *self.nodes[child].unrounded_layout();
            if matches!(spanning, Spanning::Passes) {
                // Boxes below may move without this one running: round through it.
                self.nodes[child].unrounded_layout_mut();
                let at = (x + layout.location.x, y + layout.location.y);
                let grown = self.layout_spanners(child, at, row, out);
                if grown != 0.0 {
                    self.nodes[child].unrounded_layout_mut().size.height += grown;
                    moved += grown;
                }
            }
            if !matches!(spanning, Spanning::Itself) {
                continue;
            }
            let outer = (row.width - layout.margin.left - layout.margin.right).max(0.0);
            // ponytail: an auto-width spanner fills the row; a set width is kept.
            let auto_width = self.nodes[child].layout_style().size().width.is_auto()
                && !self.nodes[child].flags.is_table_root()
                && !self.nodes[child].element_data().is_some_and(is_replaced);
            let child_id = crate::taffy_node_id(child);
            taffy::CacheTree::cache_clear(self, child_id);
            let child_inputs = LayoutInput {
                sizing_mode: SizingMode::InherentSize,
                known_dimensions: Size { width: auto_width.then_some(outer), height: None },
                parent_size: Size { width: Some(row.width), height: row.inner.known_dimensions.height },
                available_space: Size { width: AvailableSpace::Definite(outer), height: AvailableSpace::MaxContent },
                ..row.inner
            };
            let output = self.compute_child_layout(child_id, child_inputs);
            moved += output.size.height - layout.size.height;
            layout.size = output.size;
            layout.location.x = row.left + layout.margin.left - x;
            layout.scrollable_overflow_rect = output.scrollable_overflow_rect;
            *self.nodes[child].unrounded_layout_mut() = layout;
            out.push(Spanner {
                top: y + layout.location.y,
                height: layout.size.height,
                margin_top: layout.margin.top,
                margin_bottom: layout.margin.bottom,
            });
        }
        moved
    }

    /// Record where the content of `id`, whose border box starts at flow position `top`, may
    /// be cut. Returns the flow position its content reaches.
    /// `inset` is the box's top padding and border.
    fn collect_breaks(&self, id: NodeId, top: f32, inset: f32, breaks: &mut Breaks) -> f32 {
        let node = &self.nodes[id];
        let mut end = top;
        if node.flags.is_inline_root() {
            let (orphans, widows) = node.primary_styles().map_or((2, 2), |style| {
                let text = style.get_inherited_box();
                (text.orphans.max(1) as usize, text.widows.max(1) as usize)
            });
            if let Some(ild) = node.element_data().and_then(|e| e.inline_layout_data.as_deref()) {
                let scale = ild.layout.scale();
                let origin = top + inset + ild.block_offset;
                let count = if ild.text.is_empty() && ild.layout.inline_boxes().len() == 0 {
                    0
                } else {
                    ild.clamped_lines.unwrap_or(usize::MAX).min(ild.layout.len())
                };
                let mut lines: Vec<(f32, f32)> = ild
                    .layout
                    .lines()
                    .take(count)
                    .filter(|line| !line.is_empty())
                    .map(|line| {
                        let m = line.metrics();
                        (origin + m.block_min_coord / scale, origin + m.block_max_coord / scale)
                    })
                    .collect();
                // A break at the end of the content starts no line (see inline layout).
                if count >= 2
                    && lines.len() == count
                    && ild.layout.get(count - 2).is_some_and(|l| l.break_reason() == parley::BreakReason::Explicit)
                    && ild.layout.get(count - 1).is_some_and(|l| l.text_range().is_empty() && l.items().next().is_none())
                {
                    lines.pop();
                }
                if let (Some(first), Some(last)) = (lines.first(), lines.last()) {
                    breaks.soft.push((first.0, lines[orphans.min(lines.len()) - 1].1));
                    breaks.soft.push((lines[lines.len().saturating_sub(widows)].0, last.1));
                    end = last.1;
                }
                breaks.solid.extend(lines);
            }
        }

        let inline_root = node.flags.is_inline_root();
        // Flex, grid and table items are not cut into.
        let atomic_children = node.flags.is_table_root()
            || matches!(node.taffy_display(), taffy::Display::Flex | taffy::Display::Grid);
        let children = node.layout_children.borrow();
        let mut previous: Option<(f32, bool, f32)> = None; // (bottom, avoids a break after, margin)
        for &child_id in children.as_deref().unwrap_or(&[]) {
            let child = &self.nodes[child_id];
            if child.element_data().is_none() || child.is_out_of_flow() || child.taffy_display() == taffy::Display::None {
                continue;
            }
            let layout = child.unrounded_layout();
            let (child_top, bottom) = (top + layout.location.y, top + layout.location.y + layout.size.height);
            let floated = child.primary_styles().is_some_and(|s| s.get_box().float.is_floating());
            // Atomic inline boxes are part of their line box.
            if inline_root && !floated {
                continue;
            }
            end = end.max(bottom + layout.margin.bottom.max(0.0));
            let (mut before, mut after, mut avoid_inside, mut monolithic) =
                (BreakBetween::Auto, BreakBetween::Auto, false, atomic_children);
            if let Some(style) = child.primary_styles() {
                let b = style.get_box();
                (before, after) = (b.break_before, b.break_after);
                avoid_inside = matches!(b.break_inside, BreakWithin::Avoid | BreakWithin::AvoidColumn);
                // ponytail: a nested multicol box is not fragmented by the outer one.
                monolithic |= b.overflow_y != Overflow::Visible || style.get_column().is_multicol();
            }
            monolithic |= child.element_data().is_some_and(|e| {
                is_replaced(e) || matches!(&*e.name.local, "input" | "textarea" | "select" | "button")
            });

            let forced = |b: BreakBetween| matches!(b, BreakBetween::Column | BreakBetween::Always);
            let avoided = |b: BreakBetween| matches!(b, BreakBetween::Avoid | BreakBetween::AvoidColumn);
            if forced(before) && previous.is_some() {
                breaks.forced.push(child_top);
            }
            if forced(after) {
                breaks.forced.push(bottom);
            }
            if let Some((previous_bottom, avoid_after, previous_margin)) = previous {
                if avoid_after || avoided(before) {
                    breaks.soft.push((previous_bottom - 0.5, child_top + 0.5));
                } else if !floated && !atomic_children {
                    // Only the margin is dropped at a break, not clearance.
                    let gap = (child_top - previous_margin.max(layout.margin.top)).max(previous_bottom);
                    if child_top > gap + EPS {
                        breaks.gaps.push((gap, child_top));
                    }
                }
            }
            if !floated {
                previous = Some((bottom, avoided(after), layout.margin.bottom));
            }

            if monolithic {
                breaks.solid.push((child_top, bottom));
            } else {
                if avoid_inside {
                    breaks.soft.push((child_top, bottom));
                }
                end = end.max(self.collect_breaks(child_id, child_top, layout.padding.top + layout.border.top, breaks));
            }
        }
        end
    }
}

/// What a child of a multi-column box is to `column-span: all`.
enum Spanning {
    Itself,
    /// A block which may hold a spanner.
    Passes,
    No,
    /// Not in the flow.
    Skip,
}

/// What a spanner is laid out in.
struct SpannerRow {
    inner: LayoutInput,
    width: f32,
    left: f32,
}

struct Spanner {
    top: f32,
    height: f32,
    margin_top: f32,
    margin_bottom: f32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn balancing_cuts_between_lines() {
        let mut breaks = Breaks::default();
        breaks.solid.extend((0..10).map(|i| (i as f32 * 20.0, i as f32 * 20.0 + 20.0)));
        assert!((breaks.balance(0.0, 200.0, 3) - 80.0).abs() < 0.2);
        assert_eq!(breaks.columns(0.0, 200.0, 90.0, false), [(0.0, 80.0), (80.0, 160.0), (160.0, 200.0)]);
        // A margin at a break is dropped; an avoided range taller than a column is cut anyway.
        breaks = Breaks { gaps: vec![(50.0, 60.0)], soft: vec![(0.0, 500.0)], ..Default::default() };
        assert_eq!(breaks.columns(0.0, 100.0, 55.0, true), [(0.0, 50.0), (60.0, 100.0)]);
    }
}
