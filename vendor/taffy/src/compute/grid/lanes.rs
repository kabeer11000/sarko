//! sarko patch: CSS Grid Level 3 grid lanes (`display: grid-lanes`, formerly masonry).
//! <https://drafts.csswg.org/css-grid-3/>
//!
//! A grid lanes container is laid out by the grid algorithm (mod.rs) with three changes:
//! - The stacking axis has a single implicit `auto` track (lines 1 and 2 are the edges of the
//!   stacking range); every item is placed in it.
//! - Grid-axis track sizing sees each auto-placed item at every start line it could take
//!   (`add_virtual_items`), as the spec's "virtual items" do.
//! - After grid-axis sizing, `stack` places the items into lanes (the shortest lane within
//!   `fit-tolerance` wins; `grid-auto-flow: dense` backfills holes) and records each item's
//!   stacking-axis offset and alignment container (extended over the gap after it, if any).
//! - An auto repetition may hold intrinsic tracks; `intrinsic_repeat_sizes` runs the spec's
//!   hypothetical layout to count the repetitions.
//!
//! ponytail: not done yet: baseline alignment, `order`, subgrid, and the column/row re-sizing
//! passes for percentages (mod.rs skips them).
use super::types::{GridItem, GridTrack, TrackCounts};
use super::{ItemPlacement, OriginZeroLine};
use crate::geometry::{AbsoluteAxis, AbstractAxis, Line, Size};
use crate::style::{AlignContent, AlignItems, AvailableSpace, LengthPercentage};
use crate::style_helpers::TaffyAuto;
use crate::tree::{LayoutPartialTree, LayoutPartialTreeExt};
use crate::util::sys::Vec;
use crate::util::ResolveOrZero;
use crate::{GridContainerStyle, LayoutGridContainer, NodeId};

/// A grid lanes container's resolved configuration
#[derive(Clone, Copy, Debug)]
pub(super) struct Lanes {
    /// The axis with grid tracks (the lanes); items stack in the other axis
    pub grid_axis: AbsoluteAxis,
    /// `fit-tolerance` (percentages resolve against the stacking axis content box)
    pub tolerance: LengthPercentage,
    /// The gap between items in the stacking axis
    pub stacking_gap: LengthPercentage,
    /// `grid-auto-flow: dense`: items may backfill holes left by spanning items
    pub dense: bool,
    /// Items stack from the end of the stacking axis (mirrored after placement, mod.rs)
    pub fill_reverse: bool,
    /// Auto placement counts tracks from the last one
    pub track_reverse: bool,
}

impl Lanes {
    /// `Some` if `style` is a grid lanes container
    pub fn from_style(style: &impl GridContainerStyle) -> Option<Self> {
        let tolerance = style.grid_lanes()?;
        // The block axis is the grid axis only if the rows are templated and the columns are not.
        // sarko patch: subgrid: a subgridded axis counts as templated
        let templated = |axis| style.grid_subgrid_line_names(axis, 0).is_some();
        let columns = style.grid_template_columns().is_some() || templated(AbsoluteAxis::Horizontal);
        let rows = style.grid_template_rows().is_some() || templated(AbsoluteAxis::Vertical);
        let flow = style.grid_lanes_flow();
        let rows_only = flow.columns.map_or(!columns && rows, |columns| !columns);
        let grid_axis = if rows_only {
            AbsoluteAxis::Vertical
        } else {
            AbsoluteAxis::Horizontal
        };
        let gap = style.gap();
        let stacking_gap = match grid_axis {
            AbsoluteAxis::Horizontal => gap.height,
            AbsoluteAxis::Vertical => gap.width,
        };
        Some(Lanes {
            grid_axis,
            tolerance,
            stacking_gap,
            dense: flow.dense || style.grid_auto_flow().is_dense(),
            fill_reverse: flow.fill_reverse,
            track_reverse: flow.track_reverse,
        })
    }

    pub fn stacking_axis(&self) -> AbsoluteAxis {
        self.grid_axis.other_axis()
    }

