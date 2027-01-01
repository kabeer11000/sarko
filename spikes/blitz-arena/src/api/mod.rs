//! The in-process engine API for embedders built with sarko's link rules (no ASLR, the arena
//! allocator): sarko-host today, a Rust embedder or the broker later. Plan:
//! tasks/embedding-api-plan.md (E1). The browser shell drives the same `App` methods this
//! wraps (render_tab, input.rs, policy hooks); what this adds is per-view geometry, so a view
//! is any size and scale with no chrome strip, and one input path for OS and injected events.
//!
//!   Engine::new(dir, gpu)          process-wide engine init (hash seed, statics, fetcher)
//!   set_geometry(i, g)             tab i's own viewport (layout happens at this size)
//!   render(i, g) -> &[u32]         style, layout and paint into a 0RGB frame (w*h)
//!   input(i, g, &Input) -> Outcome pointer/wheel/keys/text/IME through input.rs
//!   hover_link(i) / cursor(i)      link and CSS cursor under the pointer
//!   loading(i), tab_index(id), drop_tab(i)
//!   policy::install(..)            decisions the engine leaves to the embedder
//!
//! `canvas` builds the canvas-host API on this (views by id, one shared wgpu device, frames as
//! textures, a non-blocking pump); sarko-host (src/embed) builds the window protocol on it.
//!
//! Hibernation invariants: everything here is outside arenas (frames on the system heap,
//! the renderer is rebuilt on demand, geometry is keyed by tab id).

pub mod canvas;
pub mod events;
pub mod host;
pub mod input;
mod page;
pub mod policy;
pub mod tabs;
pub use tabs::{JsStats, Life, LoadStage, Scroll, TabInfo};
pub mod view;

pub use events::TabEvent;
pub use view::Insets;
pub use input::{Button, Ime, Input, Mods, Wheel};
pub use view::{Geometry, InputEvent, Outcome, Overrides, send};
/// The clipboard a host's own UI shares with pages.
pub use crate::input::{clip_get, clip_set};

/// Downloads are process-wide, not a tab's: what a host lists, opens, cancels and adds to.
pub mod downloads {
    pub use crate::downloads::{DlState, cancel, clear_finished, get, list, open, running, show_in_folder, summary, take_changed};
    pub use crate::forms::downloads_dir;
    pub(crate) use crate::forms::save_download;
}

use crate::arena::{self, Arena};
use crate::devtools::Devtools;
use crate::embed::session;
use crate::engine::*;
use crate::render::{Renderer, Want};
use crate::common;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub struct Engine {
    /// Private: hosts outside `api` read through `app()` and change tabs through the verbs.
    app: App,
    gpu: bool,
    /// The last mouse_down's button, modifiers and target=_blank: where its navigation goes.
    press: (u8, crate::input::Mods, bool),
    // Declared after `app`, so dropped after it: tab arenas point into the statics.
    _statics: Arena,
}

impl Engine {
    /// Initialise the engine (process-wide: once) for the profile stored in `dir`: the hash
    /// seed derives from it, so snapshots written by an earlier process with the same profile
    /// revive here. `gpu`: raster on the GPU (device opened at the first frame), else CPU.
    pub fn new(dir: PathBuf, gpu: bool, idle_after: Duration) -> Result<Engine, String> {
        string_cache::set_dynamic_set_locator(atom_locator);
        if !foldhash::set_global_seed(profile_seed(&dir)) {
            return Err("hash seed already set (Engine::new called twice, or something hashed first: see canvas::seed)".into());
        }
        let files = common::pack::map();
        let statics = prewarm(&files);
        let mut app = App::new(files, crate::common::statics_fp(&statics), dir, 1024, 768);
        app.set_idle_after(idle_after);
        Ok(Engine { app, gpu, press: (0, Default::default(), false), _statics: statics })
    }

    /// The engine's tabs, read-only.
    pub fn app(&self) -> &App {
        &self.app
    }

    /// The id the next `new_tab` gets (to configure it before its first document arrives).
    pub fn next_tab_id(&self) -> u64 {
        self.app.next_tab
    }

    pub fn tab_id(&self, i: usize) -> u64 {
        self.app.tabs[i].id
    }

    /// Open `url` (already normalised) in a new tab and make it the active one.
    pub fn new_tab(&mut self, url: &str) {
        self.app.new_tab(url);
    }

    pub fn load(&mut self, i: usize, url: String, push: bool) {
        self.app.load(i, url, push);
    }

    /// Animation frames and focus requests follow the active tab.
    pub fn set_active(&mut self, i: usize) {
        self.app.set_active(i);
    }

    /// Scroll tab `i` (made active) by `dy` CSS px.
    pub fn scroll_by(&mut self, i: usize, dy: f64) {
        self.app.set_active(i);
        self.app.scroll_by(dy);
    }

    /// Hibernate tab `i`: (ms, snapshot bytes).
    pub fn sleep(&mut self, i: usize) -> Result<(f64, usize), String> {
        self.app.sleep(i)
    }

    /// Revive tab `i`: ms.
    pub fn wake(&mut self, i: usize) -> Result<f64, String> {
        self.app.wake(i)
    }

