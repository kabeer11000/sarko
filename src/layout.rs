//! Layout: block flow with sibling margin collapsing, inline formatting with line
//! wrapping, inline-block/float as atomic inlines, auto table layout (min/max-content
//! columns), a wrapping flex row, and placeholder replaced elements.
//! Output is a flat display list in page coordinates plus hit regions.

use crate::dom::{Dom, Kind, NodeId, DOCUMENT, NONE};
use crate::fonts::Fonts;
use crate::style::{Align, Display, Len, ListStyle, Rgba, Style};

pub enum Item {
    Rect { x: f32, y: f32, w: f32, h: f32, color: Rgba },
    /// `y` is the baseline. deco: bit 0 underline, bit 1 line-through.
    Text { x: f32, y: f32, size: f32, face: u8, color: Rgba, deco: u8, text: String },
}

impl Item {
    fn shift(&mut self, dx: f32, dy: f32) {
        match self {
            Item::Rect { x, y, .. } | Item::Text { x, y, .. } => {
                *x += dx;
                *y += dy;
            }
        }
    }
}

pub struct Hit {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub node: NodeId,
}

pub struct Layout {
    pub items: Vec<Item>,
    pub hits: Vec<Hit>,
    pub height: f32,
    pub canvas: Rgba,
}

impl Layout {
    pub fn hit(&self, x: f32, y: f32) -> NodeId {
        self.hits
            .iter()
            .rev()
            .find(|h| x >= h.x && x < h.x + h.w && y >= h.y && y < h.y + h.h)
            .map_or(NONE, |h| h.node)
    }
}

pub fn layout(dom: &Dom, st: &[Style], fonts: &Fonts, vw: f32) -> Layout {
    let mut l = L { dom, st, f: fonts, items: Vec::new(), hits: Vec::new(), blocky: vec![false; dom.nodes.len()] };
    for n in dom.descendants(DOCUMENT).into_iter().rev() {
        let s = &st[n as usize];
        l.blocky[n as usize] = dom.tag(n).is_some()
            && s.display != Display::None
            && (s.is_blockish()
                || (s.display == Display::Inline && dom.node(n).children.iter().any(|&c| l.blocky[c as usize])));
    }
    let html = dom.element_children(DOCUMENT).next().unwrap_or(NONE);
    let mut canvas = Rgba(255, 255, 255, 255);
    let mut height = 0.0;
    if html != NONE {
        let body = dom.element_children(html).find(|&c| dom.is_tag(c, "body")).unwrap_or(NONE);
        for n in [body, html] {
            if n != NONE && st[n as usize].bg.3 > 0 {
                canvas = st[n as usize].bg;
            }
        }
        let mt = st[html as usize].margin[0].or0(vw);
        let out = l.block(html, 0.0, mt, vw, None);
        height = mt + out.h + st[html as usize].margin[2].or0(vw);
    }
    Layout { items: l.items, hits: l.hits, height, canvas }
}

struct L<'a> {
    dom: &'a Dom,
    st: &'a [Style],
    f: &'a Fonts,
    items: Vec<Item>,
    hits: Vec<Hit>,
    blocky: Vec<bool>,
}

struct BlockOut {
    h: f32,
    frame: Frame,
}

/// Reserved display-list slots for a box's background and borders, filled once the
/// box height is known (and re-filled by tables to stretch cells to the row height).
#[derive(Clone, Copy)]
struct Frame {
    at: usize,
    n: NodeId,
    x: f32,
    y: f32,
    w: f32,
}

enum Piece {
    Word { text: String, w: f32, sty: NodeId, space: bool },
    Break { sty: NodeId },
    Atom { w: f32, h: f32, items: (usize, usize), hits: (usize, usize), space: bool },
}

fn is_replaced(tag: &str) -> bool {
    matches!(tag, "img" | "input" | "select" | "textarea")
}

