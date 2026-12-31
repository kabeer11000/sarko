//! A load that takes over 30 s says in the log what it is still waiting for (the load bar stays
//! until the `load` event). Navigations that follow each other within `QUIET` count as one
//! load, so a page that keeps navigating is reported too. URLs go without query, fragment and
//! credentials.

use crate::engine::App;
use std::time::{Duration, Instant};

const SLOW: Duration = Duration::from_secs(30);
const QUIET: Duration = Duration::from_secs(2);
/// Requests named per report.
const NAMED: usize = 8;

/// The load of a tab that is not over yet (`Load::unfinished`).
pub struct Unfinished {
    since: Instant,
    navigations: u32,
    done: Option<Instant>,
    reported: bool,
}

/// A navigation starts.
pub fn navigated(u: &mut Option<Unfinished>) {
    if u.as_ref().and_then(|u| u.done).is_some_and(|d| d.elapsed() >= QUIET) {
        *u = None;
    }
    let u = u.get_or_insert_with(|| Unfinished { since: Instant::now(), navigations: 0, done: None, reported: false });
    u.navigations += 1;
    u.done = None;
}

fn safe(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(u) if matches!(u.scheme(), "http" | "https") => format!("{}{:.80}", u.origin().ascii_serialization(), u.path()),
        Ok(u) => format!("{}:", u.scheme()),
        Err(_) => "(unparsed url)".into(),
    }
}

impl App {
    /// Called from `pump_network`: log the load of tab `i` once it has taken too long.
    pub(crate) fn watch_load(&mut self, i: usize) {
        let t = &mut self.tabs[i];
        // (without page scripts no `load` event is promised: no request left is the end)
        let done = t.doc_req.is_none() && (t.root().is_none_or(|r| r.js.load_fired()) || !self.js_enabled && t.pending == 0);
        let Some(u) = t.load.unfinished.as_mut() else { return };
        if done {
            u.done.get_or_insert_with(Instant::now);
            return;
        }
        if u.reported || u.since.elapsed() < SLOW {
            return;
        }
        u.reported = true;
        for line in self.load_report(i) {
            log::warn!(target: "load", "{line}");
        }
    }

    /// What the load of tab `i` waits for, one line each.
    pub fn load_report(&self, i: usize) -> Vec<String> {
        let t = &self.tabs[i];
        let (secs, navigations) = t.load.unfinished.as_ref().map_or((0, 0), |u| (u.since.elapsed().as_secs(), u.navigations));
        let mut head = format!("still loading after {secs} s, {navigations} navigation(s), tab {}", t.id);
        let mut waits = Vec::new();
        if t.doc_req.is_some() {
            waits.push(format!("document {}", safe(t.url())));
        }
        let now = crate::jsdom::now_ms();
        let age = |t0: f64| ((now - t0) / 1000.0).max(0.0) as u64;
        waits.extend(self.handlers.values().filter(|w| w.tab == t.id).map(|w| format!("{} {} ({} s)", w.initiator, safe(&w.url), age(w.t0))));
        if let Some(r) = t.root() {
            for &(_, k, t0) in self.script_reqs.values().filter(|s| s.0 == t.id) {
                let url = r.js.scripts.get(k).and_then(|s| s.url.as_deref()).unwrap_or("");
                waits.push(format!("script {} ({} s)", safe(url), age(t0)));
            }
            let (next, order, fetches, imports) = r.js.progress();
            head += &format!(
                ": scripts run {next}/{order}, style sheets {}, images {}, frames {}; not holding load: {fetches} fetch/XHR, {imports} import()",
                r.doc.sarko_live_pending_sheets().count(),
                r.doc.sarko_images_loading(),
                crate::frames::loading(r as *const _ as *mut _),
            );
        }
        let more = waits.len().saturating_sub(NAMED);
        waits.truncate(NAMED);
        let mut out = vec![head];
        out.extend(waits.into_iter().map(|w| format!("still waiting: {w}")));
        if more > 0 {
            out.push(format!("still waiting: {more} more"));
        }
        out
    }
}
