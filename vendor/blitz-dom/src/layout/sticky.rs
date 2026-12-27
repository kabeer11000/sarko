//! sarko patch: offsets layout cannot make itself, added to the laid-out positions after every
//! layout pass and scroll and taken off before the next one:
//! - `position: sticky` (CSS Position 3): a box follows its scrollport within its containing
//!   block. Taffy leaves sticky boxes where they flow.
//! - `position: sticky` / `relative` on table rows and row groups, which have no layout box of
//!   their own here: their cells move instead.
//!
//! ponytail: inline (non-atomic) sticky elements do not stick, and `position: sticky` is taken
//! against the physical top/bottom/left/right only (no RTL or vertical writing-mode order).

use markup5ever::local_name;
use style::computed_values::position::T as Position;
use style::values::computed::{CSSPixelLength, Inset};
use style::values::specified::box_::DisplayInside;
use stylo_taffy::CopyStyleGetters as _;

use crate::node::SpecialElementData;
use crate::{BaseDocument, NodeId};

/// A sticky or table-part relative box and the layout boxes that move for it.
pub(crate) struct Positioned {
    subject: NodeId,
    /// Itself, or the cells of a table row or row group.
    targets: Vec<NodeId>,
    /// The table of a table part: its containing block.
    table: Option<NodeId>,
    depth: usize,
}

#[derive(Default)]
pub(crate) struct PositionedState {
    subjects: Vec<Positioned>,
    /// (box, offset) currently added to its layout: unrounded, then rounded.
    applied: Vec<(NodeId, (f32, f32))>,
    /// sarko patch: sticky boxes that move with the viewport scroll right now.
    followers: Vec<NodeId>,
    /// sarko patch: how far the viewport may scroll (up, down, CSS px) with `followers`
    /// staying what it is (`None`: no sticky box limits it).
    slack: Option<(f32, f32)>,
}

/// Start and end of a box on one axis.
#[derive(Clone, Copy)]
struct Span {
    start: f32,
    end: f32,
}

/// How far a sticky box spanning `rect` moves to stay inside `view` (less its insets) without
/// leaving `block`, its containing block less its margins. The start inset wins.
fn stick(rect: Span, view: Span, block: Span, start: Option<f32>, end: Option<f32>) -> f32 {
    let mut d = 0.0;
    if let Some(end) = end {
        let over = rect.end - (view.end - end);
        if over > 0.0 {
            d = -over.min((rect.start - block.start).max(0.0));
        }
    }
    if let Some(start) = start {
        let under = view.start + start - (rect.start + d);
        if under > 0.0 {
            d += under.min((block.end - (rect.end + d)).max(0.0));
        }
    }
    d
}

impl BaseDocument {
    /// Take the offsets off again, so layout sees what it made.
    pub(crate) fn remove_position_offsets(&mut self) {
        for (id, (x, y)) in std::mem::take(&mut self.sarko_positioned.applied) {
            self.shift_box(id, -x, -y);
        }
    }

    fn shift_box(&mut self, id: NodeId, x: f32, y: f32) {
        let Some(node) = self.nodes.get_mut(id) else { return };
        let Some(data) = node.try_layout_data_mut() else { return };
        for layout in [&mut data.unrounded_layout, &mut data.final_layout] {
            layout.location.x += x;
            layout.location.y += y;
        }
    }

    /// Find the boxes to offset. Only after a pass that laid something out.
    pub(crate) fn collect_positioned(&mut self) {
        let mut subjects = Vec::new();
        for (id, node) in self.nodes.iter() {
            if !node.is_element() {
                continue;
            }
            let Some(styles) = node.primary_styles() else { continue };
            let position = styles.get_box().position;
            if position != Position::Sticky && position != Position::Relative {
                continue;
            }
            let display = styles.clone_display();
            let table_part = matches!(
                display.inside(),
                DisplayInside::TableRow | DisplayInside::TableRowGroup | DisplayInside::TableHeaderGroup | DisplayInside::TableFooterGroup
            );
            if position == Position::Relative && !table_part {
                continue;
            }
            let mut depth = 0;
            let mut table = None;
            let mut parent = node.parent;
            while let Some(p) = parent.and_then(|p| self.nodes.get(p)) {
                if table_part && table.is_none() && p.element_data().is_some_and(|e| matches!(e.special_data, SpecialElementData::TableRoot(_))) {
                    table = Some(p.id);
                }
                depth += 1;
                parent = p.parent;
            }
            let targets = match table {
                Some(table) => {
                    let Some(SpecialElementData::TableRoot(context)) = self.nodes[table].element_data().map(|e| &e.special_data) else { continue };
                    context
                        .cells
                        .iter()
                        .filter(|cell| context.rows.get(cell.row as usize).is_some_and(|row| row.node_id == id || row.group == Some(id)))
                        .map(|cell| cell.node_id)
                        .collect()
                }
                None => vec![id],
            };
            subjects.push(Positioned { subject: id, targets, table, depth });
        }
        // Outer boxes move first: inner ones stick from where they ended up.
        subjects.sort_by_key(|s| s.depth);
        self.sarko_positioned.subjects = subjects;
    }

