//! sarko patch: CSS Grid 2 subgrids (<https://drafts.csswg.org/css-grid-2/#subgrids>).
//!
//! A grid item that is a grid container with `grid-template-columns/rows: subgrid` (and does not establish an
//! independent formatting context) is a subgrid of its parent grid in that axis:
//! - The parent places it as an ordinary item (its automatic span comes from its `<line-name-list>`), then runs
//!   the subgrid's own placement (setup.rs) and adds the subgrid's items, translated into its own grid, to its
//!   track sizing in the subgridded axes (recursively through nested subgrids), with the subgrids'
//!   margin/border/padding at their edges and half their gutter differences as extra margin
//!   (`GridItem::subgrid_margin`). The subgrid itself is stretched there and does not size those tracks.
//! - The parent hands the subgrid its line names and, once known, the sizes and positions of the tracks it
//!   spans through a per-thread pointer to the parent's entries (`publish`/`lookup`): a subgrid is always laid
//!   out by its parent's algorithm, while the parent's stack frame (which owns the entries) is live. The
//!   subgrid's tracks in a subgridded axis are then fixed lengths that line up with the parent's tracks
//!   (`build_tracks`); before the parent has sized that axis they are `auto`.
//! - A subgrid's layout depends on its parent's tracks, which its layout cache key does not capture, so the
//!   parent clears its subgrids' caches whenever it publishes new track sizes.
//!
//! ponytail: not done: grid lanes parents/subgrids, the hypothetical items for empty edge tracks (spec 9, last
//! bullet but two), baseline sharing, orthogonal writing modes, percentages in a subgrid's margin/padding when
//! its items contribute to the parent (resolved against zero there).
use super::explicit_grid::AutoRepeatStrategy;
use super::lanes::Lanes;
use super::setup::setup_grid;
use super::types::{GridItem, GridTrack, NamedLineResolver, TrackCounts};
use super::OriginZeroLine;
use crate::geometry::{AbsoluteAxis, Line, Rect, Size};
use crate::style::{LengthPercentage, MaxTrackSizingFunction, MinTrackSizingFunction, OriginZeroGridPlacement, Overflow};
use crate::style_helpers::TaffyZero;
use crate::tree::{LayoutPartialTreeExt, NodeId};
use crate::util::sys::Vec;
use crate::util::ResolveOrZero;
use crate::{CheapCloneStr, CoreStyle, GridContainerStyle, LayoutGridContainer};

/// What a parent grid gives a subgrid in one subgridded axis
#[derive(Clone, Debug)]
pub(super) struct SubgridAxis<S> {
    /// The number of parent tracks the subgrid spans (its explicit track count)
    pub span: u16,
    /// Names the parent's lines give the subgrid's lines: `(one-indexed subgrid line, name)`
    pub names: Vec<(u32, S)>,
    /// The parent's named areas overlapping the subgrid, clipped: `(name, start line, end line)`
    pub areas: Vec<(S, u32, u32)>,
    /// The parent's gutter size in this axis
    pub parent_gap: f32,
    /// Whether the subgrid's inline direction is the opposite of the parent's (columns only)
    pub reversed: bool,
    /// The logical `(start, end)` of each spanned parent track relative to the first track's start,
    /// once the parent has sized this axis
    pub tracks: Option<Vec<(f32, f32)>>,
}

/// A grid's subgridded axes (width = columns, height = rows)
pub(super) type SubgridAxes<S> = Size<Option<SubgridAxis<S>>>;

/// A subgrid child of the grid being laid out
#[derive(Clone, Debug)]
pub(super) struct SubgridEntry<S> {
    /// The subgrid
    pub node: NodeId,
    /// Its index in the parent's items
    pub item_index: usize,
    /// What the parent gives it in each subgridded axis
    pub axes: SubgridAxes<S>,
    /// Whether the subgrid is auto-placed in a grid lanes container (no line names; its items are sized
    /// as if at every start line)
    pub auto: bool,
    /// The column widths of the subgrid's own items, reported by a rows-only subgrid after sizing its columns
    pub reports: core::cell::RefCell<Vec<(NodeId, f32)>>,
}

