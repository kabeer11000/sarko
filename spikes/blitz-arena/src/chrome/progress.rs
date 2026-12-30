//! The load indicator, as Chromium's: it starts the moment a tab has a document request (address
//! bar, link, form, reload, back/forward alike), moves through real milestones (request sent,
//! response headers, document committed, subresources, `load` event), creeps a little between
//! them, never goes back, then fills and fades at the `load` event: what a page fetches after
//! it is its own business. While it runs the tab shows a spinner and the reload button is stop.
//! On the GPU both are painted over the built toolbar (`paint_loads`), which is not laid out
//! again for them. System heap, keyed by tab id.

use crate::api::LoadStage;
use super::{Browser, html};
use crate::loading;
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// The bar's row (CSS px: top, height): the toolbar's lower edge.
pub const LINE: (f32, f32) = (crate::engine::CHROME_H as f32 - 2.0, 2.0);
/// How long the full bar stays before it fades, and the fade.
const HOLD: Duration = Duration::from_millis(150);
const FADE: Duration = Duration::from_millis(250);
/// Nothing outstanding for this long without a `load` event: done anyway (no script realm).
const IDLE_DONE: Duration = Duration::from_millis(1500);

#[derive(Clone, Copy, Debug)]
pub enum Stage {
    Sent,
    Headers,
    /// Document parsed; the share of the subresources seen so far that arrived.
    Committed(f32),
}

/// The next bar value: at least the stage's milestone, creeping towards the next one.
fn advance(value: f32, stage: Stage) -> f32 {
    let (floor, cap) = match stage {
        Stage::Sent => (0.1, 0.3),
        Stage::Headers => (0.35, 0.55),
        Stage::Committed(done) => (0.6 + 0.3 * done.clamp(0.0, 1.0), 0.95),
    };
    let v = value.max(floor);
    v + (cap - v).max(0.0) * 0.03
}

#[derive(Clone, Copy)]
pub struct Bar {
    /// The document request this bar belongs to.
    req: u32,
    pub value: f32,
    /// The width drawn: follows `value` in steps small enough not to jump between milestones.
    pub shown: f32,
    /// Most subresources seen outstanding.
    total: usize,
    idle: Option<Instant>,
    done: Option<Instant>,
}

impl Bar {
    fn new(req: u32) -> Self {
        Bar { req, value: advance(0.0, Stage::Sent), shown: 0.02, total: 0, idle: None, done: None }
    }

    /// One repaint's step of the drawn width towards the real one.
    pub fn ease(&mut self) {
        self.shown += (self.value - self.shown) * 0.3;
    }

    /// 1 while loading and holding, then down to 0.
    pub fn opacity(&self) -> f32 {
        match self.done {
            Some(t) => 1.0 - (t.elapsed().saturating_sub(HOLD).as_secs_f32() / FADE.as_secs_f32()).min(1.0),
            None => 1.0,
        }
    }
}

impl Browser {
    /// The tab is loading a document (spinner, stop button).
    pub fn busy(&self, i: usize) -> bool {
        let Some(t) = self.app.tab_info(i) else { return false };
        t.req.is_some() || self.shell.loads.get(&t.id).is_some_and(|b| b.done.is_none())
    }

