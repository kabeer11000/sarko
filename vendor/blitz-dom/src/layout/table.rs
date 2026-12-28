use blitz_traits::node_id::NodeId;
use std::{ops::Range, sync::Arc};
use style::logical_geometry::WritingMode;
use style::properties::ComputedValues;
use stylo_taffy::CopyStyleGetters;

use atomic_refcell::AtomicRefCell;
use thin_vec::ThinVec;
use markup5ever::local_name;
use style::servo_arc::Arc as ServoArc;
use style::typed_om::NumericBaseType;
use style::values::computed::calc::CalcPercentageLeaf;
use style::values::computed::length_percentage::{
    CalcLengthPercentage, CalcNode, ComputedLeaf, Unpacked as UnpackedLengthPercentage,
};
use style::values::computed::{Length, LengthPercentage};
use style::values::generics::Optional;
use style::values::specified::box_::{DisplayInside, DisplayOutside};
use style::{
    Atom, computed_values::border_collapse::T as BorderCollapse,
    computed_values::table_layout::T as TableLayout, values::computed::BorderStyle,
};
use style_traits::values::specified::AllowedNumericType;
use taffy::{
    CalcHandle, DetailedGridInfo, LayoutPartialTree as _, ResolveOrZero, TrackSizingFunction,
    style_helpers,
};

use crate::BaseDocument;
use crate::layout::LayoutPassState;

use super::damage::{CONSTRUCT_BOX, CONSTRUCT_DESCENDENT, CONSTRUCT_FC};
use super::resolve_calc_value;
use super::table_borders::{CollapsedBorders, set_collapsed_border};
use super::table_fixup::{TablePart, table_children};

#[path = "table_collect.rs"]
mod collect;
use collect::{ColumnCursor, collect_columns, collect_table_cells};

pub struct TableTreeWrapper<'a, 'doc> {
    pub(crate) doc: &'a mut LayoutPassState<'doc>,
    pub(crate) ctx: Arc<TableContext>,
}

// Deliberately not `Clone`: `style` may hold raw pointers into `calc_values`.
#[derive(Debug)]
pub struct TableContext {
    pub style: taffy::Style<Atom>,
    pub cells: Vec<TableCell>,
    /// Absolutely positioned descendants of the table's row groups and rows (and of the
    /// table itself). They take no part in the table grid.
    pub oof_children: Vec<(NodeId, taffy::Position)>,
    pub rows: Vec<TableRow>,
    pub columns: Vec<TableColumn>,
    pub computed_grid_info: AtomicRefCell<Option<DetailedGridInfo<Atom>>>,
    /// sarko patch: the resolved borders, in the collapsed borders model
    pub collapsed: Option<CollapsedBorders>,
    /// Backing storage for `calc()` track sizes synthesised by the table layout code.
    /// Taffy stores calc values as raw pointers, so these must outlive the `style`.
    #[allow(dead_code)]
    calc_values: Vec<LengthPercentage>,
    // sarko patch: `style`, the cell styles and the column sizes point into these computed
    // styles for `calc()`. A restyle that keeps the table's boxes would otherwise free them
    // under a later layout (access violation).
    #[allow(dead_code)]
    computed: Vec<ServoArc<ComputedValues>>,
    /// Fixed table layout: columns ignore their content
    pub(crate) is_fixed: bool,
    /// Captions, in tree order
    pub captions: Vec<NodeId>,
    /// The height the captions took above and below the grid in the last layout: the table's
    /// background and borders are painted between them
    pub caption_inset: AtomicRefCell<(f32, f32)>,
}

// #[derive(Debug, Clone, Eq, PartialEq)]
// pub enum TableItemKind {
//     Row,
//     Cell,
// }

#[derive(Debug, Clone)]
pub struct TableCell {
    // kind: TableItemKind,
    pub node_id: NodeId,
    /// Index (into `TableContext::rows`) of the row the cell originates in
    pub row: u16,
    /// Index of the column the cell originates in
    pub column: u16,
    /// Rows and columns covered, the rows within the cell's row group
    pub rowspan: u16,
    pub colspan: u16,
    style: taffy::Style<Atom>,
}

impl TableCell {
    /// End the cell at row `end` at the latest
    fn clamp_rowspan(&mut self, end: usize) {
        self.rowspan = self.rowspan.min((end - self.row as usize) as u16);
        self.style.grid_row.end = style_helpers::span(self.rowspan);
    }
}

