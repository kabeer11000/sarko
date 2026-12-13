//! Embedding host: drives the tab engine for an embedder (Panes, the JS test embedder)
//! over the protocol in `protocol`. One `Host` holds many views; each view is one engine
//! tab plus one child window (`win`). Spec: tasks/embed-protocol.md.

pub mod protocol;
pub mod win;

use crate::arena::Arena;
use crate::engine::*;
use crate::{common, net};
use anyrender::render_to_buffer;
use anyrender_vello_cpu::VelloCpuImageRenderer;
use blitz_dom::{local_name, BaseDocument};
use blitz_traits::shell::{ColorScheme, Viewport};
use protocol::*;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use win::{Hwnd, Input};

/// Background of a view that has no document yet.
const BLANK: u32 = 0xf3f4f8;
/// While a page is still loading, re-render it at most this often.
// ponytail: CPU raster on the host thread; a render thread (or render.rs on the GPU) when
// pages get heavy enough that this throttle shows.
const LOADING_FRAME: Duration = Duration::from_millis(250);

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
                for (px, c) in out.iter_mut().zip(rgba.chunks_exact(4)) {
                    *px = (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32;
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

pub struct View {
    pub id: String,
    pub tab: u64,
    pub hwnd: Hwnd,
    pub rect: Rect,
    pub scale: f32,
    pub visible: bool,
    pub crashed: bool,
    dirty: bool,
    sig: (bool, usize, usize, u8),
    last_render: Option<Instant>,
    hidden_since: Instant,
    sent: Option<ViewState>,
    hover: Option<String>,
}

pub struct Host {
    pub app: App,
    pub views: Vec<View>,
    pub profile: String,
    /// Hidden, idle views hibernate after this long.
    pub idle_after: Duration,
    pub quit: bool,
    next_view: u64,
    events: Vec<Event>,
    handshake: bool,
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
        if !foldhash::set_global_seed(profile_seed(&dir)) {
            return Err("hash seed already set (Host::new called twice?)".into());
        }
        let files = common::pack::map();
        let statics = prewarm(&files);
        let app = App {
            tabs: Vec::new(),
            active: 0,
            next_tab: 1,
            next_req: 1,
            fetcher: net::Fetcher::new(),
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
            dir,
            idle_after,
            exiting: false,
        };
        Ok(Host { app, views: Vec::new(), profile, idle_after, quit: false, next_view: 1, events: Vec::new(), handshake: false, _statics: statics, _lock: lock })
    }

    pub fn hello(&self) -> Event {
        Event::Hello { protocol: PROTOCOL, version: env!("CARGO_PKG_VERSION").into(), pid: std::process::id(), profile: self.profile.clone() }
    }

    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    /// Something is in flight: poll the network often.
    pub fn busy(&self) -> bool {
        (0..self.app.tabs.len()).any(|i| self.app.tab_loading(i)) || self.views.iter().any(|v| v.dirty && v.visible)
    }

    /// Handle one request frame. Every request gets exactly one response.
    pub fn handle(&mut self, frame: &[u8]) -> Response {
        let req = match parse_request(frame) {
            Ok(r) => r,
            Err((id, e)) => return Response::err(id.unwrap_or(0), e),
        };
        let view = req.call.view().map(String::from);
        let res = catch_unwind(AssertUnwindSafe(|| self.call(req.call)));
        // State changes a request caused go out before its response.
        self.pump();
        self.emit_states();
        match res {
            Ok(Ok(v)) => Response::ok(req.id, v),
            Ok(Err(e)) => Response::err(req.id, e),
            Err(p) => {
                let reason = panic_text(p);
                if let Some(v) = view.and_then(|v| self.views.iter().position(|x| x.id == v)) {
                    self.crash(v, &reason);
                }
                Response::err(req.id, format!("crashed: {reason}"))
            }
        }
    }

    fn find(&self, view: &str) -> Result<(usize, usize), String> {
        let v = self.views.iter().position(|x| x.id == view).ok_or_else(|| format!("no view {view}"))?;
        let i = self.app.tab_index(self.views[v].tab).ok_or_else(|| format!("view {view} has no tab"))?;
        Ok((v, i))
    }

    fn call(&mut self, call: Call) -> Result<Value, String> {
        if !self.handshake && !matches!(call, Call::Hello { .. }) {
            return Err("handshake required: send hello first".into());
        }
        match call {
            Call::Hello { protocol } => {
                if protocol != PROTOCOL {
                    return Err(format!("protocol {protocol} not supported (host speaks {PROTOCOL})"));
                }
                self.handshake = true;
                Ok(json!({ "protocol": PROTOCOL, "profile": self.profile }))
            }
            Call::CreateView { url, parent_hwnd, rect, scale, visible, profile } => {
                if let Some(p) = profile.filter(|p| *p != self.profile) {
                    return Err(format!("this host serves profile '{}', not '{p}': spawn one host per profile", self.profile));
                }
                let hwnd = win::create_child(parent_hwnd as Hwnd, rect, visible)?;
                self.app.new_tab(&normalize_url(&url));
                let id = format!("v{}", self.next_view);
                self.next_view += 1;
                self.views.push(View {
                    id: id.clone(),
                    tab: self.app.tabs.last().unwrap().id,
                    hwnd,
                    rect,
                    scale: scale.unwrap_or(1.0),
                    visible,
                    crashed: false,
                    dirty: true,
                    sig: (false, 0, 0, 0),
                    last_render: None,
                    hidden_since: Instant::now(),
                    sent: None,
                    hover: None,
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
                self.app.drop_tab(i);
                self.views.remove(v);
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
                let (v, i) = self.find(&view)?;
                if matches!(self.app.tabs[i].state, State::Asleep(_)) {
                    self.revive(v)?;
                }
                let (w, h) = (self.views[v].rect.width, self.views[v].rect.height);
                if w <= 0 || h <= 0 {
                    return Err("view has an empty rect".into());
                }
                let t0 = Instant::now();
                let px = self.app.render_tab(i, w as u32, h as u32, self.views[v].scale);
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

    pub fn state(&self, v: usize) -> Option<ViewState> {
        let view = &self.views[v];
        let i = self.app.tab_index(view.tab)?;
        let t = &self.app.tabs[i];
        Some(ViewState {
            view: view.id.clone(),
            url: t.url().to_string(),
            title: t.title.clone(),
            loading: self.app.tab_loading(i),
            can_go_back: t.hist > 0,
            can_go_forward: t.hist + 1 < t.history.len(),
            hibernated: matches!(t.state, State::Asleep(_)),
            crashed: view.crashed,
            visible: view.visible,
            arena_bytes: t.arena().map_or(0, |a| a.used()),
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
        let scale = self.views[v].scale;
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
                    match self.app.tab_js_click(i, x as f32, y as f32, scale) {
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
            let idle = !view.visible && view.hidden_since.elapsed() >= self.idle_after;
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
                    let (w, h, scale, hwnd) = (view.rect.width as u32, view.rect.height as u32, view.scale, view.hwnd);
                    match catch_unwind(AssertUnwindSafe(|| self.app.render_tab(i, w, h, scale))) {
                        Ok(px) => {
                            win::present(hwnd, w, h, px);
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
    }

    /// Queue a view_state event for every view whose state changed since the last one.
    fn emit_states(&mut self) {
        for v in 0..self.views.len() {
            let st = self.state(v);
            if st.is_some() && st != self.views[v].sent {
                self.views[v].sent = st.clone();
                self.events.push(Event::ViewState(st.unwrap()));
            }
        }
    }

    /// Close every view and delete its snapshot.
    pub fn shutdown(&mut self) {
        while let Some(v) = self.views.pop() {
            win::destroy(v.hwnd);
            if let Some(i) = self.app.tab_index(v.tab) {
                self.app.drop_tab(i);
            }
        }
    }
}