#[cfg(feature = "std")]
std::thread_local! {
    /// The `Vec<SubgridEntry<S>>` of the grid whose children are being laid out (null otherwise). Set only by
    /// `publish` from a live stack frame and reset when its guard drops, so it never outlives the layout call
    /// and never points into a tab arena at a snapshot. Const-initialised, no destructor: no allocation.
    static CURRENT: core::cell::Cell<*const ()> = const { core::cell::Cell::new(core::ptr::null()) };
}

/// Guard that restores the previously published entries when dropped
pub(super) struct Published(*const ());

impl Drop for Published {
    fn drop(&mut self) {
        #[cfg(feature = "std")]
        CURRENT.with(|current| current.set(self.0));
    }
}

/// Publish a grid's subgrid entries for its children's layout until the guard drops. The entries must not
/// be mutated while published (drop the guard first, see `republish`).
pub(super) fn publish<S>(entries: &Vec<SubgridEntry<S>>) -> Published {
    #[cfg(feature = "std")]
    return Published(CURRENT.with(|current| current.replace(entries as *const Vec<SubgridEntry<S>> as *const ())));
    #[cfg(not(feature = "std"))]
    {
        let _ = entries;
        Published(core::ptr::null())
    }
}

/// Clear the subgrids' layout caches and publish the (updated) entries, replacing `guard`
pub(super) fn republish<S>(
    tree: &mut impl LayoutGridContainer,
    entries: &Vec<SubgridEntry<S>>,
    guard: &mut Option<Published>,
) {
    *guard = None;
    for entry in entries {
        tree.clear_subgrid_cache(entry.node);
    }
    *guard = Some(publish(entries));
}

/// Record the parent's current track extents (`update_tracks`), clear the caches of the subgrids whose
/// tracks changed and republish
#[allow(clippy::too_many_arguments)]
pub(super) fn refresh<S>(
    tree: &mut impl LayoutGridContainer,
    entries: &mut Vec<SubgridEntry<S>>,
    guard: &mut Option<Published>,
    items: &[GridItem],
    columns: &[GridTrack],
    rows: &[GridTrack],
    axes: Size<bool>,
    positioned: bool,
    rtl: bool,
) {
    *guard = None;
    // Only the subgrids whose parent tracks changed need laying out again
    for (entry, changed) in update_tracks(entries, items, columns, rows, axes, positioned, rtl) {
        if changed {
            tree.clear_subgrid_cache(entry);
        }
    }
    *guard = Some(publish(entries));
}

/// The published entries of the grid laying out the current grid (its parent), as an opaque pointer to
/// keep before the current grid publishes its own (null if none)
pub(super) fn parent_entries() -> *const () {
    #[cfg(feature = "std")]
    return CURRENT.with(|current| current.get());
    #[cfg(not(feature = "std"))]
    core::ptr::null()
}

/// The entries behind a pointer from `parent_entries`
#[allow(unsafe_code)]
fn published<'a, S>(entries: *const ()) -> Option<&'a Vec<SubgridEntry<S>>> {
    #[cfg(feature = "std")]
    {
        let entries = entries as *const Vec<SubgridEntry<S>>;
        // SAFETY: `publish` stored a pointer to entries owned by a grid layout call further up this thread's
        // stack, which outlives the caller (a child layout); they are not mutated while published (only their
        // `reports` cells). All grids of one tree share the custom ident type `S`.
        (!entries.is_null()).then(|| unsafe { &*entries })
    }
    #[cfg(not(feature = "std"))]
    {
        let _ = entries;
        None
    }
}

/// The entry the parent grid published for `node`, if `node` is a subgrid being laid out by its parent
pub(super) fn lookup<S: CheapCloneStr>(node: NodeId) -> Option<SubgridEntry<S>> {
    published::<S>(parent_entries())?.iter().find(|entry| entry.node == node).cloned()
}

/// A rows-only subgrid reports the column widths of its items' grid areas to its parent, which estimates
/// their heights with them when sizing its rows (`measure_columns`)
pub(super) fn report_columns<S>(parent: *const (), node: NodeId, items: &[GridItem], columns: &[GridTrack]) {
    let Some(entry) = published::<S>(parent).and_then(|entries| entries.iter().find(|entry| entry.node == node)) else {
        return;
    };
    let width = |item: &GridItem| columns[item.track_range_excluding_lines(crate::geometry::AbstractAxis::Inline)]
        .iter()
        .map(|track| track.base_size)
        .sum::<f32>();
    *entry.reports.borrow_mut() = items.iter().map(|item| (item.node, width(item))).collect();
}

