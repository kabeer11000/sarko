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
pub mod input;
pub mod policy;
pub mod view;

pub use input::{Button, Ime, Input, Mods, Wheel};
pub use view::{Geometry, InputEvent, Outcome};

use crate::arena::{self, Arena};
use crate::engine::*;
use crate::render::{Renderer, Want};
use crate::{common, net};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

pub struct Engine {
    pub app: App,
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
            statics_fp: crate::common::statics_fp(&statics),
            chrome: None,
            chrome_buf: Vec::new(),
            chrome_dirty: false,
            content_dirty: false,
            anim_frames: Default::default(),
            edit: None,
            w: 1024,
            h: 768 + CHROME_H,
            hover: None,
            status: String::new(),
            dir,
            idle_after,
            visible: true,
            shown_views: Vec::new(),
            waking: None,
            exiting: false,
            shell: Default::default(),
        };
        Ok(Engine { app, gpu, press: (0, Default::default(), false), _statics: statics })
    }

    pub fn tab_index(&self, id: u64) -> Option<usize> {
        self.app.tabs.iter().position(|t| t.id == id)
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

    /// Lay tab `id` out at `g` from now on (its next document too; may be set before the
    /// tab exists, so its first document is laid out at the right size).
    pub fn set_geometry(&mut self, id: u64, g: &Geometry) {
        arena::outside(|| {
            self.app.shell.viewports.insert(id, g.viewport());
            self.app.shell.zoom.insert(id, g.zoom);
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
        let at = |x: f32, y: f32| g.engine_xy(x, y);
        let page = g.css_height() * 0.9;
        let mut out = Outcome::default();
        match *ev {
            Input::PointerMove { x, y, mods } => {
                let (x, y) = at(x, y);
                app.pointer_move(x, y, mods)
            }
            Input::PointerDown { x, y, button, mods } => {
                let (x, y) = at(x, y);
                self.press = (button as u8, mods, view::blank_target_at(app, x, y));
                // Blitz follows links on a main-button click only: a middle click opens here.
                if button == Button::Middle {
                    out.open = app.link_at(x, y).map(|u| (u, "background_tab"));
                }
                app.pointer_down(x, y, button as u8, mods);
            }
            Input::PointerUp { x, y, button, mods } => {
                let (x, y) = at(x, y);
                app.pointer_up(x, y, button as u8, mods)
            }
            Input::PointerLeave => app.pointer_leave(),
            Input::Wheel { x, y, delta } => {
                let ((x, y), (dx, dy)) = (at(x, y), delta.css(g.scale));
                app.wheel(x, y, dx, dy)
            }
            Input::KeyDown { key, code, mods } => {
                if !app.key_down(key, code, mods) && (mods.ctrl || mods.alt || !view::scroll_key(app, key, mods.shift, page)) {
                    out.unhandled = true;
                }
            }
            Input::KeyUp { key, code, mods } => app.key_up(key, code, mods),
            Input::Text(text) | Input::Ime(Ime::Commit(text)) => {
                if !app.text_input(text) && text == " " {
                    view::scroll_key(app, " ", false, page);
                }
            }
            Input::Ime(Ime::Preedit { .. } | Ime::Cancel) => {}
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

    /// Move tab `i` `step` entries through its history (-1 back, 1 forward, 0 the current
    /// entry: reload) and return the URL to load.
    pub fn history_step(&mut self, i: usize, step: isize) -> Result<String, String> {
        let tab = &mut self.app.tabs[i];
        let to = tab.hist as isize + step;
        if to < 0 || to as usize >= tab.history.len() {
            return Err(if step < 0 { "cannot go back" } else { "cannot go forward" }.into());
        }
        tab.hist = to as usize;
        Ok(tab.url().to_string())
    }

    /// Stop tab `i`'s navigation and its pending sub-resources.
    pub fn stop(&mut self, i: usize) {
        // ponytail: the pending URL stays in history (as Chromium shows it); restore the
        // previous entry if embedders want the old URL back.
        let app = &mut self.app;
        if let Some(r) = app.tabs[i].doc_req.take() {
            app.doc_reqs.remove(&r);
        }
        let id = app.tabs[i].id;
        app.forget_handlers(id);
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
        arena::outside(|| {
            app.shell.viewports.remove(&id);
            app.shell.zoom.remove(&id);
        });
        app.active = app.active.min(app.tabs.len().saturating_sub(1));
    }
}
