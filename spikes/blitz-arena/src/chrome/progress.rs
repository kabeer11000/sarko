//! The load indicator, as Chromium's: it starts the moment a tab has a document request (address
//! bar, link, form, reload, back/forward alike), moves through real milestones (request sent,
//! response headers, document committed, subresources, `load` event), creeps a little between
//! them, never goes back, then fills and fades. While it runs the tab shows a spinner and the
//! reload button is stop. System heap, keyed by tab id.

use crate::engine::App;
use std::collections::HashSet;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long the full bar stays before it fades, and the fade.
const HOLD: Duration = Duration::from_millis(150);
const FADE: Duration = Duration::from_millis(250);
/// Nothing outstanding for this long without a `load` event: done anyway (no script realm).
const IDLE_DONE: Duration = Duration::from_millis(1500);

/// Document requests whose response headers arrived (fetch threads; forms/nav.rs).
static HEADED: Mutex<Option<HashSet<u32>>> = Mutex::new(None);

/// Request `req`'s response headers are in (called on a fetch thread).
pub fn headers_arrived(req: u32) {
    HEADED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default().insert(req);
}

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

impl App {
    /// Document request `req` of tab `i` was sent: the bar starts now (engine `load_mode`), even
    /// if the answer comes before the next tick.
    pub fn start_load(&mut self, i: usize, req: u32) {
        self.shell.loads.insert(self.tabs[i].id, Bar::new(req));
    }

    /// The tab is loading a document (spinner, stop button).
    pub fn busy(&self, i: usize) -> bool {
        let t = &self.tabs[i];
        t.doc_req.is_some() || self.shell.loads.get(&t.id).is_some_and(|b| b.done.is_none())
    }

    /// Start, advance and retire the load bars. True when a bar appeared, ended or went: the
    /// creep alone does not repaint (chrome_tick's spinner timer shows it, 12-25 times a second
    /// instead of every loop turn).
    pub fn progress_tick(&mut self) -> bool {
        let mut changed = false;
        for i in 0..self.tabs.len() {
            let t = &self.tabs[i];
            let id = t.id;
            if let Some(req) = t.doc_req {
                if self.shell.loads.get(&id).is_none_or(|b| b.req != req) {
                    self.shell.loads.insert(id, Bar::new(req));
                    changed = true;
                }
            }
            let Some(mut b) = self.shell.loads.get(&id).copied() else { continue };
            if b.done.is_some() {
                continue;
            }
            let t = &self.tabs[i];
            if t.doc_req.is_some() {
                let headed = HEADED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|h| h.contains(&b.req));
                b.value = advance(b.value, if headed { Stage::Headers } else { Stage::Sent });
            } else {
                let left = t.pending + self.script_reqs.values().filter(|s| s.0 == id).count();
                b.total = b.total.max(left);
                let done = if b.total == 0 { 0.0 } else { 1.0 - left as f32 / b.total as f32 };
                b.value = advance(b.value, Stage::Committed(done));
                b.idle = (left == 0).then(|| b.idle.unwrap_or_else(Instant::now));
                let loaded = t.root().is_some_and(|r| r.js.load_fired());
                if left == 0 && (loaded || b.idle.is_some_and(|s| s.elapsed() >= IDLE_DONE)) {
                    self.finish_load(i);
                    changed = true;
                    continue;
                }
            }
            self.shell.loads.insert(id, b);
        }
        // Faded bars and those of closed tabs go.
        let before = self.shell.loads.len();
        let ids: HashSet<u64> = self.tabs.iter().map(|t| t.id).collect();
        self.shell.loads.retain(|id, b| ids.contains(id) && b.opacity() > 0.0);
        changed |= before != self.shell.loads.len();
        if self.shell.loads.is_empty() {
            *HEADED.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        changed
    }

    /// The load ended (load event, or stopped): the bar fills and fades.
    pub fn finish_load(&mut self, i: usize) {
        if let Some(b) = self.shell.loads.get_mut(&self.tabs[i].id) {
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