impl<'a> L<'a> {
    fn s(&self, n: NodeId) -> &'a Style {
        &self.st[n as usize]
    }

    fn face(s: &Style) -> usize {
        Fonts::face(s.bold, s.italic, s.mono)
    }

    /// (margin-left, content width, padding-left, border-left, frame width)
    fn hsizes(&self, n: NodeId, cw: f32, force: Option<f32>) -> (f32, f32, f32, f32, f32) {
        let s = self.s(n);
        let pl = s.padding[3].or0(cw);
        let pr = s.padding[1].or0(cw);
        let (bl, br) = (s.border[3], s.border[1]);
        let frame = pl + pr + bl + br;
        if let Some(outer) = force {
            return (0.0, (outer - frame).max(0.0), pl, bl, frame);
        }
        let ml = s.margin[3].or0(cw);
        let mr = s.margin[1].or0(cw);
        let to_content = |w: f32| if s.border_box { (w - frame).max(0.0) } else { w };
        let auto_w = (cw - ml - mr - frame).max(0.0);
        let specified = s.width.resolve(cw).map(to_content).or_else(|| {
            let tag = self.dom.tag(n).unwrap_or("");
            if is_replaced(tag) { Some(self.replaced_size(n).0) } else { None }
        });
        let mut w = specified.unwrap_or(auto_w);
        if let Some(mx) = s.max_width.resolve(cw).map(to_content) {
            w = w.min(mx);
        }
        if let Some(mn) = s.min_width.resolve(cw).map(to_content) {
            w = w.max(mn);
        }
        let mut ml = ml;
        if w != auto_w {
            let free = (cw - w - frame - ml - mr).max(0.0);
            match (s.margin[3] == Len::Auto, s.margin[1] == Len::Auto) {
                (true, true) => ml += free / 2.0,
                (true, false) => ml += free,
                _ => {}
            }
        }
        (ml, w, pl, bl, frame)
    }

    fn reserve_frame(&mut self, n: NodeId, x: f32, y: f32, w: f32) -> Frame {
        let at = self.items.len();
        for _ in 0..5 {
            self.items.push(Item::Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0, color: Rgba::NONE });
        }
        Frame { at, n, x, y, w }
    }

    fn fill_frame(&mut self, f: Frame, h: f32) {
        let s = self.s(f.n);
        if !s.visible {
            return;
        }
        let b = s.border;
        let c = s.border_color;
        let (x, y, w) = (f.x, f.y, f.w);
        let rects = [
            (x, y, w, h, s.bg),
            (x, y, w, b[0], c[0]),
            (x + w - b[1], y, b[1], h, c[1]),
            (x, y + h - b[2], w, b[2], c[2]),
            (x, y, b[3], h, c[3]),
        ];
        for (i, (x, y, w, h, color)) in rects.into_iter().enumerate() {
            let color = if w > 0.0 && h > 0.0 { color } else { Rgba::NONE };
            self.items[f.at + i] = Item::Rect { x, y, w, h, color };
        }
    }

    /// Lay out `n` as a block at (cx, cy) inside a containing block of width `cw`.
    /// `force` sets the outer (border-box) width, used for table cells.
    fn block(&mut self, n: NodeId, cx: f32, cy: f32, cw: f32, force: Option<f32>) -> BlockOut {
        let s = self.s(n);
        let tag = self.dom.tag(n).unwrap_or("");
        let (ml, mut w, pl, bl, frame_w) = self.hsizes(n, cw, force);
        if s.display == Display::Table && s.width == Len::Auto && force.is_none() {
            w = w.min(self.intrinsic(n).1 - frame_w).max(0.0);
        }
        let pt = s.padding[0].or0(cw);
        let pb = s.padding[2].or0(cw);
        let (bt, bb) = (s.border[0], s.border[2]);
        let x = cx + ml;
        let frame = self.reserve_frame(n, x, cy, w + frame_w);
        let hit_at = self.hits.len();
        self.hits.push(Hit { x, y: cy, w: w + frame_w, h: 0.0, node: n });
        let (ix, iy) = (x + bl + pl, cy + bt + pt);
        let mut h = if is_replaced(tag) {
            self.replaced(n, ix, iy, w)
        } else if s.display == Display::Table {
            self.table(n, ix, iy, w)
        } else if s.display == Display::Flex && !s.flex_column {
            let kids = self.dom.node(n).children.clone();
            self.inline(&kids, ix, iy, w, n, true)
        } else {
            self.children(n, ix, iy, w)
        };
        if let Len::Px(p) = s.height {
            h = if s.border_box { p - pt - pb - bt - bb } else { p }.max(0.0);
        }
        let bh = h + pt + pb + bt + bb;
        self.fill_frame(frame, bh);
        self.hits[hit_at].h = bh;
        if s.display == Display::ListItem && s.list != ListStyle::None && s.visible {
            self.marker(n, ix, iy);
        }
        BlockOut { h: bh, frame }
    }

    fn marker(&mut self, n: NodeId, x: f32, y: f32) {
        let s = self.s(n);
        let baseline = y + (s.line_px() - (self.f.ascent + self.f.descent) * s.font_size) / 2.0 + self.f.ascent * s.font_size;
        let text = match s.list {
            ListStyle::Decimal => {
                let p = self.dom.parent(n);
                let start: i64 = self.dom.attr(p, "start").and_then(|v| v.parse().ok()).unwrap_or(1);
                let idx = self.dom.element_children(p).filter(|&c| self.dom.is_tag(c, "li")).position(|c| c == n).unwrap_or(0);
                format!("{}.", start + idx as i64)
            }
            ListStyle::Circle => "◦".into(),
            ListStyle::Square => "▪".into(),
            _ => "•".into(),
        };
        let face = Self::face(s);
        let w = self.f.width(face, &text, s.font_size);
        self.items.push(Item::Text {
            x: x - w - s.font_size * 0.4,
            y: baseline,
            size: s.font_size,
            face: face as u8,
            color: s.color,
            deco: 0,
            text,
        });
    }

    /// Block-level children stacked vertically, inline runs wrapped into lines.
    fn children(&mut self, n: NodeId, cx: f32, cy: f32, cw: f32) -> f32 {
        let force_block = self.s(n).display == Display::Flex; // column flex / grid
        let kids = self.dom.node(n).children.clone();
        let mut y = cy;
        let mut pending: f32 = 0.0;
        let mut run: Vec<NodeId> = Vec::new();
        let mut first = true;
        for c in kids {
            let is_el = self.dom.tag(c).is_some();
            if is_el && self.s(c).display == Display::None {
                continue;
            }
            if self.blocky[c as usize] || (force_block && is_el) {
                y += self.flush(&mut run, cx, y, cw, n, &mut pending);
                let s = self.s(c);
                let mt = s.margin[0].or0(cw);
                let mb = s.margin[2].or0(cw);
                y += if first { mt } else if mt >= 0.0 && pending >= 0.0 { mt.max(pending) } else { mt + pending };
                let out = self.block(c, cx, y, cw, None);
                y += out.h;
                pending = mb;
                first = false;
            } else {
                run.push(c);
            }
        }
        y += self.flush(&mut run, cx, y, cw, n, &mut pending);
        y += pending;
        y - cy
    }

    fn flush(&mut self, run: &mut Vec<NodeId>, cx: f32, y: f32, cw: f32, parent: NodeId, pending: &mut f32) -> f32 {
        if run.is_empty() {
            return 0.0;
        }
        let only_space = run.iter().all(|&c| match &self.dom.node(c).kind {
            Kind::Text(t) => t.trim_ascii().is_empty(),
            _ => false,
        });
        let nodes = std::mem::take(run);
        if only_space && !self.s(parent).pre {
            return 0.0;
        }
        let off = *pending;
        *pending = 0.0;
        off + self.inline(&nodes, cx, y + off, cw, parent, false)
    }

    fn collect(&mut self, n: NodeId, cw: f32, out: &mut Vec<Piece>, space: &mut bool, flex: bool) {
        match &self.dom.node(n).kind {
            Kind::Text(t) => {
                let s = self.s(n);
                if flex && t.trim_ascii().is_empty() {
                    return;
                }
                let face = Self::face(s);
                let t = if s.upper { t.to_uppercase() } else { t.clone() };
                if s.pre {
                    for (i, line) in t.split('\n').enumerate() {
                        if i > 0 {
                            out.push(Piece::Break { sty: n });
                        }
                        let line = line.trim_end_matches('\r').replace('\t', "    ");
                        if !line.is_empty() {
                            let w = self.f.width(face, &line, s.font_size);
                            out.push(Piece::Word { text: line, w, sty: n, space: false });
                        }
                    }
                    return;
                }
                let ws = |c: char| c.is_ascii_whitespace();
                if t.starts_with(ws) {
                    *space = true;
                }
                let mut had_words = false;
                for word in t.split_ascii_whitespace() {
                    let w = self.f.width(face, word, s.font_size);
                    out.push(Piece::Word { text: word.to_string(), w, sty: n, space: *space });
                    *space = true;
                    had_words = true;
                }
                if had_words {
                    *space = t.ends_with(ws);
                }
            }
            Kind::Element { tag, .. } => {
                let s = self.s(n);
                if s.display == Display::None {
                    return;
                }
                if tag == "br" {
                    out.push(Piece::Break { sty: n });
                    *space = false;
                    return;
                }
                let atomic = flex
                    || s.float
                    || is_replaced(tag)
                    || matches!(s.display, Display::InlineBlock | Display::InlineFlex | Display::TableCell | Display::Table);
                if atomic {
                    let (_, max) = self.intrinsic(n);
                    let s = self.s(n);
                    let avail = if s.width != Len::Auto || s.display == Display::Table { cw } else { max.min(cw) };
                    let (i0, h0) = (self.items.len(), self.hits.len());
                    let out_b = self.block(n, 0.0, 0.0, avail, None);
                    let mt = s.margin[0].or0(cw);
                    let mb = s.margin[2].or0(cw);
                    if mt != 0.0 {
                        for it in &mut self.items[i0..] {
                            it.shift(0.0, mt);
                        }
                        for h in &mut self.hits[h0..] {
                            h.y += mt;
                        }
                    }
                    let (ml, w, _, _, frame) = self.hsizes(n, avail, None);
                    let w_outer = ml + w + frame + s.margin[1].or0(cw).max(0.0);
                    out.push(Piece::Atom {
                        w: w_outer.max(out_b.frame.w + ml),
                        h: out_b.h + mt + mb,
                        items: (i0, self.items.len()),
                        hits: (h0, self.hits.len()),
                        space: *space && !flex,
                    });
                    *space = false;
                    return;
                }
                for c in self.dom.node(n).children.clone() {
                    self.collect(c, cw, out, space, false);
                }
            }
            _ => {}
        }
    }

    /// Vertical extent of a word above and below its baseline, from its line-height.
    fn word_metrics(&self, s: &Style) -> (f32, f32) {
        let content = (self.f.ascent + self.f.descent) * s.font_size;
        let lh = s.line_px();
        let top = (lh - content) / 2.0 + self.f.ascent * s.font_size;
        (top, lh - top)
    }

    fn inline(&mut self, nodes: &[NodeId], cx: f32, cy: f32, cw: f32, parent: NodeId, flex: bool) -> f32 {
        let mut pieces = Vec::new();
        let mut space = false;
        for &n in nodes {
            self.collect(n, cw, &mut pieces, &mut space, flex);
        }
        let ps = self.s(parent);
        let nowrap = ps.nowrap;
        // Break pieces into lines: (piece index, x) per line.
        let mut lines: Vec<Vec<(usize, f32)>> = vec![Vec::new()];
        let mut x = 0.0;
        for (i, p) in pieces.iter().enumerate() {
            let (w, sp, sty) = match p {
                Piece::Break { .. } => {
                    lines.last_mut().unwrap().push((i, x));
                    lines.push(Vec::new());
                    x = 0.0;
                    continue;
                }
                Piece::Word { w, space, sty, .. } => (*w, *space, *sty),
                Piece::Atom { w, space, .. } => (*w, *space, parent),
            };
            let line = lines.last_mut().unwrap();
            let s = self.s(sty);
            let sw = if sp && !line.is_empty() { self.f.advance(Self::face(s), ' ', s.font_size) } else { 0.0 };
            if !line.is_empty() && x + sw + w > cw + 0.01 && !nowrap && !s.nowrap {
                lines.push(Vec::new());
                x = 0.0;
                lines.last_mut().unwrap().push((i, 0.0));
                x += w;
            } else {
                line.push((i, x + sw));
                x += sw + w;
            }
        }
        let (strut_top, strut_bottom) = self.word_metrics(ps);
        let mut y = cy;
        let n_lines = lines.len();
        for (li, line) in lines.into_iter().enumerate() {
            let is_only_break = line.len() == 1 && matches!(pieces[line[0].0], Piece::Break { .. });
            if line.is_empty() && li == n_lines - 1 && li > 0 {
                break;
            }
            let (mut top, mut bottom) = if flex { (0.0, 0.0) } else { (strut_top, strut_bottom) };
            let mut width: f32 = 0.0;
            for &(i, px) in &line {
                match &pieces[i] {
                    Piece::Word { w, sty, .. } => {
                        let (t, b) = self.word_metrics(self.s(*sty));
                        top = top.max(t);
                        bottom = bottom.max(b);
                        width = width.max(px + w);
                    }
                    Piece::Atom { w, h, .. } => {
                        top = top.max(*h);
                        width = width.max(px + w);
                    }
                    Piece::Break { sty } if is_only_break => {
                        let (t, b) = self.word_metrics(self.s(*sty));
                        top = top.max(t);
                        bottom = bottom.max(b);
                    }
                    _ => {}
                }
            }
            let free = (cw - width).max(0.0);
            let atoms = line.iter().filter(|(i, _)| matches!(pieces[*i], Piece::Atom { .. })).count();
            let (mut dx, gap) = if flex {
                match ps.justify {
                    1 => (free / 2.0, 0.0),
                    2 => (free, 0.0),
                    3 if atoms > 1 => (0.0, free / (atoms - 1) as f32),
                    _ => (0.0, 0.0),
                }
            } else {
                match ps.align {
                    Align::Center => (free / 2.0, 0.0),
                    Align::Right => (free, 0.0),
                    Align::Left => (0.0, 0.0),
                }
            };
            let line_h = top + bottom;
            let baseline = y + top;
            // Emit words, merging adjacent words of the same text node into one run.
            let mut k = 0;
            let mut atom_no = 0;
            while k < line.len() {
                let (i, px) = line[k];
                match &pieces[i] {
                    Piece::Word { sty, .. } => {
                        let sty = *sty;
                        let mut text = String::new();
                        let mut end_x = px;
                        let mut j = k;
                        while j < line.len() {
                            let (pi, ppx) = line[j];
                            match &pieces[pi] {
                                Piece::Word { text: t, w, sty: s2, space } if *s2 == sty => {
                                    if j > k && *space {
                                        text.push(' ');
                                    }
                                    text.push_str(t);
                                    end_x = ppx + w;
                                }
                                _ => break,
                            }
                            j += 1;
                        }
                        self.emit_text(sty, cx + dx + px, baseline, end_x - px, y, line_h, text);
                        k = j;
                    }
                    Piece::Atom { h, items, hits, .. } => {
                        if atom_no > 0 {
                            dx += gap;
                        }
                        atom_no += 1;
                        let ay = if flex && ps.items_center { y + (line_h - h) / 2.0 } else if flex { y } else { baseline - h };
                        let ax = cx + dx + px;
                        for it in &mut self.items[items.0..items.1] {
                            it.shift(ax, ay);
                        }
                        for h in &mut self.hits[hits.0..hits.1] {
                            h.x += ax;
                            h.y += ay;
                        }
                        k += 1;
                    }
                    Piece::Break { .. } => k += 1,
                }
            }
            y += line_h;
        }
        y - cy
    }

    fn emit_text(&mut self, sty: NodeId, x: f32, baseline: f32, w: f32, line_y: f32, line_h: f32, text: String) {
        let s = self.s(sty);
        let p = self.dom.parent(sty);
        let hit_node = if self.dom.tag(sty).is_some() { sty } else { p };
        if p != NONE && self.s(p).display == Display::Inline && s.bg.3 > 0 {
            self.items.push(Item::Rect { x, y: line_y, w, h: line_h, color: s.bg });
        }
        if s.visible {
            let deco = s.underline as u8 | (s.strike as u8) << 1;
            let face = Self::face(s) as u8;
            self.items.push(Item::Text { x, y: baseline, size: s.font_size, face, color: s.color, deco, text });
        }
        self.hits.push(Hit { x, y: line_y, w, h: line_h, node: hit_node });
    }

    /// Placeholder content for replaced elements; returns the content height.
    fn replaced_size(&self, n: NodeId) -> (f32, f32) {
        let s = self.s(n);
        let d = self.dom;
        let tag = d.tag(n).unwrap_or("");
        let face = Self::face(s);
        let lh = s.line_px();
        let px = |l: Len| if let Len::Px(p) = l { Some(p) } else { None };
        let text_w = |t: &str| self.f.width(face, t, s.font_size);
        let (w, h) = match tag {
            "img" => {
                let alt = d.attr(n, "alt").unwrap_or("");
                let w = px(s.width).unwrap_or(if alt.is_empty() { 16.0 } else { text_w(alt) + 4.0 });
                let h = px(s.height).unwrap_or(if alt.is_empty() { 16.0 } else { lh });
                (w, h)
            }
            "input" => {
                let t = d.attr(n, "type").unwrap_or("text").to_ascii_lowercase();
                match t.as_str() {
                    "checkbox" | "radio" => (13.0, 13.0),
                    "submit" | "button" | "reset" => {
                        let label = d.attr(n, "value").unwrap_or(if t == "submit" { "Submit" } else { "" });
                        (px(s.width).unwrap_or(text_w(label)), lh)
                    }
                    _ => (px(s.width).unwrap_or(150.0), lh),
                }
            }
            "select" => {
                let first = d.descendants(n).into_iter().find(|&c| d.is_tag(c, "option")).map(|o| d.text_content(o));
                (px(s.width).unwrap_or(text_w(first.as_deref().unwrap_or("")) + 20.0), lh)
            }
            "textarea" => {
                let cols: f32 = d.attr(n, "cols").and_then(|v| v.parse().ok()).unwrap_or(20.0);
                let rows: f32 = d.attr(n, "rows").and_then(|v| v.parse().ok()).unwrap_or(2.0);
                (px(s.width).unwrap_or(cols * self.f.advance(face, '0', s.font_size)), rows * lh)
            }
            _ => (0.0, 0.0),
        };
        (w, px(s.height).unwrap_or(h))
    }

    fn replaced(&mut self, n: NodeId, x: f32, y: f32, w: f32) -> f32 {
        let (_, h) = self.replaced_size(n);
        let s = self.s(n);
        let d = self.dom;
        let tag = d.tag(n).unwrap_or("");
        let gray = Rgba(117, 117, 117, 255);
        let face = Self::face(s) as u8;
        let baseline = y + self.word_metrics(s).0;
        let label = |text: String, color: Rgba, items: &mut Vec<Item>| {
            if !text.is_empty() {
                items.push(Item::Text { x, y: baseline, size: s.font_size, face, color, deco: 0, text });
            }
        };
        match tag {
            "img" => {
                self.items.push(Item::Rect { x, y, w, h, color: Rgba(0, 0, 0, 14) });
                label(d.attr(n, "alt").unwrap_or("").to_string(), gray, &mut self.items);
            }
            "input" => {
                let t = d.attr(n, "type").unwrap_or("text").to_ascii_lowercase();
                match t.as_str() {
                    "checkbox" | "radio" => {
                        if d.attr(n, "checked").is_some() {
                            self.items.push(Item::Rect { x: x + 3.0, y: y + 3.0, w: w - 6.0, h: h - 6.0, color: Rgba(0, 95, 204, 255) });
                        }
                    }
                    "submit" | "button" | "reset" => {
                        let v = d.attr(n, "value").unwrap_or(if t == "submit" { "Submit" } else { "" });
                        label(v.to_string(), s.color, &mut self.items);
                    }
                    "password" => {
                        let v = d.attr(n, "value").unwrap_or("");
                        label("•".repeat(v.chars().count()), s.color, &mut self.items);
                    }
                    _ => match d.attr(n, "value").filter(|v| !v.is_empty()) {
                        Some(v) => label(v.to_string(), s.color, &mut self.items),
                        None => label(d.attr(n, "placeholder").unwrap_or("").to_string(), gray, &mut self.items),
                    },
                }
            }
            "select" => {
                let first = d.descendants(n).into_iter().find(|&c| d.is_tag(c, "option")).map(|o| d.text_content(o));
                label(first.unwrap_or_default().trim().to_string(), s.color, &mut self.items);
                self.items.push(Item::Text { x: x + w - 12.0, y: baseline, size: s.font_size, face, color: s.color, deco: 0, text: "▾".into() });
            }
            "textarea" => label(d.text_content(n).lines().next().unwrap_or("").to_string(), s.color, &mut self.items),
            _ => {}
        }
        h
    }

    /// (min-content, max-content) outer width.
    fn intrinsic(&self, n: NodeId) -> (f32, f32) {
        let d = self.dom;
        match &d.node(n).kind {
            Kind::Text(t) => {
                let s = self.s(n);
                let face = Self::face(s);
                if s.pre {
                    let w = t.lines().map(|l| self.f.width(face, l, s.font_size)).fold(0.0, f32::max);
                    return (w, w);
                }
                let space = self.f.advance(face, ' ', s.font_size);
                let mut min: f32 = 0.0;
                let mut max = 0.0;
                for (i, w) in t.split_ascii_whitespace().enumerate() {
                    let ww = self.f.width(face, w, s.font_size);
                    min = min.max(ww);
                    max += ww + if i > 0 { space } else { 0.0 };
                }
                if s.nowrap {
                    min = max;
                }
                (min, max)
            }
            Kind::Element { tag, .. } => {
                let s = self.s(n);
                if s.display == Display::None {
                    return (0.0, 0.0);
                }
                let px = |l: Len| if let Len::Px(p) = l { p } else { 0.0 };
                let pad = px(s.padding[1]) + px(s.padding[3]) + s.border[1] + s.border[3];
                let frame = pad + px(s.margin[1]).max(0.0) + px(s.margin[3]).max(0.0);
                if let Len::Px(w) = s.width {
                    let w = if s.border_box { w } else { w + pad };
                    return (w + frame - pad, w + frame - pad);
                }
                if is_replaced(tag) {
                    let w = self.replaced_size(n).0;
                    return (w + frame, w + frame);
                }
                let (min, max) = if s.display == Display::Table {
                    self.table_intrinsic(n)
                } else {
                    let row = s.display == Display::Flex && !s.flex_column;
                    let (mut min, mut max): (f32, f32) = (0.0, 0.0);
                    let mut run = 0.0;
                    for &c in &d.node(n).children {
                        let (cmin, cmax) = self.intrinsic(c);
                        min = min.max(cmin);
                        if self.blocky[c as usize] && !row {
                            max = max.max(run).max(cmax);
                            run = 0.0;
                        } else {
                            run += cmax;
                        }
                    }
                    (min, max.max(run))
                };
                (min + frame, max + frame)
            }
            _ => (0.0, 0.0),
        }
    }

    fn rows(&self, t: NodeId) -> Vec<NodeId> {
        let d = self.dom;
        let mut rows = Vec::new();
        for c in d.element_children(t) {
            match self.s(c).display {
                Display::TableRow => rows.push(c),
                Display::TableRowGroup => rows.extend(d.element_children(c).filter(|&r| self.s(r).display == Display::TableRow)),
                _ => {}
            }
        }
        rows
    }

    fn cells(&self, r: NodeId) -> Vec<NodeId> {
        self.dom.element_children(r).filter(|&c| self.s(c).display == Display::TableCell).collect()
    }

    fn colspan(&self, c: NodeId) -> usize {
        self.dom.attr(c, "colspan").and_then(|v| v.trim().parse().ok()).unwrap_or(1usize).clamp(1, 100)
    }

    /// Per-column (min, max, percent) from cells that span one column.
    fn columns(&self, rows: &[NodeId]) -> (Vec<f32>, Vec<f32>, Vec<f32>) {
        let ncols = rows.iter().map(|&r| self.cells(r).iter().map(|&c| self.colspan(c)).sum::<usize>()).max().unwrap_or(0);
        let (mut min, mut max, mut pct) = (vec![0.0f32; ncols], vec![0.0f32; ncols], vec![0.0f32; ncols]);
        for &r in rows {
            let mut col = 0;
            for c in self.cells(r) {
                let span = self.colspan(c);
                if span == 1 && col < ncols {
                    let (mn, mx) = self.intrinsic(c);
                    min[col] = min[col].max(mn);
                    max[col] = max[col].max(mx);
                    if let Len::Pct(p) = self.s(c).width {
                        pct[col] = pct[col].max(p);
                    }
                }
                col += span;
            }
        }
        // Spanning cells: make sure their combined columns are wide enough.
        for &r in rows {
            let mut col = 0;
            for c in self.cells(r) {
                let span = self.colspan(c);
                if span > 1 {
                    let end = (col + span).min(ncols);
                    let (mn, mx) = self.intrinsic(c);
                    let have_min: f32 = min[col..end].iter().sum();
                    let have_max: f32 = max[col..end].iter().sum();
                    let k = (end - col).max(1) as f32;
                    if mn > have_min {
                        min[col..end].iter_mut().for_each(|m| *m += (mn - have_min) / k);
                    }
                    if mx > have_max {
                        max[col..end].iter_mut().for_each(|m| *m += (mx - have_max) / k);
                    }
                }
                col += span;
            }
        }
        for i in 0..ncols {
            max[i] = max[i].max(min[i]);
        }
        (min, max, pct)
    }

    fn table_intrinsic(&self, t: NodeId) -> (f32, f32) {
        let rows = self.rows(t);
        let (min, max, _) = self.columns(&rows);
        let sp = self.s(t).spacing * (min.len() + 1) as f32;
        (min.iter().sum::<f32>() + sp, max.iter().sum::<f32>() + sp)
    }

    fn table(&mut self, t: NodeId, cx: f32, cy: f32, w: f32) -> f32 {
        let s = self.s(t);
        let mut y = cy;
        for cap in self.dom.element_children(t).filter(|&c| self.dom.is_tag(c, "caption")).collect::<Vec<_>>() {
            y += self.block(cap, cx, y, w, None).h;
        }
        let rows = self.rows(t);
        let (min, max, pct) = self.columns(&rows);
        let ncols = min.len();
        if ncols == 0 {
            return y - cy;
        }
        let sp = s.spacing;
        let avail = (w - sp * (ncols + 1) as f32).max(0.0);
        let explicit = s.width != Len::Auto;
        let (mut min, mut max) = (min, max);
        for i in 0..ncols {
            if pct[i] > 0.0 {
                let p = pct[i] / 100.0 * avail;
                max[i] = max[i].max(p);
                min[i] = min[i].max(p.min(max[i]));
            }
        }
        let (smin, smax): (f32, f32) = (min.iter().sum(), max.iter().sum());
        let widths: Vec<f32> = if smax <= avail {
            if explicit && smax > 0.0 {
                // Grow columns without a percentage first, proportionally to max-content.
                let extra = avail - smax;
                let flex: f32 = (0..ncols).filter(|&i| pct[i] == 0.0).map(|i| max[i]).sum();
                (0..ncols)
                    .map(|i| {
                        if flex > 0.0 {
                            max[i] + if pct[i] == 0.0 { extra * max[i] / flex } else { 0.0 }
                        } else {
                            max[i] + extra / ncols as f32
                        }
                    })
                    .collect()
            } else {
                max.clone()
            }
        } else if smin >= avail {
            min.clone()
        } else {
            let k = (avail - smin) / (smax - smin);
            (0..ncols).map(|i| min[i] + (max[i] - min[i]) * k).collect()
        };
        y += sp;
        for r in rows {
            let row_frame = self.reserve_frame(r, cx, y, w);
            let mut x = cx + sp;
            let mut col = 0;
            let mut row_h: f32 = 0.0;
            let mut placed = Vec::new();
            for c in self.cells(r) {
                let span = self.colspan(c);
                let end = (col + span).min(ncols);
                if col >= ncols {
                    break;
                }
                let cw: f32 = widths[col..end].iter().sum::<f32>() + sp * (end - col - 1) as f32;
                let (i0, h0) = (self.items.len(), self.hits.len());
                let out = self.block(c, x, y, cw, Some(cw));
                row_h = row_h.max(out.h);
                placed.push((c, out, i0, self.items.len(), h0, self.hits.len()));
                x += cw + sp;
                col = end;
            }
            if let Len::Px(p) = self.s(r).height {
                row_h = row_h.max(p);
            }
            for (c, out, i0, i1, h0, h1) in placed {
                let shift = match self.s(c).valign {
                    1 => (row_h - out.h) / 2.0,
                    2 => row_h - out.h,
                    _ => 0.0,
                };
                if shift > 0.0 {
                    for it in &mut self.items[i0 + 5..i1] {
                        it.shift(0.0, shift);
                    }
                    for h in &mut self.hits[h0 + 1..h1] {
                        h.y += shift;
                    }
                }
                self.fill_frame(out.frame, row_h);
                self.hits[h0].h = row_h;
            }
            self.fill_frame(Frame { w: x - cx, ..row_frame }, row_h);
            y += row_h + sp;
        }
        y - cy
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::css;
    use crate::style::{self, Env};

    fn run(src: &str) -> (Dom, Layout) {
        let fonts = Fonts::load();
        let dom = crate::html::parse(src);
        let sheets = vec![(0, css::parse_sheet(style::UA_CSS))];
        let st = style::compute(&dom, &sheets, &Env { vw: 800.0, vh: 600.0 });
        let l = layout(&dom, &st, &fonts, 800.0);
        (dom, l)
    }

    fn texts(l: &Layout) -> Vec<(f32, f32, String)> {
        l.items
            .iter()
            .filter_map(|i| match i {
                Item::Text { x, y, text, .. } => Some((*x, *y, text.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn wraps_and_stacks() {
        let long = "word ".repeat(200);
        let (_, l) = run(&format!("<p>{long}</p><p>after</p>"));
        let t = texts(&l);
        assert!(t.len() > 3, "long paragraph should wrap into several lines");
        let after = t.iter().find(|x| x.2 == "after").unwrap();
        assert!(t.iter().all(|x| x.0 >= 8.0 && x.0 < 800.0));
        assert!(after.1 > t[0].1 + 40.0);
    }

    #[test]
    fn table_columns_follow_content() {
        let (_, l) = run("<table><tr><td>1.</td><td>a much longer cell with several words</td></tr></table>");
        let t = texts(&l);
        let one = t.iter().find(|x| x.2 == "1.").unwrap();
        let long = t.iter().find(|x| x.2.starts_with("a much")).unwrap();
        assert!(long.0 - one.0 < 40.0, "narrow first column, got {} vs {}", one.0, long.0);
        assert!((long.1 - one.1).abs() < 0.5, "cells share a baseline row");
    }

    #[test]
    fn centered_block_and_hit() {
        let (d, l) = run("<div style='width:200px;margin:0 auto'><a href=x>link</a></div>");
        let t = texts(&l);
        assert!((t[0].0 - 300.0).abs() < 1.0, "x = {}", t[0].0);
        let n = l.hit(t[0].0 + 2.0, t[0].1 - 4.0);
        assert!(d.is_tag(n, "a"));
    }

    #[test]
    fn inline_block_side_by_side() {
        let (_, l) = run("<span style='display:inline-block;width:100px'>A</span><span style='display:inline-block;width:100px'>B</span>");
        let t = texts(&l);
        assert!((t[0].1 - t[1].1).abs() < 0.5 && t[1].0 > t[0].0 + 90.0);
    }
}