#[derive(Debug, Clone)]
pub struct TableColumn {
    pub node_id: NodeId,
    /// The column group (if any) that contains the column
    pub group: Option<NodeId>,
}

#[derive(Debug, Clone)]
pub struct TableRow {
    // kind: TableItemKind,
    pub node_id: NodeId,
    /// The row group (if any) that contains the row
    pub group: Option<NodeId>,
    /// The row's specified `height`, if it is a length
    pub height: Option<f32>,
    /// Whether the row or any cell originating in it (and spanning only this row) has a
    /// specified length `height`. Such rows do not receive excess table height when there
    /// are unconstrained rows to receive it instead.
    pub is_constrained: bool,
}

/// The used width of one border side: border widths are not adjusted for
/// border-style in computed styles, so a border with `none`/`hidden` style
/// must be treated as zero-width.
/// The writing mode the table's grid runs in (the table's own)
#[cfg_attr(not(feature = "writing-mode"), allow(unused_variables))]
fn table_wm(doc: &BaseDocument, table_root_node_id: NodeId) -> WritingMode {
    #[cfg(feature = "writing-mode")]
    {
        if doc.try_root_element().map(|root| root.id) == Some(table_root_node_id) {
            doc.root_layout_wm(table_root_node_id)
        } else {
            doc.nodes[table_root_node_id].writing_mode()
        }
    }
    #[cfg(not(feature = "writing-mode"))]
    {
        WritingMode::empty()
    }
}

/// Convert a table part's style into the table's writing mode
fn table_taffy_style(style: &ComputedValues, table_wm: WritingMode) -> taffy::Style<Atom> {
    stylo_taffy::to_taffy_style_in(style, table_wm)
}

pub(super) fn side_width(width: app_units::Au, style: BorderStyle) -> f32 {
    if style.none_or_hidden() {
        0.0
    } else {
        width.to_f32_px()
    }
}

/// Build a `calc(<percent> + <length>)` track sizing function. The calc value is
/// boxed and stored in `calc_values` so that the raw pointer Taffy holds stays valid.
fn percent_plus_length(
    calc_values: &mut Vec<LengthPercentage>,
    percent: f32,
    length: f32,
) -> TrackSizingFunction {
    let node = CalcNode::Sum(
        vec![
            CalcNode::Leaf(ComputedLeaf::Percentage(CalcPercentageLeaf::new(
                percent,
                Optional::Some(NumericBaseType::Length),
            ))),
            CalcNode::Leaf(ComputedLeaf::Length(Length::new(length))),
        ]
        .into(),
    );
    let value = LengthPercentage::new_calc(node, AllowedNumericType::NonNegative);
    let dim = match value.unpack() {
        UnpackedLengthPercentage::Calc(calc) => {
            let ptr = calc as *const CalcLengthPercentage as *const ();
            // SAFETY: the pointer targets the heap allocation owned by `value`, which
            // is kept alive by `calc_values` for as long as the TableContext exists.
            unsafe {
                taffy::Dimension::from_raw(taffy::CompactLength::calc(CalcHandle::from_ptr(ptr)))
            }
        }
        UnpackedLengthPercentage::Length(len) => style_helpers::length(len.px()),
        UnpackedLengthPercentage::Percentage(p) => style_helpers::percent(p.0),
    };
    calc_values.push(value);
    dim.into()
}

/// A cell whose length `width` (with its padding and border) sizes its columns
struct WidthCell {
    /// Index into the cells
    cell: usize,
    width: f32,
}

