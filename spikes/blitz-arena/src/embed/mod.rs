//! Embedding host: drives the engine (src/api) for an embedder (Panes, the JS test embedder)
//! over the protocol in `protocol`. One `Host` holds many views; each view is one engine tab
//! plus a presentation target: a child window (`win`), shared-memory frames (`frames`) or
//! none (headless, capture only). Spec: tasks/embed-protocol.md.
//!
//! Modules: `protocol` (wire types), `calls` (request handlers), `events` (input, page and
//! network events, view_state), `policy` (the engine policy hooks: declarative rules, a Rust
//! embedder's callbacks, questions to the client), `session` (views saved by restore key
//! across host restarts), `win` (child windows, OS input), `frames` (shared-memory frames),
//! `hooks` (the engine calls these: preload, console capture, page -> host channel), `page`
//! (page control: JS, CSS, find, DOM queries), `netctl` (request interception, custom
//! protocols, downloads).

mod calls;
pub(crate) use calls::encode_png; // devtools: Page.captureScreenshot
mod events;
pub mod frames;
pub mod hooks;
pub mod netctl;
pub mod page;
pub mod policy;
pub mod protocol;
mod session;
/// Window presentation of views: Win32 child windows (win.rs); elsewhere headless.rs (views
/// are window ids without a screen until a native layer exists).
#[cfg(windows)]
pub mod win;
#[cfg(not(windows))]
#[path = "headless.rs"]
pub mod win;

use crate::api::{Engine, Geometry};
use crate::engine::*;
use crate::net;
use protocol::*;
use serde_json::Value;
use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use win::Hwnd;

/// Input from a view's window for the host loop.
#[derive(Debug)]
pub enum Input {
    /// An event for the view's page (device px of the view). `vk`: the Windows virtual-key
    /// code of key events (reported back in `unhandled_key`), else 0.
    Event { hwnd: Hwnd, ev: crate::api::InputEvent, vk: u32 },
    Destroyed { hwnd: Hwnd },
}

/// While a page is still loading, re-render it at most this often.
// ponytail: raster on the host thread; a render thread when pages get heavy enough that this
// throttle shows.
const LOADING_FRAME: Duration = Duration::from_millis(250);
/// A single script run or render longer than this is reported as `unresponsive`.
const UNRESPONSIVE: Duration = Duration::from_millis(1000);
/// Persistent cookies are written to the profile folder this often (and at shutdown).
const COOKIE_SAVE: Duration = Duration::from_secs(60);

/// An active find-in-page session.
struct Find {
    text: String,
    match_case: bool,
    count: usize,
    active: usize,
}

pub struct View {
    pub id: String,
    pub tab: u64,
    /// Child window (0: none, headless or shared-memory view, or the parent died).
    pub hwnd: Hwnd,
    /// Shared-memory frame target (offscreen views).
    frames: Option<frames::Frames>,
    pub rect: Rect,
    pub scale: f32,
    /// Page zoom on top of `scale` (Electron's zoom factor).
    pub zoom: f32,
    /// Content setting: prefers-color-scheme dark.
    dark: bool,
    pub visible: bool,
    pub crashed: bool,
    dirty: bool,
    sig: (bool, usize, usize, u8),
    last_render: Option<Instant>,
    hidden_since: Instant,
    sent: Option<ViewState>,
    hover: Option<String>,
    cursor: crate::input::CursorIcon,
    muted: bool,
    /// Hibernation policy "never".
    pinned: bool,
    idle_after: Option<Duration>,
    /// Most sub-resources in flight since the document arrived (for `progress`).
    max_pending: usize,
    meta_sig: Option<(bool, usize, usize, u8)>,
    favicon: Option<String>,
    theme_color: Option<String>,
    find: Option<Find>,
    next_css: u64,
    /// Saved at host exit under this key and restored by `create_view {restore_key}`.
    restore_key: Option<String>,
}

impl View {
    fn new(id: String, tab: u64, hwnd: Hwnd, rect: Rect, scale: Option<f32>, visible: bool) -> View {
        View {
            id,
            tab,
            hwnd,
            frames: None,
            rect,
            scale: scale.filter(|s| *s > 0.0).unwrap_or(1.0),
            zoom: 1.0,
            dark: false,
            visible,
            crashed: false,
            dirty: true,
            sig: (false, 0, 0, 0),
            last_render: None,
            hidden_since: Instant::now(),
            sent: None,
            hover: None,
            cursor: Default::default(),
            muted: false,
            pinned: false,
            idle_after: None,
            max_pending: 0,
            meta_sig: None,
            favicon: None,
            theme_color: None,
            find: None,
            next_css: 1,
            restore_key: None,
        }
    }

