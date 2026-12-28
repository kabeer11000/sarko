//! window.open and window.opener across tabs. Each tab is its own arena that may be asleep, so a
//! page never holds anything of another tab: it holds a window id (a u32), and everything else is
//! here, outside every arena. JS side: popups.js; native ops: the forms table (forms/mod.rs).
//!
//! - The table maps an id to (tab, frame), the URL and origin shown, the opener's id and name.
//!   It is written to session.txt, so the ids pages keep still work after a restart.
//! - postMessage, location, close and focus on a handle are queued and applied by `tick`. A
//!   message wakes a hibernated receiver and then goes through its realm's ordinary mail
//!   (web/messaging.rs).
//!
//! What cannot work: anything that needs the other page's objects (its document, functions,
//! `opener.callback()`), and transferring ports. Process mode (SARKO_PROCESS=1) has one table
//! per content process, so tabs there do not reach each other yet.

pub mod selftest;

use crate::arena;
use crate::engine::{App, Root, State};
use crate::js::Arg;
use std::collections::BTreeMap;
use std::sync::Mutex;

#[derive(Default)]
struct Win {
    /// 0 until the tab is made.
    tab: u64,
    /// The frame of that tab (0: the top document).
    frame: u32,
    url: String,
    origin: String,
    name: String,
    /// The window that opened this one (0: none, or the user's own).
    opener: u32,
    closed: bool,
}

enum Act {
    Post { to: u32, from: u32, origin: String, target: String, data: String, bytes: Vec<u8> },
    Nav { to: u32, url: String },
    Close(u32),
    Focus(u32),
}

// ponytail: closed entries stay until exit (a few dozen bytes each).
static WINS: Mutex<BTreeMap<u32, Win>> = Mutex::new(BTreeMap::new());
static ACTS: Mutex<Vec<Act>> = Mutex::new(Vec::new());

/// The table, with whatever the closure allocates on the system heap.
fn with<T>(f: impl FnOnce(&mut BTreeMap<u32, Win>) -> T) -> T {
    arena::outside(|| f(&mut WINS.lock().unwrap_or_else(|e| e.into_inner())))
}

fn queue(a: impl FnOnce() -> Act) {
    arena::outside(|| ACTS.lock().unwrap_or_else(|e| e.into_inner()).push(a()));
}

/// An unused id, random so that ids from an earlier run stay distinct.
fn new_id(w: &BTreeMap<u32, Win>) -> u32 {
    use std::hash::{BuildHasher, Hasher};
    loop {
        let id = std::collections::hash_map::RandomState::new().build_hasher().finish() as u32;
        if id != 0 && !w.contains_key(&id) {
            return id;
        }
    }
}

/// The id of frame `frame` of tab `tab`, made if it has none.
pub(crate) fn address(tab: u64, frame: u32, origin: &str) -> u32 {
    with(|w| {
        if let Some((&id, _)) = w.iter().find(|(_, x)| x.tab == tab && x.frame == frame && !x.closed) {
            return id;
        }
        let id = new_id(w);
        w.insert(id, Win { tab, frame, origin: origin.to_string(), url: "about:blank".to_string(), ..Default::default() });
        id
    })
}

/// The window `opener` opened under `name` that is still open, else a new one (not yet a tab).
/// The bool: it is new. Its initial about:blank has the opener's origin.
pub(crate) fn open(opener: u32, name: &str, origin: &str) -> (u32, bool) {
    with(|w| {
        let named = !name.is_empty() && !name.eq_ignore_ascii_case("_blank");
        if named {
            if let Some((&id, _)) = w.iter().find(|(_, x)| x.opener == opener && x.name == name && !x.closed) {
                return (id, false);
            }
        }
        let id = new_id(w);
        let name = if named { name.to_string() } else { String::new() };
        w.insert(id, Win { opener, name, origin: origin.to_string(), url: "about:blank".to_string(), ..Default::default() });
        (id, true)
    })
}

/// The tab of window `id`, 0 if it has none yet.
pub(crate) fn tab_of(id: u32) -> u64 {
    with(|w| w.get(&id).map_or(0, |x| x.tab))
}

pub(crate) fn opened(id: u32, tab: u64) {
    with(|w| w.get_mut(&id).map(|x| x.tab = tab));
}

/// The embedder or the engine refused to open it.
pub(crate) fn refused(id: u32) {
    with(|w| w.get_mut(&id).map(|x| x.closed = true));
}

/// The opener of the window shown in tab `tab` (0: none).
pub(crate) fn opener_of(tab: u64) -> u32 {
    with(|w| w.values().find(|x| x.tab == tab && x.frame == 0 && x.opener != 0).map_or(0, |x| x.opener))
}

/// (closed, URL if `origin` may read it).
pub(crate) fn state(id: u32, origin: &str) -> (bool, Option<String>) {
    let w = WINS.lock().unwrap_or_else(|e| e.into_inner());
    match w.get(&id) {
        Some(x) => (x.closed, (origin != "null" && x.origin == origin).then(|| x.url.clone())),
        None => (true, None),
    }
}

pub(crate) fn post(to: u32, from: u32, origin: &str, target: &str, data: &str, bytes: &[u8]) {
    queue(|| Act::Post { to, from, origin: origin.into(), target: target.into(), data: data.into(), bytes: bytes.to_vec() });
}