    pub fn refresh_title(&mut self, i: usize) {
        self.app.refresh_title(i);
    }

    pub fn download_url(&mut self, tab: u64, url: String) {
        self.app.download_url(tab, url);
    }

    pub fn became_download(&mut self, i: usize, req: u32) {
        self.app.became_download(i, req);
    }

    /// The tabs on screen (Page Visibility, no throttling: App::shown).
    pub fn set_shown(&mut self, tabs: impl Iterator<Item = u64>) {
        self.app.shown_views.clear();
        self.app.shown_views.extend(tabs);
    }

    /// Deliver network results, then run due page timers (all tabs).
    pub fn pump_pages(&mut self) {
        self.app.pump_network();
        self.app.tick_js();
    }

    pub fn set_interceptor(&mut self, interceptor: Option<std::sync::Arc<dyn crate::net::Interceptor>>) {
        self.app.fetcher.set_interceptor(interceptor);
    }

    pub fn answer_auth(&mut self, tab: u64, ch: &crate::net::Challenge, user: &str, pass: &str) {
        crate::forms::answer_auth(&mut self.app, tab, ch, user, pass);
    }

    /// The root of tab `i`'s live document (the page channel adopts revived ones).
    pub(crate) fn page_root(&self, i: usize) -> Option<*mut Root> {
        self.app.tabs[i].root().map(|r| r as *mut Root)
    }

    pub(crate) fn claim_saved(&mut self, dir: &std::path::Path) -> std::collections::HashMap<String, session::Saved> {
        session::claim_saved(dir, &mut self.app)
    }

    pub(crate) fn adopt_saved(&mut self, dir: &std::path::Path, key: &str, saved: session::Saved) -> (session::Meta, bool) {
        session::adopt_tab(&mut self.app, dir, key, saved)
    }

    pub(crate) fn save_tab(&mut self, dir: &std::path::Path, key: &str, i: usize) -> session::Meta {
        session::save_tab(&mut self.app, dir, key, i)
    }

    /// Serve DevTools for this engine's tabs on `port` (src/devtools); `wake` is called from
    /// its server threads when `pump_devtools` has work.
    pub fn start_devtools(&mut self, port: u16, wake: fn()) -> Result<Devtools, String> {
        Devtools::start(&mut self.app, port, false, true, wake)
    }

    pub fn pump_devtools(&mut self, devtools: &mut Devtools) {
        devtools.pump(&mut self.app);
    }

    pub fn tab_index(&self, id: u64) -> Option<usize> {
        self.app.tab_index(id)
    }

    /// (document request, sub-resources in flight, arena bytes, state) of tab `i`: when it
    /// changes, the page changed without telling (scripts, arriving resources) and needs a
    /// render. Read it again after rendering (rendering allocates in the arena).
    pub fn sig(&self, i: usize) -> (bool, usize, usize, u8) {
        let t = &self.app.tabs[i];
        let kind = match t.state {
            State::Blank => 0,
            State::Live(_) => 1,
            State::Asleep(_) => 2,
            State::Remote(_) => 3,
        };
        (t.doc_req.is_some(), t.pending, t.arena().map_or(0, |a| a.used()), kind)
    }

    /// Document, scripts, script fetches or sub-resources in flight. Fetches a document
    /// queued count once `pump_network` started them, so pump before asking.
    pub fn loading(&self, i: usize) -> bool {
        let t = &self.app.tabs[i];
        t.doc_req.is_some() || t.pending > 0 || self.app.script_reqs.values().any(|(tab, ..)| *tab == t.id) || self.app.js_fetch_reqs.values().any(|(tab, _)| *tab == t.id)
    }

    /// The idle policy of both hosts: tab `i`, hidden since `hidden_since` for `after` or more,
    /// is due to hibernate.
    pub fn idle_due(&self, i: usize, hidden_since: Instant, after: Duration) -> bool {
        hidden_since.elapsed() >= after && self.app.life(i) == Life::Live && !self.loading(i)
    }

    /// Lay tab `id` out at `g` from now on (its next document too; may be set before the
    /// tab exists, so its first document is laid out at the right size).
    pub fn set_geometry(&mut self, id: u64, g: &Geometry) {
        arena::outside(|| {
            self.app.overrides.viewports.insert(id, g.viewport());
            self.app.overrides.zoom.insert(id, g.zoom);
        });
    }

    /// Style, lay out and paint tab `i` at `g`; the 0RGB frame (g.width * g.height, rows
    /// top-down) stays valid until the next call. Second value: an animation runs (render
    /// again soon).
    pub fn render(&mut self, i: usize, g: &Geometry) -> (&[u32], bool) {
        self.set_geometry(self.app.tabs[i].id, g);
        let (w, h) = (g.width.max(1), g.height.max(1));
        let gpu = self.gpu;
        // ponytail: one renderer resized per view; views of different sizes reallocate its
        // frame each switch. One renderer per size class if hosts show many views at once.
        let r = self.app.renderer.get_or_insert_with(|| Renderer::offscreen(if gpu { Want::Gpu } else { Want::Cpu }, w, h));
        r.set_scale(1.0); // regions are device px; the document's viewport carries DPI and zoom
        r.resize(w, h);
        let vp = g.viewport();
        let animating = self.app.render_tab(i, vp, (0, 0, w, h), &mut []);
        let frame = self.app.renderer.as_mut().and_then(|r| r.present()).unwrap_or(&[]);
        (frame, animating)
    }

