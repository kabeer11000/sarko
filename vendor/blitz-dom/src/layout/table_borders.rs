//! sarko patch: collapsed table borders (CSS 2.2 section 17.6.2). Every edge of the table grid
//! gets the strongest of the borders that meet there; half of it goes to the box on each side.
//!
//! Coordinates are the table's own (Taffy's) axes: columns along x, rows along y.

use blitz_traits::node_id::NodeId;
use style::logical_geometry::WritingMode;
use style::properties::ComputedValues;
use style::values::computed::{BorderStyle, Color};
use stylo_taffy::WritingModeExt as _;
use taffy::Rect;

use crate::BaseDocument;

use super::table::{TableCell, TableColumn, TableRow, side_width};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Side {
    Top,
    Right,
    Bottom,
    Left,
}

/// The border that won one edge of the grid. The colour is looked up when it is painted, so a
/// colour change needs no layout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CollapsedEdge {
    pub width: f32,
    pub style: BorderStyle,
    pub node: NodeId,
    side: Side,
    /// Of the element: cells before rows, row groups, columns, column groups and the table
    precedence: u8,
}

impl CollapsedEdge {
    /// Conflict resolution order below `hidden`: width, then style, then element
    pub fn strength(&self) -> (f32, u8, u8) {
        let rank = match self.style {
            BorderStyle::Double => 8,
            BorderStyle::Solid => 7,
            BorderStyle::Dashed => 6,
            BorderStyle::Dotted => 5,
            BorderStyle::Ridge => 4,
            BorderStyle::Outset => 3,
            BorderStyle::Groove => 2,
            BorderStyle::Inset => 1,
            BorderStyle::None | BorderStyle::Hidden => 0,
        };
        (self.width, rank, self.precedence)
    }

    pub fn color<'a>(&self, style: &'a ComputedValues) -> &'a Color {
        let border = style.get_border();
        match self.side {
            Side::Top => &border.border_top_color,
            Side::Right => &border.border_right_color,
            Side::Bottom => &border.border_bottom_color,
            Side::Left => &border.border_left_color,
        }
    }

    /// Offer another border for the edge; the first of two equal ones stays
    fn offer(slot: &mut Option<Self>, new: Self) {
        let wins = new.style != BorderStyle::None
            && slot.is_none_or(|old| {
                old.style != BorderStyle::Hidden
                    && (new.style == BorderStyle::Hidden || new.strength() > old.strength())
            });
        if wins {
            *slot = Some(new);
        }
    }
}

#[derive(Debug)]
pub struct CollapsedBorders {
    pub columns: usize,
    pub rows: usize,
    /// Column 0 is on the right (in the table's axes)
    pub rtl: bool,
    /// Every border is solid, so a run of edges looks the same wherever painting starts it
    pub solid: bool,
    /// The widest border and the longest row span
    pub widest: f32,
    pub max_rowspan: usize,
    wm: WritingMode,
    /// `rows` lines of `columns + 1` edges, then `rows + 1` lines of `columns` edges.
    /// Edges inside a spanning cell are `hidden`.
    /// ponytail: dense, so a 1000-column span costs 1000 slots in every row.
    vertical: Vec<Option<CollapsedEdge>>,
    horizontal: Vec<Option<CollapsedEdge>>,
}

/// ponytail: a table with more edges than this (24 bytes each) is not resolved; a sparse map
/// would lift it.
const MAX_EDGES: usize = 3_000_000;

impl CollapsedBorders {
    /// Whether a table of this size is resolved
    pub(super) fn fits(rows: usize, columns: usize) -> bool {
        rows * (columns + 1) + (rows + 1) * columns <= MAX_EDGES
    }