/// Before sizing its rows, a grid measures its rows-only subgrids at their column widths so that they size
/// their own columns and report their items' widths (`report_columns`), which then replace the subgrid's
/// width as those items' width estimate.
pub(super) fn measure_columns<Tree: LayoutGridContainer>(
    tree: &mut Tree,
    entries: &[SubgridEntry<Tree::CustomIdent>],
    items: &mut [GridItem],
    own_item_count: usize,
    columns: &[GridTrack],
    columns_sized: bool,
) {
    for entry in entries.iter().filter(|entry| entry.axes.width.is_none() && entry.axes.height.is_some()) {
        // Measure it as the parent would measure its height (its own width constraints apply)
        let subgrid = &mut items[entry.item_index];
        // (A row grid lanes container's columns are its stacking axis: indefinite)
        let area: Option<f32> = columns_sized.then(|| {
            columns[subgrid.track_range_excluding_lines(crate::geometry::AbstractAxis::Inline)]
                .iter()
                .map(|track| track.base_size)
                .sum()
        });
        let grid_area_size = Size { width: area, height: None };
        subgrid.min_content_contribution(crate::geometry::AbstractAxis::Block, tree, grid_area_size, grid_area_size);
        let reports = entry.reports.borrow();
        for item in items[own_item_count..].iter_mut() {
            if let Some(&(_, width)) = reports.iter().find(|(node, _)| *node == item.node) {
                item.subgrid_area.width = Some(width);
                item.subgrid_margin.left = 0.0;
                item.subgrid_margin.right = 0.0;
            }
        }
    }
}

/// Give a subgrid with an automatic span in an axis the span of its `<line-name-list>`
pub(super) fn automatic_span(placement: Line<OriginZeroGridPlacement>, span: u16) -> Line<OriginZeroGridPlacement> {
    use crate::style::GenericGridPlacement as P;
    match (placement.start, placement.end) {
        (P::Auto | P::Line(_), P::Auto) => Line { start: placement.start, end: P::Span(span) },
        (P::Auto, P::Line(_)) => Line { start: P::Span(span), end: placement.end },
        _ => placement,
    }
}

/// Clamp the items' placements in a subgridded axis into its `count` explicit tracks
pub(super) fn clamp_items(items: &mut [GridItem], axis: AbsoluteAxis, count: u16) -> TrackCounts {
    let count = count.max(1) as i16;
    for item in items {
        let line = match axis {
            AbsoluteAxis::Horizontal => &mut item.column,
            AbsoluteAxis::Vertical => &mut item.row,
        };
        let start = line.start.0.clamp(0, count - 1);
        let end = line.end.0.clamp(start + 1, count);
        *line = Line { start: OriginZeroLine(start), end: OriginZeroLine(end) };
    }
    TrackCounts::from_raw(0, count as u16, 0)
}

/// What a grid gives a subgrid placed at `line` in `axis` (names, gutter), its track sizes left for later
fn axis_input<S: CheapCloneStr>(
    name_resolver: &NamedLineResolver<S>,
    axis: AbsoluteAxis,
    line: Line<OriginZeroLine>,
    parent_gap: f32,
    reversed: bool,
) -> SubgridAxis<S> {
    let span = line.span();
    let (names, areas) = name_resolver.subgrid_names(axis, line.start, span, reversed);
    SubgridAxis { span, names, areas, parent_gap, reversed, tracks: None }
}

