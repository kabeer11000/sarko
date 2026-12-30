//! Back/forward cache through hibernation (HTML "bfcache"; tasks/reload-cache.md).
//!
//! When a navigation commits a new document, the old one is "unloaded" (`unloading`, HTML
//! "unload a document"): if it may be kept (no network or script work in flight, no unload
//! listener, no open BroadcastChannel, no opener relation, not a reload/replace of its own
//! entry) it gets `pagehide` with persisted = true and is frozen; otherwise `pagehide` and
//! `unload`. A kept document stays on screen as the previous page until the new one paints
//! (loading.rs); then (`release`, `tick`: the frame after, so the new page's first paint
//! does not wait for the disk) its arena is hibernated to a snapshot and unmapped. Back or
//! forward to its history entry (`restore`) revives it in a few ms instead of loading:
//! `resume`, then `pageshow` with persisted = true. The page's own state (scroll, form
//! input, JS heap, timers) is exactly as it was left.
//!
//! Hibernation invariants: everything here lives outside arenas (thread-local lists on the
//! main thread, built under `arena::outside`); a kept page's arena is only snapshotted at a
//! quiescent point (frozen, no handlers pending). Eviction: at most `MAX_ENTRIES` pages and
//! `MAX_BYTES` of snapshots per process, none older than `MAX_AGE`; a tab's entries go with
//! the tab and with the history entries a new navigation prunes.

use crate::arena::{self, Arena, Hibernated};
use crate::engine::{App, Root, State};
use std::cell::RefCell;
use std::time::{Duration, Instant};

const MAX_ENTRIES: usize = 6;
const MAX_BYTES: usize = 512 << 20;
const MAX_AGE: Duration = Duration::from_secs(600);

/// A kept page: tab, history index, URL.
struct Key {
    tab: u64,
    hist: usize,
    url: String,
}

struct Entry {
    key: Key,
    h: Hibernated,
    /// The snapshot when it came from `set_file_source` (no path: revive from this handle).
    file: Option<std::fs::File>,
    bytes: usize,
    at: Instant,
}

#[derive(Default)]
struct Cache {
    /// Unloaded, kept documents still mapped as a tab's previous page, by arena slot.
    candidates: Vec<(usize, Key)>,
    /// Released by their tab, hibernated at the next `tick`.
    pending: Vec<(Key, Arena)>,
    entries: Vec<Entry>,
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::new(Cache::default());
}

fn with<R>(f: impl FnOnce(&mut Cache) -> R) -> R {
    arena::outside(|| CACHE.with(|c| f(&mut c.borrow_mut())))
}

/// Why tab `i`'s live document may not enter the bfcache (None: it may).
fn blocker(app: &App, i: usize, root: *mut Root, a: &Arena) -> Option<&'static str> {
    let tab = &app.tabs[i];
    let r = unsafe { &*root };
    if tab.pending > 0 || crate::engine::QUEUE.lock().unwrap().iter().any(|p| p.tab == tab.id) || r.js.busy() || crate::frames::busy(r) {
        return Some("network or scripts in flight");
    }
    if !r.doc.url().scheme().starts_with("http") && r.doc.url().scheme() != "file" {
        return Some("not a web page");
    }
    let Some(s) = crate::forms::peek(root) else { return Some("no history state") };
    if s.cur == tab.hist {
        return Some("its history entry gets the new document (reload or replace)");
    }
    if s.opener {
        return Some("opener relation");
    }
    if r.js.has_ctx() {
        let bits = a.enter(|| crate::js::call(r.js.ctx as *mut crate::js::Context, "__sarko_lifecycle", 0.0, Some("bfcheck"))) as u32;
        if bits & 1 != 0 {
            return Some("unload listener");
        }
        if bits & 2 != 0 {
            return Some("open BroadcastChannel");
        }
    }
    None
}

fn lifecycle(a: &Arena, r: *mut Root, types: &[&str]) {
    let js = unsafe { &(*r).js };
    if js.has_ctx() {
        for t in types {
            a.enter(|| crate::js::call(js.ctx as *mut crate::js::Context, "__sarko_lifecycle", 0.0, Some(t)));
        }
    }
}