    /// The grid axis as an abstract axis (horizontal writing modes only, as elsewhere in Taffy)
    pub fn grid_abstract(&self) -> AbstractAxis {
        match self.grid_axis {
            AbsoluteAxis::Horizontal => AbstractAxis::Inline,
            AbsoluteAxis::Vertical => AbstractAxis::Block,
        }
    }
}

/// The track counts of the stacking axis: one track
pub(super) const STACKING_COUNTS: TrackCounts = TrackCounts::from_raw(0, 1, 0);

/// The stacking axis tracks: one `auto` track between two zero gutters
pub(super) fn stacking_tracks(tracks: &mut Vec<GridTrack>) {
    tracks.clear();
    tracks.push(GridTrack::gutter(LengthPercentage::length(0.0)));
    tracks.push(GridTrack::new(crate::MinTrackSizingFunction::AUTO, crate::MaxTrackSizingFunction::AUTO));
    tracks.push(GridTrack::gutter(LengthPercentage::length(0.0)));
}

/// Resolve the grid-axis track counts and give every item a provisional placement: definite
/// grid-axis placements as specified, auto-placed items at the first line (moved by `stack`),
/// the single stacking track in the other axis. Returns the track counts, which items are
/// auto-placed, and which tracks count as occupied for `auto-fit` collapsing.
pub(super) fn place_items(
    items: &mut [GridItem],
    placements: &[ItemPlacement],
    lanes: Lanes,
    explicit_count: u16,
) -> (TrackCounts, Vec<bool>, Vec<bool>) {
    let mut negative = 0u16;
    let mut positive = 0u16;
    let mut largest_auto_span = 0u16;
    for placement in placements {
        let line = placement.get(lanes.grid_axis);
        if line.is_definite() {
            let lines = line.resolve_definite_grid_lines();
            negative = negative.max(lines.start.implied_negative_implicit_tracks());
            positive = positive.max(lines.end.implied_positive_implicit_tracks(explicit_count));
        } else {
            largest_auto_span = largest_auto_span.max(line.indefinite_span());
        }
    }
    let total = negative + explicit_count + positive;
    if largest_auto_span > total {
        positive += largest_auto_span - total;
    }
    let counts = TrackCounts::from_raw(negative, explicit_count, positive);

    let mut auto = Vec::with_capacity(items.len());
    let mut occupied: Vec<bool> = (0..counts.len()).map(|_| false).collect();
    let mut auto_span_sum = 0usize;
    for (item, placement) in items.iter_mut().zip(placements) {
        let line = placement.get(lanes.grid_axis);
        let is_auto = !line.is_definite();
        let lines = if is_auto {
            let start = counts.implicit_start_line();
            auto_span_sum += line.indefinite_span() as usize;
            Line { start, end: start + line.indefinite_span() }
        } else {
            let lines = line.resolve_definite_grid_lines();
            for track in counts.oz_line_range_to_track_range(lines) {
                occupied[track as usize] = true;
            }
            lines
        };
        set_placement(item, lanes, lines);
        auto.push(is_auto);
    }
    // auto-fit: with N the sum of the auto-placed items' spans, tracks up to the Nth count as occupied
    let len = occupied.len();
    for track in 0..auto_span_sum.min(len) {
        occupied[if lanes.track_reverse { len - 1 - track } else { track }] = true;
    }
    (counts, auto, occupied)
}

fn set_placement(item: &mut GridItem, lanes: Lanes, lines: Line<OriginZeroLine>) {
    let stacking = Line { start: OriginZeroLine(0), end: OriginZeroLine(1) };
    match lanes.grid_axis {
        AbsoluteAxis::Horizontal => {
            item.column = lines;
            item.row = stacking;
        }
        AbsoluteAxis::Vertical => {
            item.row = lines;
            item.column = stacking;
        }
    }
}