    /// One input event for tab `i` shown at `g`. Link clicks navigate the tab, except
    /// middle/ctrl/shift clicks: those come back in `Outcome::open` for the embedder
    /// (target=_blank links reach it as window.open, see policy::new_window).
    /// `out.repaint` tells whether the event may have changed pixels (hover styles, focus,
    /// typing, scrolling); a plain pointer move over static content does not.
    pub fn input(&mut self, i: usize, g: &Geometry, ev: &Input) -> Outcome {
        let app = &mut self.app;
        app.active = i;
        app.tick_input(); // focus()/blur() the page asked for since, before keys are routed
        let scroll = app.tabs[i].root().map_or(0.0, |r| r.scroll);
        let page = g.css_height() * 0.9;
        let mut out = Outcome::default();
        match *ev {
            Input::PointerDown { x, y, button, mods } => {
                let (x, y) = g.css_xy(x, y);
                self.press = (button as u8, mods, view::blank_target_at(app, x, y));
                // Blitz follows links on a main-button click only: a middle click opens here.
                if button == Button::Middle {
                    out.open = app.link_at(x, y).map(|u| (u, "background_tab"));
                }
                send(app, g.scale, ev);
            }
            Input::KeyDown { key, mods, .. } => {
                if !send(app, g.scale, ev) && (mods.ctrl || mods.alt || !view::scroll_key(app, key, mods.shift, page)) {
                    out.unhandled = true;
                }
            }
            Input::Text(text) | Input::Ime(Ime::Commit(text)) => {
                if !send(app, g.scale, ev) && text == " " {
                    view::scroll_key(app, " ", false, page);
                }
            }
            _ => {
                send(app, g.scale, ev);
            }
        }
        app.tick_input();
        // Links and GET form submissions the event caused.
        if let Some((j, url)) = app.take_navigation() {
            let (button, m, blank) = self.press;
            match view::disposition(button, m, blank).filter(|_| j == i) {
                Some(d) => out.open = Some((url, d)),
                None => app.load(j, url, true),
            }
        }
        let scrolled = app.tabs.get(i).and_then(|t| t.root()).map_or(0.0, |r| r.scroll) != scroll;
        out.repaint = !matches!(ev, Input::PointerMove { .. }) || app.content_dirty || scrolled;
        app.content_dirty = false;
        out
    }

    /// Move tab `i` `step` entries through its history (-1 back, 1 forward, 0 reload) and
    /// load it (`App::go`: the back/forward cache, else the HTTP cache).
    pub fn history_step(&mut self, i: usize, step: isize) -> Result<(), String> {
        let tab = &self.app.tabs[i];
        let to = tab.hist as isize + step;
        if to < 0 || to as usize >= tab.history.len() {
            return Err(if step < 0 { "cannot go back" } else { "cannot go forward" }.into());
        }
        self.app.go(i, step);
        Ok(())
    }

    /// Stop tab `i`'s navigation and its pending sub-resources.
    pub fn stop(&mut self, i: usize) {
        self.app.stop(i);
    }

    /// URL of the link under the pointer in tab `i` (after an input event moved it).
    pub fn hover_link(&mut self, i: usize) -> Option<String> {
        self.app.active = i;
        self.app.hover_link()
    }

    /// CSS cursor under the pointer in tab `i`.
    pub fn cursor(&mut self, i: usize) -> crate::input::CursorIcon {
        self.app.active = i;
        self.app.cursor()
    }

    /// Drop tab `i`'s document (live or hibernated, its snapshot deleted) and its requests;
    /// the tab stays, blank. After a panic, the arena may be inconsistent.
    pub fn discard(&mut self, i: usize) {
        let app = &mut self.app;
        let id = app.tabs[i].id;
        app.forget_handlers(id);
        app.doc_reqs.retain(|_, t| *t != id);
        crate::bfcache::forget_tab(app, id);
        let tab = &mut app.tabs[i];
        tab.doc_req = None;
        match std::mem::replace(&mut tab.state, State::Blank) {
            State::Asleep(h) => {
                let p = app.snap_path(h.slot());
                drop(h);
                let _ = std::fs::remove_file(p);
            }
            State::Live(a) => crate::gpu::on_close(a.slot()), // gpu-apis: free the tab's GPU objects
            State::Blank | State::Remote(_) => {}
        }
    }

    /// Remove tab `i` without activating another one or opening a start page; deletes its
    /// snapshot.
    pub fn drop_tab(&mut self, i: usize) {
        self.discard(i);
        let app = &mut self.app;
        let id = app.tabs.remove(i).id;
        arena::outside(|| app.overrides.forget(id));
        app.active = app.active.min(app.tabs.len().saturating_sub(1));
    }
}
