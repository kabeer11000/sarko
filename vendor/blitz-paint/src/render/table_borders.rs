//! sarko patch: collapsed table borders (CSS 2.2 section 17.6.2), painted by the table over the
//! backgrounds of its cells. Conflicts are resolved in blitz-dom (layout/table_borders.rs).

use anyrender::{AntiAliasing, PaintScene};
use blitz_dom::{CollapsedBorders, CollapsedEdge, TableCell, TableContext};
use blitz_dom::CopyStyleGetters as _;
use blitz_dom::node::SpecialElementData;
use kurbo::{Affine, Insets, Rect, Shape as _};
use peniko::{Color, Fill};
use style::values::computed::BorderStyle;

use super::border::BorderSide;
use super::{ElementCx, PhysicalTracks};
use crate::color::ToColorColor as _;
use crate::kurbo_css::{CssBox, NonUniformRoundedRectRadii};

impl ElementCx<'_, '_> {
    /// Paint the element's background and inset shadow, unless its collapsed table did
    pub(super) fn draw_background_and_shadow(&self, scene: &mut impl PaintScene) {
        if self.node.flags.is_table_root() || self.node.collapsed_border().is_none() {
            self.draw_background(scene);
            self.draw_inset_box_shadow(scene);
        } else if !self.node.table_paints_background() {
            // A positioned cell paints after the table's borders: keep off them.
            scene.push_clip_layer(Fill::NonZero, self.transform, &self.frame.padding_box());
            self.draw_background(scene);
            self.draw_inset_box_shadow(scene);
            scene.pop_layer();
        }
    }