    pub fn geometry(&self) -> Geometry {
        Geometry { width: self.rect.width.max(1) as u32, height: self.rect.height.max(1) as u32, scale: self.scale, zoom: self.zoom, dark: self.dark }
    }

    /// Device pixels per CSS pixel: the embedder's scale times the page zoom.
    fn eff_scale(&self) -> f32 {
        self.scale * self.zoom
    }
}

/// An execute_javascript request waiting for a promise.
struct Exec {
    req: u64,
    tab: u64,
    doc: u64,
}

pub struct Host {
    pub eng: Engine,
    pub views: Vec<View>,
    pub profile: String,
    /// Hidden, idle views hibernate after this long.
    pub idle_after: Duration,
    pub quit: bool,
    pub net: Arc<netctl::Net>,
    /// Shared with the engine's policy hooks (see policy.rs).
    pub policy: Arc<Mutex<policy::Shared>>,
    next_view: u64,
    events: Vec<Event>,
    /// Responses to requests answered after `handle` returned (awaited promises).
    late: Vec<Response>,
    handshake: bool,
    /// Protocol version the client asked for in `hello`.
    protocol: u32,
    execs: HashMap<u64, Exec>,
    next_exec: u64,
    /// While an execute_javascript runs: its id, and its result if the page answered at once.
    current_exec: Option<u64>,
    immediate: Option<Result<Value, String>>,
    /// The request being handled will be answered later (`late`).
    deferred: bool,
    /// Messages for pages that are hibernated, delivered when they revive (by tab id).
    queued: HashMap<u64, Vec<String>>,
    /// Questions to the client waiting for an answer (policy.rs), by id.
    asks: HashMap<u64, policy::Pending>,
    /// Views saved by an earlier host, claimed at startup (session.rs), by restore key.
    saved: HashMap<String, session::Saved>,
    cookies_saved: Instant,
    dir: PathBuf,
    _lock: std::fs::File,
}

fn panic_text(p: Box<dyn std::any::Any + Send>) -> String {
    p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "panic".into())
}

/// Resident and private bytes of this process.
fn process_memory() -> (usize, usize) {
    let (private, resident) = crate::chrome::panel::process_memory();
    (resident, private)
}