/// The entries for the subgrid items of a grid (`rtl`: its direction), with names but no track sizes yet
pub(super) fn entries<Tree: LayoutGridContainer>(
    tree: &Tree,
    items: &[GridItem],
    lanes_auto: &[bool],
    name_resolver: &NamedLineResolver<Tree::CustomIdent>,
    gap: Size<f32>,
    rtl: bool,
) -> Vec<SubgridEntry<Tree::CustomIdent>> {
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.subgrid.width || item.subgrid.height)
        .map(|(item_index, item)| {
            let reversed = tree.get_grid_child_style(item.node).direction().is_rtl() != rtl;
            let auto = lanes_auto.get(item_index).copied().unwrap_or(false);
            let mut entry = SubgridEntry {
                node: item.node,
                item_index,
                auto,
                reports: Default::default(),
                axes: Size {
                    width: item.subgrid.width.then(|| {
                        axis_input(name_resolver, AbsoluteAxis::Horizontal, item.column, gap.width, reversed)
                    }),
                    height: item
                        .subgrid
                        .height
                        .then(|| axis_input(name_resolver, AbsoluteAxis::Vertical, item.row, gap.height, false)),
                },
            };
            // An auto-placed grid lanes subgrid does not inherit line names (its placement comes after sizing)
            if auto {
                for axis in [&mut entry.axes.width, &mut entry.axes.height].into_iter().flatten() {
                    axis.names.clear();
                    axis.areas.clear();
                }
            }
            entry
        })
        .collect()
}

/// Add the items of the subgrids (recursively) to `items`, in the grid's coordinates, for its track sizing.
/// A subgrid without items is sized as an ordinary item instead.
pub(super) fn collect_items<Tree: LayoutGridContainer>(
    tree: &Tree,
    entries: &[SubgridEntry<Tree::CustomIdent>],
    items: &mut Vec<GridItem>,
    rtl: bool,
    lanes: Option<(AbsoluteAxis, TrackCounts)>,
) {
    for entry in entries {
        let item = &items[entry.item_index];
        let (mask, area) = (item.subgrid, (item.column, item.row));
        let first = items.len();
        if collect(tree, entry.node, &entry.axes, mask, area, Rect::ZERO, rtl, entry.auto, items) == 0 {
            items[entry.item_index].sizes_axis = Size { width: true, height: true };
        }
        // Grid lanes: the items of an auto-placed subgrid are sized at every start line of the grid axis
        if let (true, Some((axis, counts))) = (entry.auto, lanes) {
            let collected = items.split_off(first);
            let (start, end) = (counts.implicit_start_line(), counts.implicit_end_line());
            for item in collected {
                let span = item.placement(axis_abstract(axis)).span().min(counts.len() as u16).max(1);
                let mut line = start;
                while line + span <= end {
                    let mut copy = item.clone();
                    let placed = Line { start: line, end: line + span };
                    match axis {
                        AbsoluteAxis::Horizontal => copy.column = placed,
                        AbsoluteAxis::Vertical => copy.row = placed,
                    }
                    items.push(copy);
                    line += 1u16;
                }
            }
        }
    }
}

/// The abstract axis of a physical one (horizontal writing modes)
fn axis_abstract(axis: AbsoluteAxis) -> crate::geometry::AbstractAxis {
    match axis {
        AbsoluteAxis::Horizontal => crate::geometry::AbstractAxis::Inline,
        AbsoluteAxis::Vertical => crate::geometry::AbstractAxis::Block,
    }
}