/// Freeze a kept page like hibernation does (jsdom, iframes, web stream).
fn freeze(a: &Arena, p: *mut Root) {
    a.enter(|| crate::jsdom::on_freeze(p));
    a.enter(|| crate::frames::on_freeze(p));
    a.enter(|| crate::web::on_freeze(p));
}

/// Tab `i`'s live document is being replaced by a new one (`document_arrived`, before the
/// tab's handlers are dropped). Fires its unload events and remembers whether it is kept.
/// `kept`: its arena becomes the previous page (painted until the new one paints).
pub fn unloading(app: &mut App, i: usize, kept: bool) {
    let (Some(a), Some(r)) = (app.tabs[i].arena(), app.tabs[i].root()) else { return };
    let p = r as *mut Root;
    // Its slot cannot hold an older kept page any more (that one was dropped elsewhere).
    let slot = a.slot();
    with(|c| c.candidates.retain(|(s, _)| *s != slot));
    let why = if kept { blocker(app, i, p, a) } else { Some("previous page not shown") };
    log(&app.tabs[i], why.unwrap_or("kept"));
    if why.is_some() {
        lifecycle(a, p, &["pagehide", "unload"]);
        if r.js.has_ctx() {
            a.enter(|| crate::js::finish_scripts(r.js.ctx as *mut crate::js::Context));
        }
        return;
    }
    lifecycle(a, p, &["pagehide-persisted"]);
    freeze(a, p);
    let hist = crate::forms::peek(p).map_or(0, |s| s.cur);
    let url = crate::engine::outside_copy(r.doc.url().as_str());
    let tab = app.tabs[i].id;
    with(|c| c.candidates.push((slot, Key { tab, hist, url })));
}

fn log(tab: &crate::engine::Tab, what: &str) {
    if std::env::var_os("SARKO_LOG_BFCACHE").is_some() {
        log::info!(target: "hibernate", "tab {} {}: {what}", tab.id, tab.url());
    }
}

/// The tab no longer shows its previous page: keep it if it was kept at unload, else drop it.
pub fn release(prev: Arena) {
    let slot = prev.slot();
    let key = with(|c| c.candidates.iter().position(|(s, _)| *s == slot).map(|k| c.candidates.swap_remove(k).1));
    match key {
        Some(key) => with(|c| c.pending.push((key, prev))),
        None => drop(prev),
    }
}

type FileSource = Box<dyn Fn() -> Option<std::fs::File> + Send + Sync>;
static FILES: std::sync::OnceLock<FileSource> = std::sync::OnceLock::new();

/// A sandboxed content process cannot create files: kept pages go into files its broker
/// creates (`ipc::op::SNAP_FILE`, already deleted, so nothing is left behind).
pub fn set_file_source(f: FileSource) {
    let _ = FILES.set(f);
}

/// Once per frame (start of pump_network): hibernate released pages, apply the budget.
pub fn tick(app: &mut App) {
    let pending = with(|c| std::mem::take(&mut c.pending));
    for (key, a) in pending {
        crate::engine::save_counters(&a);
        let bytes = a.used();
        let res = match FILES.get() {
            Some(src) => match arena::outside(src) {
                Some(f) => f.try_clone().and_then(|keep| a.hibernate_to(f, false).map(|h| (h, Some(keep)))),
                None => {
                    arena::outside(|| drop(a));
                    Err(std::io::Error::other("no snapshot file from the broker"))
                }
            },
            None => {
                let path = app.snap_path(a.slot());
                a.hibernate(&path).map(|h| (h, None))
            }
        };
        match res {
            Ok((h, file)) => with(|c| c.entries.push(Entry { key, h, file, bytes, at: Instant::now() })),
            Err(e) => log::warn!(target: "hibernate", "hibernate failed: {e}"),
        }
    }
    evict(app, |c| {
        let (n, bytes) = (c.entries.len(), c.entries.iter().map(|e| e.bytes).sum::<usize>());
        let oldest = c.entries.iter().enumerate().min_by_key(|(_, e)| e.at).map(|(k, _)| k);
        if n > MAX_ENTRIES || bytes > MAX_BYTES { oldest } else { c.entries.iter().position(|e| e.at.elapsed() > MAX_AGE) }
    });
}