/// Append a copy of each auto-placed item at every other start line it could take, so that
/// grid-axis track sizing accounts for it in every track. Skipped when no grid-axis track
/// depends on its items' sizes. `stack` truncates `items` back to the real items.
/// ponytail: one copy per (item, line), O(items x tracks); the spec's grouping of items by span
/// into one virtual item per group is the upgrade if this shows in profiles.
#[allow(clippy::too_many_arguments)]
pub(super) fn add_virtual_items<Tree: LayoutGridContainer>(
    tree: &Tree,
    items: &mut Vec<GridItem>,
    auto: &[bool],
    lanes: Lanes,
    counts: TrackCounts,
    grid_tracks: &[GridTrack],
    align_items: AlignItems,
    justify_items: AlignItems,
) {
    if !grid_tracks.iter().any(|track| track.has_intrinsic_sizing_function() || track.is_flexible()) {
        return;
    }
    let first = counts.implicit_start_line();
    let last = counts.implicit_end_line();
    let axis = lanes.grid_abstract();
    let real_count = items.len();
    for index in 0..real_count {
        if !auto[index] {
            continue;
        }
        let span = items[index].span(axis);
        let mut start = first + 1u16;
        while start + span <= last {
            // sarko patch: subgrid: a copy keeps the item's subgrid state (grid/subgrid.rs)
            let mut copy = items[index].clone();
            set_placement(&mut copy, lanes, Line { start, end: start + span });
            items.push(copy);
            start += 1u16;
        }
    }
}

/// Give `item` the grid-axis tracks `start..start + span` (and the stacking track) and resolve
/// its track vector indexes
fn place_at(item: &mut GridItem, lanes: Lanes, counts: TrackCounts, start: usize, span: usize) {
    let oz_start = counts.track_to_prev_oz_line(start as u16);
    set_placement(item, lanes, Line { start: oz_start, end: oz_start + span as u16 });
    let (column_counts, row_counts) = match lanes.grid_axis {
        AbsoluteAxis::Horizontal => (counts, STACKING_COUNTS),
        AbsoluteAxis::Vertical => (STACKING_COUNTS, counts),
    };
    item.column_indexes = item.column.map(|line| line.into_track_vec_index(column_counts) as u16);
    item.row_indexes = item.row.map(|line| line.into_track_vec_index(row_counts) as u16);
}

/// Each item's position in the stacking axis: offset of its margin box from the start of the
/// stacking range, and the size of its alignment container. That is its outer size, extended to
/// the next item (minus the gap) when a gap follows it: before a spanning item that had to wait for
/// a longer lane, or to the end of the stacking range for the last item in a lane.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Stacked {
    pub offset: f32,
    pub size: f32,
}