    /// Paint the cell backgrounds and the borders of a collapsed table. `self` is the table's
    /// grid box; `table_transform` places the table with its captions, which cells are relative to.
    /// Nothing outside `clip_rect` (`render_element`'s) is painted: a table can be very long.
    pub(super) fn draw_collapsed_borders(&self, scene: &mut impl PaintScene, table_transform: Affine, clip_rect: Rect) {
        let SpecialElementData::TableRoot(table) = &self.element.special_data else { return };
        let Some(borders) = &table.collapsed else { return };
        let painter = self.context;
        if self.transform.determinant() == 0.0 {
            return;
        }
        let clip = clip_rect + kurbo::Vec2::new(painter.initial_x, painter.initial_y);

        // The visible part of the table's axes, with room for the borders on its edge
        let room = self.device_width(borders.widest) + 2.0;
        let visible = self.transform.inverse().transform_rect_bbox(clip).inset(room);
        let size = self.frame.border_box.size();
        let (inline, block) = if borders.turned() { (size.height, size.width) } else { (size.width, size.height) };
        let insets = borders.to_logical(taffy::Rect { left: visible.x0, right: size.width - visible.x1, top: visible.y0, bottom: size.height - visible.y1 });
        let visible = ((insets.left, inline - insets.right), (insets.top, block - insets.bottom));
        let outside = |a: f64, b: f64, (low, high): (f64, f64)| a.max(b) < low || a.min(b) > high;

        let Some(mut lines) = self.track_lines(table, borders) else { return };
        // Only the rows in view (cells are in row order). Not with dashes, whose pattern starts
        // where a run of edges does.
        let (r0, r1) = match borders.solid {
            true => visible_tracks(&lines.1, visible.1),
            false => (0, borders.rows),
        };
        if r0 >= r1 {
            return;
        }
        let first = table.cells.partition_point(|cell| cell.row as usize + borders.max_rowspan <= r0);
        let last = table.cells.partition_point(|cell| (cell.row as usize) < r1);
        let cells = &table.cells[first..last.max(first)];
        self.snap_lines(cells, table.caption_inset.borrow().0, borders, &mut lines);

        for cell in cells {
            let Some(node) = painter.dom.get_node(cell.node_id).filter(|n| n.table_paints_background()) else { continue };
            let layout = *node.final_layout();
            let transform = painter.node_transform(node, table_transform);
            let size = kurbo::Size::new(layout.size.width as f64, layout.size.height as f64) * self.scale;
            if !transform.transform_rect_bbox(size.to_rect()).overlaps(clip) {
                continue;
            }
            let Some(style) = node.primary_styles() else { continue };
            let background = style.get_background();
            let empty = background.background_color.resolve_to_absolute(&style.clone_color()).as_srgb_color() == Color::TRANSPARENT
                && background.background_image.0.iter().all(|image| matches!(image, style::values::generics::image::Image::None))
                && style.get_effects().box_shadow.0.is_empty();
            if empty || style.get_inherited_box().visibility != style::computed_values::visibility::T::Visible {
                continue;
            }
            let cx = painter.element_cx(node, layout, transform, None);
            cx.draw_background(scene);
            cx.draw_inset_box_shadow(scene);
        }

        for horizontal in [true, false] {
            let (across, along) = if horizontal { (r0..=r1, 0..borders.columns) } else { (0..=borders.columns, r0..r1) };
            let (on_line, on_run) = if horizontal { (&lines.1, &lines.0) } else { (&lines.0, &lines.1) };
            let (line_range, run_range) = if horizontal { (visible.1, visible.0) } else { (visible.0, visible.1) };
            for line in across {
                if outside(on_line[line], on_line[line], line_range) {
                    continue;
                }
                let mut next = along.start;
                while next < along.end {
                    let start = next;
                    next += 1;
                    let Some(edge) = edge_at(borders, horizontal, line, start) else { continue };
                    let Some(color) = self.edge_color(edge) else { continue };
                    // Extend over the edges that continue this one
                    while next < along.end
                        && edge_at(borders, horizontal, line, next).is_some_and(|e| {
                            (e.width, e.style) == (edge.width, edge.style)
                                && (e.node == edge.node || self.edge_color(e) == Some(color))
                        })
                        && self.owns_joint(borders, horizontal, line, next, edge)
                    {
                        next += 1;
                    }
                    if color.components[3] > 0.0 && !outside(on_run[start], on_run[next], run_range) {
                        let from = self.run_end(borders, &lines, horizontal, line, start, edge, true);
                        let to = self.run_end(borders, &lines, horizontal, line, next, edge, false);
                        let width = self.device_width(edge.width);
                        let at = span(if horizontal { lines.1[line] } else { lines.0[line] }, width).0;
                        let (from, to) = (from.min(to), from.max(to));
                        let rect = if horizontal { Rect::new(from, at, to, at + width) } else { Rect::new(at, from, at + width, to) };
                        self.draw_edge(scene, borders, rect, horizontal, edge.style, color);
                    }
                }
            }
        }
    }

    fn edge_color(&self, edge: &CollapsedEdge) -> Option<Color> {
        let node = self.context.dom.get_node(edge.node)?;
        let style = node.primary_styles()?;
        Some(edge.color(&style).resolve_to_absolute(&style.clone_color()).as_srgb_color())
    }

    fn device_width(&self, width: f32) -> f64 {
        (width as f64 * self.scale).round().max(1.0)
    }