/// sarko patch: the tracks of the automatic table layout. A column is at least as wide as its
/// content whatever its width, and columns with widths share the rest of a table with a definite
/// width when no column without one can take it. `occupied`: columns sized by a cell.
/// ponytail: percentages do nothing in a table without a width (browsers widen the table).
fn auto_layout_tracks(columns: &mut [TrackSizingFunction], occupied: &[bool], definite: bool) {
    use taffy::CompactLength;
    let has = |columns: &[TrackSizingFunction], tag| columns.iter().any(|c| c.max.into_raw().tag() == tag);
    let grows = if !definite || has(columns, CompactLength::AUTO_TAG) {
        None
    } else if has(columns, CompactLength::LENGTH_TAG) {
        Some(CompactLength::LENGTH_TAG)
    } else {
        Some(CompactLength::PERCENT_TAG)
    };
    for (column, occupied) in columns.iter_mut().zip(occupied) {
        let raw = column.max.into_raw();
        if raw.tag() != CompactLength::LENGTH_TAG && raw.tag() != CompactLength::PERCENT_TAG {
            continue;
        }
        if raw.tag() == CompactLength::PERCENT_TAG && !definite {
            *column = style_helpers::auto();
            continue;
        }
        if !occupied && grows.is_none() {
            continue;
        }
        *column = if grows == Some(raw.tag()) {
            // Factors that sum to less than 1 would leave space over
            let scale = if raw.tag() == CompactLength::PERCENT_TAG { 100.0 } else { 1.0 };
            style_helpers::minmax(style_helpers::min_content(), style_helpers::fr(raw.value() * scale))
        } else {
            style_helpers::minmax(style_helpers::min_content(), column.max)
        };
    }
}

