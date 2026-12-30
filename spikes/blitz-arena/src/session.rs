//! Session save and restore (split from engine.rs). Every tab is hibernated on exit and
//! session.txt lists, per tab, its snapshot slot and stamp, history position and history:
//!
//!     active\t<index>
//!     <slot>:<stamp hex> | -\t<hist>\t<url>\u{1f}<url>...[\t<page state JSON>]
//!
//! The page state (webstd/pagestate.js: scroll, edited form fields, sessionStorage) is
//! captured whenever a tab sleeps. A tab that cannot be revived (a sarko update, an updated
//! system DLL, a damaged file) reloads from its URL and gets it back once loaded.
//!
//! Snapshots are keyed by slot, and slots are reused: after a crash, session.txt is the one of
//! the last clean exit while slot-N.snap may since hold another tab (the owner saw one tab's
//! page inside another). So every hibernation writes a fresh random stamp into the arena
//! header (user word SNAP_STAMP) and the session records it; restore revives a snapshot only
//! if its stamp matches, else the tab loads from its URL. session.txt is written after the
//! snapshots, to a temp file that is flushed and renamed, and restore deletes snapshot files
//! no restored tab uses.

use crate::arena::{self, Arena, Hibernated};
use crate::engine::{App, State, Tab};
use std::time::{Duration, Instant};

/// Arena header user word holding the snapshot stamp (registry: src/arena.rs Header).
pub const SNAP_STAMP: usize = 6;

/// Give the arena a fresh stamp before it is hibernated: the next snapshot is told apart from
/// every earlier one, of this tab or any other.
pub(crate) fn stamp(a: &Arena) {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    *arena::user_word(a.slot(), SNAP_STAMP) = (h.finish() | 1) as usize; // never 0 (= no stamp)
}

/// Write `text` to `path` so that a crash leaves either the old or the new file.
pub(crate) fn write_atomic(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)
}

/// The capture handed over by webstd/pagestate.js (op 1230), copied out of the arena.
static CAPTURED: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Ops 1230..=1239 (session): 1230 capture(json).
pub fn native(op: i32, a: &[crate::js::Arg]) -> crate::js::Ret {
    match op {
        1230 => {
            let s = a.first().map_or("", |v| v.str());
            let copy = arena::outside(|| (!s.is_empty()).then(|| s.to_string()));
            *CAPTURED.lock().unwrap_or_else(|e| e.into_inner()) = copy;
            crate::js::Ret::Undef
        }
        _ => crate::js::Ret::Throw(format!("unknown session op {op}")),
    }
}