pub(crate) fn navigate(to: u32, url: &str) {
    queue(|| Act::Nav { to, url: url.into() });
}

/// window.close() on a handle: only a window a page opened (HTML "script-closable").
pub(crate) fn close(id: u32) {
    if with(|w| w.get_mut(&id).filter(|x| x.opener != 0 && x.frame == 0 && !x.closed).map(|x| x.closed = true)).is_some() {
        queue(|| Act::Close(id));
    }
}

pub(crate) fn focus(id: u32) {
    queue(|| Act::Focus(id));
}

/// session.txt lines. No tabs in them: older builds skip them.
pub(crate) fn session_lines(tabs: &[u64]) -> String {
    let w = WINS.lock().unwrap_or_else(|e| e.into_inner());
    w.iter()
        .filter(|(_, x)| !x.closed)
        .filter_map(|(id, x)| {
            let i = tabs.iter().position(|&t| t == x.tab)?;
            Some(format!("window {id} {i} {} {} {} {} {}\n", x.frame, x.opener, x.origin, x.url, x.name.replace(['\n', '\r', '\t'], " ")))
        })
        .collect()
}

pub(crate) fn restore_line(line: &str, tabs: &[u64]) {
    let mut p = line.splitn(8, ' ');
    let mut next = || p.next().unwrap_or("");
    let (_, id, i, frame, opener, origin, url, name) = (next(), next(), next(), next(), next(), next(), next(), next());
    let (Ok(id), Some(&tab), Ok(frame), Ok(opener)) = (id.parse::<u32>(), i.parse::<usize>().ok().and_then(|i| tabs.get(i)), frame.parse(), opener.parse()) else { return };
    with(|w| w.insert(id, Win { tab, frame, opener, origin: origin.into(), url: url.into(), name: name.into(), closed: false }));
}

/// App::tick_js, after forms::tick (which made the new tabs).
pub fn tick(app: &mut App) {
    {
        let mut w = WINS.lock().unwrap_or_else(|e| e.into_inner());
        for x in w.values_mut().filter(|x| x.tab != 0 && !x.closed) {
            let Some(t) = app.tabs.iter().find(|t| t.id == x.tab) else {
                x.closed = true;
                continue;
            };
            // While a navigation is in flight the old document is still the one there.
            if x.frame == 0 && t.doc_req.is_none() && x.url != t.url() {
                x.url = t.url().to_string();
                // about:blank keeps the origin it was given.
                if !x.url.starts_with("about:") {
                    x.origin = url::Url::parse(&x.url).map_or("null".into(), |u| u.origin().ascii_serialization());
                }
            }
        }
    }
    let acts = std::mem::take(&mut *ACTS.lock().unwrap_or_else(|e| e.into_inner()));
    let mut later = Vec::new();
    for act in acts {
        let (Act::Post { to, .. } | Act::Nav { to, .. } | Act::Close(to) | Act::Focus(to)) = act;
        let Some((tab, frame, closed)) = with(|w| w.get(&to).map(|x| (x.tab, x.frame, x.closed))) else { continue };
        let Some(i) = app.tabs.iter().position(|t| t.id == tab) else { continue };
        match act {
            Act::Close(_) => app.close_tab_remembered(i),
            _ if closed => {}
            Act::Focus(_) => app.activate(i),
            Act::Nav { url, .. } => {
                if !url.starts_with("sarko:") && crate::engine::javascript_url(&url).is_none() {
                    app.load(i, url, true);
                }
            }
            Act::Post { .. } => {
                if let Some(act) = deliver(app, i, frame, act) {
                    later.push(act);
                }
            }
        }
    }
    if !later.is_empty() {
        let mut q = ACTS.lock().unwrap_or_else(|e| e.into_inner());
        later.append(&mut q);
        *q = later;
    }
}

/// Hand a message to tab `i`; gives it back while the document there is still loading.
fn deliver(app: &mut App, i: usize, frame: u32, act: Act) -> Option<Act> {
    if matches!(app.tabs[i].state, State::Asleep(_)) {
        if let Err(e) = app.wake(i) {
            log::warn!(target: "popups", "message dropped, the tab did not revive: {e}");
            let url = app.tabs[i].url().to_string();
            app.load(i, url, false); // as App::ensure_live does
            return None;
        }
    }
    if app.tabs[i].doc_req.is_some() {
        return Some(act);
    }
    let t = &app.tabs[i];
    let (Some(a), Some(r)) = (t.arena(), t.root()) else { return None };
    if !r.js.loaded() {
        return Some(act);
    }
    let top = r as *mut Root;
    let Act::Post { from, ref origin, ref target, ref data, ref bytes, .. } = act else { return None };
    a.enter(|| {
        let Some(f) = crate::frames::find(top, frame) else { return };
        if target != "*" && crate::frames::origin_str(f) != *target {
            return;
        }
        let bytes = if bytes.is_empty() { Arg::None } else { Arg::Bytes(bytes.clone()) };
        crate::web::send(top, Some(crate::web::Realm::Doc(f as usize)), "popup", from, origin.clone(), &Arg::Str(data.clone()), &Arg::None, &bytes);
    });
    None
}
