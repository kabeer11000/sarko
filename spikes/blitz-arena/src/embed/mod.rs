//! Embedding host: drives the tab engine for an embedder (Panes, the JS test embedder)
//! over the protocol in `protocol`. One `Host` holds many views; each view is one engine
//! tab plus one child window (`win`). Spec: tasks/embed-protocol.md.
//!
//! Modules: `protocol` (wire types), `win` (child windows, input), `hooks` (the engine
//! calls these: preload, console capture, page -> host channel), `page` (page control:
//! JS, CSS, find, DOM queries), `netctl` (request interception, custom protocols,
//! downloads).

pub mod hooks;
pub mod netctl;
pub mod page;
pub mod protocol;
pub mod win;

use crate::arena::Arena;
use crate::engine::*;
use crate::{common, net};
use anyrender::render_to_buffer;
use anyrender_vello_cpu::VelloCpuImageRenderer;
use blitz_dom::{local_name, BaseDocument};
use blitz_traits::shell::{ColorScheme, Viewport};
use hooks::PageMsg;
use netctl::{Answer, NetEvent};
use protocol::*;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use win::{Hwnd, Input};

/// Background of a view that has no document yet.
const BLANK: u32 = 0xf3f4f8;
/// While a page is still loading, re-render it at most this often.
// ponytail: CPU raster on the host thread; a render thread (or render.rs on the GPU) when
// pages get heavy enough that this throttle shows.
const LOADING_FRAME: Duration = Duration::from_millis(250);
/// A single script run or render longer than this is reported as `unresponsive`.
const UNRESPONSIVE: Duration = Duration::from_millis(1000);
/// Persistent cookies are written to the profile folder this often (and at shutdown).
const COOKIE_SAVE: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------------------
// Engine additions for embedding: per-tab operations that do not assume the browser
// shell's single active tab or its 94 px chrome strip.

impl App {
    pub fn tab_index(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    /// Document, scripts, script fetches or sub-resources in flight. Fetches a document queued (QUEUE) count only
    /// once `pump_network` started them, so the host pumps before reporting state.
    pub fn tab_loading(&self, i: usize) -> bool {
        let t = &self.tabs[i];
        t.doc_req.is_some()
            || t.pending > 0
            || self.script_reqs.values().any(|(tab, _)| *tab == t.id)
            || self.js_fetch_reqs.values().any(|(tab, _)| *tab == t.id)
    }

    /// Render tab `i` at `w` x `h` device pixels (no chrome) into a 0x00RRGGBB buffer that
    /// lives on the system heap.
    pub fn render_tab(&mut self, i: usize, w: u32, h: u32, scale: f32) -> Vec<u32> {
        let mut out = vec![BLANK; (w * h) as usize];
        let tab = &self.tabs[i];
        if let (Some(a), Some(root)) = (tab.arena(), tab.root()) {
            a.enter(|| {
                let doc = &mut root.doc;
                if doc.viewport().window_size != (w, h) || doc.viewport().scale() != scale {
                    doc.set_viewport(Viewport::new(w, h, scale, ColorScheme::Light));
                }
                doc.handle_messages();
                doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y: root.scroll });
                doc.resolve_at_time_origin();
                let rgba = render_to_buffer::<VelloCpuImageRenderer, _>(|s| blitz_paint::paint_scene(s, doc, scale as f64, w, h, 0, 0), w, h);
                // Premultiplied RGBA over the white initial canvas (as the browser does).
                for (px, c) in out.iter_mut().zip(rgba.chunks_exact(4)) {
                    *px = blend_white(c);
                }
            });
            self.refresh_title(i);
        }
        out
    }

    /// The link under device pixel (x, y) of tab `i`: (absolute URL, wants a new window).
    pub fn tab_link_at(&self, i: usize, x: f32, y: f32, scale: f32) -> Option<(String, bool)> {
        let tab = &self.tabs[i];
        let root = tab.root()?;
        let a = tab.arena()?;
        a.enter(|| {
            let doc: &BaseDocument = &root.doc;
            let mut n = doc.element_from_point(x / scale, y / scale)?;
            loop {
                let node = doc.get_node(n)?;
                if let Some(el) = node.element_data() {
                    if el.name.local == local_name!("a") {
                        if let Some(href) = node.attr(local_name!("href")) {
                            let href = href.trim();
                            if href.starts_with('#') || href.to_ascii_lowercase().starts_with("javascript:") {
                                return None;
                            }
                            let url = doc.url().join(href).ok()?.to_string();
                            let blank = node.attr(local_name!("target")).is_some_and(|t| t.trim() == "_blank");
                            return Some((outside_copy(&url), blank));
                        }
                    }
                }
                n = node.parent?;
            }
        })
    }

    /// Dispatch a click at device pixel (x, y) of tab `i` to the page's JS listeners.
    /// Returns (URL the script navigated to, default action prevented).
    pub fn tab_js_click(&mut self, i: usize, x: f32, y: f32, scale: f32) -> (Option<String>, bool) {
        let tab = &self.tabs[i];
        let (Some(a), Some(r)) = (tab.arena(), tab.root()) else { return (None, false) };
        let p = r as *mut Root;
        let Some(node) = a.enter(|| r.doc.element_from_point(x / scale, y / scale)) else { return (None, false) };
        let prevented = a.enter(|| crate::jsdom::click(p, node));
        let nav = a.enter(|| unsafe { (*p).js.nav.take() }.map(|n| outside_copy(&n)));
        (nav, prevented)
    }

    /// Scroll tab `i` by `dy` CSS pixels, clamped to a viewport `vh` CSS pixels tall.
    pub fn scroll_tab(&mut self, i: usize, dy: f64, vh: f64) -> bool {
        let tab = &self.tabs[i];
        let (Some(root), Some(_)) = (tab.root(), tab.arena()) else { return false };
        let height = root.doc.try_root_element().map_or(0.0, |r| r.final_layout().size.height as f64);
        let before = root.scroll;
        root.scroll = (root.scroll + dy).min((height - vh).max(0.0)).max(0.0);
        root.scroll != before
    }

    /// Remove tab `i` without activating another one or opening a start page.
    pub fn drop_tab(&mut self, i: usize) {
        let id = self.tabs[i].id;
        self.forget_handlers(id);
        self.doc_reqs.retain(|_, t| *t != id);
        let tab = self.tabs.remove(i);
        if let State::Asleep(h) = tab.state {
            let p = self.snap_path(h.slot());
            drop(h);
            let _ = std::fs::remove_file(p);
        }
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
    }
}


