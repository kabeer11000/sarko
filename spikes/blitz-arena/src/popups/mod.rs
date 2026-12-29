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
//! `opener.callback()`), and transferring ports.
//!
//! Process mode (SARKO_PROCESS=1): the one table is the broker's. A content process installs
//! `set_remote`, and every function a page reaches becomes a broker call (`serve`), which the
//! broker answers for the tab the process shows (never a tab the process names). The broker's
//! `tick` then navigates, closes and focuses as in-process, and posts a message to the
//! receiver's process (`Msg::Popup`), which delivers it with `deliver_local`.

pub mod selftest;

use crate::arena;
use crate::engine::{App, Root, State};
use crate::forms::NavRequest;
use crate::js::Arg;
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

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

/// A postMessage on its way to frame `frame` of the receiver.
#[derive(Clone)]
pub struct Post {
    pub frame: u32,
    pub from: u32,
    pub origin: String,
    pub target: String,
    pub data: String,
    pub bytes: Vec<u8>,
}

enum Act {
    Post { to: u32, post: Post },
    Nav { to: u32, url: String },
    Close(u32),
    Focus(u32),
    /// window.close() by a content process's own page.
    CloseTab(u64),
}

/// Broker calls of a content process (`Msg::Call` ops).
mod call {
    pub const ADDRESS: u16 = 1040;
    pub const OPEN: u16 = 1041;
    pub const OPENER: u16 = 1042;
    pub const STATE: u16 = 1043;
    pub const POST: u16 = 1044;
    pub const NAVIGATE: u16 = 1045;
    pub const CLOSE: u16 = 1046;
    pub const FOCUS: u16 = 1047;
    pub const CLOSE_SELF: u16 = 1048;
}

/// Content process: the broker call (op, url, a, b, wait for the answer).
type Remote = Box<dyn Fn(u16, &str, &str, &str, bool) -> Option<Vec<u8>> + Send + Sync>;
static REMOTE: OnceLock<Remote> = OnceLock::new();
/// Content process: windows the page asked for (window id, request), until the loop sends them.
pub(crate) static WINDOWS: Mutex<Vec<(u32, NavRequest)>> = Mutex::new(Vec::new());

pub(crate) fn set_remote(r: Remote) {
    let _ = REMOTE.set(r);
}

/// In a content process: make the call and give the answer (None: the table is here).
fn remote(op: u16, url: &str, a: &str, b: &str, reply: bool) -> Option<String> {
    let r = REMOTE.get()?;
    Some(arena::outside(|| r(op, url, a, b, reply).and_then(|v| String::from_utf8(v).ok()).unwrap_or_default()))
}

fn number(s: String) -> u32 {
    s.parse().unwrap_or(0)
}

/// A content process leaves opening the tab to the broker. False: open it here.
pub(crate) fn forward_open(window: u32, req: &NavRequest) -> bool {
    if REMOTE.get().is_none() {
        return false;
    }
    arena::outside(|| WINDOWS.lock().unwrap_or_else(|e| e.into_inner()).push((window, req.clone())));
    true
}

/// window.close() of the page's own window. False: not a content process.
pub(crate) fn close_self() -> bool {
    remote(call::CLOSE_SELF, "", "", "", false).is_some()
}

/// Bytes as text and back (the broker calls carry strings).
fn latin1(b: &[u8]) -> String {
    b.iter().map(|&b| b as char).collect()
}

/// Broker: a call of the content process showing tab `tab`.
pub(crate) fn serve(tab: u64, op: u16, url: &str, a: &str, b: &str) -> Option<String> {
    let id = || url.parse::<u32>().unwrap_or(0);
    match op {
        call::ADDRESS => Some(address(tab, a.parse().unwrap_or(0), b).to_string()),
        call::OPEN => {
            let (w, new) = open(url.parse().unwrap_or(0), a, b);
            Some(format!("{w} {}", new as u8))
        }
        call::OPENER => Some(opener_of(tab).to_string()),
        call::STATE => {
            let (closed, u) = state(id(), a);
            Some(serde_json::json!([closed, u]).to_string())
        }
        call::POST => {
            let (to, from) = url.split_once(' ')?;
            let (origin, target, data): (String, String, String) = serde_json::from_str(a).ok()?;
            post(to.parse().ok()?, from.parse().ok()?, &origin, &target, &data, &b.chars().map(|c| c as u8).collect::<Vec<_>>());
            None
        }
        call::NAVIGATE => {
            // A content process gets no local files opened for it (ipc/tabs.rs `may_open`).
            if !a.starts_with("file:") {
                navigate(id(), a);
            }
            None
        }
        call::CLOSE => {
            close(id());
            None
        }
        call::FOCUS => {
            focus(id());
            None
        }
        call::CLOSE_SELF => {
            // HTML "script-closable": only a window a page opened.
            if opener_of(tab) != 0 {
                queue(|| Act::CloseTab(tab));
            }
            None
        }
        _ => None,
    }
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
    crate::chrome::win::wake_window(); // a content process's call arrives while the loop sleeps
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
    if let Some(r) = remote(call::ADDRESS, "", &frame.to_string(), origin, true) {
        return number(r);
    }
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
    if let Some(r) = remote(call::OPEN, &opener.to_string(), name, origin, true) {
        let (id, new) = r.split_once(' ').unwrap_or(("0", "0"));
        return (id.parse().unwrap_or(0), new == "1");
    }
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
    if let Some(r) = remote(call::OPENER, "", "", "", true) {
        return number(r);
    }
    with(|w| w.values().find(|x| x.tab == tab && x.frame == 0 && x.opener != 0).map_or(0, |x| x.opener))
}