pub(crate) fn build_table_context(
    doc: &mut BaseDocument,
    table_root_node_id: NodeId,
    anonymous: &mut ThinVec<NodeId>,
) -> (TableContext, Vec<NodeId>) {
    let mut cells: Vec<TableCell> = Vec::new();
    let mut oof_children: Vec<(NodeId, taffy::Position)> = Vec::new();
    let mut rows: Vec<TableRow> = Vec::new();
    let mut row = 0u16;
    let mut cursor = ColumnCursor::default();

    let wm = table_wm(doc, table_root_node_id);
    // sarko patch: misparented content gets anonymous rows (and cells)
    let children = table_children(doc, table_root_node_id, TablePart::Table, anonymous);
    let root_node = &doc.nodes[table_root_node_id];

    let Some(stylo_styles) = root_node.primary_styles() else {
        panic!("Ignoring table because it has no styles");
    };

    let mut style = table_taffy_style(&stylo_styles, wm);
    style.item_is_table = true;
    // Use `dense` row-flow so that each cell scans the row from its
    // leftmost column for the first free track. Without `dense`,
    // `place_definite_secondary_axis_item` keeps a per-item secondary
    // cursor across rows, which means cells in later rows do not
    // backfill columns freed up by rowspan cells from earlier rows.
    style.grid_auto_flow = taffy::GridAutoFlow::RowDense;
    style.grid_auto_columns = Vec::new();
    style.grid_auto_rows = Vec::new();

    // The fixed table layout algorithm only applies when the table has a non-auto width
    let is_fixed = match stylo_styles.clone_table_layout() {
        TableLayout::Fixed => !style.size.width.is_auto(),
        TableLayout::Auto => false,
    };

    let border_collapse = stylo_styles.clone_border_collapse();
    let border_spacing = stylo_styles.clone_border_spacing().0;

    drop(stylo_styles);

    let mut columns: Vec<TableColumn> = Vec::new();
    let mut column_sizes: Vec<taffy::TrackSizingFunction> = Vec::new();
    for child_id in children.iter().copied() {
        collect_columns(doc, child_id, wm, &mut columns, &mut column_sizes);
    }
    let mut captions: Vec<NodeId> = Vec::new();
    for child_id in children.iter().copied() {
        if doc.nodes[child_id]
            .display_style()
            .is_some_and(|d| d.outside() == DisplayOutside::TableCaption)
        {
            captions.push(child_id);
        }
    }
    let mut width_cells: Vec<WidthCell> = Vec::new();
    // Percentage widths set on first-row cells: (column index, percentage, padding + border)
    let mut percent_columns: Vec<(u16, f32, f32)> = Vec::new();
    let mut calc_values: Vec<LengthPercentage> = Vec::new();
    // sarko patch: the first header group is laid out before the other rows and the first footer
    // group after them; any more of them are ordinary row groups (CSS 2.2 section 17.2)
    let first_group = |kind: DisplayInside| {
        children.iter().copied().find(|id| doc.nodes[*id].display_style().is_some_and(|d| d.inside() == kind))
    };
    let (header, footer) = (first_group(DisplayInside::TableHeaderGroup), first_group(DisplayInside::TableFooterGroup));
    for order in 0..3 {
        for child_id in children.iter().copied() {
            let group = match Some(child_id) {
                id if id == header => 0,
                id if id == footer => 2,
                _ => 1,
            };
            if group != order {
                continue;
            }
            collect_table_cells(
                doc,
                child_id,
                wm,
                is_fixed,
                border_collapse,
                &mut row,
                &mut cursor,
                &mut cells,
                &mut oof_children,
                &mut rows,
                &mut column_sizes,
                &mut width_cells,
                &mut percent_columns,
                anonymous,
            );
        }
    }
    for cell in &mut cells {
        cell.clamp_rowspan(rows.len());
    }
    let remaining_column = if is_fixed {
        style_helpers::minmax(style_helpers::length(0.0), style_helpers::fr(1.0))
    } else {
        style_helpers::auto()
    };
    // Trailing `<col>` columns which contain no cells and have no definite width
    // (i.e. would be zero-width) are dropped, so they don't add border-spacing. A percentage is
    // not definite in a table without a width.
    let auto_width = style.size.width.is_auto();
    while column_sizes.len() > cursor.num_columns as usize
        && column_sizes.last().is_some_and(|c| {
            c.min.into_raw().tag() == taffy::CompactLength::AUTO_TAG
                || (auto_width && c.max.into_raw().tag() == taffy::CompactLength::PERCENT_TAG)
        })
    {
        column_sizes.pop();
        columns.pop();
    }
    let num_columns = cursor.num_columns.max(column_sizes.len() as u16);
    column_sizes.resize(num_columns as usize, remaining_column);

    // sarko patch: collapsed borders. The cells were collected without borders, so add theirs to
    // the columns they size.
    let rtl = style.direction == taffy::Direction::Rtl;
    let resolves = CollapsedBorders::fits(rows.len(), num_columns as usize);
    if border_collapse == BorderCollapse::Collapse && !resolves {
        // Too big to resolve: every cell keeps its own borders
        for cell in &mut cells {
            if let Some(own) = doc.nodes[cell.node_id].primary_styles() {
                cell.style.border = table_taffy_style(&own, wm).border;
            }
        }
    }
    let collapsed = (border_collapse == BorderCollapse::Collapse && resolves).then(|| {
        CollapsedBorders::resolve(doc, table_root_node_id, wm, rtl, &cells, &rows, &columns, num_columns as usize)
    });
    for cell in &mut cells {
        let halves = collapsed.as_ref().map(|b| b.halves(b.area(cell)));
        if let Some(halves) = halves {
            cell.style.border = halves.map(style_helpers::length);
        }
        set_collapsed_border(doc, cell.node_id, collapsed.as_ref().zip(halves).map(|(b, h)| b.to_physical(h)));
    }
    if let Some(borders) = &collapsed {
        let insets = |cell: &TableCell| match cell.style.box_sizing {
            taffy::BoxSizing::ContentBox => {
                let halves = borders.halves(borders.area(cell));
                halves.left + halves.right
            }
            taffy::BoxSizing::BorderBox => 0.0,
        };
        for WidthCell { cell, width } in &mut width_cells {
            *width += insets(&cells[*cell]);
        }
        for (column, _, extra) in &mut percent_columns {
            *extra += cells.iter().find(|cell| cell.column == *column).map_or(0.0, insets);
        }
        let halves = borders.table_halves();
        style.border = halves.map(style_helpers::length);
        style.padding = taffy::Rect::ZERO.map(style_helpers::length);
        set_collapsed_border(doc, table_root_node_id, Some(borders.to_physical(halves)));
    } else {
        set_collapsed_border(doc, table_root_node_id, None);
    }
    // sarko patch: columns take the widest of their cells' widths. In the fixed layout only
    // first-row cells are here.
    let mut occupied = vec![false; column_sizes.len()];
    for cell in cells.iter().filter(|cell| cell.colspan == 1) {
        occupied[cell.column as usize] = true;
    }
    let length_of = |size: &TrackSizingFunction| {
        let raw = size.max.into_raw();
        (raw.tag() == taffy::CompactLength::LENGTH_TAG).then(|| raw.value())
    };
    let is_open = |size: &TrackSizingFunction| size.max.is_auto() || size.max == remaining_column.max;
    let (single, spanning): (Vec<_>, Vec<_>) = width_cells.into_iter().partition(|w| cells[w.cell].colspan == 1);
    for WidthCell { cell, width } in single {
        let size = &mut column_sizes[cells[cell].column as usize];
        if let Some(old) = length_of(size) {
            *size = style_helpers::length(old.max(width));
        } else if is_open(size) {
            *size = style_helpers::length(width);
        }
    }
    // What a spanning cell asks for beyond the columns that have a width goes to those without.
    // ponytail: nothing if there are none; browsers then widen the columns in proportion.
    for WidthCell { cell, width } in spanning {
        let (column, span) = (cells[cell].column as usize, cells[cell].colspan as usize);
        let sizes = &mut column_sizes[column..column + span];
        let spacing = if border_collapse == BorderCollapse::Collapse { 0.0 } else { border_spacing.width.px() };
        let taken: f32 = sizes.iter().filter_map(length_of).sum();
        let open = sizes.iter().filter(|size| is_open(size)).count();
        let share = ((width - spacing * (span - 1) as f32 - taken) / open.max(1) as f32).max(0.0);
        for (size, occupied) in sizes.iter_mut().zip(&mut occupied[column..]) {
            if is_open(size) {
                *size = style_helpers::length(share);
                *occupied = true;
            }
        }
    }
    if !is_fixed {
        auto_layout_tracks(&mut column_sizes, &occupied, !style.size.width.is_auto());
    }
    if is_fixed {
        // In the fixed table layout algorithm, percentage column widths resolve against
        // the table's content width minus the horizontal border-spacing between columns,
        // whereas Taffy resolves percentage tracks against the container's inner width
        // (from which only the outer border-spacing has been removed via padding). Fold
        // the inner border-spacing into the percentage using `calc(N% - N * spacing)`.
        let spacing_x = match border_collapse {
            BorderCollapse::Separate => border_spacing.width.px(),
            BorderCollapse::Collapse => 0.0,
        };
        let inner_spacing = spacing_x * num_columns.saturating_sub(1) as f32;
        let mut percent_track = |percent: f32, extra: f32| -> TrackSizingFunction {
            let extra = extra - percent * inner_spacing;
            if extra == 0.0 {
                style_helpers::percent(percent)
            } else {
                percent_plus_length(&mut calc_values, percent, extra)
            }
        };

        for column in column_sizes.iter_mut() {
            if column.max.is_auto() {
                *column = remaining_column;
            } else if column.max.into_raw().tag() == taffy::CompactLength::PERCENT_TAG {
                *column = percent_track(column.max.into_raw().value(), 0.0);
            }
        }

        // Percentage widths on cells apply to the cell's content box, so the
        // cell's horizontal padding and border must be added to the column width.
        for (col_idx, percent, extra) in percent_columns {
            if let Some(column) = column_sizes.get_mut(col_idx as usize) {
                *column = percent_track(percent, extra);
            }
        }
    }

    style.grid_template_columns = column_sizes.into_iter().map(|dim| dim.into()).collect();
    // A row's `height` is a minimum: the row grows to fit the content of its cells.
    // Excess table height is distributed to unconstrained rows (via the stretching of
    // `auto` tracks) if there are any, and to all rows otherwise. So constrained rows
    // use a `max-content` (rather than `auto`) maximum when there are unconstrained rows.
    let has_unconstrained_rows = rows.iter().any(|row| !row.is_constrained);
    style.grid_template_rows = rows
        .iter()
        .map(|row| {
            let min = match row.height {
                Some(height) => style_helpers::length(height),
                None => style_helpers::auto(),
            };
            let max = if row.is_constrained && has_unconstrained_rows {
                style_helpers::max_content()
            } else {
                style_helpers::auto()
            };
            style_helpers::minmax(min, max)
        })
        .collect();

    style.gap = match border_collapse {
        BorderCollapse::Separate => {
            // In the separated borders model, `border-spacing` also applies between
            // the table border and the outermost cells, in addition to between cells.
            let spacing_x = border_spacing.width.px();
            let spacing_y = border_spacing.height.px();
            let padding = style.padding.resolve_or_zero(None, resolve_calc_value);
            // sarko patch: that spacing is part of the table's width and height, the padding it
            // is laid out as is not.
            if style.box_sizing == taffy::BoxSizing::ContentBox {
                for (size, spacing) in [(&mut style.size.width, spacing_x), (&mut style.size.height, spacing_y)] {
                    if size.tag() == taffy::CompactLength::LENGTH_TAG {
                        *size = style_helpers::length((size.value() - 2.0 * spacing).max(0.0));
                    }
                }
            }
            style.padding = taffy::Rect {
                left: style_helpers::length(padding.left + spacing_x),
                right: style_helpers::length(padding.right + spacing_x),
                top: style_helpers::length(padding.top + spacing_y),
                bottom: style_helpers::length(padding.bottom + spacing_y),
            };
            taffy::Size {
                width: style_helpers::length(spacing_x),
                height: style_helpers::length(spacing_y),
            }
        }
        // The cells' borders meet in the middle
        BorderCollapse::Collapse => taffy::Size::ZERO.map(style_helpers::length),
    };

    let layout_children = cells
        .iter()
        .map(|cell| cell.node_id)
        .chain(oof_children.iter().map(|(node_id, _)| *node_id))
        .chain(captions.iter().copied())
        .collect();

    let computed = std::iter::once(table_root_node_id)
        .chain(cells.iter().map(|cell| cell.node_id))
        .chain(columns.iter().flat_map(|column| [Some(column.node_id), column.group]).flatten())
        .filter_map(|id| doc.nodes[id].primary_styles().map(|s| ServoArc::clone(&s)))
        .collect();

    (
        TableContext {
            computed,
            style,
            cells,
            oof_children,
            rows,
            columns,
            is_fixed,
            computed_grid_info: AtomicRefCell::new(None),
            collapsed,
            calc_values,
            captions,
            caption_inset: AtomicRefCell::new((0.0, 0.0)),
        },
        layout_children,
    )
}