impl Host {
    /// Initialise the engine (process-wide: call once) for the profile stored in `dir`.
    /// `gpu`: raster views on the GPU (device opened at the first frame) instead of the CPU.
    pub fn new(dir: PathBuf, profile: String, idle_after: Duration, gpu: bool) -> Result<Host, String> {
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        // Snapshots and saved views live in the folder: two hosts on it would overwrite each
        // other's.
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(windows)]
        std::os::windows::fs::OpenOptionsExt::share_mode(&mut o, 0);
        let in_use = || format!("{} is in use by another sarko-host", dir.display());
        let lock = o.open(dir.join("host.lock")).map_err(|_| in_use())?;
        #[cfg(not(windows))]
        lock.try_lock().map_err(|_| in_use())?;
        // Slot-named snapshots belong to views of a host that is gone (saved views are
        // renamed to their restore key at exit).
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with("slot-") && name.ends_with(".snap") {
                let _ = std::fs::remove_file(e.path());
            }
        }
        let mut eng = Engine::new(dir.clone(), gpu, idle_after)?;
        // Tags host-bound messages on the page console channel (see hooks.rs). Per profile,
        // not per process: pages saved by an earlier host keep it in their JS context.
        hooks::enable(session::profile_nonce(&dir));
        if let Ok(text) = std::fs::read_to_string(dir.join("cookies.txt")) {
            net::load_cookies(&text);
        }
        let net_ctl = Arc::new(netctl::Net::new(win::thread_id()));
        eng.app.fetcher.set_interceptor(Some(net_ctl.clone()));
        let shared = Arc::new(Mutex::new(policy::Shared::default()));
        crate::api::policy::install(Some(Box::new(policy::HostPolicy(shared.clone()))));
        let saved = session::claim_saved(&dir, &mut eng.app);
        Ok(Host {
            eng,
            views: Vec::new(),
            profile,
            idle_after,
            quit: false,
            net: net_ctl,
            policy: shared,
            next_view: 1,
            events: Vec::new(),
            late: Vec::new(),
            handshake: false,
            protocol: PROTOCOL,
            execs: HashMap::new(),
            next_exec: 1,
            current_exec: None,
            immediate: None,
            deferred: false,
            queued: HashMap::new(),
            asks: HashMap::new(),
            saved,
            cookies_saved: Instant::now(),
            dir,
            _lock: lock,
        })
    }

    pub fn hello(&self) -> Event {
        Event::Hello { protocol: PROTOCOL, version: env!("CARGO_PKG_VERSION").into(), pid: std::process::id(), profile: self.profile.clone(), features: FEATURES.iter().map(|f| f.to_string()).collect() }
    }

    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    /// Responses to earlier requests that completed since the last call (write them after
    /// `take_events`).
    pub fn take_responses(&mut self) -> Vec<Response> {
        std::mem::take(&mut self.late)
    }

    /// Something is in flight: poll the network often.
    pub fn busy(&self) -> bool {
        (0..self.eng.app.tabs.len()).any(|i| self.eng.loading(i)) || self.views.iter().any(|v| v.dirty && v.visible && (v.hwnd != 0 || v.frames.is_some())) || !self.execs.is_empty() || !self.asks.is_empty()
    }

    /// Handle one request frame. Every request gets exactly one response: returned here, or
    /// (None) later through `take_responses`.
    pub fn handle(&mut self, frame: &[u8]) -> Option<Response> {
        let req = match parse_request(frame) {
            Ok(r) => r,
            Err((id, e)) => return Some(Response::err(id.unwrap_or(0), e)),
        };
        let view = req.call.view().map(String::from);
        self.deferred = false;
        let res = catch_unwind(AssertUnwindSafe(|| self.call(req.id, req.call)));
        // State changes a request caused go out before its response.
        self.pump();
        self.emit_states();
        match res {
            Ok(Ok(_)) if std::mem::take(&mut self.deferred) => None,
            Ok(Ok(v)) => Some(Response::ok(req.id, v)),
            Ok(Err(e)) => Some(Response::err(req.id, e)),
            Err(p) => {
                let reason = panic_text(p);
                if let Some(v) = view.and_then(|v| self.views.iter().position(|x| x.id == v)) {
                    self.crash(v, &reason);
                }
                Some(Response::err(req.id, format!("crashed: {reason}")))
            }
        }
    }

    fn find(&self, view: &str) -> Result<(usize, usize), String> {
        let v = self.views.iter().position(|x| x.id == view).ok_or_else(|| format!("no view {view}"))?;
        let i = self.eng.tab_index(self.views[v].tab).ok_or_else(|| format!("view {view} has no tab"))?;
        Ok((v, i))
    }

    /// `find` for calls that need the document: revives a hibernated view.
    fn find_doc(&mut self, view: &str) -> Result<(usize, usize), String> {
        let (v, i) = self.find(view)?;
        if matches!(self.eng.app.tabs[i].state, State::Asleep(_)) {
            self.revive(v)?;
        }
        Ok((v, i))
    }

    fn view_of(&self, tab: u64) -> Option<String> {
        self.views.iter().find(|v| v.tab == tab).map(|v| v.id.clone())
    }

    /// Load `url` in tab `i` because the embedder asked (not asked back through will_navigate).
    fn load(&mut self, i: usize, url: String, push: bool) {
        self.policy.lock().unwrap().host_nav = true;
        self.eng.app.load(i, url, push);
        self.policy.lock().unwrap().host_nav = false;
    }

    /// Evaluate host code in view `v`'s page; `{id}` in `code` is replaced by a fresh
    /// execute id. Returns the id and the result if the page answered synchronously.
    fn run_js(&mut self, v: usize, i: usize, code: &str) -> Result<(u64, Option<Result<Value, String>>), String> {
        let eid = self.next_exec;
        self.next_exec += 1;
        let code = code.replacen("{id}", &eid.to_string(), 1);
        self.current_exec = Some(eid);
        let t0 = Instant::now();
        let r = page::eval(&self.eng.app.tabs[i], &code);
        self.note_busy(v, t0);
        self.views[v].dirty = true;
        self.drain_page();
        self.current_exec = None;
        r?;
        Ok((eid, self.immediate.take()))
    }

    fn note_busy(&mut self, v: usize, t0: Instant) {
        let e = t0.elapsed();
        if e >= UNRESPONSIVE {
            self.events.push(Event::Unresponsive { view: self.views[v].id.clone(), ms: e.as_secs_f64() * 1000.0 });
        }
    }

    /// Call the bootstrap's `__sarko_embed(kind, payload)` in tab `i`'s page. A hibernated
    /// page gets it when it revives.
    fn deliver(&mut self, i: usize, kind: &str, payload: Value) {
        let code = format!("__sarko_embed({}, {payload})", serde_json::json!(kind));
        let tab = &self.eng.app.tabs[i];
        match tab.state {
            State::Asleep(_) => self.queued.entry(tab.id).or_default().push(code),
            State::Live(_) => {
                let _ = page::eval(tab, &code);
                if let Some(v) = self.views.iter_mut().find(|v| v.tab == tab.id) {
                    v.dirty = true;
                }
            }
            State::Blank => {}
        }
    }

    /// Scroll so that document span (y, h) (CSS px) is visible, a third down the view.
    fn scroll_into_view(&mut self, v: usize, i: usize, y: f64, h: f64) {
        let vh = self.views[v].rect.height as f64 / self.views[v].eff_scale() as f64;
        let cur = self.eng.app.tabs[i].root().map_or(0.0, |r| r.scroll);
        if y < cur || y + h > cur + vh {
            self.scroll_by(i, y - vh / 3.0 - cur);
        }
    }

    /// Scroll tab `i`'s viewport by `dy` CSS px (Blitz clamps it and fires scroll events).
    fn scroll_by(&mut self, i: usize, dy: f64) {
        self.eng.app.active = i;
        self.eng.app.scroll_by(dy);
    }

    /// History step: -1 back, 1 forward, 0 reload.
    fn go(&mut self, view: &str, step: isize) -> Result<Value, String> {
        let (v, i) = self.find(view)?;
        let tab = &mut self.eng.app.tabs[i];
        let to = tab.hist as isize + step;
        if to < 0 || to as usize >= tab.history.len() {
            return Err(if step < 0 { "cannot go back" } else { "cannot go forward" }.into());
        }
        tab.hist = to as usize;
        let url = tab.url().to_string();
        self.views[v].crashed = false;
        self.load(i, url, false);
        Ok(serde_json::json!({}))
    }

    fn hibernate(&mut self, v: usize, reason: &str) -> Result<(f64, usize), String> {
        let i = self.eng.tab_index(self.views[v].tab).ok_or("no tab")?;
        let (ms, bytes) = self.eng.app.sleep(i)?;
        self.events.push(Event::Hibernated { view: self.views[v].id.clone(), ms, bytes, reason: reason.into() });
        Ok((ms, bytes))
    }

    fn revive(&mut self, v: usize) -> Result<f64, String> {
        let i = self.eng.tab_index(self.views[v].tab).ok_or("no tab")?;
        if !matches!(self.eng.app.tabs[i].state, State::Asleep(_)) {
            return Err("view is not hibernated".into());
        }
        self.views[v].dirty = true;
        match self.eng.app.wake(i) {
            Ok(ms) => {
                // A page saved by an earlier host: register its document with the page channel.
                if let Some(r) = self.eng.app.tabs[i].root() {
                    hooks::adopt(self.views[v].tab, r as *mut Root);
                }
                self.events.push(Event::Revived { view: self.views[v].id.clone(), ms });
                for code in self.queued.remove(&self.views[v].tab).unwrap_or_default() {
                    let _ = page::eval(&self.eng.app.tabs[i], &code);
                }
                Ok(ms)
            }
            Err(e) => {
                let url = self.eng.app.tabs[i].url().to_string();
                self.load(i, url, false);
                Err(format!("revive failed ({e}); reloading"))
            }
        }
    }

    /// A panic while handling view `v`: drop its document (the arena may be inconsistent),
    /// keep the view so the embedder can reload or close it.
    fn crash(&mut self, v: usize, reason: &str) {
        let view = &mut self.views[v];
        view.crashed = true;
        view.dirty = false;
        win::forget_frame(view.hwnd);
        if let Some(i) = self.eng.tab_index(view.tab) {
            let app = &mut self.eng.app;
            let id = app.tabs[i].id;
            app.forget_handlers(id);
            app.doc_reqs.retain(|_, t| *t != id);
            let tab = &mut app.tabs[i];
            tab.doc_req = None;
            if let State::Asleep(h) = std::mem::replace(&mut tab.state, State::Blank) {
                let p = app.snap_path(h.slot());
                drop(h);
                let _ = std::fs::remove_file(p);
            }
        }
        self.events.push(Event::Crashed { view: self.views[v].id.clone(), reason: reason.into() });
    }

    /// Host state of a closed view's tab.
    fn forget_tab(&mut self, tab: u64) {
        hooks::forget_tab(tab);
        self.net.headers.write().unwrap().remove(&tab);
        self.policy.lock().unwrap().forget_tab(tab);
        self.queued.remove(&tab);
    }

    fn sig(&self, i: usize) -> (bool, usize, usize, u8) {
        let t = &self.eng.app.tabs[i];
        let kind = match t.state {
            State::Blank => 0,
            State::Live(_) => 1,
            State::Asleep(_) => 2,
        };
        (t.doc_req.is_some(), t.pending, t.arena().map_or(0, |a| a.used()), kind)
    }

    /// One turn of the host loop (after window messages were pumped): input, network,
    /// hibernation policy, painting, state events.
    pub fn tick(&mut self) {
        for input in win::take_input() {
            self.on_input(input);
        }
        self.pump();
        for v in 0..self.views.len() {
            let Some(i) = self.eng.tab_index(self.views[v].tab) else { continue };
            let view = &self.views[v];
            let idle = !view.pinned && !view.visible && view.hidden_since.elapsed() >= view.idle_after.unwrap_or(self.idle_after);
            if idle && matches!(self.eng.app.tabs[i].state, State::Live(_)) && !self.eng.loading(i) {
                let _ = self.hibernate(v, "idle");
            }
        }
        for v in 0..self.views.len() {
            self.paint(v);
        }
        // Documents queue fetches while they are built and rendered; start them so that
        // `loading` is reported truthfully.
        self.pump();
        self.emit_states();
        if self.cookies_saved.elapsed() >= COOKIE_SAVE {
            self.save_cookies();
        }
    }

    /// Render view `v` to its target if it changed and is shown.
    fn paint(&mut self, v: usize) {
        let Some(i) = self.eng.tab_index(self.views[v].tab) else { return };
        let sig = self.sig(i);
        if sig != self.views[v].sig {
            self.views[v].dirty = true;
            self.views[v].sig = sig;
        }
        let view = &self.views[v];
        let throttled = self.eng.loading(i) && view.last_render.is_some_and(|t| t.elapsed() < LOADING_FRAME);
        let live = matches!(self.eng.app.tabs[i].state, State::Live(_));
        let target = view.hwnd != 0 || view.frames.is_some();
        if !(view.dirty && view.visible && target && live && !throttled && view.rect.width > 0 && view.rect.height > 0) {
            return;
        }
        let (g, hwnd) = (view.geometry(), view.hwnd);
        let t0 = Instant::now();
        let eng = &mut self.eng;
        let shm = &mut self.views[v].frames;
        let res = catch_unwind(AssertUnwindSafe(|| {
            let (px, animating) = eng.render(i, &g);
            if hwnd != 0 {
                win::present(hwnd, g.width, g.height, px.to_vec());
            }
            let sent = shm.as_mut().and_then(|f| f.write(g.width, g.height, px));
            (animating, sent)
        }));
        match res {
            Ok((animating, sent)) => {
                self.note_busy(v, t0);
                if let Some(f) = sent {
                    self.events.push(Event::FrameReady { view: self.views[v].id.clone(), seq: f.seq, slot: f.slot, offset: f.offset, width: g.width, height: g.height, damage: f.damage, copy_ms: f.copy_ms });
                }
                // Rendering allocates in the arena; do not count that as a change.
                let sig = self.sig(i);
                let view = &mut self.views[v];
                view.dirty = animating;
                view.last_render = Some(Instant::now());
                view.sig = sig;
            }
            Err(p) => self.crash(v, &panic_text(p)),
        }
    }

    fn pump(&mut self) {
        // tick_js runs page timers and follows script navigations (all tabs).
        if let Err(p) = catch_unwind(AssertUnwindSafe(|| {
            self.eng.app.pump_network();
            self.eng.app.tick_js();
        })) {
            // ponytail: the failing tab is unknown here; attribute it when pump_network
            // reports per-tab progress.
            eprintln!("sarko-host: panic while delivering network data: {}", panic_text(p));
        }
        self.drain_net();
        self.drain_page();
        self.drain_policy();
        self.expire_execs();
    }

    fn save_cookies(&mut self) {
        self.cookies_saved = Instant::now();
        let _ = std::fs::write(self.dir.join("cookies.txt"), net::save_cookies());
    }

    /// Close every view: views with a restore key are saved for the next host (session.rs),
    /// the others' snapshots deleted.
    pub fn shutdown(&mut self) {
        crate::web::flush_profile(); // web stream: storage and cookies to disk
        self.save_views();
        while let Some(v) = self.views.pop() {
            win::destroy(v.hwnd);
            if let Some(i) = self.eng.tab_index(v.tab) {
                self.eng.drop_tab(i);
            }
            self.forget_tab(v.tab);
        }
        for (_, e) in std::mem::take(&mut self.execs) {
            self.late.push(Response::err(e.req, "host shut down"));
        }
        self.save_cookies();
    }
}