// ---------------------------------------------------------------------------------------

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
    pub hwnd: Hwnd,
    pub rect: Rect,
    pub scale: f32,
    /// Page zoom on top of `scale` (Electron's zoom factor).
    pub zoom: f32,
    pub visible: bool,
    pub crashed: bool,
    dirty: bool,
    sig: (bool, usize, usize, u8),
    last_render: Option<Instant>,
    hidden_since: Instant,
    sent: Option<ViewState>,
    hover: Option<String>,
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
}

impl View {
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
    pub app: App,
    pub views: Vec<View>,
    pub profile: String,
    /// Hidden, idle views hibernate after this long.
    pub idle_after: Duration,
    pub quit: bool,
    pub net: Arc<netctl::Net>,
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
    cookies_saved: Instant,
    dir: PathBuf,
    // Declared after `app`, so dropped after it: tab arenas point into the statics.
    _statics: Arena,
    _lock: std::fs::File,
}

fn panic_text(p: Box<dyn std::any::Any + Send>) -> String {
    p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "panic".into())
}

fn encode_png(w: u32, h: u32, px: &[u32]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    let data: Vec<u8> = px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
    let mut wr = enc.write_header().map_err(|e| e.to_string())?;
    wr.write_image_data(&data).map_err(|e| e.to_string())?;
    wr.finish().map_err(|e| e.to_string())?;
    Ok(out)
}

fn origin_of(url: &str) -> String {
    url::Url::parse(url).map(|u| u.origin().ascii_serialization()).unwrap_or_default()
}

fn mime_for(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "txt" => "text/plain",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

/// Resident and private bytes of this process.
fn process_memory() -> (usize, usize) {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS_EX { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, c.cb) };
    if ok == 0 { (0, 0) } else { (c.WorkingSetSize, c.PrivateUsage) }
}