    /// Start, advance and retire the load bars. True when a bar appeared, ended or went: the
    /// creep alone does not repaint (chrome_tick's spinner timer shows it, 12-25 times a second
    /// instead of every loop turn).
    pub fn progress_tick(&mut self) -> bool {
        let mut changed = false;
        for i in 0..self.app.tab_count() {
            let Some(t) = self.app.tab_info(i) else { break };
            let (id, req) = (t.id, t.req);
            if let Some(req) = req {
                if self.shell.loads.get(&id).is_none_or(|b| b.req != req) {
                    self.shell.loads.insert(id, Bar::new(req));
                    changed = true;
                }
            }
            let Some(mut b) = self.shell.loads.get(&id).copied() else { continue };
            if b.done.is_some() {
                continue;
            }
            match self.app.load_stage(i) {
                LoadStage::Idle => {}
                LoadStage::Sent => b.value = advance(b.value, Stage::Sent),
                LoadStage::Headers => b.value = advance(b.value, Stage::Headers),
                LoadStage::Resources { left, load_fired } => {
                    b.total = b.total.max(left);
                    let done = if b.total == 0 { 0.0 } else { 1.0 - left as f32 / b.total as f32 };
                    b.value = advance(b.value, Stage::Committed(done));
                    b.idle = (left == 0).then(|| b.idle.unwrap_or_else(Instant::now));
                    if load_fired || b.idle.is_some_and(|s| s.elapsed() >= IDLE_DONE) {
                        self.finish_load(i);
                        changed = true;
                        continue;
                    }
                }
            }
            self.shell.loads.insert(id, b);
        }
        // Faded bars and those of closed tabs go.
        let before = self.shell.loads.len();
        let ids: HashSet<u64> = self.app.tab_infos().map(|t| t.id).collect();
        self.shell.loads.retain(|id, b| ids.contains(id) && b.opacity() > 0.0);
        changed |= before != self.shell.loads.len();
        if self.shell.loads.is_empty() {
            loading::forget_headed();
        }
        changed
    }

    /// The load line of the shown tab and the spinners of the loading ones, over the built bar.
    pub(super) fn paint_loads(&mut self) {
        let wc = self.app.w as f32;
        let line = self.app.tab_info(self.app.active).and_then(|t| self.shell.loads.get(&t.id)).map(|b| (b.shown, b.opacity()));
        let busy: Vec<(u32, u32)> = html::icons(self, wc).filter(|&(i, ..)| self.busy(i)).map(|(_, x, y)| (x as u32, y as u32)).collect();
        // A turn a second, from the clock: a late frame does not slow it down.
        let turn = (crate::jsdom::now_ms() / 1000.0).fract() * std::f64::consts::TAU;
        let rgb = |name: &str| u32::from_str_radix(&html::colour(&self.shell, name)[1..], 16).unwrap_or(0);
        let (accent, paper) = (rgb("accent"), rgb("bar"));
        let Some(r) = self.app.renderer.as_mut().filter(|r| r.draws_scenes()) else { return };
        if let Some((shown, opacity)) = line {
            let mix = |shift: u32| {
                let part = |c: u32| ((c >> shift) & 0xff) as f32;
                ((part(accent) * opacity + part(paper) * (1.0 - opacity)) as u32) << shift
            };
            r.fill((0, LINE.0 as u32, (wc * shown).round() as u32, LINE.1 as u32), mix(16) | mix(8) | mix(0));
        }
        for (x, y) in busy {
            let ink = vello::peniko::Color::from_rgb8((accent >> 16) as u8, (accent >> 8) as u8, accent as u8);
            let scene = crate::arena::outside(|| {
                use vello::kurbo::{Affine, Arc, Cap, Stroke};
                let mut scene = vello::Scene::new();
                let arc = Arc::new((x as f64 + 8.0, y as f64 + 8.0), (6.0, 6.0), turn, 4.2, 0.0);
                scene.stroke(&Stroke::new(2.0).with_caps(Cap::Round), Affine::IDENTITY, ink, None, &arc);
                scene
            });
            r.paint_scene(&scene, (x, y, 16, 16));
            crate::arena::outside(|| drop(scene));
        }
    }

    /// The load ended (load event, or stopped): the bar fills and fades.
    pub fn finish_load(&mut self, i: usize) {
        let Some(id) = self.app.tab_info(i).map(|t| t.id) else { return };
        if let Some(b) = self.shell.loads.get_mut(&id) {
            b.value = 1.0;
            b.shown = 1.0;
            b.done.get_or_insert_with(Instant::now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_goes_back_and_stays_below_full() {
        let mut v = 0.0;
        for stage in [Stage::Sent, Stage::Headers, Stage::Committed(0.9), Stage::Committed(0.1), Stage::Committed(1.0)] {
            for _ in 0..200 {
                let next = advance(v, stage);
                assert!(next >= v && next < 1.0, "{stage:?}: {v} -> {next}");
                v = next;
            }
        }
    }
}