/// Add the items of subgrid `node` that reach the ancestor grid in the `mask` axes to `out` and return how
/// many. `area` is the subgrid's grid area in the ancestor's coordinates (columns, rows) and `inherited` its
/// own extra margin there; `ancestor_rtl` is the ancestor grid's direction. `anywhere`: the items may end
/// up at any position (auto-placed grid lanes subgrid), so each side gets the larger of the subgrid's
/// edge and its half gutter difference.
#[allow(clippy::too_many_arguments)]
fn collect<Tree: LayoutGridContainer>(
    tree: &Tree,
    node: NodeId,
    axes: &SubgridAxes<Tree::CustomIdent>,
    mask: Size<bool>,
    area: (Line<OriginZeroLine>, Line<OriginZeroLine>),
    inherited: Rect<f32>,
    ancestor_rtl: bool,
    anywhere: bool,
    out: &mut Vec<GridItem>,
) -> usize {
    let style = tree.get_grid_container_style(node);
    let calc = |val, basis| tree.calc(val, basis);
    let own_gap = style.gap().map(|gap| gap.resolve_or_zero(None, calc));
    let gap_is_normal = style.gap_is_normal();
    let used_gap = Size {
        width: match &axes.width {
            Some(axis) if gap_is_normal.width => axis.parent_gap,
            _ => own_gap.width,
        },
        height: match &axes.height {
            Some(axis) if gap_is_normal.height => axis.parent_gap,
            _ => own_gap.height,
        },
    };
    let rtl = style.direction().is_rtl();
    let edges = edges(&style, None, calc);
    let (align_items, justify_items) = (style.align_items(), style.justify_items());
    // A grid lanes subgrid places its items in its grid axis only
    let lanes = Lanes::from_style(&style);
    let setup = setup_grid(
        tree,
        node,
        &style,
        Size::NONE,
        Size {
            width: AutoRepeatStrategy::MinRepetitionsThatDoOverflow,
            height: AutoRepeatStrategy::MinRepetitionsThatDoOverflow,
        },
        lanes,
        None,
        align_items,
        justify_items,
        axes,
    );
    drop(style);

    // Physical left/right <-> this subgrid's logical inline start/end
    let logical = |line: Line<f32>| if rtl { Line { start: line.end, end: line.start } } else { line };
    let (edge_x, inherited_x) = (logical(edges.horizontal_components()), logical(inherited.horizontal_components()));
    let (edge_y, inherited_y) = (edges.vertical_components(), inherited.vertical_components());
    // The extra margin of an item at lines `line` of this subgrid in one axis
    // (an item that may end up anywhere takes the larger of the two at each side)
    let extra = |line: Line<OriginZeroLine>, span: u16, half_gap: f32, edge: Line<f32>, inh: Line<f32>, anywhere: bool| {
        let side = |at_edge: bool, edge: f32| match (at_edge, anywhere) {
            (true, _) => edge,
            (false, true) => edge.max(half_gap),
            (false, false) => half_gap,
        };
        Line { start: side(line.start.0 == 0, inh.start + edge.start), end: side(line.end.0 as u16 >= span, inh.end + edge.end) }
    };
    let whole = Line { start: OriginZeroLine(0), end: OriginZeroLine(i16::MAX) };
    // Translate an item at `local` lines of this subgrid into the ancestor's grid and give it its extra margin
    let place = |item: &mut GridItem, local: (Line<OriginZeroLine>, Line<OriginZeroLine>), anywhere: bool| {
        let column_margin = match (&axes.width, mask.width) {
            (Some(axis), true) => {
                let span = axis.span as i16;
                item.column = match rtl != ancestor_rtl {
                    false => Line { start: area.0.start + local.0.start, end: area.0.start + local.0.end },
                    true => Line {
                        start: area.0.start + OriginZeroLine(span - local.0.end.0),
                        end: area.0.start + OriginZeroLine(span - local.0.start.0),
                    },
                };
                let half_gap = (used_gap.width - axis.parent_gap) / 2.0;
                extra(local.0, axis.span, half_gap, edge_x, inherited_x, anywhere)
            }
            _ => {
                item.column = area.0;
                extra(whole, 1, 0.0, edge_x, inherited_x, false)
            }
        };
        let column_margin = logical(column_margin);
        let row_margin = match (&axes.height, mask.height) {
            (Some(axis), true) => {
                item.row = Line { start: area.1.start + local.1.start, end: area.1.start + local.1.end };
                let half_gap = (used_gap.height - axis.parent_gap) / 2.0;
                extra(local.1, axis.span, half_gap, edge_y, inherited_y, anywhere)
            }
            _ => {
                item.row = area.1;
                extra(whole, 1, 0.0, edge_y, inherited_y, false)
            }
        };
        item.subgrid_margin =
            Rect { left: column_margin.start, right: column_margin.end, top: row_margin.start, bottom: row_margin.end };
        item.sizes_axis = Size { width: mask.width && !item.subgrid.width, height: mask.height && !item.subgrid.height };
    };

    let mut count = 0;
    for (index, mut item) in setup.items.into_iter().enumerate() {
        let local = (item.column, item.row);
        // A grid lanes subgrid's auto-placed item may end up at any start line of its grid axis
        if let Some(lanes) = lanes.filter(|_| setup.lanes_auto.get(index).copied().unwrap_or(false)) {
            let subgridded = match lanes.grid_axis {
                AbsoluteAxis::Horizontal => &axes.width,
                AbsoluteAxis::Vertical => &axes.height,
            };
            if let Some(subgridded) = subgridded {
                let item_span = item.placement(axis_abstract(lanes.grid_axis)).span().min(subgridded.span).max(1) as i16;
                for start in 0..=(subgridded.span as i16 - item_span) {
                    let lines = Line { start: OriginZeroLine(start), end: OriginZeroLine(start + item_span) };
                    let local = match lanes.grid_axis {
                        AbsoluteAxis::Horizontal => (lines, local.1),
                        AbsoluteAxis::Vertical => (local.0, lines),
                    };
                    let mut copy = item.clone();
                    place(&mut copy, local, true);
                    copy.sizes_axis = mask;
                    out.push(copy);
                    count += 1;
                }
                continue;
            }
        }
        place(&mut item, local, anywhere);

        // A nested subgrid's items reach the ancestor through the axes it shares with this subgrid's mask;
        // one without items is sized as an ordinary item
        let nested = Size { width: item.subgrid.width && mask.width, height: item.subgrid.height && mask.height };
        if nested.width || nested.height {
            let reversed = tree.get_grid_child_style(item.node).direction().is_rtl() != rtl;
            let resolver = &setup.name_resolver;
            let item_axes = Size {
                width: item.subgrid.width.then(|| {
                    axis_input(resolver, AbsoluteAxis::Horizontal, local.0, used_gap.width, reversed)
                }),
                height: item
                    .subgrid
                    .height
                    .then(|| axis_input(resolver, AbsoluteAxis::Vertical, local.1, used_gap.height, false)),
            };
            let area = (item.column, item.row);
            match collect(tree, item.node, &item_axes, nested, area, item.subgrid_margin, ancestor_rtl, anywhere, out) {
                0 => item.sizes_axis = mask,
                pushed => count += pushed,
            }
        }
        if item.sizes_axis.width || item.sizes_axis.height {
            out.push(item);
            count += 1;
        }
    }
    count
}