impl Host {
    /// Initialise the engine (process-wide: call once) for the profile stored in `dir`.
    pub fn new(dir: PathBuf, profile: String, idle_after: Duration) -> Result<Host, String> {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        // Snapshots are named by arena slot, so two hosts on one folder would overwrite each
        // other's hibernated tabs.
        let lock = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .share_mode(0)
            .open(dir.join("host.lock"))
            .map_err(|_| format!("{} is in use by another sarko-host", dir.display()))?;
        // Snapshots of a previous host cannot be revived (no cross-process restore yet).
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with("slot-") && name.ends_with(".snap") {
                let _ = std::fs::remove_file(e.path());
            }
        }
        string_cache::set_dynamic_set_locator(atom_locator);
        let seed = profile_seed(&dir);
        if !foldhash::set_global_seed(seed) {
            return Err("hash seed already set (Host::new called twice?)".into());
        }
        // Tags host-bound messages on the page console channel (see hooks.rs).
        let nonce = format!("{:016x}", seed.rotate_left(17) ^ std::process::id() as u64 ^ jsdom_now_bits());
        hooks::enable(nonce);
        if let Ok(text) = std::fs::read_to_string(dir.join("cookies.txt")) {
            net::load_cookies(&text);
        }
        let files = common::pack::map();
        let statics = prewarm(&files);
        let net_ctl = Arc::new(netctl::Net::new(win::thread_id()));
        let mut fetcher = net::Fetcher::new();
        fetcher.set_interceptor(Some(net_ctl.clone()));
        let app = App {
            tabs: Vec::new(),
            active: 0,
            next_tab: 1,
            next_req: 1,
            fetcher,
            handlers: HashMap::new(),
            doc_reqs: HashMap::new(),
            script_reqs: HashMap::new(),
            js_fetch_reqs: HashMap::new(),
            js_enabled: true,
            renderer: None,
            files,
            statics_fp: statics.used(),
            chrome: None,
            chrome_buf: Vec::new(),
            chrome_dirty: false,
            content_dirty: false,
            edit: None,
            w: 1024,
            h: 768 + CHROME_H,
            hover: None,
            status: String::new(),
            dir: dir.clone(),
            idle_after,
            exiting: false,
            shell: Default::default(),
        };
        Ok(Host {
            app,
            views: Vec::new(),
            profile,
            idle_after,
            quit: false,
            net: net_ctl,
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
            cookies_saved: Instant::now(),
            dir,
            _statics: statics,
            _lock: lock,
        })
    }

    pub fn hello(&self) -> Event {
        Event::Hello { protocol: PROTOCOL, version: env!("CARGO_PKG_VERSION").into(), pid: std::process::id(), profile: self.profile.clone() }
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
        (0..self.app.tabs.len()).any(|i| self.app.tab_loading(i)) || self.views.iter().any(|v| v.dirty && v.visible) || !self.execs.is_empty()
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
        let i = self.app.tab_index(self.views[v].tab).ok_or_else(|| format!("view {view} has no tab"))?;
        Ok((v, i))
    }

    /// `find` for calls that need the document: revives a hibernated view.
    fn find_doc(&mut self, view: &str) -> Result<(usize, usize), String> {
        let (v, i) = self.find(view)?;
        if matches!(self.app.tabs[i].state, State::Asleep(_)) {
            self.revive(v)?;
        }
        Ok((v, i))
    }

    fn view_of(&self, tab: u64) -> Option<String> {
        self.views.iter().find(|v| v.tab == tab).map(|v| v.id.clone())
    }

    fn call(&mut self, req_id: u64, call: Call) -> Result<Value, String> {
        if !self.handshake && !matches!(call, Call::Hello { .. }) {
            return Err("handshake required: send hello first".into());
        }
        match call {
            Call::Hello { protocol } => {
                if !(MIN_PROTOCOL..=PROTOCOL).contains(&protocol) {
                    return Err(format!("protocol {protocol} not supported (host speaks {MIN_PROTOCOL} to {PROTOCOL})"));
                }
                self.handshake = true;
                self.protocol = protocol;
                self.net.downloads.store(protocol >= 2, std::sync::atomic::Ordering::Relaxed);
                Ok(json!({ "protocol": protocol, "profile": self.profile }))
            }
            Call::CreateView { url, parent_hwnd, rect, scale, visible, profile, preload, trusted, user_agent } => {
                if let Some(p) = profile.filter(|p| *p != self.profile) {
                    return Err(format!("this host serves profile '{}', not '{p}': spawn one host per profile", self.profile));
                }
                let hwnd = win::create_child(parent_hwnd as Hwnd, rect, visible)?;
                // Configure the tab before its first document can arrive.
                let tab = self.app.next_tab;
                let ua = user_agent.filter(|u| !u.is_empty());
                hooks::set_cfg(tab, |c| {
                    c.preload = preload;
                    c.trusted = trusted;
                    c.user_agent = ua.clone();
                });
                if let Some(ua) = ua {
                    self.net.headers.write().unwrap().entry(tab).or_default().user_agent = Some(ua);
                }
                self.app.new_tab(&normalize_url(&url));
                let id = format!("v{}", self.next_view);
                self.next_view += 1;
                self.views.push(View {
                    id: id.clone(),
                    tab,
                    hwnd,
                    rect,
                    scale: scale.filter(|s| *s > 0.0).unwrap_or(1.0),
                    zoom: 1.0,
                    visible,
                    crashed: false,
                    dirty: true,
                    sig: (false, 0, 0, 0),
                    last_render: None,
                    hidden_since: Instant::now(),
                    sent: None,
                    hover: None,
                    muted: false,
                    pinned: false,
                    idle_after: None,
                    max_pending: 0,
                    meta_sig: None,
                    favicon: None,
                    theme_color: None,
                    find: None,
                    next_css: 1,
                });
                Ok(json!({ "view": id }))
            }
            Call::Navigate { view, url } => {
                let (v, i) = self.find(&view)?;
                self.views[v].crashed = false;
                self.app.load(i, normalize_url(&url), true);
                Ok(json!({}))
            }
            Call::GoBack { view } => self.go(&view, -1),
            Call::GoForward { view } => self.go(&view, 1),
            Call::Reload { view } => self.go(&view, 0),
            Call::Stop { view } => {
                let (_, i) = self.find(&view)?;
                // ponytail: the pending URL stays in history (as Chromium shows it); restore
                // the previous entry if embedders want the old URL back.
                if let Some(r) = self.app.tabs[i].doc_req.take() {
                    self.app.doc_reqs.remove(&r);
                }
                let id = self.app.tabs[i].id;
                self.app.forget_handlers(id);
                Ok(json!({}))
            }
            Call::SetRect { view, rect, scale } => {
                let (v, _) = self.find(&view)?;
                let w = &mut self.views[v];
                w.rect = rect;
                if let Some(s) = scale.filter(|s| *s > 0.0) {
                    w.scale = s;
                }
                w.dirty = true;
                if w.hwnd != 0 {
                    win::set_rect(w.hwnd, rect);
                }
                Ok(json!({}))
            }
            Call::SetVisible { view, visible } => {
                let (v, i) = self.find(&view)?;
                let w = &mut self.views[v];
                w.visible = visible;
                if w.hwnd != 0 {
                    win::set_visible(w.hwnd, visible);
                }
                if visible {
                    w.dirty = true;
                    if matches!(self.app.tabs[i].state, State::Asleep(_)) {
                        let _ = self.revive(v);
                    }
                } else {
                    w.hidden_since = Instant::now();
                    win::forget_frame(w.hwnd);
                }
                Ok(json!({}))
            }
            Call::Focus { view } => {
                let (v, _) = self.find(&view)?;
                win::focus(self.views[v].hwnd);
                Ok(json!({}))
            }
            Call::CloseView { view } => {
                let (v, i) = self.find(&view)?;
                win::destroy(self.views[v].hwnd);
                let tab = self.views[v].tab;
                self.app.drop_tab(i);
                self.views.remove(v);
                self.forget_tab(tab);
                Ok(json!({}))
            }
            Call::HibernateView { view } => {
                let (v, _) = self.find(&view)?;
                let (ms, bytes) = self.hibernate(v, "requested")?;
                Ok(json!({ "ms": ms, "bytes": bytes }))
            }
            Call::ReviveView { view } => {
                let (v, _) = self.find(&view)?;
                let ms = self.revive(v)?;
                Ok(json!({ "ms": ms }))
            }
            Call::CaptureView { view, path } => {
                let (v, i) = self.find_doc(&view)?;
                let (w, h) = (self.views[v].rect.width, self.views[v].rect.height);
                if w <= 0 || h <= 0 {
                    return Err("view has an empty rect".into());
                }
                let t0 = Instant::now();
                let px = self.app.render_tab(i, w as u32, h as u32, self.views[v].eff_scale());
                let render_ms = t0.elapsed().as_secs_f64() * 1000.0;
                let png = encode_png(w as u32, h as u32, &px)?;
                let mut r = json!({ "width": w, "height": h, "render_ms": render_ms });
                match path {
                    Some(p) => {
                        std::fs::write(&p, &png).map_err(|e| format!("{p}: {e}"))?;
                        r["path"] = json!(p);
                    }
                    None => {
                        use base64::Engine;
                        r["png_base64"] = json!(base64::engine::general_purpose::STANDARD.encode(&png));
                    }
                }
                Ok(r)
            }
            Call::GetState { view } => {
                let mut out = Vec::new();
                for v in 0..self.views.len() {
                    if view.as_deref().is_none_or(|id| id == self.views[v].id) {
                        out.extend(self.state(v));
                    }
                }
                if view.is_some() && out.is_empty() {
                    return Err(format!("no view {}", view.unwrap()));
                }
                Ok(json!({ "views": out }))
            }
            Call::Shutdown {} => {
                self.quit = true;
                Ok(json!({}))
            }

            // ---- page control
            Call::ExecuteJavascript { view, code, await_promise } => {
                let (v, i) = self.find_doc(&view)?;
                let code = format!("__sarko_embed('x', [{{id}}, {}, {await_promise}])", serde_json::to_string(&code).unwrap_or_default());
                match self.run_js(v, i, &code)? {
                    (_, Some(res)) => res.map(|value| json!({ "value": value })),
                    (eid, None) => {
                        let tab = self.app.tabs[i].id;
                        self.execs.insert(eid, Exec { req: req_id, tab, doc: hooks::doc_gen(tab) });
                        self.deferred = true;
                        Ok(Value::Null)
                    }
                }
            }
            Call::CheckBeforeUnload { view } => {
                let (v, i) = self.find_doc(&view)?;
                match self.run_js(v, i, "__sarko_embed('x', [{id}, \"__sarko_embed('beforeunload')\", false])")? {
                    (_, Some(res)) => Ok(json!({ "prevented": res?.as_bool().unwrap_or(false) })),
                    (_, None) => Ok(json!({ "prevented": false })),
                }
            }
            Call::InsertCss { view, css } => {
                let (v, i) = self.find_doc(&view)?;
                let key = format!("css{}", self.views[v].next_css);
                self.views[v].next_css += 1;
                page::insert_css(&self.app.tabs[i], &key, &css)?;
                self.views[v].dirty = true;
                Ok(json!({ "key": key }))
            }
            Call::RemoveCss { view, key } => {
                let (v, i) = self.find_doc(&view)?;
                let removed = page::remove_css(&self.app.tabs[i], &key)?;
                self.views[v].dirty = true;
                Ok(json!({ "removed": removed }))
            }
            Call::SetZoom { view, factor } => {
                let (v, _) = self.find(&view)?;
                if !(factor.is_finite() && factor > 0.0) {
                    return Err("zoom factor must be positive".into());
                }
                self.views[v].zoom = factor.clamp(0.25, 5.0);
                self.views[v].dirty = true;
                Ok(json!({ "factor": self.views[v].zoom }))
            }
            Call::GetZoom { view } => {
                let (v, _) = self.find(&view)?;
                Ok(json!({ "factor": self.views[v].zoom }))
            }
            Call::SetUserAgent { view, user_agent } => {
                let ua = (!user_agent.is_empty()).then_some(user_agent);
                match view {
                    Some(view) => {
                        let (v, _) = self.find(&view)?;
                        let tab = self.views[v].tab;
                        hooks::set_cfg(tab, |c| c.user_agent = ua.clone());
                        self.net.headers.write().unwrap().entry(tab).or_default().user_agent = ua;
                    }
                    None => {
                        net::set_user_agent(ua.as_deref().unwrap_or(""));
                        hooks::set_profile_ua(ua);
                    }
                }
                Ok(json!({}))
            }
            Call::SetExtraHeaders { view, headers } => {
                let tab = match view {
                    Some(view) => self.views[self.find(&view)?.0].tab,
                    None => 0,
                };
                self.net.headers.write().unwrap().entry(tab).or_default().extra = headers;
                Ok(json!({}))
            }
            Call::FindInPage { view, text, match_case, forward, new_session } => {
                let (v, i) = self.find_doc(&view)?;
                let same = self.views[v].find.as_ref().is_some_and(|f| f.text == text && f.match_case == match_case);
                if same && !new_session {
                    let f = self.views[v].find.as_mut().unwrap();
                    if f.count > 0 {
                        f.active = if forward { (f.active + 1) % f.count } else { (f.active + f.count - 1) % f.count };
                    }
                } else {
                    let count = page::find(&self.app.tabs[i], &text, match_case)?;
                    let active = if forward || count == 0 { 0 } else { count - 1 };
                    self.views[v].find = Some(Find { text, match_case, count, active });
                }
                let (count, active) = self.views[v].find.as_ref().map_or((0, 0), |f| (f.count, f.active));
                if count > 0 {
                    if let Some((y, h)) = page::find_select(&self.app.tabs[i], active)? {
                        self.scroll_into_view(v, i, y, h);
                    }
                }
                self.views[v].dirty = true;
                Ok(json!({ "matches": count, "active_match_ordinal": if count > 0 { active + 1 } else { 0 } }))
            }
            Call::StopFindInPage { view } => {
                let (v, i) = self.find_doc(&view)?;
                page::stop_find(&self.app.tabs[i])?;
                self.views[v].find = None;
                self.views[v].dirty = true;
                Ok(json!({}))
            }
            Call::GetHtml { view } => {
                let (_, i) = self.find_doc(&view)?;
                Ok(json!({ "html": page::html(&self.app.tabs[i])? }))
            }
            Call::GetText { view } => {
                let (_, i) = self.find_doc(&view)?;
                Ok(json!({ "text": page::text(&self.app.tabs[i])? }))
            }
            Call::QuerySelector { view, selector, all } => {
                let (_, i) = self.find_doc(&view)?;
                page::query(&self.app.tabs[i], &selector, all)
            }
            Call::ScrollTo { view, y, selector } => {
                let (v, i) = self.find_doc(&view)?;
                let target = match (y, selector) {
                    (Some(y), _) => y,
                    (None, Some(sel)) => page::element_y(&self.app.tabs[i], &sel)?.ok_or_else(|| format!("no element matches '{sel}'"))?,
                    (None, None) => return Err("scroll_to needs y or selector".into()),
                };
                let cur = self.app.tabs[i].root().map_or(0.0, |r| r.scroll);
                let vh = self.views[v].rect.height as f64 / self.views[v].eff_scale() as f64;
                self.app.scroll_tab(i, target - cur, vh);
                self.views[v].dirty = true;
                Ok(json!({ "scroll_y": self.app.tabs[i].root().map_or(0.0, |r| r.scroll) }))
            }

            // ---- preload and IPC
            Call::SetPreload { view, preload, trusted } => {
                let (v, _) = self.find(&view)?;
                hooks::set_cfg(self.views[v].tab, |c| {
                    c.preload = preload;
                    if let Some(t) = trusted {
                        c.trusted = t;
                    }
                });
                Ok(json!({}))
            }
            Call::IpcSend { view, channel, args } => {
                let (_, i) = self.find(&view)?;
                self.deliver(i, "ipc", json!([channel, args]));
                Ok(json!({}))
            }
            Call::IpcReply { view, invoke_id, ok, value, error } => {
                let (_, i) = self.find(&view)?;
                let payload = if ok { value } else { json!(error.unwrap_or_else(|| "error".into())) };
                self.deliver(i, "settle", json!([invoke_id, ok, payload]));
                Ok(json!({}))
            }
            Call::PermissionDecision { view, id, granted, data } => {
                let (_, i) = self.find(&view)?;
                self.deliver(i, "settle", json!([id, true, { "granted": granted, "data": data }]));
                Ok(json!({}))
            }

            // ---- network
            Call::SetRequestFilter { rules, intercept, intercept_types } => {
                let parsed = netctl::Rules::parse(&rules);
                let count = parsed.count;
                *self.net.rules.write().unwrap() = parsed;
                *self.net.intercept.write().unwrap() = intercept.then_some(intercept_types);
                Ok(json!({ "rules": count }))
            }
            Call::RequestDecision { id, action, url, headers } => {
                if !matches!(action.as_str(), "allow" | "block" | "cancel" | "redirect") {
                    return Err(format!("unknown action '{action}' (allow, block, redirect)"));
                }
                if action == "redirect" && url.is_none() {
                    return Err("redirect needs url".into());
                }
                if !self.net.answer(id, Answer::Decision { action, url, headers }) {
                    return Err(format!("no request {id} is waiting (answered already or timed out)"));
                }
                Ok(json!({}))
            }
            Call::RegisterProtocol { scheme } => {
                let s = scheme.trim_end_matches(':').to_ascii_lowercase();
                let valid = s.chars().next().is_some_and(|c| c.is_ascii_lowercase()) && s.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c));
                if !valid || ["http", "https", "file", "about", "data", "ws", "wss", "javascript"].contains(&s.as_str()) {
                    return Err(format!("cannot register scheme '{scheme}'"));
                }
                let mut schemes = self.net.schemes.write().unwrap();
                if !schemes.contains(&s) {
                    schemes.push(s);
                }
                hooks::set_schemes(schemes.clone());
                Ok(json!({}))
            }
            Call::UnregisterProtocol { scheme } => {
                let s = scheme.trim_end_matches(':').to_ascii_lowercase();
                let mut schemes = self.net.schemes.write().unwrap();
                schemes.retain(|x| *x != s);
                hooks::set_schemes(schemes.clone());
                Ok(json!({}))
            }
            Call::ProtocolResponse { id, status, mime, body, body_base64, path, error } => {
                let res = match (error, body, body_base64, path) {
                    (Some(e), ..) => Err(e),
                    (None, Some(b), _, _) => Ok((b.into_bytes(), None)),
                    (None, None, Some(b), _) => {
                        use base64::Engine;
                        base64::engine::general_purpose::STANDARD.decode(b).map(|b| (b, None)).map_err(|e| format!("body_base64: {e}"))
                    }
                    (None, None, None, Some(p)) => std::fs::read(&p).map(|b| (b, Some(mime_for(&p)))).map_err(|e| format!("{p}: {e}")),
                    (None, None, None, None) => Ok((Vec::new(), None)),
                };
                // The response URL is filled in by the Fetcher thread from the request.
                let res = res.map(|(body, guessed)| net::Response { url: String::new(), status, content_type: mime.or(guessed.map(String::from)).unwrap_or_else(|| "text/html".into()), body, headers: Vec::new() });
                if !self.net.answer(id, Answer::Protocol(res)) {
                    return Err(format!("no protocol request {id} is waiting (timed out?)"));
                }
                Ok(json!({}))
            }
            Call::SetProxy { proxy } => {
                net::set_proxy(proxy.as_deref().filter(|p| !p.is_empty()))?;
                Ok(json!({ "proxy": net::proxy() }))
            }
            Call::GetCookies { url } => {
                let list: Vec<Value> = net::cookies(url.as_deref())
                    .into_iter()
                    .map(|c| json!({ "name": c.name, "value": c.value, "domain": c.domain, "host_only": c.host_only, "path": c.path, "secure": c.secure, "http_only": c.http_only, "expires": c.expires, "same_site": format!("{:?}", c.same_site).to_ascii_lowercase() }))
                    .collect();
                Ok(json!({ "cookies": list }))
            }
            Call::SetCookie { url, cookie } => {
                net::set_cookie(&url, &cookie)?;
                self.save_cookies();
                Ok(json!({}))
            }
            Call::RemoveCookies { url, name } => {
                let removed = net::remove_cookies(url.as_deref(), name.as_deref());
                self.save_cookies();
                Ok(json!({ "removed": removed }))
            }

            // ---- lifecycle
            Call::DownloadDecision { id, path } => {
                if !self.net.answer(id, Answer::Download(path)) {
                    return Err(format!("no download {id} is waiting for a decision"));
                }
                Ok(json!({}))
            }
            Call::DownloadUrl { view, url } => {
                let tab = match view {
                    Some(view) => self.views[self.find(&view)?.0].tab,
                    None => 0,
                };
                if self.protocol < 2 {
                    return Err("downloads need protocol 2".into());
                }
                let req = self.app.next_req;
                self.app.next_req += 1;
                self.app.fetcher.start_kind(tab, req, normalize_url(&url), "download");
                Ok(json!({}))
            }
            Call::CancelDownload { id } => Ok(json!({ "cancelled": self.net.cancel_download(id) })),
            Call::GetMemory { view } => {
                let mut out = Vec::new();
                for v in &self.views {
                    if view.as_deref().is_some_and(|id| id != v.id) {
                        continue;
                    }
                    let Some(i) = self.app.tab_index(v.tab) else { continue };
                    let t = &self.app.tabs[i];
                    out.push(json!({ "view": v.id, "arena_bytes": t.arena().map_or(0, |a| a.used()), "js_heap_bytes": page::js_heap(t), "hibernated": matches!(t.state, State::Asleep(_)) }));
                }
                if view.is_some() && out.is_empty() {
                    return Err(format!("no view {}", view.unwrap()));
                }
                let (working_set, private) = process_memory();
                Ok(json!({ "views": out, "process": { "working_set_bytes": working_set, "private_bytes": private } }))
            }
            Call::SetHibernation { view, policy, idle_secs } => {
                let (v, _) = self.find(&view)?;
                match policy.as_str() {
                    "auto" => self.views[v].pinned = false,
                    "never" => self.views[v].pinned = true,
                    "now" => {
                        let (ms, bytes) = self.hibernate(v, "requested")?;
                        return Ok(json!({ "ms": ms, "bytes": bytes }));
                    }
                    p => return Err(format!("unknown policy '{p}' (auto, never, now)")),
                }
                if let Some(s) = idle_secs {
                    self.views[v].idle_after = Some(Duration::from_secs(s));
                }
                Ok(json!({}))
            }
            Call::SetAudioMuted { view, muted } => {
                let (v, _) = self.find(&view)?;
                self.views[v].muted = muted;
                Ok(json!({}))
            }
        }
    }

    /// Evaluate host code in view `v`'s page; `{id}` in `code` is replaced by a fresh
    /// execute id. Returns the id and the result if the page answered synchronously.
    fn run_js(&mut self, v: usize, i: usize, code: &str) -> Result<(u64, Option<Result<Value, String>>), String> {
        let eid = self.next_exec;
        self.next_exec += 1;
        let code = code.replacen("{id}", &eid.to_string(), 1);
        self.current_exec = Some(eid);
        let t0 = Instant::now();
        let r = page::eval(&self.app.tabs[i], &code);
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
        let code = format!("__sarko_embed({}, {payload})", json!(kind));
        let tab = &self.app.tabs[i];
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
        let cur = self.app.tabs[i].root().map_or(0.0, |r| r.scroll);
        if y < cur || y + h > cur + vh {
            self.app.scroll_tab(i, y - vh / 3.0 - cur, vh);
        }
    }

    /// History step: -1 back, 1 forward, 0 reload.
    fn go(&mut self, view: &str, step: isize) -> Result<Value, String> {
        let (v, i) = self.find(view)?;
        let tab = &mut self.app.tabs[i];
        let to = tab.hist as isize + step;
        if to < 0 || to as usize >= tab.history.len() {
            return Err(if step < 0 { "cannot go back" } else { "cannot go forward" }.into());
        }
        tab.hist = to as usize;
        let url = tab.url().to_string();
        self.views[v].crashed = false;
        self.app.load(i, url, false);
        Ok(json!({}))
    }

    fn hibernate(&mut self, v: usize, reason: &str) -> Result<(f64, usize), String> {
        let i = self.app.tab_index(self.views[v].tab).ok_or("no tab")?;
        let (ms, bytes) = self.app.sleep(i)?;
        self.events.push(Event::Hibernated { view: self.views[v].id.clone(), ms, bytes, reason: reason.into() });
        Ok((ms, bytes))
    }

    fn revive(&mut self, v: usize) -> Result<f64, String> {
        let i = self.app.tab_index(self.views[v].tab).ok_or("no tab")?;
        if !matches!(self.app.tabs[i].state, State::Asleep(_)) {
            return Err("view is not hibernated".into());
        }
        self.views[v].dirty = true;
        match self.app.wake(i) {
            Ok(ms) => {
                self.events.push(Event::Revived { view: self.views[v].id.clone(), ms });
                for code in self.queued.remove(&self.views[v].tab).unwrap_or_default() {
                    let _ = page::eval(&self.app.tabs[i], &code);
                }
                Ok(ms)
            }
            Err(e) => {
                let url = self.app.tabs[i].url().to_string();
                self.app.load(i, url, false);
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
        if let Some(i) = self.app.tab_index(view.tab) {
            let id = self.app.tabs[i].id;
            self.app.forget_handlers(id);
            self.app.doc_reqs.retain(|_, t| *t != id);
            let tab = &mut self.app.tabs[i];
            tab.doc_req = None;
            if let State::Asleep(h) = std::mem::replace(&mut tab.state, State::Blank) {
                let p = self.app.snap_path(h.slot());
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
        self.queued.remove(&tab);
    }

    pub fn state(&self, v: usize) -> Option<ViewState> {
        let view = &self.views[v];
        let i = self.app.tab_index(view.tab)?;
        let t = &self.app.tabs[i];
        let loading = self.app.tab_loading(i);
        let progress = if t.doc_req.is_some() {
            0.1
        } else if loading && view.max_pending > 0 {
            let p = 0.1 + 0.9 * (1.0 - t.pending as f32 / view.max_pending as f32);
            (p * 20.0).round() / 20.0
        } else if loading {
            0.5
        } else {
            1.0
        };
        Some(ViewState {
            view: view.id.clone(),
            url: t.url().to_string(),
            title: t.title.clone(),
            loading,
            can_go_back: t.hist > 0,
            can_go_forward: t.hist + 1 < t.history.len(),
            hibernated: matches!(t.state, State::Asleep(_)),
            crashed: view.crashed,
            visible: view.visible,
            arena_bytes: t.arena().map_or(0, |a| a.used()),
            progress,
            zoom: view.zoom,
            favicon: view.favicon.clone(),
            theme_color: view.theme_color.clone(),
            audible: false,
            muted: view.muted,
            hibernation: if view.pinned { "never" } else { "auto" }.into(),
        })
    }

    /// Input the OS delivered to a view's window.
    pub fn on_input(&mut self, input: Input) {
        let hwnd = match &input {
            Input::Move { hwnd, .. } | Input::Leave { hwnd } | Input::Down { hwnd, .. } | Input::Wheel { hwnd, .. } | Input::Key { hwnd, .. } | Input::Destroyed { hwnd } => *hwnd,
        };
        let Some(v) = self.views.iter().position(|w| w.hwnd == hwnd) else { return };
        let Some(i) = self.app.tab_index(self.views[v].tab) else { return };
        let id = self.views[v].id.clone();
        let scale = self.views[v].eff_scale();
        if matches!(input, Input::Down { .. } | Input::Wheel { .. } | Input::Key { .. }) && matches!(self.app.tabs[i].state, State::Asleep(_)) {
            let _ = self.revive(v);
        }
        match input {
            Input::Destroyed { .. } => self.views[v].hwnd = 0, // parent died; capture still works
            Input::Move { x, y, .. } => {
                let link = self.app.tab_link_at(i, x as f32, y as f32, scale).map(|l| l.0);
                self.set_hover(v, link);
            }
            Input::Leave { .. } => self.set_hover(v, None),
            Input::Down { x, y, button, ctrl, shift, .. } => {
                // A plain left click goes to the page's JS first; it may navigate or cancel.
                if button == 0 && !ctrl && !shift {
                    self.views[v].dirty = true;
                    let t0 = Instant::now();
                    let r = self.app.tab_js_click(i, x as f32, y as f32, scale);
                    self.note_busy(v, t0);
                    match r {
                        (Some(url), _) => return self.app.load(i, url, true),
                        (None, true) => return,
                        (None, false) => {}
                    }
                }
                if let Some((url, blank)) = self.app.tab_link_at(i, x as f32, y as f32, scale) {
                    if blank || button == 1 || ctrl || shift {
                        let disposition = if shift { "new_window" } else if button == 1 || ctrl { "background_tab" } else { "foreground_tab" };
                        self.events.push(Event::NavigationRequested { view: id, url, disposition: disposition.into() });
                    } else {
                        self.app.load(i, url, true);
                    }
                }
            }
            Input::Wheel { delta, .. } => {
                let vh = self.views[v].rect.height as f64 / scale as f64;
                if self.app.scroll_tab(i, -(delta as f64) / 120.0 * 100.0, vh) {
                    self.views[v].dirty = true;
                }
            }
            Input::Key { vk, ctrl, shift, alt, .. } => {
                let vh = self.views[v].rect.height as f64 / scale as f64;
                let plain = !ctrl && !alt;
                let scroll = match vk {
                    0x28 if plain => Some(40.0),       // down
                    0x26 if plain => Some(-40.0),      // up
                    0x22 | 0x20 if plain => Some(vh * 0.9), // page down, space
                    0x21 if plain => Some(-vh * 0.9),  // page up
                    0x24 if plain => Some(-1e9),       // home
                    0x23 if plain => Some(1e9),        // end
                    _ => None,
                };
                let handled = if let Some(dy) = scroll {
                    if self.app.scroll_tab(i, dy, vh) {
                        self.views[v].dirty = true;
                    }
                    true
                } else {
                    match vk {
                        0x25 if alt && !ctrl => self.go(&id, -1).is_ok(), // alt+left
                        0x27 if alt && !ctrl => self.go(&id, 1).is_ok(),  // alt+right
                        0x74 if !alt => self.go(&id, 0).is_ok(),           // F5
                        _ => false,
                    }
                };
                if !handled {
                    self.events.push(Event::UnhandledKey { view: id, key: vk, ctrl, shift, alt });
                }
            }
        }
    }

    fn set_hover(&mut self, v: usize, link: Option<String>) {
        let view = &mut self.views[v];
        if link != view.hover {
            win::set_hand_cursor(view.hwnd, link.is_some());
            view.hover = link.clone();
            self.events.push(Event::LinkHover { view: view.id.clone(), url: link });
        }
    }

    fn sig(&self, i: usize) -> (bool, usize, usize, u8) {
        let t = &self.app.tabs[i];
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
            let Some(i) = self.app.tab_index(self.views[v].tab) else { continue };
            let view = &self.views[v];
            let idle = !view.pinned && !view.visible && view.hidden_since.elapsed() >= view.idle_after.unwrap_or(self.idle_after);
            if idle && matches!(self.app.tabs[i].state, State::Live(_)) && !self.app.tab_loading(i) {
                let _ = self.hibernate(v, "idle");
            }
        }
        let mut v = 0;
        while v < self.views.len() {
            if let Some(i) = self.app.tab_index(self.views[v].tab) {
                let sig = self.sig(i);
                if sig != self.views[v].sig {
                    self.views[v].dirty = true;
                    self.views[v].sig = sig;
                }
                let view = &self.views[v];
                let throttled = self.app.tab_loading(i) && view.last_render.is_some_and(|t| t.elapsed() < LOADING_FRAME);
                let live = matches!(self.app.tabs[i].state, State::Live(_));
                if view.dirty && view.visible && view.hwnd != 0 && live && !throttled && view.rect.width > 0 && view.rect.height > 0 {
                    let (w, h, scale, hwnd) = (view.rect.width as u32, view.rect.height as u32, view.eff_scale(), view.hwnd);
                    let t0 = Instant::now();
                    match catch_unwind(AssertUnwindSafe(|| self.app.render_tab(i, w, h, scale))) {
                        Ok(px) => {
                            win::present(hwnd, w, h, px);
                            self.note_busy(v, t0);
                            // Rendering allocates in the arena; do not count that as a change.
                            let sig = self.sig(i);
                            let view = &mut self.views[v];
                            view.dirty = false;
                            view.last_render = Some(Instant::now());
                            view.sig = sig;
                        }
                        Err(p) => self.crash(v, &panic_text(p)),
                    }
                }
            }
            v += 1;
        }
        // Documents queue fetches while they are built and rendered; start them so that
        // `loading` is reported truthfully.
        self.pump();
        self.emit_states();
        if self.cookies_saved.elapsed() >= COOKIE_SAVE {
            self.save_cookies();
        }
    }

    fn pump(&mut self) {
        // tick_js runs page timers and follows script navigations (all tabs).
        if let Err(p) = catch_unwind(AssertUnwindSafe(|| {
            self.app.pump_network();
            self.app.tick_js();
        })) {
            // ponytail: the failing tab is unknown here; attribute it when pump_network
            // reports per-tab progress.
            eprintln!("sarko-host: panic while delivering network data: {}", panic_text(p));
        }
        self.drain_net();
        self.drain_page();
        self.expire_execs();
    }

    /// Page -> host messages (console, errors, bootstrap channel).
    fn drain_page(&mut self) {
        for (tab, msg) in hooks::take() {
            let Some(view) = self.view_of(tab) else { continue };
            match msg {
                PageMsg::Console { level, text } => self.events.push(Event::ConsoleMessage { view, level: ["log", "warn", "error"][level.clamp(0, 2) as usize].into(), message: text }),
                PageMsg::Error(message) => self.events.push(Event::PageError { view, message }),
                PageMsg::Channel { kind, payload } => {
                    if let Ok(a) = serde_json::from_str::<Vec<Value>>(&payload) {
                        self.on_channel(tab, view, kind, a);
                    }
                }
            }
        }
    }

    fn on_channel(&mut self, tab: u64, view: String, kind: char, a: Vec<Value>) {
        let Some(i) = self.app.tab_index(tab) else { return };
        let s = |k: usize| a.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let n = |k: usize| a.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
        let url = self.app.tabs[i].url().to_string();
        match kind {
            'c' => self.events.push(Event::ConsoleMessage { view, level: ["log", "warn", "error"][n(0).min(2) as usize].into(), message: s(1) }),
            'r' => {
                let res = if a.get(1) == Some(&Value::Bool(true)) { serde_json::from_str(&s(2)).map_err(|e| e.to_string()) } else { Err(s(2)) };
                let id = n(0);
                if self.current_exec == Some(id) {
                    self.immediate = Some(res);
                } else if let Some(e) = self.execs.remove(&id) {
                    if e.tab == tab {
                        self.late.push(match res {
                            Ok(value) => Response::ok(e.req, json!({ "value": value })),
                            Err(err) => Response::err(e.req, err),
                        });
                    } else {
                        self.execs.insert(id, e);
                    }
                }
            }
            'i' | 'v' => {
                // ponytail: messages need both the bootstrap nonce and an allowed origin; an
                // isolated preload world would remove the shared-context gap entirely.
                if !hooks::allowed(tab, &url) {
                    if kind == 'v' {
                        self.deliver(i, "settle", json!([n(0), false, "IPC is not allowed for this page"]));
                    }
                    return;
                }
                let (invoke_id, k) = if kind == 'v' { (Some(n(0)), 1) } else { (None, 0) };
                let args = a.get(k + 1).and_then(|v| v.as_array()).cloned().unwrap_or_default();
                self.events.push(Event::IpcMessage { view, channel: s(k), args, invoke_id });
            }
            'p' => self.events.push(Event::PermissionRequest { view, id: n(0), permission: s(1), origin: origin_of(&url) }),
            'n' => {
                let opt = |k: usize| a.get(k).and_then(|v| v.as_str()).map(String::from);
                self.events.push(Event::Notification { view, title: s(0), body: s(1), icon: opt(2), tag: opt(3) });
            }
            'o' => {
                let disposition = if s(2).is_empty() { "foreground_tab" } else { "new_window" };
                self.events.push(Event::NavigationRequested { view, url: s(0), disposition: disposition.into() });
            }
            _ => {}
        }
    }

    /// Events from request worker threads.
    fn drain_net(&mut self) {
        for e in self.net.take() {
            let ev = match e {
                NetEvent::Request { id, tab, url, method, kind, initiator } => Event::Request { id, view: self.view_of(tab), url, method, resource_type: kind, initiator },
                NetEvent::Protocol { id, tab, url, method } => Event::ProtocolRequest { id, view: self.view_of(tab), url, method },
                NetEvent::LoadFailed { tab, url, error } => match self.view_of(tab) {
                    Some(view) => Event::LoadFailed { view, url, error },
                    None => continue,
                },
                NetEvent::DownloadStarted { id, tab, req, url, filename, mime, total } => {
                    self.download_navigation(tab, req);
                    Event::DownloadStarted { id, view: self.view_of(tab), url, filename, mime, total }
                }
                NetEvent::DownloadProgress { id, received, total } => Event::DownloadProgress { id, received, total },
                NetEvent::DownloadDone { id, state, path, error } => Event::DownloadDone { id, state: state.into(), path, error },
            };
            self.events.push(ev);
        }
    }

    /// A navigation turned out to be a download: the view keeps its current page.
    fn download_navigation(&mut self, tab: u64, req: u32) {
        let Some(i) = self.app.tab_index(tab) else { return };
        if self.app.tabs[i].doc_req != Some(req) {
            return;
        }
        self.app.tabs[i].doc_req = None;
        self.app.doc_reqs.remove(&req);
        let t = &mut self.app.tabs[i];
        // load() pushed the download URL as a history entry; drop it again.
        if matches!(t.state, State::Live(_)) && t.hist > 0 {
            t.history.remove(t.hist);
            t.hist -= 1;
        }
        self.app.refresh_title(i);
    }

    /// Fail awaited execute_javascript requests whose page went away.
    fn expire_execs(&mut self) {
        let gone: Vec<u64> = self
            .execs
            .iter()
            .filter(|(_, e)| self.app.tab_index(e.tab).is_none() || hooks::doc_gen(e.tab) != e.doc || self.views.iter().any(|v| v.tab == e.tab && v.crashed))
            .map(|(k, _)| *k)
            .collect();
        for k in gone {
            let e = self.execs.remove(&k).unwrap();
            self.late.push(Response::err(e.req, "the page navigated away or was closed before the script finished"));
        }
    }

    /// Queue a view_state event for every view whose state changed since the last one.
    fn emit_states(&mut self) {
        for v in 0..self.views.len() {
            if let Some(i) = self.app.tab_index(self.views[v].tab) {
                let t = &self.app.tabs[i];
                let view = &mut self.views[v];
                view.max_pending = if t.doc_req.is_some() { 0 } else { view.max_pending.max(t.pending) };
                let sig = self.sig(i);
                if self.views[v].meta_sig != Some(sig) && !self.app.tab_loading(i) {
                    let (favicon, theme) = page::meta(&self.app.tabs[i]);
                    let view = &mut self.views[v];
                    view.meta_sig = Some(sig);
                    if !matches!(self.app.tabs[i].state, State::Asleep(_)) {
                        view.favicon = favicon;
                        view.theme_color = theme;
                    }
                }
            }
            let st = self.state(v);
            if st.is_some() && st != self.views[v].sent {
                self.views[v].sent = st.clone();
                self.events.push(Event::ViewState(st.unwrap()));
            }
        }
    }

    fn save_cookies(&mut self) {
        self.cookies_saved = Instant::now();
        let _ = std::fs::write(self.dir.join("cookies.txt"), net::save_cookies());
    }

    /// Close every view and delete its snapshot.
    pub fn shutdown(&mut self) {
        while let Some(v) = self.views.pop() {
            win::destroy(v.hwnd);
            if let Some(i) = self.app.tab_index(v.tab) {
                self.app.drop_tab(i);
            }
            self.forget_tab(v.tab);
        }
        for (_, e) in std::mem::take(&mut self.execs) {
            self.late.push(Response::err(e.req, "host shut down"));
        }
        self.save_cookies();
    }
}

fn jsdom_now_bits() -> u64 {
    crate::jsdom::now_ms().to_bits()
}