pub struct RangeIter(Range<usize>);

impl Iterator for RangeIter {
    type Item = taffy::NodeId;

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(taffy::NodeId::from)
    }
}

impl taffy::TraversePartialTree for TableTreeWrapper<'_, '_> {
    type ChildIter<'a>
        = RangeIter
    where
        Self: 'a;

    #[inline(always)]
    fn child_ids(&self, _node_id: taffy::NodeId) -> Self::ChildIter<'_> {
        RangeIter(0..self.ctx.cells.len())
    }

    #[inline(always)]
    fn child_count(&self, _node_id: taffy::NodeId) -> usize {
        self.ctx.cells.len()
    }

    #[inline(always)]
    fn get_child_id(&self, _node_id: taffy::NodeId, index: usize) -> taffy::NodeId {
        index.into()
    }
}
impl taffy::TraverseTree for TableTreeWrapper<'_, '_> {}

impl taffy::LayoutPartialTree for TableTreeWrapper<'_, '_> {
    type CoreContainerStyle<'a>
        = &'a taffy::Style<Atom>
    where
        Self: 'a;

    type CustomIdent = Atom;

    fn get_core_container_style(&self, _node_id: taffy::NodeId) -> &taffy::Style<Atom> {
        &self.ctx.style
    }

    fn resolve_calc_value(&self, calc: CalcHandle, parent_size: f32) -> f32 {
        resolve_calc_value(calc, parent_size)
    }