/// Remove (and delete the snapshot of) the entries `pick` names, one at a time.
fn evict(app: &App, mut pick: impl FnMut(&Cache) -> Option<usize>) {
    while let Some(e) = with(|c| pick(c).map(|k| c.entries.remove(k))) {
        let path = app.snap_path(e.h.slot());
        arena::outside(|| drop(e));
        let _ = std::fs::remove_file(path);
    }
}

/// Give up the oldest kept page to free its arena slot; false when none is hibernated.
pub fn drop_oldest(app: &App) -> bool {
    let n = with(|c| c.entries.len());
    evict(app, |c| c.entries.iter().enumerate().min_by_key(|(_, e)| e.at).map(|(k, _)| k).filter(|_| c.entries.len() == n));
    with(|c| c.entries.len()) < n
}

/// A new entry is pushed after history index `hist` of tab `tab`: later entries are gone.
pub fn prune(app: &App, tab: u64, hist: usize) {
    evict(app, |c| c.entries.iter().position(|e| e.key.tab == tab && e.key.hist > hist));
}

/// Tab closed: drop its pages.
pub fn forget_tab(app: &App, tab: u64) {
    with(|c| c.candidates.retain(|(_, k)| k.tab != tab));
    let pending: Vec<(Key, Arena)> = with(|c| {
        let (mine, rest) = std::mem::take(&mut c.pending).into_iter().partition(|(k, _)| k.tab == tab);
        c.pending = rest;
        mine
    });
    arena::outside(|| drop(pending));
    evict(app, |c| c.entries.iter().position(|e| e.key.tab == tab));
}

/// Back/forward in tab `i` to its current history entry (`url`): revive the page kept for
/// it, if any. The document shown now is unloaded first (and kept itself when it may be).
pub fn restore(app: &mut App, i: usize, url: &str) -> bool {
    tick(app); // a page released this frame is hibernated now, so it can be found
    let (tab, hist) = (app.tabs[i].id, app.tabs[i].hist);
    let Some(e) = with(|c| c.entries.iter().position(|e| e.key.tab == tab && e.key.hist == hist && e.key.url == url).map(|k| c.entries.remove(k))) else { return false };
    if let Some(req) = app.tabs[i].doc_req.take() {
        app.doc_reqs.remove(&req);
    }
    app.tabs[i].load.abandon();
    // The document shown now: kept (hibernated at once) or unloaded and dropped. Its
    // requests in flight make it ineligible, so dropping the handlers after is safe.
    if matches!(app.tabs[i].state, State::Live(_)) {
        unloading(app, i, true);
        app.forget_handlers(tab);
        if let State::Live(a) = std::mem::replace(&mut app.tabs[i].state, State::Blank) {
            release(a);
            tick(app);
        }
    }
    let path = app.snap_path(e.h.slot());
    let woken = match e.file {
        Some(f) => {
            let t0 = Instant::now();
            e.h.revive_file(f).map_err(|e| e.to_string()).and_then(|a| app.adopt(i, a, t0))
        }
        None => {
            app.tabs[i].state = State::Asleep(e.h);
            app.wake(i)
        }
    };
    match woken {
        Ok(ms) => {
            let _ = std::fs::remove_file(path);
            let (Some(a), Some(r)) = (app.tabs[i].arena(), app.tabs[i].root()) else { return true };
            let p = r as *mut Root;
            let len = app.tabs[i].history.len();
            if let Some(s) = crate::forms::peek(p) {
                s.cur = hist;
                s.len = len;
            }
            // An embedder's page channel follows the document on screen (no-op otherwise).
            a.enter(|| crate::embed::hooks::document_created(tab, p));
            lifecycle(a, p, &["pageshow-persisted"]);
            app.tabs[i].note = format!("restored from the back/forward cache in {ms:.2} ms");
            log(&app.tabs[i], &app.tabs[i].note.clone());
            app.refresh_title(i);
            true
        }
        Err(err) => {
            log::warn!(target: "hibernate", "revive failed: {err}");
            let _ = std::fs::remove_file(path);
            app.tabs[i].state = State::Blank;
            false
        }
    }
}