    /// sarko patch: whether `id` is a stuck sticky box: it stays put while the page scrolls.
    pub fn sarko_sticky_follows(&self, id: NodeId) -> bool {
        self.sarko_positioned.followers.contains(&id)
    }

    /// sarko patch: how far the viewport can scroll up and down (CSS px) before a sticky box
    /// sticks or unsticks.
    pub fn sarko_sticky_slack(&self) -> (f32, f32) {
        self.sarko_positioned.slack.unwrap_or((f32::MAX, f32::MAX))
    }

    /// How sticky box `s` behaves as the viewport scrolls: does
    /// it follow (the offset grows with the scroll), and for how far up and down does that hold.
    // ponytail (sarko): about 30 evaluations per viewport-sticky box per layout; if a page with
    // hundreds shows in a profile, solve the three linear pieces in `stick` directly.
    fn sticky_scroll(&self, s: &Positioned) -> (bool, f32, f32) {
        const FAR: f32 = 16384.0;
        let at = |delta: f32| self.position_offset(s, delta).map_or(0.0, |o| o.1);
        // Unrounded, like the offsets it is compared with.
        let d = at(0.0);
        let follows = at(1.0) - d > 0.5;
        let slope = if follows { 1.0 } else { 0.0 };
        // The offset is piecewise linear in the scroll (slopes 0, 1, 0): the deviation from
        // the current slope only grows with the distance, so it can be bisected.
        let reach = |sign: f32| {
            let holds = |x: f32| (at(sign * x) - d - slope * sign * x).abs() < 0.75;
            if holds(FAR) {
                return f32::MAX;
            }
            let (mut lo, mut hi) = (0.0, FAR);
            while hi - lo > 0.5 {
                let mid = (lo + hi) / 2.0;
                if holds(mid) { lo = mid } else { hi = mid }
            }
            lo.floor()
        };
        (follows, reach(-1.0), reach(1.0))
    }

    pub(crate) fn apply_position_offsets(&mut self) {
        self.sarko_positioned.followers.clear();
        self.sarko_positioned.slack = None;
        if self.sarko_positioned.subjects.is_empty() {
            return;
        }
        let subjects = std::mem::take(&mut self.sarko_positioned.subjects);
        for s in &subjects {
            let Some((dx, dy)) = self.position_offset(s, 0.0) else { continue };
            if self.nodes.get(s.subject).and_then(|n| n.primary_styles()).is_some_and(|st| st.get_box().position == Position::Sticky) {
                let (follows, up, down) = self.sticky_scroll(s);
                if follows {
                    self.sarko_positioned.followers.extend_from_slice(&s.targets);
                }
                let (u, w) = self.sarko_positioned.slack.unwrap_or((f32::MAX, f32::MAX));
                self.sarko_positioned.slack = Some((u.min(up), w.min(down)));
            }
            let k = self.sarko_rounded_k.max(1.0);
            let (dx, dy) = ((dx * k).round() / k, (dy * k).round() / k);
            if dx == 0.0 && dy == 0.0 {
                continue;
            }
            for &target in &s.targets {
                self.shift_box(target, dx, dy);
                self.sarko_positioned.applied.push((target, (dx, dy)));
            }
        }
        self.sarko_positioned.subjects = subjects;
    }

    /// The position of a box's border box in the content of its nearest scroll container, that
    /// container (None: the viewport), and whether the chain passes a fixed box.
    fn in_scroller(&self, id: NodeId) -> (f32, f32, Option<NodeId>, bool) {
        let root = self.root_element().id;
        let (mut x, mut y, mut fixed) = (0.0, 0.0, false);
        let mut current = id;
        loop {
            let node = &self.nodes[current];
            let location = node.final_layout().location;
            x += location.x;
            y += location.y;
            fixed |= node.primary_styles().is_some_and(|s| s.get_box().position == Position::Fixed);
            let Some(block) = node.containing_block() else { return (x, y, None, fixed) };
            let b = &self.nodes[block];
            if block != root && !b.data.is_element_with_tag_name(&local_name!("body")) && b.is_scroll_container() {
                return (x, y, Some(block), fixed);
            }
            current = block;
        }
    }