    fn set_unrounded_layout(&mut self, node_id: taffy::NodeId, layout: &taffy::Layout) {
        let node_id = crate::taffy_node_id(self.ctx.cells[usize::from(node_id)].node_id);
        self.doc.set_unrounded_layout(node_id, layout)
    }

    fn compute_child_layout(
        &mut self,
        node_id: taffy::NodeId,
        inputs: taffy::tree::LayoutInput,
    ) -> taffy::LayoutOutput {
        let cell = &self.ctx.cells[usize::from(node_id)];
        let node_id = crate::taffy_node_id(cell.node_id);
        self.doc.compute_child_layout(node_id, inputs)
    }
}

impl taffy::LayoutGridContainer for TableTreeWrapper<'_, '_> {
    type GridContainerStyle<'a>
        = &'a taffy::Style<Atom>
    where
        Self: 'a;

    type GridItemStyle<'a>
        = &'a taffy::Style<Atom>
    where
        Self: 'a;

    fn get_grid_container_style(&self, node_id: taffy::NodeId) -> Self::GridContainerStyle<'_> {
        self.get_core_container_style(node_id)
    }

    fn get_grid_child_style(&self, child_node_id: taffy::NodeId) -> Self::GridItemStyle<'_> {
        &self.ctx.cells[usize::from(child_node_id)].style
    }

    fn set_detailed_grid_info(
        &mut self,
        _node_id: taffy::NodeId,
        detailed_grid_info: DetailedGridInfo<Atom>,
    ) {
        *self.ctx.computed_grid_info.borrow_mut() = Some(detailed_grid_info);
    }
}