/// A grid's margin, border, padding and scrollbar gutter at each edge (physical); percentages resolve
/// against `basis` (the grid area's width)
fn edges<S: GridContainerStyle>(
    style: &S,
    basis: Option<f32>,
    calc: impl Fn(crate::style::CalcHandle, f32) -> f32 + Copy,
) -> Rect<f32> {
    let margin = style.margin().resolve_or_zero(basis, calc);
    let padding = style.padding().resolve_or_zero(basis, calc);
    let border = style.border().resolve_or_zero(basis, calc);
    // A vertical scrollbar takes inline space at the end edge; a horizontal one block space at the bottom
    let overflow = style.overflow();
    let scrollbar = |overflow: Overflow| if overflow == Overflow::Scroll { style.scrollbar_width() } else { 0.0 };
    let gutter = Rect { left: 0.0, right: scrollbar(overflow.y), top: 0.0, bottom: scrollbar(overflow.x) };
    margin + padding + border + gutter
}

/// The logical extents of the parent tracks a subgrid spans (`indexes`: its lines as track vector indexes),
/// from the tracks' offsets once positioned, or from their sizes before that
pub(super) fn track_extents(tracks: &[GridTrack], indexes: Line<u16>, positioned: bool, reversed: bool) -> Vec<(f32, f32)> {
    // Track, gutter, track, ..., track
    let spanned = &tracks[indexes.start as usize + 1..indexes.end as usize];
    if positioned {
        let first = &spanned[0];
        spanned
            .iter()
            .step_by(2)
            .map(|track| match reversed {
                false => (track.offset - first.offset, track.offset + track.base_size - first.offset),
                true => {
                    let origin = first.offset + first.base_size;
                    (origin - track.offset - track.base_size, origin - track.offset)
                }
            })
            .collect()
    } else {
        let mut position = 0.0;
        let mut extents = Vec::with_capacity(spanned.len() / 2 + 1);
        for (index, track) in spanned.iter().enumerate() {
            if index % 2 == 0 {
                extents.push((position, position + track.base_size));
            }
            position += track.base_size;
        }
        extents
    }
}

