//! What the render thread draws again by itself (render_gpu.rs): the shown page further
//! scrolled (src/offthread.rs) or with newer video frames (render/video.rs).

use super::{GpuRender, RenderTimes, Target};
use crate::offthread;
use crate::render_list;

/// The shown frame's page, as far as scrolling it alone goes.
pub(super) struct Scrollable {
    /// Err (why): the engine moves this page (only its video frames are redrawn alone).
    pub(super) page: Result<offthread::Page, &'static str>,
    /// The page region in the window, the window, the band's height, the painted rows' offset
    /// in it.
    pub(super) rect: render_list::Rect,
    pub(super) size: (u32, u32),
    pub(super) band: u32,
    pub(super) shift: i64,
    /// Solid layers over the page (the scrollbar thumb).
    pub(super) fills: Vec<(render_list::Rect, u32)>,
    /// The offset now shown, device px.
    pub(super) dy: i64,
    /// Popups drawn over the page (status bubble, menus): the shown frame keeps them.
    pub(super) covers: Vec<render_list::Rect>,
    /// When the engine's frame arrived.
    pub(super) at: std::time::Instant,
}

/// `rect` without the `covers`, as rectangles.
fn uncovered(rect: render_list::Rect, covers: &[render_list::Rect]) -> Vec<render_list::Rect> {
    let mut out = vec![rect];
    for &(cx, cy, cw, ch) in covers {
        let mut next = Vec::with_capacity(out.len() + 3);
        for r @ (x, y, w, h) in out {
            if !render_list::intersects(r, (cx, cy, cw, ch)) {
                next.push(r);
                continue;
            }
            let (top, bottom) = (cy.max(y), (cy + ch).min(y + h));
            let parts = [
                (x, y, w, top - y),
                (x, bottom, w, y + h - bottom),
                (x, top, cx.saturating_sub(x), bottom - top),
                ((cx + cw).min(x + w), top, (x + w).saturating_sub(cx + cw), bottom - top),
            ];
            next.extend(parts.into_iter().filter(|p| p.2 > 0 && p.3 > 0));
        }
        out = next;
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn popups_are_cut_out() {
        let r = (10, 20, 100, 100);
        // A bubble in the bottom left corner, and one over everything.
        let parts = super::uncovered(r, &[(10, 100, 40, 20)]);
        assert_eq!(parts.iter().map(|p| p.2 * p.3).sum::<u32>(), 100 * 100 - 40 * 20);
        assert!(parts.iter().all(|&p| !crate::render_list::intersects(p, (10, 100, 40, 20))));
        assert!(super::uncovered(r, &[(0, 0, 500, 500)]).is_empty());
    }
}

impl Scrollable {
    /// Device px to move the painted page by for `pending` CSS px more scroll: kept inside the
    /// painted band and the page's scroll range.
    pub(super) fn offset(&self, smooth: f64) -> i64 {
        let Ok(p) = &self.page else { return 0 };
        let pending = smooth - p.acked;
        let room = self.band as i64 - self.rect.3 as i64 - self.shift;
        let (lo, hi) = (p.range.0.max(0.0), p.range.1.min(p.max));
        let css = pending.clamp((lo - p.scroll).min(0.0), (hi - p.scroll).max(0.0));
        (((p.scroll + css) * p.k).round() as i64 - (p.scroll * p.k).round() as i64).clamp(-self.shift, room.max(0))
    }

    /// The scroll thumb among `fills`, moved by `dy` device px of page scroll.
    fn thumb(&self, r: render_list::Rect, dy: i64) -> render_list::Rect {
        let Ok(offthread::Page { bar: Some(b), max, k, .. }) = &self.page else { return r };
        if (r.0 as f32) < b.x || *max <= 0.0 {
            return r;
        }
        let y = (r.1 as f64 + dy as f64 / k / max * b.travel as f64).round().max(0.0) as u32;
        (r.0, y.min(self.size.1.saturating_sub(r.3)), r.2, r.3)
    }

    pub(super) fn hint(&self) -> Result<offthread::Hint, &'static str> {
        let page = self.page.as_ref().map_err(|why| *why)?;
        let (x, y, w, h) = (self.rect.0 as f32, self.rect.1 as f32, self.rect.2 as f32, self.rect.3 as f32);
        let dy = self.dy as f32;
        // A box may be fixed or scrolled: cover both places.
        let popups = self.covers.iter().map(|&(x, y, w, h)| [x as f32, y as f32, (x + w) as f32, (y + h) as f32]);
        let blockers = page.blockers.iter().map(|b| [b[0] + x, b[1] + y - dy.max(0.0), b[2] + x, b[3] + y - dy.min(0.0)]).chain(popups).collect();
        Ok(offthread::Hint { rect: [x, y, x + w, y + h], blockers, blocking: page.blocking, scroll: page.scroll, max: page.max, acked: page.acked, step: page.step, bar: page.bar })
    }
}

impl GpuRender {
    /// One more step of the smooth scroll towards what the wheel asked for.
    pub(super) fn step(&mut self) {
        let left = offthread::target() - self.smooth;
        self.smooth += if left.abs() < 4.0 { left } else { (left / 3.0).round() };
    }

    /// The wheel is ahead of what is shown.
    pub(super) fn scrolling(&self) -> bool {
        self.scrollable.as_ref().is_some_and(|s| s.page.is_ok()) && self.smooth != offthread::target()
    }

    /// Redraw the shown page without a new frame from the engine: further scrolled (the layers
    /// composite at another offset) or with a newer video frame. Present paces it.
    pub(crate) fn redraw(&mut self) {
        let Some(mut s) = self.scrollable.take() else { return };
        if s.page.is_ok() {
            self.step();
            // Past what is painted: the page waits for the engine here.
            if let Ok(p) = &s.page
                && s.at.elapsed() > offthread::WAIT
                && ((self.smooth - p.acked) * p.k - s.offset(self.smooth) as f64).abs() > 2.0
                && (p.scroll + self.smooth - p.acked).clamp(0.0, p.max) == p.scroll + self.smooth - p.acked
            {
                offthread::refused("past-painted-area");
            }
        }
        let dy = s.offset(self.smooth);
        let scrolled = dy != s.dy;
        if scrolled || self.compose.stale() {
            self.unmark();
            if let Some(page) = self.fx.as_mut().and_then(|fx| self.compose.record(dy, fx, &mut self.guard, &self.device, &self.queue)) {
                s.dy = dy;
                self.held.moved();
                let view = page.create_view(&Default::default());
                let mut ops: Vec<_> = uncovered(s.rect, &s.covers).into_iter().map(|r| crate::render_guard::Op::OverAt(r, (s.rect.0, s.rect.1), &view)).collect();
                ops.extend(s.fills.iter().map(|&(r, rgb)| crate::render_guard::Op::Fill(s.thumb(r, dy), rgb, &view)));
                let mut enc = self.device.create_command_encoder(&Default::default());
                self.guard.finish(&self.device, &self.queue, &mut enc, &self.shown, s.size, &ops, false);
                self.queue.submit([enc.finish()]);
                self.guard.submitted();
                drop(ops);
                if let Target::Layers { tree, .. } = &mut self.target {
                    tree.damage(&[s.rect]);
                }
                offthread::set_hint(s.hint());
                self.mark();
                self.show(&mut RenderTimes::default(), s.size);
                if scrolled {
                    offthread::redrawn();
                }
            } else {
                self.mark();
            }
        }
        self.scrollable = Some(s);
    }
}
