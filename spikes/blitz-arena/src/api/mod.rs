//! The in-process engine API for embedders built with sarko's link rules (no ASLR, the arena
//! allocator): sarko-host today, a Rust embedder or the broker later. Plan:
//! tasks/embedding-api-plan.md (E1). The browser shell drives the same `App` methods this
//! wraps (render_tab, input.rs, policy hooks); what this adds is per-view geometry, so a view
//! is any size and scale with no chrome strip, and one input path for OS and injected events.
//!
//!   Engine::new(dir, gpu)          process-wide engine init (hash seed, statics, fetcher)
//!   set_geometry(i, g)             tab i's own viewport (layout happens at this size)
//!   render(i, g) -> &[u32]         style, layout and paint into a 0RGB frame (w*h)
//!   input(i, g, event) -> Outcome  pointer/wheel/keys/text through input.rs
//!   hover_link(i) / cursor(i)      link and CSS cursor under the pointer
//!   loading(i), tab_index(id), drop_tab(i)
//!   policy::install(..)            decisions the engine leaves to the embedder
//!
//! Hibernation invariants: everything here is outside arenas (frames on the system heap,
//! the renderer is rebuilt on demand, geometry is keyed by tab id).

pub mod policy;
pub mod view;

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
            return Err("hash seed already set (Engine::new called twice?)".into());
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
            shell: Default::default(),
        };
        Ok(Engine { app, gpu, press: (0, Default::default(), false), _statics: statics })
    }

    pub fn tab_index(&self, id: u64) -> Option<usize> {
        self.app.tabs.iter().position(|t| t.id == id)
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
        self.render_to(i, g, true)
    }

    /// `render`; `readback` false on the GPU leaves the frame in `frame_texture` and returns
    /// an empty one (embedded views presented on the GPU, src/embed/present.rs).
    pub fn render_to(&mut self, i: usize, g: &Geometry, readback: bool) -> (&[u32], bool) {
        self.set_geometry(self.app.tabs[i].id, g);
        let (w, h) = (g.width.max(1), g.height.max(1));
        let gpu = self.gpu;
        // ponytail: one renderer resized per view; views of different sizes reallocate its
        // frame each switch. One renderer per size class if hosts show many views at once.
        let r = self.app.renderer.get_or_insert_with(|| Renderer::offscreen(if gpu { Want::Gpu } else { Want::Cpu }, w, h));
        r.set_scale(1.0); // regions are device px; the document's viewport carries DPI and zoom
        r.set_readback(readback);
        r.resize(w, h);
        let vp = g.viewport();
        let animating = self.app.render_tab(i, vp, (0, 0, w, h), &mut []);
        let frame = self.app.renderer.as_mut().and_then(|r| r.present()).unwrap_or(&[]);
        (frame, animating)
    }

    /// The GPU texture of the last `render` (GPU raster), else None.
    pub fn frame_texture(&self) -> Option<vello::wgpu::Texture> {
        self.app.renderer.as_ref().and_then(|r| r.frame_texture())
    }

    /// One input event for tab `i` shown at `g`. Link clicks navigate the tab, except
    /// middle/ctrl/shift clicks: those come back in `Outcome::open` for the embedder
    /// (target=_blank links reach it as window.open, see policy::new_window).
    pub fn input(&mut self, i: usize, g: &Geometry, ev: &InputEvent) -> Result<Outcome, String> {
        let app = &mut self.app;
        app.active = i;
        app.tick_input(); // focus()/blur() the page asked for since, before keys are routed
        let mods = ev.mods();
        let (x, y) = g.engine_xy(ev.x, ev.y);
        let mut out = Outcome::default();
        match ev.kind.as_str() {
            "mouse_move" => app.pointer_move(x, y, mods),
            "mouse_down" => {
                self.press = (ev.button, mods, view::blank_target_at(app, x, y));
                // Blitz follows links on a main-button click only: a middle click opens here.
                if ev.button == 1 {
                    out.open = app.link_at(x, y).map(|u| (u, "background_tab"));
                }
                app.pointer_down(x, y, ev.button, mods);
            }
            "mouse_up" => app.pointer_up(x, y, ev.button, mods),
            "mouse_leave" => app.pointer_leave(),
            "wheel" => app.wheel(x, y, ev.dx / g.scale as f64, ev.dy / g.scale as f64),
            "key_down" => {
                if !app.key_down(&ev.key, &ev.code, mods) && (mods.ctrl || mods.alt || !view::scroll_key(app, &ev.key, ev.shift, g.css_height() * 0.9)) {
                    out.unhandled = true;
                }
            }
            "key_up" => app.key_up(&ev.key, &ev.code, mods),
            "text" => {
                if !app.text_input(&ev.text) && ev.text == " " {
                    view::scroll_key(app, " ", ev.shift, g.css_height() * 0.9);
                }
            }
            k => return Err(format!("unknown input type '{k}' (mouse_move, mouse_down, mouse_up, mouse_leave, wheel, key_down, key_up, text)")),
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
        Ok(out)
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

    /// Remove tab `i` without activating another one or opening a start page; deletes its
    /// snapshot.
    pub fn drop_tab(&mut self, i: usize) {
        let app = &mut self.app;
        let id = app.tabs[i].id;
        app.forget_handlers(id);
        app.doc_reqs.retain(|_, t| *t != id);
        let tab = app.tabs.remove(i);
        if let State::Asleep(h) = tab.state {
            let p = app.snap_path(h.slot());
            drop(h);
            let _ = std::fs::remove_file(p);
        }
        arena::outside(|| {
            app.shell.viewports.remove(&id);
            app.shell.zoom.remove(&id);
        });
        app.active = app.active.min(app.tabs.len().saturating_sub(1));
    }
}