/// Record the parent's current track extents in the entries' `axes` (width = columns, height = rows);
/// yields each subgrid and whether its extents changed
pub(super) fn update_tracks<'a, S: 'a>(
    entries: &'a mut [SubgridEntry<S>],
    items: &'a [GridItem],
    columns: &'a [GridTrack],
    rows: &'a [GridTrack],
    axes: Size<bool>,
    positioned: bool,
    rtl: bool,
) -> impl Iterator<Item = (NodeId, bool)> + 'a {
    entries.iter_mut().map(move |entry| {
        let item = &items[entry.item_index];
        let mut changed = false;
        let mut set = |axis: &mut SubgridAxis<S>, extents: Vec<(f32, f32)>| {
            changed |= axis.tracks.as_ref() != Some(&extents);
            axis.tracks = Some(extents);
        };
        if let (Some(axis), true) = (&mut entry.axes.width, axes.width) {
            set(axis, track_extents(columns, item.column_indexes, positioned, rtl));
        }
        if let (Some(axis), true) = (&mut entry.axes.height, axes.height) {
            set(axis, track_extents(rows, item.row_indexes, positioned, false));
        }
        (entry.node, changed)
    })
}

/// Build a subgrid's tracks in a subgridded axis. With the parent's track extents, each track is a fixed
/// length such that the subgrid's gutters (`own_gap`, or the parent's for `normal`) are centred on the
/// parent's and its outer tracks end at its content box (`edges`: the logical start/end margin, border,
/// padding and scrollbar gutter). Before the parent has sized the axis, the tracks are `auto`.
pub(super) fn build_tracks<S>(tracks: &mut Vec<GridTrack>, axis: &SubgridAxis<S>, own_gap: Option<f32>, edges: Line<f32>) {
    let count = axis.span as usize;
    tracks.clear();
    tracks.reserve(count * 2 + 1);
    tracks.push(GridTrack::gutter(LengthPercentage::ZERO));
    // In the subgrid's own logical order
    let reversed: Option<Vec<(f32, f32)>> = axis.tracks.as_ref().filter(|_| axis.reversed).map(|parent| {
        let total = parent.last().map(|track| track.1).unwrap_or(0.0);
        parent.iter().rev().map(|&(start, end)| (total - end, total - start)).collect()
    });
    match reversed.as_ref().or(axis.tracks.as_ref()) {
        Some(parent) if parent.len() == count => {
            let gutter = |i: usize| own_gap.unwrap_or(parent[i].0 - parent[i - 1].1);
            let middle = |i: usize| (parent[i - 1].1 + parent[i].0) / 2.0;
            let start = |i: usize| if i == 0 { edges.start } else { middle(i) + gutter(i) / 2.0 };
            let end = |i: usize| if i + 1 == count { parent[i].1 - edges.end } else { middle(i + 1) - gutter(i + 1) / 2.0 };
            for i in 0..count {
                let size = (end(i) - start(i)).max(0.0);
                tracks.push(GridTrack::new(MinTrackSizingFunction::length(size), MaxTrackSizingFunction::length(size)));
                let next_gutter = if i + 1 < count { gutter(i + 1).max(0.0) } else { 0.0 };
                tracks.push(GridTrack::gutter(LengthPercentage::length(next_gutter)));
            }
        }
        _ => {
            let gap = LengthPercentage::length(own_gap.unwrap_or(axis.parent_gap));
            for _ in 0..count {
                tracks.push(GridTrack::new(MinTrackSizingFunction::auto(), MaxTrackSizingFunction::auto()));
                tracks.push(GridTrack::gutter(gap));
            }
        }
    }
    tracks.first_mut().unwrap().collapse();
    tracks.last_mut().unwrap().collapse();
}

/// A subgrid's logical margin, border, padding and scrollbar gutter in each axis, for `build_tracks`
pub(super) fn own_edges<S: GridContainerStyle>(
    style: &S,
    basis: Option<f32>,
    rtl: bool,
    calc: impl Fn(crate::style::CalcHandle, f32) -> f32 + Copy,
) -> Size<Line<f32>> {
    let edges = edges(style, basis, calc);
    let horizontal = edges.horizontal_components();
    Size {
        width: if rtl { Line { start: horizontal.end, end: horizontal.start } } else { horizontal },
        height: edges.vertical_components(),
    }
}