    /// The column and row lines of the grid in the table's axes, device px, from the tracks
    fn track_lines(&self, table: &TableContext, borders: &CollapsedBorders) -> Option<(Vec<f64>, Vec<f64>)> {
        let info = table.computed_grid_info.borrow();
        let info = info.as_ref()?;
        let lines = |tracks: PhysicalTracks<'_>, count: usize, reversed: bool| {
            let mut lines: Vec<f64> = tracks.iter().take(count).map(|t| t.start as f64 * self.scale).collect();
            lines.push((tracks.origin() + tracks.span()) as f64 * self.scale);
            if reversed {
                lines.reverse();
            }
            (lines.len() == count + 1).then_some(lines)
        };
        let columns = lines(PhysicalTracks::from_tracks(&info.columns), borders.columns, borders.rtl)?;
        let rows = lines(PhysicalTracks::from_tracks(&info.rows), borders.rows, false)?;
        Some((columns, rows))
    }

    /// Move the lines to where the pixel-snapped `cells` put them. `top`: height of the captions
    /// above the grid.
    fn snap_lines(&self, cells: &[TableCell], top: f32, borders: &CollapsedBorders, (columns, rows): &mut (Vec<f64>, Vec<f64>)) {
        let size = self.frame.border_box.size();
        let (inline, block) = if borders.turned() { (size.height, size.width) } else { (size.width, size.height) };
        // Of the cells along a line, the one with the widest border has its edge on the line.
        let mut widest = (vec![0.0; columns.len()], vec![0.0; rows.len()]);
        let set = |line: &mut f64, widest: &mut f64, at: f64, half: f64| {
            if half >= *widest {
                (*line, *widest) = (at, half);
            }
        };
        for end in [true, false] {
            for cell in cells {
                let Some(node) = self.context.dom.get_node(cell.node_id) else { continue };
                let layout = node.final_layout();
                let (x, y) = (layout.location.x as f64, (layout.location.y - top) as f64);
                let (w, h) = (layout.size.width as f64, layout.size.height as f64);
                // The insides of the borders are on whole pixels; the lines are half a border out.
                let inside = borders.to_logical(taffy::Rect {
                    left: (x + layout.border.left as f64) * self.scale,
                    right: size.width - (x + w - layout.border.right as f64) * self.scale,
                    top: (y + layout.border.top as f64) * self.scale,
                    bottom: size.height - (y + h - layout.border.bottom as f64) * self.scale,
                });
                let area = borders.area(cell);
                let halves = borders.halves(area).map(|half| half as f64 * self.scale);
                let left = inside.left - halves.left;
                let right = inline - inside.right + halves.right;
                let (r0, r1, c0, c1) = area;
                let (start, stop) = ((left, halves.left), (right, halves.right));
                let (start, stop) = if borders.rtl { (stop, start) } else { (start, stop) };
                if end {
                    set(&mut columns[c1], &mut widest.0[c1], stop.0, stop.1);
                    set(&mut rows[r1], &mut widest.1[r1], block - inside.bottom + halves.bottom, halves.bottom);
                } else {
                    set(&mut columns[c0], &mut widest.0[c0], start.0, start.1);
                    set(&mut rows[r0], &mut widest.1[r0], inside.top - halves.top, halves.top);
                }
            }
        }
    }

    /// Whether `edge`, which ends or passes at the grid point `at` along its line, is painted
    /// over that point: the strongest edge there is, horizontal ones first.
    fn owns_joint(&self, borders: &CollapsedBorders, horizontal: bool, line: usize, at: usize, edge: &CollapsedEdge) -> bool {
        crossing(borders, horizontal, line, at).into_iter().flatten().all(|other| {
            if horizontal { edge.strength() >= other.strength() } else { edge.strength() > other.strength() }
        })
    }

    /// Where a run of edges starts (`first`) or stops at grid point `at`: beyond the crossing
    /// edges if it is painted over them, else short of them.
    #[allow(clippy::too_many_arguments)]
    fn run_end(
        &self,
        borders: &CollapsedBorders,
        (columns, rows): &(Vec<f64>, Vec<f64>),
        horizontal: bool,
        line: usize,
        at: usize,
        edge: &CollapsedEdge,
        first: bool,
    ) -> f64 {
        let (along, len) = if horizontal { (columns, borders.columns) } else { (rows, borders.rows) };
        let widest = crossing(borders, horizontal, line, at).into_iter().flatten().fold(0f32, |w, e| w.max(e.width));
        if widest == 0.0 {
            return (along[at] + 0.5).floor();
        }
        let (low, high) = span(along[at], self.device_width(widest));
        // The edge on the other side of the point may go on over it
        let beyond = if first { at.checked_sub(1) } else { (at < len).then_some(at) };
        let taken = beyond.and_then(|i| edge_at(borders, horizontal, line, i)).is_some_and(|e| {
            if first { e.strength() >= edge.strength() } else { e.strength() > edge.strength() }
        });
        let over = !taken && self.owns_joint(borders, horizontal, line, at, edge);
        let ascending = !(horizontal && borders.rtl);
        if (first == over) == ascending { low } else { high }
    }

    /// Paint one straight run given by its rect in the table's axes
    fn draw_edge(&self, scene: &mut impl PaintScene, borders: &CollapsedBorders, rect: Rect, horizontal: bool, style: BorderStyle, color: Color) {
        let size = self.frame.border_box.size();
        let (inline, block) = if borders.turned() { (size.height, size.width) } else { (size.width, size.height) };
        let insets = borders.to_physical(taffy::Rect { left: rect.x0, right: inline - rect.x1, top: rect.y0, bottom: block - rect.y1 });
        let rect = Rect::new(insets.left, insets.top, size.width - insets.right, size.height - insets.bottom);
        let flat = horizontal != borders.turned();
        let style = match style {
            BorderStyle::Solid => {
                scene.fill(Fill::NonZero, self.transform, color, None, &rect.into_path(0.1), AntiAliasing::Enabled);
                return;
            }
            // CSS 2.2 section 17.6.2: in the collapsed model these look like ridge and groove
            BorderStyle::Inset => BorderStyle::Ridge,
            BorderStyle::Outset => BorderStyle::Groove,
            other => other,
        };
        let width = if flat { Insets::new(0.0, rect.height(), 0.0, 0.0) } else { Insets::new(rect.width(), 0.0, 0.0, 0.0) };
        let frame = CssBox::new(rect, width, Insets::ZERO, NonUniformRoundedRectRadii::default());
        self.draw_border_frame(scene, &frame, [BorderSide { style, color }; 4]);
    }
}