/// Place the items into lanes (grid-axis tracks are already sized) and size the stacking track
/// to the stacking range. Drops the virtual items added by `add_virtual_items`.
#[allow(clippy::too_many_arguments)]
pub(super) fn stack(
    tree: &mut impl LayoutPartialTree,
    items: &mut Vec<GridItem>,
    auto: &[bool],
    lanes: Lanes,
    counts: TrackCounts,
    grid_tracks: &[GridTrack],
    stacking_tracks: &mut [GridTrack],
    inner_node_size: Size<Option<f32>>,
) -> Vec<Stacked> {
    items.truncate(auto.len());
    let grid_axis = lanes.grid_abstract();
    let stacking_axis = grid_axis.other();
    let stacking_basis = inner_node_size.get(stacking_axis);
    let gap = lanes.stacking_gap.resolve_or_zero(stacking_basis, |val, basis| tree.calc(val, basis));
    let tolerance = lanes.tolerance.resolve_or_zero(stacking_basis, |val, basis| tree.calc(val, basis));

    let track_count = counts.len();
    // Total size of `span` tracks starting at track `start`, with the gutters between them
    let span_size = |start: usize, span: usize| -> f32 {
        grid_tracks[2 * start + 1..2 * (start + span)].iter().map(|track| track.base_size).sum()
    };
    // Running position of each track, from the start of the stacking range
    let mut running: Vec<f32> = (0..track_count).map(|_| 0.0).collect();
    // Dense packing: the empty stretches [start, end) left in each track below its running position
    let mut holes: Vec<Vec<(f32, f32)>> = (0..track_count).map(|_| Vec::new()).collect();
    let mut cursor = 0usize;
    let mut stacked: Vec<Stacked> = Vec::with_capacity(items.len());
    // The last item placed in each track, and the end of each item's alignment container
    let mut last_in_track: Vec<Option<usize>> = (0..track_count).map(|_| None).collect();
    let mut area_end: Vec<f32> = Vec::with_capacity(items.len());
    for (item, &is_auto) in items.iter_mut().zip(auto) {
        let span = (item.span(grid_axis) as usize).min(track_count).max(1);
        let lanes_max =
            |running: &[f32], start: usize| running[start..start + span].iter().copied().fold(0.0f32, f32::max);
        let cursor_before = cursor;
        let mut start = if is_auto {
            // Collapsed (empty auto-fit) tracks take no items
            let open = |start: usize| !grid_tracks[2 * start + 1..2 * (start + span)].iter().any(|track| track.is_collapsed);
            // Candidates are walked in placement order; `logical` mirrors a start for track-reverse
            let last = track_count - span;
            let logical = |start: usize| if lanes.track_reverse { last - start } else { start };
            let candidates = (0..=last).map(logical).filter(|&start| open(start));
            let lowest = candidates.clone().map(|start| lanes_max(&running, start)).fold(f32::INFINITY, f32::min);
            // Every start line within the tolerance of the lowest is a candidate; the first at or
            // after the cursor wins (else the first), so equal lanes fill in order.
            let mut fitting = candidates.filter(|&start| lanes_max(&running, start) <= lowest + tolerance);
            let first = fitting.next().unwrap_or(0);
            let start = if logical(first) >= cursor {
                first
            } else {
                fitting.find(|&start| logical(start) >= cursor).unwrap_or(first)
            };
            cursor = logical(start) + span;
            start
        } else {
            (counts.oz_line_to_next_track(item.placement(grid_axis).start).max(0) as usize).min(track_count - span)
        };
        place_at(item, lanes, counts, start, span);

        // The item's grid area: its tracks (and the gutters between them) in the grid axis,
        // indefinite in the stacking axis; its stacking size is its max-content contribution there.
        let width = span_size(start, span);
        let mut area = Size::NONE;
        area.set(grid_axis, Some(width));
        item.grid_area_size_cache = None;
        item.known_dimensions_cache = None;
        let margins = item.margins_axis_sums_with_baseline_shims(inner_node_size.width, tree).get(stacking_axis);
        let size = item.max_content_contribution(stacking_axis, tree, area, area) + margins;
        let extent = size.max(0.0) + gap;
        let mut offset = lanes_max(&running, start);

        // Dense packing: backfill the highest earlier hole the item fits in, among start lines whose
        // tracks have the same total size (so its layout stays valid); start-most within the tolerance.
        let mut backfilled = false;
        if lanes.dense {
            let hole_fits = |hole: &(f32, f32), position: f32| hole.0 <= position + 0.01 && position + extent <= hole.1 + 0.01;
            let mut spaces: Vec<(f32, usize)> = Vec::new();
            let starts = if is_auto { 0..=track_count - span } else { start..=start };
            for candidate in starts {
                if (span_size(candidate, span) - width).abs() > 0.01
                    || grid_tracks[2 * candidate + 1..2 * (candidate + span)].iter().any(|track| track.is_collapsed)
                {
                    continue;
                }
                let tracks = &holes[candidate..candidate + span];
                for &(position, _) in tracks.iter().flatten() {
                    if position < offset - 0.01
                        && tracks.iter().all(|track_holes| track_holes.iter().any(|hole| hole_fits(hole, position)))
                    {
                        spaces.push((position, candidate));
                    }
                }
            }
            let highest = spaces.iter().map(|space| space.0).fold(f32::INFINITY, f32::min);
            let chosen = spaces
                .iter()
                .filter(|space| space.0 <= highest + tolerance)
                .min_by(|a, b| {
                    let order = a.1.cmp(&b.1);
                    if lanes.track_reverse { order.reverse() } else { order }.then(a.0.total_cmp(&b.0))
                })
                .copied();
            if let Some((position, candidate)) = chosen {
                backfilled = true;
                cursor = cursor_before;
                start = candidate;
                offset = position;
                place_at(item, lanes, counts, start, span);
                for track in start..start + span {
                    let track_holes = &mut holes[track];
                    if let Some(index) = track_holes.iter().position(|hole| hole_fits(hole, position)) {
                        let (hole_start, hole_end) = track_holes.remove(index);
                        if position - hole_start > 0.01 {
                            track_holes.push((hole_start, position));
                        }
                        if hole_end - (position + extent) > 0.01 {
                            track_holes.push((position + extent, hole_end));
                        }
                    }
                    running[track] = running[track].max(position + extent);
                }
            }
        }
        if !backfilled {
            for track in start..start + span {
                if lanes.dense && running[track] < offset - 0.01 {
                    holes[track].push((running[track], offset));
                }
                running[track] = offset + extent;
            }
        }
        // A backfilled item sits in a hole above the lanes' last items: its alignment container is its own size
        let mut own_end = f32::INFINITY;
        if backfilled {
            own_end = offset + size;
        } else {
            for last in &mut last_in_track[start..start + span] {
                if let Some(previous) = last.replace(stacked.len()) {
                    area_end[previous] = area_end[previous].min(offset - gap);
                }
            }
        }
        stacked.push(Stacked { offset, size });
        area_end.push(own_end);
    }
    let range = if stacked.is_empty() { 0.0 } else { (running.iter().copied().fold(0.0f32, f32::max) - gap).max(0.0) };
    // The last item of a lane reaches the end of the range; in column lanes (and `fill-reverse`) the end of the container
    let extent = stacking_basis
        .filter(|_| lanes.fill_reverse || stacking_axis == AbstractAxis::Block)
        .map_or(range, |basis| basis.max(range));
    for (item, end) in stacked.iter_mut().zip(area_end) {
        item.size = item.size.max(end.min(extent) - item.offset);
    }
    stacking_tracks[1].base_size = range;
    stacking_tracks[1].growth_limit = range;
    stacked
}

