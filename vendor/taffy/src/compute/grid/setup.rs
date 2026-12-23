//! sarko patch: steps 2-4 of the grid algorithm (explicit grid, named lines, items and placement), split out of
//! `compute_grid_layout` so that a parent grid can also run them for its subgrids (subgrid.rs), whose items
//! take part in the parent's track sizing.
use super::explicit_grid::{AutoRepeatStrategy, compute_explicit_grid_size_in_axis_with};
use super::implicit_grid::compute_grid_size_estimate;
use super::lanes::{self, Lanes};
use super::placement::{ItemPlacement, place_grid_items};
use super::subgrid::{self, SubgridAxes};
use super::types::{CellOccupancyMatrix, GridItem, NamedLineResolver, TrackCounts};
use super::MAX_GRID_TRACKS;
use crate::geometry::{AbsoluteAxis, InBothAbsAxis, Size};
use crate::style::AlignItems;
use crate::tree::{LayoutPartialTreeExt, NodeId};
use crate::util::sys::Vec;
use crate::{BoxGenerationMode, CoreStyle, GridContainerStyle, GridItemStyle, LayoutGridContainer};

/// The placed grid: explicit grid, named lines and the in-flow items with their grid areas
pub(super) struct GridSetup<S: crate::CheapCloneStr> {
    /// Number of `repeat(auto-fill/auto-fit)` repetitions in the column template
    pub col_auto_repetition_count: u16,
    /// Number of `repeat(auto-fill/auto-fit)` repetitions in the row template
    pub row_auto_repetition_count: u16,
    /// Resolver for named lines and areas
    pub name_resolver: NamedLineResolver<S>,
    /// The in-flow items in document order
    pub items: Vec<GridItem>,
    /// Column counts (explicit and implicit)
    pub final_col_counts: TrackCounts,
    /// Row counts (explicit and implicit)
    pub final_row_counts: TrackCounts,
    /// The occupancy matrix (not built for grid lanes)
    pub cell_occupancy_matrix: Option<CellOccupancyMatrix>,
    /// Grid lanes: the auto-placed items
    pub lanes_auto: Vec<bool>,
    /// Grid lanes: the grid-axis tracks that count as occupied for auto-fit
    pub lanes_occupied: Vec<bool>,
}