fn edge_at(borders: &CollapsedBorders, horizontal: bool, line: usize, index: usize) -> Option<&CollapsedEdge> {
    let (len, lines) = if horizontal { (borders.columns, borders.rows) } else { (borders.rows, borders.columns) };
    if index >= len || line > lines {
        return None;
    }
    if horizontal { borders.horizontal(line, index) } else { borders.vertical(index, line) }
}

/// The tracks between ascending `lines` that reach into `low..high`, as a range
fn visible_tracks(lines: &[f64], (low, high): (f64, f64)) -> (usize, usize) {
    let start = lines.partition_point(|line| *line < low).saturating_sub(1);
    let end = lines.partition_point(|line| *line <= high).min(lines.len() - 1);
    (start, end)
}

/// The two edges that cross a line (or end on it) at grid point `at`
fn crossing(borders: &CollapsedBorders, horizontal: bool, line: usize, at: usize) -> [Option<&CollapsedEdge>; 2] {
    [
        line.checked_sub(1).and_then(|before| edge_at(borders, !horizontal, at, before)),
        edge_at(borders, !horizontal, at, line),
    ]
}

/// The whole pixels a border of `width` device px centred on `line` covers
fn span(line: f64, width: f64) -> (f64, f64) {
    let low = (line - width / 2.0 + 0.5).floor();
    (low, low + width)
}

#[cfg(test)]
mod tests {
    use super::visible_tracks;

    #[test]
    fn rows_in_view() {
        let lines = [0.0, 10.0, 20.0, 30.0, 40.0];
        assert_eq!(visible_tracks(&lines, (12.0, 25.0)), (1, 3));
        assert_eq!(visible_tracks(&lines, (-50.0, 500.0)), (0, 4));
        assert_eq!(visible_tracks(&lines, (35.0, 500.0)), (3, 4));
        // Out of view: nothing, or the last row (which is then culled by itself)
        let (start, end) = visible_tracks(&lines, (-50.0, -10.0));
        assert!(start >= end);
        let (start, end) = visible_tracks(&lines, (400.0, 500.0));
        assert!(start >= end);
        assert_eq!(visible_tracks(&[0.0], (0.0, 5.0)), (0, 0));
    }
}