    pub(super) fn resolve(
        doc: &BaseDocument,
        table: NodeId,
        wm: WritingMode,
        rtl: bool,
        cells: &[TableCell],
        rows: &[TableRow],
        columns: &[TableColumn],
        num_columns: usize,
    ) -> Self {
        let (nc, nr) = (num_columns, rows.len());
        let mut this = Self {
            columns: nc,
            rows: nr,
            rtl,
            solid: true,
            widest: 0.0,
            max_rowspan: cells.iter().map(|cell| cell.rowspan as usize).max().unwrap_or(1),
            wm,
            vertical: vec![None; nr * (nc + 1)],
            horizontal: vec![None; (nr + 1) * nc],
        };
        for cell in cells {
            let (r0, r1, c0, c1) = this.area(cell);
            let inside = CollapsedEdge { width: 0.0, style: BorderStyle::Hidden, node: cell.node_id, side: Side::Top, precedence: 0 };
            for r in r0..r1 {
                for c in c0 + 1..c1 {
                    this.vertical[r * (nc + 1) + c] = Some(inside);
                }
            }
            for r in r0 + 1..r1 {
                this.horizontal[r * nc + c0..r * nc + c1].fill(Some(inside));
            }
        }
        for cell in cells {
            let area = this.area(cell);
            this.offer(doc, cell.node_id, 5, area);
        }
        for (r, row) in rows.iter().enumerate() {
            this.offer(doc, row.node_id, 4, (r, r + 1, 0, nc));
        }
        for_runs(rows.iter().map(|row| row.group), |group, r0, r1| {
            this.offer(doc, group, 3, (r0, r1, 0, nc));
        });
        for_runs(columns.iter().take(nc).map(|c| Some(c.node_id)), |column, c0, c1| {
            // One `<col span>` is that many columns
            for c in c0..c1 {
                this.offer(doc, column, 2, (0, nr, c, c + 1));
            }
        });
        for_runs(columns.iter().take(nc).map(|c| c.group), |group, c0, c1| {
            this.offer(doc, group, 1, (0, nr, c0, c1));
        });
        this.offer(doc, table, 0, (0, nr, 0, nc));
        for edge in this.vertical.iter().chain(&this.horizontal).flatten().filter(|e| e.width > 0.0) {
            this.solid &= edge.style == BorderStyle::Solid;
            this.widest = this.widest.max(edge.width);
        }
        this
    }

    /// Row and column ranges of a cell
    pub fn area(&self, cell: &TableCell) -> (usize, usize, usize, usize) {
        let (r, c) = (cell.row as usize, cell.column as usize);
        (
            r.min(self.rows),
            (r + cell.rowspan as usize).min(self.rows),
            c.min(self.columns),
            (c + cell.colspan as usize).min(self.columns),
        )
    }

    /// Offer the borders of a box covering the given rows and columns to the edges around it
    fn offer(&mut self, doc: &BaseDocument, node: NodeId, precedence: u8, (r0, r1, c0, c1): (usize, usize, usize, usize)) {
        let Some(style) = doc.nodes[node].primary_styles() else { return };
        if r0 >= r1 || c0 >= c1 {
            return;
        }
        let b = style.get_border();
        let edge = |width: app_units::Au, style, side| CollapsedEdge { width: side_width(width, style), style, node, side, precedence };
        let sides = self.wm.logical_rect(Rect {
            left: edge(b.border_left_width.0, b.border_left_style, Side::Left),
            right: edge(b.border_right_width.0, b.border_right_style, Side::Right),
            top: edge(b.border_top_width.0, b.border_top_style, Side::Top),
            bottom: edge(b.border_bottom_width.0, b.border_bottom_style, Side::Bottom),
        });
        let (start, end) = if self.rtl { (sides.right, sides.left) } else { (sides.left, sides.right) };
        let nc = self.columns;
        for r in r0..r1 {
            CollapsedEdge::offer(&mut self.vertical[r * (nc + 1) + c0], start);
            CollapsedEdge::offer(&mut self.vertical[r * (nc + 1) + c1], end);
        }
        for c in c0..c1 {
            CollapsedEdge::offer(&mut self.horizontal[r0 * nc + c], sides.top);
            CollapsedEdge::offer(&mut self.horizontal[r1 * nc + c], sides.bottom);
        }
    }

    /// The edge of row `row` at column line `line`, if one is drawn there
    pub fn vertical(&self, row: usize, line: usize) -> Option<&CollapsedEdge> {
        self.vertical[row * (self.columns + 1) + line].as_ref().filter(|e| e.width > 0.0)
    }