/// Resolve the explicit grid, create the items and place them (steps 2-4 of `compute_grid_layout`).
/// `subgrid` holds what the parent grid gave this grid in its subgridded axes.
#[allow(clippy::too_many_arguments)]
pub(super) fn setup_grid<Tree: LayoutGridContainer>(
    tree: &Tree,
    node: NodeId,
    style: &Tree::GridContainerStyle<'_>,
    auto_fit_container_size: Size<Option<f32>>,
    auto_repeat_fit_strategy: Size<AutoRepeatStrategy>,
    lanes: Option<Lanes>,
    lanes_intrinsic_sizes: Option<(f32, f32)>,
    align_items: AlignItems,
    justify_items: AlignItems,
    subgrid: &SubgridAxes<Tree::CustomIdent>,
) -> GridSetup<Tree::CustomIdent> {
    // 2. Resolve the explicit grid

    // Compute the number of rows and columns in the explicit grid *template*
    // (explicit tracks from grid_areas are computed separately below)
    let (col_auto_repetition_count, grid_template_col_count) = compute_explicit_grid_size_in_axis_with(
        style,
        auto_fit_container_size.width,
        auto_repeat_fit_strategy.width,
        |val, basis| tree.calc(val, basis),
        AbsoluteAxis::Horizontal,
        lanes_intrinsic_sizes.filter(|_| lanes.is_some_and(|l| l.grid_axis == AbsoluteAxis::Horizontal)),
    );
    let (row_auto_repetition_count, grid_template_row_count) = compute_explicit_grid_size_in_axis_with(
        style,
        auto_fit_container_size.height,
        auto_repeat_fit_strategy.height,
        |val, basis| tree.calc(val, basis),
        AbsoluteAxis::Vertical,
        lanes_intrinsic_sizes.filter(|_| lanes.is_some_and(|l| l.grid_axis == AbsoluteAxis::Vertical)),
    );

    // sarko patch: grid lanes: the stacking axis has one track and no template
    let (col_auto_repetition_count, grid_template_col_count) =
        if lanes.is_some_and(|l| l.grid_axis == AbsoluteAxis::Vertical) { (0, 1) } else { (col_auto_repetition_count, grid_template_col_count) };
    let (row_auto_repetition_count, grid_template_row_count) =
        if lanes.is_some_and(|l| l.grid_axis == AbsoluteAxis::Horizontal) { (0, 1) } else { (row_auto_repetition_count, grid_template_row_count) };

    let mut name_resolver = NamedLineResolver::new(style, col_auto_repetition_count, row_auto_repetition_count);

    // Clamp the explicit grid to MAX_GRID_TRACKS tracks in each axis
    // https://www.w3.org/TR/css-grid-1/#overlarge-grids
    let explicit_col_count = grid_template_col_count.max(name_resolver.area_column_count()).min(MAX_GRID_TRACKS);
    let explicit_row_count = grid_template_row_count.max(name_resolver.area_row_count()).min(MAX_GRID_TRACKS);
    // sarko patch: grid lanes: grid-template-areas does not add stacking-axis tracks
    let explicit_col_count = if lanes.is_some_and(|l| l.grid_axis == AbsoluteAxis::Vertical) { 1 } else { explicit_col_count };
    let explicit_row_count = if lanes.is_some_and(|l| l.grid_axis == AbsoluteAxis::Horizontal) { 1 } else { explicit_row_count };

    // sarko patch: subgrid: a subgridded axis has exactly the tracks the subgrid spans in its parent, named
    // by the parent's lines and the subgrid's own <line-name-list>
    let (col_auto_repetition_count, explicit_col_count) = match &subgrid.width {
        Some(axis) => {
            let own = style.grid_subgrid_line_names(AbsoluteAxis::Horizontal, axis.span + 1);
            name_resolver.apply_subgrid(AbsoluteAxis::Horizontal, axis.span, &axis.names, &axis.areas, own);
            (0, axis.span)
        }
        None => (col_auto_repetition_count, explicit_col_count),
    };
    let (row_auto_repetition_count, explicit_row_count) = match &subgrid.height {
        Some(axis) => {
            let own = style.grid_subgrid_line_names(AbsoluteAxis::Vertical, axis.span + 1);
            name_resolver.apply_subgrid(AbsoluteAxis::Vertical, axis.span, &axis.names, &axis.areas, own);
            (0, axis.span)
        }
        None => (row_auto_repetition_count, explicit_row_count),
    };

    name_resolver.set_explicit_column_count(explicit_col_count);
    name_resolver.set_explicit_row_count(explicit_row_count);

    // 3. Create the grid items (in document order) and resolve the named lines in their `grid-row`/`grid-column` styles
    // Absolutely positioned children do not take part in grid placement and do not create implicit tracks,
    // so they are excluded here. Each child's style is read and its named lines resolved exactly once; the
    // results drive both the grid size estimate and item placement below.
    let child_count = tree.child_count(node);
    let vertical = style.writing_mode_is_vertical();
    let mut items: Vec<GridItem> = Vec::with_capacity(child_count);
    let mut placements: Vec<ItemPlacement> = Vec::with_capacity(child_count);
    for (index, child_node) in tree.child_ids(node).enumerate() {
        let child_style = tree.get_grid_child_style(child_node);
        if child_style.box_generation_mode() == BoxGenerationMode::None || child_style.position().is_out_of_flow() {
            continue;
        }
        // sarko patch: subgrid: a child that is `subgrid` in an axis is a subgrid of this grid (only in the
        // grid axis of a grid lanes container); its automatic span comes from its <line-name-list>
        let subgrid_span = |axis| match lanes {
            Some(lanes) if lanes.grid_axis != axis => None,
            _ => child_style.subgrid_span(axis, vertical),
        };
        let (col_subgrid, row_subgrid) = (subgrid_span(AbsoluteAxis::Horizontal), subgrid_span(AbsoluteAxis::Vertical));
        let mut placement = InBothAbsAxis {
            horizontal: name_resolver
                .resolve_column_names(&child_style.grid_column())
                .into_origin_zero(explicit_col_count),
            vertical: name_resolver.resolve_row_names(&child_style.grid_row()).into_origin_zero(explicit_row_count),
        };
        if let Some(span) = col_subgrid {
            placement.horizontal = subgrid::automatic_span(placement.horizontal, span);
        }
        if let Some(span) = row_subgrid {
            placement.vertical = subgrid::automatic_span(placement.vertical, span);
        }
        placements.push(placement);
        let mut item =
            GridItem::new_with_style_and_order(child_node, child_style, align_items, justify_items, index as u16);
        if col_subgrid.is_some() || row_subgrid.is_some() {
            item.make_subgrid(Size { width: col_subgrid.is_some(), height: row_subgrid.is_some() });
        }
        items.push(item);
    }

    // 4. Implicit Grid: Estimate Track Counts
    // Estimate the number of rows and columns in the implicit grid (= the entire grid)
    // This is necessary as part of placement. Doing it early here is a perf optimisation to reduce allocations.
    // sarko patch: grid lanes place items in the grid axis only (lanes.rs); `lanes_auto` marks the
    // auto-placed items and `lanes_occupied` the grid-axis tracks that count as occupied for auto-fit.
    let mut lanes_auto = Vec::new();
    let mut lanes_occupied = Vec::new();
    let (mut final_col_counts, mut final_row_counts, cell_occupancy_matrix) = if let Some(lanes) = lanes {
        let explicit = match lanes.grid_axis {
            AbsoluteAxis::Horizontal => explicit_col_count,
            AbsoluteAxis::Vertical => explicit_row_count,
        };
        let (counts, auto, occupied) = lanes::place_items(&mut items, &placements, lanes, explicit);
        lanes_auto = auto;
        lanes_occupied = occupied;
        match lanes.grid_axis {
            AbsoluteAxis::Horizontal => (counts, lanes::STACKING_COUNTS, None),
            AbsoluteAxis::Vertical => (lanes::STACKING_COUNTS, counts, None),
        }
    } else {
        let (est_col_counts, est_row_counts) =
            compute_grid_size_estimate(explicit_col_count, explicit_row_count, &placements);

        // 5. Grid Item Placement
        // Match items (children) to a definite grid position (row start/end and column start/end position)
        let mut cell_occupancy_matrix = CellOccupancyMatrix::with_track_counts(est_col_counts, est_row_counts);
        // `items` is in document order from here on (placement only fills in each item's grid area). The track
        // sizing and baseline passes sort references to the items rather than the items themselves.
        place_grid_items(&mut cell_occupancy_matrix, &mut items, &placements, style.grid_auto_flow());

        // Extract track counts from previous step (auto-placement can expand the number of tracks)
        let final_col_counts = *cell_occupancy_matrix.track_counts(AbsoluteAxis::Horizontal);
        let final_row_counts = *cell_occupancy_matrix.track_counts(AbsoluteAxis::Vertical);
        (final_col_counts, final_row_counts, Some(cell_occupancy_matrix))
    };

    // sarko patch: subgrid: no implicit tracks in a subgridded axis; items are clamped into the explicit grid
    if subgrid.width.is_some() {
        final_col_counts = subgrid::clamp_items(&mut items, AbsoluteAxis::Horizontal, explicit_col_count);
    }
    if subgrid.height.is_some() {
        final_row_counts = subgrid::clamp_items(&mut items, AbsoluteAxis::Vertical, explicit_row_count);
    }

    GridSetup {
        col_auto_repetition_count,
        row_auto_repetition_count,
        name_resolver,
        items,
        final_col_counts,
        final_row_counts,
        cell_occupancy_matrix,
        lanes_auto,
        lanes_occupied,
    }
}