/// The page state the last freeze captured (jsdom::on_freeze), if any.
pub(crate) fn take_captured() -> Option<String> {
    CAPTURED.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// Apply tab `t`'s kept page state once its document has loaded from its URL.
pub(crate) fn apply_restore(t: &mut Tab) {
    if t.load.restore.is_none() || !t.root().is_some_and(|r| r.js.loaded()) {
        return;
    }
    let state = t.load.restore.take().unwrap_or_default();
    let (Some(a), Some(r)) = (t.arena(), t.root()) else { return };
    let p = r as *mut crate::engine::Root;
    // A page without scripts has no context yet; the restore needs one.
    a.enter(|| crate::js::call(crate::jsdom::ensure_ctx(p), "__sarko_apply_page_state", 0.0, Some(&state)));
}

/// Parse a session entry's snapshot field: Some((slot, stamp)) for "<slot>:<hex>".
fn parse_snap(field: &str) -> Option<(usize, usize)> {
    let (slot, stamp) = field.split_once(':')?;
    Some((slot.parse().ok()?, usize::from_str_radix(stamp, 16).ok().filter(|&s| s != 0)?))
}

impl App {
    pub fn save_session(&mut self) {
        self.exiting = true;
        if let Some(r) = self.remote.as_mut() {
            r.save_session(); // hibernates every content process, writes session-proc.txt
        }
        crate::web::flush_profile(); // web stream: storage and cookies to disk
        // DevTools tabs end with their server (devtools::is_ui_url): not part of the session.
        while let Some(i) = self.tabs.iter().position(|t| self.tabs.len() > 1 && crate::devtools::is_ui_url(t.url())) {
            self.close_tab(i);
        }
        // Exit fires pagehide/visibilitychange, where pages send beacons and keepalive fetches
        // (Reddit's /svc/shreddit/events): a tab with requests in flight cannot hibernate, so
        // let them settle for a bounded time before saving it as a bare URL instead.
        // ponytail: 2 s for all tabs together; a page that keeps requesting still reloads.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let mut waiting = None;
            for i in 0..self.tabs.len() {
                if matches!(self.tabs[i].state, State::Live(_)) {
                    if let Err(e) = self.sleep(i) {
                        waiting = Some((i, e));
                    }
                }
            }
            let Some((i, e)) = waiting else { break };
            if Instant::now() >= deadline {
                log::warn!(target: "session", "tab {i} saved as its URL: {e}");
                break;
            }
            self.pump_network();
            self.tick_js();
            std::thread::sleep(Duration::from_millis(5));
        }
        crate::web::flush_profile(); // what pagehide handlers stored
        let out = self.session_text(true);
        if let Err(e) = write_atomic(&self.dir.join("session.txt"), &out) {
            log::error!(target: "session", "cannot write session.txt: {e}");
        }
    }

    /// session.txt for the tabs as they are; `wait`: wait for snapshots still being written
    /// (exit) instead of listing those tabs by URL (checkpoints).
    fn session_text(&self, wait: bool) -> String {
        let mut out = format!("active\t{}\n", self.active);
        for t in &self.tabs {
            // A checkpoint keeps the tab's place, not its session token.
            if crate::devtools::is_ui_url(t.url()) {
                out += "-\t0\tabout:blank\n";
                continue;
            }
            let stamp = match &t.state {
                State::Asleep(h) if wait => h.user_word(SNAP_STAMP).ok().map(|s| (h.slot(), s)),
                State::Asleep(h) => h.user_word_now(SNAP_STAMP).map(|s| (h.slot(), s)),
                _ => None,
            };
            let snap = match &t.state {
                State::Remote(r) => format!("@{}.{}", r.id, r.base),
                _ => stamp.map_or("-".into(), |(slot, s)| format!("{slot}:{s:x}")),
            };
            let page = t.load.restore.as_deref().map_or(String::new(), |s| format!("\t{s}"));
            out += &format!("{snap}\t{}\t{}{page}\n", t.hist, t.history.join("\u{1f}"));
        }
        out += &crate::popups::session_lines(&self.tabs.iter().map(|t| t.id).collect::<Vec<_>>());
        // The host's lines (the browser's `pinned\tN`). Builds that do not know one skip it (it
        // has no third field).
        for line in &self.host_lines {
            out += line;
            out.push('\n');
        }
        out
    }

    /// Crash safety: rewrite session.txt (atomically) when it changed, at most every
    /// CHECKPOINT, without hibernating anything: hibernated tabs by snapshot, the rest by URL
    /// (they reload after a crash). Called from the browser loop; the exit still saves every
    /// tab with `save_session`.
    pub fn checkpoint_session(&mut self) {
        const CHECKPOINT: Duration = Duration::from_secs(30);
        static LAST: std::sync::Mutex<(Option<Instant>, String)> = std::sync::Mutex::new((None, String::new()));
        let Ok(mut last) = LAST.lock() else { return };
        if last.0.is_some_and(|t| t.elapsed() < CHECKPOINT) || self.tabs.is_empty() {
            return;
        }
        if let Some(r) = self.remote.as_mut() {
            r.write_session();
        }
        let text = self.session_text(false);
        if text != last.1 && write_atomic(&self.dir.join("session.txt"), &text).is_err() {
            return;
        }
        *last = (Some(Instant::now()), text);
    }

    pub fn restore_session(&mut self) -> bool {
        Self::restore_session_into(self, 0, |_| {})
    }

    /// `restore_session` for whatever holds the `App` (the browser), after `strikes` starts in a row that died early (crash_loop.rs): the
    /// tab that was active is kept but not opened, and later no snapshot is opened at all.
    pub fn restore_session_into<H: std::borrow::BorrowMut<App>>(host: &mut H, strikes: u32, listed: impl FnOnce(&mut H)) -> bool {
        let app: &mut App = host.borrow_mut();
        use crate::crash_loop::{FLIP_AT, HOLD_ACTIVE_AT};
        let mut t0 = Instant::now();
        let Ok(text) = std::fs::read_to_string(app.dir.join("session.txt")) else { return false };
        if let Some(r) = app.remote.as_mut() {
            r.restore_session(); // the "@id.base" entries below
        }
        app.host_lines.clear();
        let mut lines = text.lines();
        let active: usize = lines.next().and_then(|l| l.strip_prefix("active\t")).and_then(|v| v.parse().ok()).unwrap_or(0);
        let mut snaps = Vec::new(); // (tab, slot, stamp), opened once the window has the tabs
        for line in lines {
            if line.starts_with("window ") {
                // Written after the tabs.
                crate::popups::restore_line(line, &app.tabs.iter().map(|t| t.id).collect::<Vec<_>>());
                continue;
            }
            let mut p = line.splitn(4, '\t');
            let (Some(snap), Some(hist), Some(urls)) = (p.next(), p.next(), p.next()) else {
                app.host_lines.push(line.to_string()); // not a tab's: the host's
                continue;
            };
            let page = p.next().filter(|s| !s.is_empty()).map(String::from);
            let history: Vec<String> = urls.split('\u{1f}').map(String::from).collect();
            let hist = hist.parse::<usize>().unwrap_or(0).min(history.len().saturating_sub(1));
            let held = strikes >= FLIP_AT || (strikes >= HOLD_ACTIVE_AT && app.tabs.len() == active);
            if let Some((slot, stamp)) = parse_snap(snap).filter(|_| !held) {
                snaps.push((app.tabs.len(), slot, stamp));
            }
            let remote = snap.strip_prefix('@').filter(|_| !held).and_then(|s| {
                let (id, base) = s.split_once('.')?;
                let (id, base) = (id.parse().ok()?, base.parse().ok()?);
                let known = app.remote.as_ref().is_some_and(|r| r.tabs.iter().any(|t| t.id == id));
                (known && base <= hist).then_some(State::Remote(crate::remote::Remote { id, base }))
            });
            if let (Some(State::Remote(r)), Some(tabs)) = (&remote, app.remote.as_mut()) {
                if let Some(t) = tabs.tabs.iter_mut().find(|t| t.id == r.id) {
                    t.win = app.next_tab; // the id popups know it by
                }
            }
            let state = remote.unwrap_or(State::Blank);
            app.tabs.push(Tab {
                id: app.next_tab,
                state,
                title: history[hist].clone(),
                history,
                hist,
                doc_req: None,
                pending: 0,
                note: String::new(),
                last_active: Instant::now(),
                load: {
                    let mut l = crate::loading::Load::default();
                    l.restore = page;
                    l
                },
            });
            app.next_tab += 1;
        }
        if let Some(r) = app.remote.as_mut() {
            // Content tabs no entry took (closed, or held after a crash).
            let used: Vec<u64> = app.tabs.iter().filter_map(|t| if let State::Remote(r) = t.state { Some(r.id) } else { None }).collect();
            for k in (0..r.tabs.len()).rev().filter(|&k| !used.contains(&r.tabs[k].id)).collect::<Vec<_>>() {
                r.close(k);
            }
        }
        if app.tabs.is_empty() {
            return false;
        }
        app.active = active.min(app.tabs.len() - 1);
        // The tabs are known: the window shows them now, before any snapshot file is opened
        // (~40 ms each on a cold hard disk). Not counted in the restore time. `listed` must not
        // create an arena: the snapshots' slots are not claimed yet.
        // "restore open" split: on one laptop it took 8 s and nothing said where.
        crate::telemetry::stage("restore list", t0.elapsed());
        let shown = Instant::now();
        listed(host);
        let app: &mut App = host.borrow_mut();
        t0 += shown.elapsed();
        let opening = Instant::now();
        for (i, slot, want) in snaps {
            let Ok(h) = Hibernated::open(&app.snap_path(slot)) else { continue };
            let got = h.user_word(SNAP_STAMP).ok();
            if got != Some(want) {
                log::info!(target: "session", "slot-{slot}.snap is not this tab's snapshot (stamp {got:x?}, want {want:x}); loading {}", app.tabs[i].url());
                continue;
            }
            app.tabs[i].state = State::Asleep(h);
        }
        crate::telemetry::stage("restore snapshots", opening.elapsed());
        let opening = Instant::now();
        app.remove_orphan_snapshots();
        crate::telemetry::stage("restore orphans", opening.elapsed());
        let was_asleep = matches!(app.tabs[app.active].state, State::Asleep(_));
        crate::telemetry::stage("restore open", t0.elapsed());
        // Held: the caller opens a new tab instead.
        if strikes < HOLD_ACTIVE_AT {
            let t = Instant::now();
            app.ensure_live();
            crate::telemetry::stage("wake tab", t.elapsed());
        }
        // After a reboot the exe and DLLs sit elsewhere: rebase the other tabs' files now, on
        // helper threads, so waking them later costs a normal revive (arena_rebase.rs). Only
        // after the active tab is up: on a hard disk their reads would hold up its own.
        for (i, t) in app.tabs.iter().enumerate() {
            if let (true, true, State::Asleep(h)) = (strikes == 0, i != app.active, &t.state) {
                h.rebase_later();
            }
        }
        if was_asleep {
            let n = &mut app.tabs[app.active].note;
            *n = format!("restored from disk: {n}");
        }
        let asleep = app.tabs.iter().filter(|t| matches!(t.state, State::Asleep(_))).count();
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        log::info!(target: "session", "restored {} tabs ({asleep} hibernated) in {ms:.1} ms", app.tabs.len());
        crate::telemetry::event("restore", Some(ms), Some(app.tabs.len() as u64), None);
        true
    }

    /// Delete slot-N.snap (and leftover .tmp) files no tab holds: snapshots of closed tabs,
    /// of entries whose stamp did not match, and of crashed sessions. Only at restore, when
    /// this process (profile lock) has not hibernated anything yet.
    fn remove_orphan_snapshots(&self) {
        let used: Vec<usize> = self.tabs.iter().filter_map(|t| if let State::Asleep(h) = &t.state { Some(h.slot()) } else { None }).collect();
        let Ok(dir) = std::fs::read_dir(&self.dir) else { return };
        for e in dir.flatten() {
            let name = e.file_name();
            let Some(slot) = name.to_str().and_then(|n| n.strip_prefix("slot-")).and_then(|n| n.strip_suffix(".snap").or_else(|| n.strip_suffix(".tmp"))) else { continue };
            if slot.parse::<usize>().is_ok_and(|s| !used.contains(&s) || name.to_str().is_some_and(|n| n.ends_with(".tmp"))) {
                if let Err(err) = std::fs::remove_file(e.path()) {
                    log::warn!(target: "session", "could not delete stale {name:?}: {err}");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn parse_snap_field() {
        assert_eq!(super::parse_snap("3:1f"), Some((3, 0x1f)));
        assert_eq!(super::parse_snap("3"), None); // sessions of older builds: reload
        assert_eq!(super::parse_snap("3:0"), None);
        assert_eq!(super::parse_snap("-"), None);
    }
}