/// The number of tracks an item spans, from its grid-axis placement alone (named lines count as one)
fn placement_span<S: crate::CheapCloneStr>(line: &Line<crate::GridPlacement<S>>) -> u16 {
    use crate::GridPlacement as G;
    match (&line.start, &line.end) {
        (G::Span(span), _) | (_, G::Span(span)) | (G::NamedSpan(_, span), _) | (_, G::NamedSpan(_, span)) => {
            (*span).max(1)
        }
        (G::Line(start), G::Line(end)) if start.as_i16().signum() * end.as_i16().signum() == 1 => {
            (end.as_i16() - start.as_i16()).unsigned_abs().max(1)
        }
        _ => 1,
    }
}

/// CSS Grid 3 section 3.1.1: hypothetical sizes for an auto repetition with intrinsic tracks.
/// Returns the used space of the non-repeating tracks and of one repetition, or `None` if the
/// grid-axis template has no auto repetition or only tracks with a fixed component (then the
/// Level 2 rules apply). The hypothetical layout ignores explicit placement, collapses nothing,
/// and repeats the listing `2 + (largest span - 2) / tracks in repeat()` times (rounded down);
/// each repeated track takes the largest size of its entries.
pub(super) fn intrinsic_repeat_sizes<Tree: LayoutGridContainer>(
    tree: &mut Tree,
    node: NodeId,
    lanes: Lanes,
    inner_node_size: Size<Option<f32>>,
    align_items: AlignItems,
    justify_items: AlignItems,
) -> Option<(f32, f32)> {
    use super::explicit_grid::initialize_grid_tracks;
    use crate::style::{GenericGridTemplateComponent, GenericRepetition, RepetitionCount};
    use crate::{BoxGenerationMode, CoreStyle, GridItemStyle};

    let axis = lanes.grid_axis;
    let mut tracks = Vec::new();
    let mut items = Vec::new();
    let (before, repetitions, repeat_len, count) = {
        let style = tree.get_grid_container_style(node);
        let template = style.grid_template_tracks(axis)?;
        let (mut before, mut after, mut repeat_len, mut seen, mut fixed) = (0u16, 0u16, 0u16, false, true);
        for def in template {
            let (tracks, is_auto, all_fixed) = match def {
                GenericGridTemplateComponent::Single(function) => (1, false, function.has_fixed_component()),
                GenericGridTemplateComponent::Repeat(repeat) => {
                    let all_fixed = repeat.tracks().all(|function| function.has_fixed_component());
                    match repeat.count() {
                        RepetitionCount::Count(count) => (count.saturating_mul(repeat.track_count()), false, all_fixed),
                        RepetitionCount::AutoFill | RepetitionCount::AutoFit => (repeat.track_count(), true, all_fixed),
                    }
                }
            };
            fixed &= all_fixed;
            if is_auto {
                if seen {
                    return None;
                }
                seen = true;
                repeat_len = tracks;
            } else if seen {
                after = after.saturating_add(tracks);
            } else {
                before = before.saturating_add(tracks);
            }
        }
        if !seen || fixed || repeat_len == 0 {
            return None;
        }

        let mut spans = Vec::new();
        for child in tree.child_ids(node) {
            let child_style = tree.get_grid_child_style(child);
            if child_style.box_generation_mode() == BoxGenerationMode::None || child_style.position().is_out_of_flow() {
                continue;
            }
            let line = match axis {
                AbsoluteAxis::Horizontal => child_style.grid_column(),
                AbsoluteAxis::Vertical => child_style.grid_row(),
            };
            spans.push((child, placement_span(&line)));
        }
        let largest_span = spans.iter().map(|&(_, span)| span).max().unwrap_or(1) as i32;
        let repetitions = (2 + (largest_span - 2).div_euclid(repeat_len as i32)).clamp(1, 1000) as u16;
        let count = (before as u32 + repetitions as u32 * repeat_len as u32 + after as u32)
            .min(super::MAX_GRID_TRACKS as u32) as u16;
        let counts = TrackCounts::from_raw(0, count, 0);
        initialize_grid_tracks(&mut tracks, counts, &style, axis, repetitions, |_| true);

        // Every item at every start line it could take (explicit placement is ignored)
        for (child, span) in spans {
            let span = span.min(count).max(1) as usize;
            for start in 0..=(count as usize - span) {
                let child_style = tree.get_grid_child_style(child);
                let mut item = GridItem::new_with_style_and_order(child, child_style, align_items, justify_items, 0);
                place_at(&mut item, lanes, counts, start, span);
                items.push(item);
            }
        }
        (before, repetitions, repeat_len, count)
    };

    let mut stacking = Vec::new();
    stacking_tracks(&mut stacking);
    match axis {
        AbsoluteAxis::Horizontal => {
            super::determine_if_item_crosses_flexible_or_intrinsic_tracks(&mut items, &tracks, &stacking)
        }
        AbsoluteAxis::Vertical => {
            super::determine_if_item_crosses_flexible_or_intrinsic_tracks(&mut items, &stacking, &tracks)
        }
    }
    let available = Size { width: AvailableSpace::MaxContent, height: AvailableSpace::MaxContent };
    super::track_sizing_algorithm(
        tree,
        lanes.grid_abstract(),
        None,
        None,
        AlignContent::START,
        AlignContent::START,
        available,
        inner_node_size,
        &mut tracks,
        &mut stacking,
        &mut items,
        |_: &GridTrack, _, _| None,
        false,
    );

    let size = |track: usize| tracks.get(2 * track + 1).map_or(0.0, |track| track.base_size);
    let repeat_end = before as usize + repetitions as usize * repeat_len as usize;
    let non_repeating = (0..before as usize).chain(repeat_end..count as usize).map(size).sum();
    let per_repetition = (0..repeat_len as usize)
        .map(|entry| {
            (0..repetitions as usize)
                .map(|repetition| size(before as usize + repetition * repeat_len as usize + entry))
                .fold(0.0f32, f32::max)
        })
        .sum();
    Some((non_repeating, per_repetition))
}