/// (closed, URL if `origin` may read it).
pub(crate) fn state(id: u32, origin: &str) -> (bool, Option<String>) {
    if let Some(r) = remote(call::STATE, &id.to_string(), origin, "", true) {
        return serde_json::from_str(&r).unwrap_or((true, None));
    }
    let w = WINS.lock().unwrap_or_else(|e| e.into_inner());
    match w.get(&id) {
        Some(x) => (x.closed, (origin != "null" && x.origin == origin).then(|| x.url.clone())),
        None => (true, None),
    }
}

pub(crate) fn post(to: u32, from: u32, origin: &str, target: &str, data: &str, bytes: &[u8]) {
    if REMOTE.get().is_some() {
        arena::outside(|| {
            let a = serde_json::json!([origin, target, data]).to_string();
            remote(call::POST, &format!("{to} {from}"), &a, &latin1(bytes), false);
        });
        return;
    }
    queue(|| Act::Post { to, post: Post { frame: 0, from, origin: origin.into(), target: target.into(), data: data.into(), bytes: bytes.to_vec() } });
}

pub(crate) fn navigate(to: u32, url: &str) {
    if remote(call::NAVIGATE, &to.to_string(), url, "", false).is_some() {
        return;
    }
    queue(|| Act::Nav { to, url: url.into() });
}

/// window.close() on a handle: only a window a page opened (HTML "script-closable").
pub(crate) fn close(id: u32) {
    if remote(call::CLOSE, &id.to_string(), "", "", false).is_some() {
        return;
    }
    if with(|w| w.get_mut(&id).filter(|x| x.opener != 0 && x.frame == 0 && !x.closed).map(|x| x.closed = true)).is_some() {
        queue(|| Act::Close(id));
    }
}

pub(crate) fn focus(id: u32) {
    if remote(call::FOCUS, &id.to_string(), "", "", false).is_some() {
        return;
    }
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
        if let Act::CloseTab(tab) = act {
            if let Some(i) = app.tabs.iter().position(|t| t.id == tab) {
                app.close_tab_remembered(i);
            }
            continue;
        }
        let (Act::Post { to, .. } | Act::Nav { to, .. } | Act::Close(to) | Act::Focus(to)) = act else { continue };
        let Some((tab, frame, closed)) = with(|w| w.get(&to).map(|x| (x.tab, x.frame, x.closed))) else { continue };
        if tab == 0 && !closed {
            // Its tab is not made yet (a content process's window is on its way).
            later.push(act);
            continue;
        }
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
            Act::Post { to, mut post } => {
                post.frame = frame;
                if !deliver(app, i, &post) {
                    later.push(Act::Post { to, post });
                }
            }
            Act::CloseTab(_) => {}
        }
    }
    if !later.is_empty() {
        let mut q = ACTS.lock().unwrap_or_else(|e| e.into_inner());
        later.append(&mut q);
        *q = later;
    }
}

/// Hand a message to tab `i`. False: the document there is still loading, try again.
fn deliver(app: &mut App, i: usize, post: &Post) -> bool {
    if matches!(app.tabs[i].state, State::Remote(_)) {
        return app.post_remote(i, post);
    }
    if matches!(app.tabs[i].state, State::Asleep(_)) {
        if let Err(e) = app.wake(i) {
            log::warn!(target: "popups", "message dropped, the tab did not revive: {e}");
            let url = app.tabs[i].url().to_string();
            app.load(i, url, false); // as App::ensure_live does
            return true;
        }
    }
    deliver_local(app, i, post)
}

/// `deliver` to a live document of this process (also a content process's own tab).
pub(crate) fn deliver_local(app: &mut App, i: usize, post: &Post) -> bool {
    if app.tabs[i].doc_req.is_some() {
        return false;
    }
    let t = &app.tabs[i];
    let (Some(a), Some(r)) = (t.arena(), t.root()) else { return true };
    if !r.js.loaded() {
        return false;
    }
    let top = r as *mut Root;
    a.enter(|| {
        let Some(f) = crate::frames::find(top, post.frame) else { return };
        if post.target != "*" && crate::frames::origin_str(f) != *post.target {
            return;
        }
        let bytes = if post.bytes.is_empty() { Arg::None } else { Arg::Bytes(post.bytes.clone()) };
        crate::web::send(top, Some(crate::web::Realm::Doc(f as usize)), "popup", post.from, post.origin.clone(), &Arg::Str(post.data.clone()), &Arg::None, &bytes);
    });
    true
}
