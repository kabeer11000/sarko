//! What the render thread draws again by itself (render_gpu.rs): the shown page further
//! scrolled (src/offthread.rs) or with newer video frames (render/video.rs).

use super::{GpuRender, RenderTimes, Target};
use crate::offthread;
use crate::render_list;

/// The shown frame's page, as far as scrolling it alone goes.
pub(super) struct Scrollable {
    /// None: the engine moves this page (only its video frames are redrawn alone).
    pub(super) page: Option<offthread::Page>,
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
}

impl Scrollable {
    /// Device px to move the painted page by for `pending` CSS px more scroll: kept inside the
    /// painted band and the page's scroll range.
    pub(super) fn offset(&self, smooth: f64) -> i64 {
        let Some(p) = &self.page else { return 0 };
        let pending = smooth - p.acked;
        let room = self.band as i64 - self.rect.3 as i64 - self.shift;
        let (lo, hi) = (p.range.0.max(0.0), p.range.1.min(p.max));
        let css = pending.clamp((lo - p.scroll).min(0.0), (hi - p.scroll).max(0.0));
        (((p.scroll + css) * p.k).round() as i64 - (p.scroll * p.k).round() as i64).clamp(-self.shift, room.max(0))
    }

    pub(super) fn hint(&self) -> Option<offthread::Hint> {
        let page = self.page.as_ref()?;
        let (x, y, w, h) = (self.rect.0 as f32, self.rect.1 as f32, self.rect.2 as f32, self.rect.3 as f32);
        let dy = self.dy as f32;
        // A box may be fixed or scrolled: cover both places.
        let blockers = page.blockers.iter().map(|b| [b[0] + x, b[1] + y - dy.max(0.0), b[2] + x, b[3] + y - dy.min(0.0)]).collect();
        Some(offthread::Hint { rect: [x, y, x + w, y + h], blockers, blocking: page.blocking })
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
        self.scrollable.as_ref().is_some_and(|s| s.page.is_some()) && self.smooth != offthread::target()
    }

    /// Redraw the shown page without a new frame from the engine: further scrolled (the layers
    /// composite at another offset) or with a newer video frame. Present paces it.
    pub(crate) fn redraw(&mut self) {
        let Some(mut s) = self.scrollable.take() else { return };
        if s.page.is_some() {
            self.step();
        }
        let dy = s.offset(self.smooth);
        let scrolled = dy != s.dy;
        if scrolled || self.compose.stale() {
            self.unmark();
            if let Some(page) = self.fx.as_mut().and_then(|fx| self.compose.record(dy, fx, &mut self.guard, &self.device, &self.queue)) {
                s.dy = dy;
                self.held.moved();
                let view = page.create_view(&Default::default());
                let mut ops = vec![crate::render_guard::Op::Over(s.rect, &view)];
                ops.extend(s.fills.iter().map(|&(r, rgb)| crate::render_guard::Op::Fill(r, rgb, &view)));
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