    /// `delta`: with the viewport scrolled this much further (boxes of other scrollports and
    /// in fixed boxes do not see it).
    fn position_offset(&self, s: &Positioned, delta: f32) -> Option<(f32, f32)> {
        let styles = self.nodes.get(s.subject)?.primary_styles()?;
        let position = styles.get_box().position;
        // The boxes' union in the scroller's content.
        let mut rect: Option<(f32, f32, f32, f32)> = None;
        let mut scroller = None;
        let mut fixed = false;
        for &t in &s.targets {
            let node = self.nodes.get(t)?;
            node.try_layout_data()?;
            let size = node.final_layout().size;
            let (x, y, sc, f) = self.in_scroller(t);
            scroller = sc;
            fixed = f;
            let r = (x, y, x + size.width, y + size.height);
            rect = Some(rect.map_or(r, |a| (a.0.min(r.0), a.1.min(r.1), a.2.max(r.2), a.3.max(r.3))));
        }
        let (left, top, right, bottom) = rect?;

        let scale = self.viewport.scale();
        let (view_x, view_y) = match scroller {
            Some(id) => {
                let node = &self.nodes[id];
                let l = node.final_layout();
                let scroll = node.scroll_offset();
                let x = scroll.x as f32 + l.border.left + l.padding.left;
                let y = scroll.y as f32 + l.border.top + l.padding.top;
                let width = l.size.width - l.border.left - l.border.right - l.scrollbar_size.width - l.padding.left - l.padding.right;
                let height = l.size.height - l.border.top - l.border.bottom - l.scrollbar_size.height - l.padding.top - l.padding.bottom;
                (Span { start: x, end: x + width }, Span { start: y, end: y + height })
            }
            None => {
                let scroll = if fixed { crate::Point::ZERO } else { self.viewport_scroll() };
                let (w, h) = (self.viewport.window_size.0 as f32 / scale, self.viewport.window_size.1 as f32 / scale);
                let (x, y) = (scroll.x as f32, scroll.y as f32 + if fixed { 0.0 } else { delta });
                (Span { start: x, end: x + w }, Span { start: y, end: y + h })
            }
        };
        let inset = |i: &Inset, basis: f32| match i {
            Inset::LengthPercentage(l) => Some(l.resolve(CSSPixelLength::new(basis)).px()),
            _ => None,
        };
        let p = styles.get_position();
        let (l, r) = (inset(&p.left, view_x.end - view_x.start), inset(&p.right, view_x.end - view_x.start));
        let (t, b) = (inset(&p.top, view_y.end - view_y.start), inset(&p.bottom, view_y.end - view_y.start));
        // Percentages of a table's auto height are auto.
        // ponytail: percentage insets on relative table parts are ignored even with a height.
        let definite = |i: &Inset| matches!(i, Inset::LengthPercentage(l) if l.to_length().is_some());
        let (t, b) = match position {
            Position::Relative => (t.filter(|_| definite(&p.top)), b.filter(|_| definite(&p.bottom))),
            _ => (t, b),
        };
        if position == Position::Relative {
            return Some((l.or(r.map(|r| -r)).unwrap_or(0.0), t.or(b.map(|b| -b)).unwrap_or(0.0)));
        }

        // The containing block's content box, in the same coordinates.
        let first = *s.targets.first()?;
        let block = s.table.or_else(|| self.nodes[first].containing_block())?;
        let node = &self.nodes[block];
        let layout = node.final_layout();
        let (bx, by, bw, bh) = if Some(block) == scroller {
            (0.0, 0.0, node.scroll_width().max(layout.size.width), node.scroll_height().max(layout.size.height))
        } else {
            let (x, y, ..) = self.in_scroller(block);
            (x, y, layout.size.width, layout.size.height)
        };
        let margin = match s.table {
            Some(_) => Default::default(),
            None => self.nodes[first].final_layout().margin,
        };
        let block_x = Span { start: bx + layout.border.left + layout.padding.left + margin.left, end: bx + bw - layout.border.right - layout.padding.right - margin.right };
        let block_y = Span { start: by + layout.border.top + layout.padding.top + margin.top, end: by + bh - layout.border.bottom - layout.padding.bottom - margin.bottom };
        Some((
            stick(Span { start: left, end: right }, view_x, block_x, l, r),
            stick(Span { start: top, end: bottom }, view_y, block_y, t, b),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::{Span, stick};

    #[test]
    fn sticky_follows_the_view_within_its_block() {
        let span = |start, end| Span { start, end };
        let block = span(0.0, 500.0);
        let header = span(100.0, 150.0);
        // Not reached, stuck, and pushed out by the block's end.
        assert_eq!(stick(header, span(0.0, 600.0), block, Some(0.0), None), 0.0);
        assert_eq!(stick(header, span(300.0, 900.0), block, Some(10.0), None), 210.0);
        assert_eq!(stick(header, span(800.0, 1400.0), block, Some(0.0), None), 350.0);
        // A bottom inset pulls a box below the view up, not above its block.
        assert_eq!(stick(span(400.0, 450.0), span(0.0, 200.0), span(350.0, 500.0), None, Some(0.0)), -50.0);
    }
}