    /// The edge of column `column` at row line `line`, if one is drawn there
    pub fn horizontal(&self, line: usize, column: usize) -> Option<&CollapsedEdge> {
        self.horizontal[line * self.columns + column].as_ref().filter(|e| e.width > 0.0)
    }

    /// The border widths of a box covering the given rows and columns: half of the widest edge
    /// on each side
    pub fn halves(&self, (r0, r1, c0, c1): (usize, usize, usize, usize)) -> Rect<f32> {
        let widest = |edges: &mut dyn Iterator<Item = Option<&CollapsedEdge>>| {
            edges.flatten().fold(0f32, |w, e| w.max(e.width)) / 2.0
        };
        if r0 >= r1 || c0 >= c1 {
            return Rect::ZERO;
        }
        let start = widest(&mut (r0..r1).map(|r| self.vertical(r, c0)));
        let end = widest(&mut (r0..r1).map(|r| self.vertical(r, c1)));
        let (left, right) = if self.rtl { (end, start) } else { (start, end) };
        Rect {
            left,
            right,
            top: widest(&mut (c0..c1).map(|c| self.horizontal(r0, c))),
            bottom: widest(&mut (c0..c1).map(|c| self.horizontal(r1, c))),
        }
    }

    /// The table's own border widths: its inline sides come from the first row only
    pub(super) fn table_halves(&self) -> Rect<f32> {
        let inline = self.halves((0, self.rows.min(1), 0, self.columns));
        let block = self.halves((0, self.rows, 0, self.columns));
        Rect { top: block.top, bottom: block.bottom, ..inline }
    }

    /// Whether the table's columns run down the page (a vertical writing mode)
    pub fn turned(&self) -> bool {
        self.wm.swaps_axes()
    }

    /// Insets in the table's axes as physical ones, and back
    pub fn to_physical<T>(&self, insets: Rect<T>) -> Rect<T> {
        self.wm.physical_rect(insets)
    }

    pub fn to_logical<T>(&self, insets: Rect<T>) -> Rect<T> {
        self.wm.logical_rect(insets)
    }
}

/// Call `f(value, start, end)` for each run of equal `Some` values
fn for_runs(items: impl Iterator<Item = Option<NodeId>>, mut f: impl FnMut(NodeId, usize, usize)) {
    let mut run: Option<(NodeId, usize)> = None;
    let mut n = 0;
    for item in items {
        if run.map(|(id, _)| id) != item {
            if let Some((id, start)) = run {
                f(id, start, n);
            }
            run = item.map(|id| (id, n));
        }
        n += 1;
    }
    if let Some((id, start)) = run {
        f(id, start, n);
    }
}

/// Record the border widths a box of a collapsed table is laid out and painted with (physical
/// px), dropping its cached layout if they changed: a neighbour's border may have.
pub(super) fn set_collapsed_border(doc: &mut BaseDocument, node: NodeId, border: Option<Rect<f32>>) {
    let Some(element) = doc.nodes[node].element_data_mut() else { return };
    if element.layout_data().collapsed_border != border {
        let layout = element.layout_data_mut();
        layout.collapsed_border = border;
        layout.cache.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edge(width: f32, style: BorderStyle) -> CollapsedEdge {
        CollapsedEdge { width, style, node: crate::dom_node_id(taffy::NodeId::new(0)), side: Side::Top, precedence: 0 }
    }

    /// CSS 2.2 section 17.6.2.1
    #[test]
    fn conflict_resolution() {
        let pick = |edges: &[CollapsedEdge]| {
            let mut slot = None;
            edges.iter().for_each(|e| CollapsedEdge::offer(&mut slot, *e));
            slot.map(|e| (e.width, e.style))
        };
        use BorderStyle::{Dotted, Double, Hidden, Solid};
        assert_eq!(pick(&[edge(0.0, BorderStyle::None)]), None);
        assert_eq!(pick(&[edge(1.0, Solid), edge(3.0, Dotted)]), Some((3.0, Dotted)));
        assert_eq!(pick(&[edge(3.0, Solid), edge(3.0, Double)]), Some((3.0, Double)));
        assert_eq!(pick(&[edge(9.0, Solid), edge(0.0, Hidden), edge(9.0, Double)]), Some((0.0, Hidden)));
    }
}
