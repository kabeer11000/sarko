//! What a host of the engine (the browser, the API, tools) does to `App` besides tab verbs:
//! construct it, say what to repaint and set the values it owns. The browser changes `App`
//! through these, never by writing fields (scripts/check.sh).
//!
//! Hibernation invariants: all of it is host state outside every arena.

use crate::engine::{App, Files};
use crate::render::{FrameStats, Renderer};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

impl App {
    /// An engine with no tabs, no renderer and no host UI (insets zero) in a `w` x `h` CSS px
    /// window, for the profile at `dir`. Process-wide setup (hash seed, statics) comes first.
    pub fn new(files: Files, statics_fp: usize, dir: PathBuf, w: usize, h: usize) -> App {
        App {
            tabs: Vec::new(),
            active: 0,
            next_tab: 1,
            warm: None,
            next_req: 1,
            fetcher: crate::net::Fetcher::new(),
            handlers: HashMap::new(),
            doc_reqs: HashMap::new(),
            script_reqs: HashMap::new(),
            js_fetch_reqs: HashMap::new(),
            js_enabled: true,
            renderer: None,
            files,
            statics_fp,
            chrome_dirty: false,
            content_dirty: false,
            anim_frames: Default::default(),
            w,
            h,
            status: String::new(),
            dir,
            idle_after: Duration::from_secs(3600),
            visible: true,
            shown_views: Vec::new(),
            exiting: false,
            waking: None,
            overrides: Default::default(),
            remote: None,
            insets: Default::default(),
            events: None,
            host_lines: Vec::new(),
        }
    }

    /// What the host shows about tabs changed: it must repaint its own UI.
    pub fn invalidate_chrome(&mut self) {
        self.chrome_dirty = true;
    }

    /// The page area must be painted again.
    pub fn invalidate_content(&mut self) {
        self.content_dirty = true;
    }

    pub fn invalidate(&mut self) {
        (self.chrome_dirty, self.content_dirty) = (true, true);
    }

    /// The host has repainted its UI.
    pub fn chrome_painted(&mut self) {
        self.chrome_dirty = false;
    }

    /// The page area is being painted.
    pub fn content_painted(&mut self) {
        self.content_dirty = false;
    }

    /// Report frames due only to CSS animations apart (`anim_frames.due`), so the host can skip them.
    pub fn split_animation_frames(&mut self) {
        self.anim_frames.split = true;
    }

    /// As `take_animation_frame` for a page in another process: the frame it sent is due for a paint now.
    pub fn take_remote_animation(&mut self) {
        if std::mem::take(&mut self.anim_frames.remote_due) {
            self.anim_frames.remote_only = !self.content_dirty && !self.chrome_dirty;
            self.content_dirty = true;
        }
    }

    /// Start the frame a CSS animation is due: dirty only while the animation is in view.
    pub fn take_animation_frame(&mut self) {
        self.anim_frames.due = false;
        self.content_dirty = self.animation_frame_visible();
    }

    /// The line the host shows about what just happened. Does not ask for a repaint.
    pub fn set_status(&mut self, status: impl Into<String>) {
        self.status = status.into();
    }

    pub fn clear_status(&mut self) {
        self.status.clear();
    }

    /// Window size in CSS px (insets included).
    pub fn set_window_size(&mut self, w: usize, h: usize) {
        (self.w, self.h) = (w, h);
    }

    /// Returns the renderer it replaces.
    pub fn set_renderer(&mut self, renderer: Option<Renderer>) -> Option<Renderer> {
        std::mem::replace(&mut self.renderer, renderer)
    }

    /// Make tab `i` the active one, without waking it or repainting (`activate` does both).
    pub fn set_active(&mut self, i: usize) {
        self.active = i;
    }

    /// `push_tab`, and make it the active one. Not loaded.
    pub fn push_active_tab(&mut self, history: Vec<String>, hist: usize) {
        self.active = self.push_tab(history, hist);
    }

    /// The window is on screen (`App::visible`).
    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
    }

    /// Hidden tabs unused this long hibernate.
    pub fn set_idle_after(&mut self, idle_after: Duration) {
        self.idle_after = idle_after;
    }

    /// The host's zoom settings: the default and the per-site values (`api::view::site` keys).
    pub fn set_zoom_prefs(&mut self, default: f32, sites: &HashMap<String, f32>) {
        self.overrides.default_zoom = default;
        self.overrides.site_zoom.clone_from(sites);
    }

    /// False before the first frame, and on the legacy path that rasters without a renderer.
    pub fn has_renderer(&self) -> bool {
        self.renderer.is_some()
    }

    /// The renderer takes scenes, so the host may paint over the page itself.
    pub fn draws_scenes(&self) -> bool {
        self.renderer.as_ref().is_some_and(|r| r.draws_scenes())
    }

    /// The renderer's name, for the host's diagnostics.
    pub fn renderer_backend(&self) -> &'static str {
        self.renderer.as_ref().map_or("legacy (in-arena raster)", |r| r.backend())
    }

    /// The last frame's phase times and GPU milliseconds (zero without a renderer).
    pub fn frame_stats(&self) -> (FrameStats, f64) {
        self.renderer.as_ref().map_or((Default::default(), 0.0), |r| (r.last, r.gpu_ms()))
    }

    /// Documents, sub-resources, scripts and page fetches in flight.
    pub fn open_requests(&self) -> usize {
        self.doc_reqs.len() + self.handlers.len() + self.script_reqs.len() + self.js_fetch_reqs.len()
    }

    /// Drop tab `id`'s own zoom: it follows the site's and the default again.
    pub fn reset_tab_zoom(&mut self, id: u64) {
        self.overrides.zoom.remove(&id);
    }
}
