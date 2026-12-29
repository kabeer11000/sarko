//! A view's geometry and input: device-pixel rectangles and events from an embedder, mapped
//! onto the engine's (page-area CSS px; see input.rs). `send` is the one input path into a
//! page: embedders' views (`Engine::input`) and the browser's own window both use it.

use super::{Input, Ime};
use crate::engine::App;
use crate::input::Mods;
use blitz_dom::local_name;
use blitz_traits::shell::{ColorScheme, Viewport};
use serde::Deserialize;
use std::collections::HashMap;

/// Page area a host's own UI takes from the window, above and below the page (CSS px). The
/// default top is the browser toolbar's height (`CHROME_H`): selftests index frames with it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Insets {
    pub top: usize,
    pub bottom: usize,
}

impl Default for Insets {
    fn default() -> Self {
        Insets { top: crate::engine::CHROME_H, bottom: 0 }
    }
}

/// Per-tab layout an embedder (or DevTools emulation) set, by tab id; it may be set before the
/// tab exists. Absent: the window's page area and the site's zoom.
/// The zoom fields are the host's settings, pushed in as data: zoom must be known when a
/// document is created, or scripts see a wrong `innerWidth`.
pub struct Overrides {
    pub viewports: HashMap<u64, Viewport>,
    pub zoom: HashMap<u64, f32>,
    pub default_zoom: f32,
    /// Zoom per site key (`site`).
    pub site_zoom: HashMap<String, f32>,
}

impl Default for Overrides {
    fn default() -> Self {
        Overrides { viewports: HashMap::new(), zoom: HashMap::new(), default_zoom: 1.0, site_zoom: HashMap::new() }
    }
}

impl Overrides {
    pub fn forget(&mut self, tab: u64) {
        self.viewports.remove(&tab);
        self.zoom.remove(&tab);
    }
}

/// Site key for per-site zoom: the host; URLs without one (files) share their scheme's key,
/// as in Chromium. A slice of `url`, no allocation: page_viewport asks for it every frame.
pub fn site(url: &str) -> &str {
    let Some((scheme, rest)) = url.split_once("://") else { return url.split('#').next().unwrap_or(url) };
    let auth = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let host = auth.rsplit_once('@').map_or(auth, |(_, h)| h);
    let host = if host.starts_with('[') { host.split_inclusive(']').next().unwrap_or(host) } else { host.split(':').next().unwrap_or(host) };
    if host.is_empty() { scheme } else { host }
}

impl App {
    /// Zoom of the active tab's page.
    pub fn zoom(&self) -> f32 {
        self.tab_zoom(self.active)
    }

    /// Zoom of tab i: an embedder's for that tab, else its site's, else the default.
    pub(crate) fn tab_zoom(&self, i: usize) -> f32 {
        let o = &self.overrides;
        let Some(t) = self.tabs.get(i) else { return o.default_zoom };
        let by_site = || (!o.site_zoom.is_empty()).then(|| o.site_zoom.get(site(t.url())).copied()).flatten();
        o.zoom.get(&t.id).copied().or_else(by_site).unwrap_or(o.default_zoom)
    }

    /// Viewport for tab `i`'s document: content size, DPI scale, the tab's zoom.
    pub fn page_viewport(&self, i: usize) -> Viewport {
        if let Some(vp) = self.tabs.get(i).and_then(|t| self.overrides.viewports.get(&t.id)) {
            return vp.clone(); // an embedder's view (src/api)
        }
        let (vw, vh) = self.view();
        let mut vp = self.viewport(vw, vh);
        vp.zoom = self.tab_zoom(i);
        vp
    }
}

/// Deliver one event to the active tab's page. Coordinates and pixel wheel deltas are device px
/// of its view, `scale` device px per CSS px. True when the page used a key or text; the
/// scrolling keys, navigation and window requests that follow are the caller's policy.
pub fn send(app: &mut App, scale: f32, ev: &Input) -> bool {
    crate::loading::input(false); // its frames are not held (App::hold_paint)
    let css = |x: f32, y: f32| (x / scale, y / scale);
    match *ev {
        Input::PointerMove { x, y, mods } => {
            let (x, y) = css(x, y);
            app.pointer_move(x, y, mods)
        }
        Input::PointerDown { x, y, button, mods } => {
            let (x, y) = css(x, y);
            app.pointer_down(x, y, button as u8, mods)
        }
        Input::PointerUp { x, y, button, mods } => {
            let (x, y) = css(x, y);
            app.pointer_up(x, y, button as u8, mods)
        }
        Input::PointerLeave => app.pointer_leave(),
        Input::Wheel { x, y, delta } => {
            let ((x, y), (dx, dy)) = (css(x, y), delta.css(scale));
            app.wheel(x, y, dx, dy)
        }
        Input::KeyDown { key, code, mods } => return app.key_down(key, code, mods),
        Input::KeyUp { key, code, mods } => app.key_up(key, code, mods),
        Input::Text(text) | Input::Ime(Ime::Commit(text)) => return app.text_input(text),
        Input::Ime(Ime::Preedit { .. } | Ime::Cancel) => {}
    }
    false
}

/// Size and scale of a view. `width`/`height` are device pixels, `scale` the device pixel
/// ratio, `zoom` the page zoom on top of it (CSS px = device px / (scale * zoom)).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub zoom: f32,
    pub dark: bool,
}

impl Geometry {
    pub fn viewport(&self) -> Viewport {
        let mut vp = Viewport::new(self.width.max(1), self.height.max(1), self.scale, if self.dark { ColorScheme::Dark } else { ColorScheme::Light });
        vp.zoom = self.zoom;
        vp
    }

    /// Device px of the view -> page-area CSS px before zoom (what input.rs takes).
    pub fn css_xy(&self, x: f32, y: f32) -> (f32, f32) {
        (x / self.scale, y / self.scale)
    }

    /// Viewport height in page CSS px.
    pub fn css_height(&self) -> f64 {
        self.height as f64 / (self.scale * self.zoom) as f64
    }
}

/// One input event (protocol `send_input`, and the host's own windows). Coordinates and wheel
/// deltas are device pixels of the view; `key`/`code` are DOM KeyboardEvent values ("Enter",
/// "a"; "KeyA"); `text` is typed text (layout-mapped characters).
#[derive(Clone, Debug, Default, Deserialize)]
pub struct InputEvent {
    /// mouse_move, mouse_down, mouse_up, mouse_leave, wheel, key_down, key_up, text.
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    /// 0 main, 1 middle, 2 right.
    #[serde(default)]
    pub button: u8,
    #[serde(default)]
    pub dx: f64,
    /// Positive scrolls down (DOM deltaY).
    #[serde(default)]
    pub dy: f64,
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub ctrl: bool,
    #[serde(default)]
    pub shift: bool,
    #[serde(default)]
    pub alt: bool,
}

impl InputEvent {
    pub fn mods(&self) -> Mods {
        Mods { ctrl: self.ctrl, shift: self.shift, alt: self.alt }
    }
}

/// What an input event asks of the embedder.
#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    /// A link or page wants a new window: (url, disposition: foreground_tab, background_tab
    /// or new_window). The engine does not open it.
    pub open: Option<(String, &'static str)>,
    /// A key the page and the engine's scrolling did not use (embedder accelerators).
    pub unhandled: bool,
    /// The event may have changed the view's pixels: render it again.
    pub repaint: bool,
}

/// Disposition of a link click that does not stay in the tab. target=_blank links normally
/// go through window.open in forms.js; `blank` covers pages without a JS context.
pub fn disposition(button: u8, m: Mods, blank: bool) -> Option<&'static str> {
    if m.shift {
        Some("new_window")
    } else if button == 1 || m.ctrl {
        Some("background_tab")
    } else if blank {
        Some("foreground_tab")
    } else {
        None
    }
}

/// Does the link under page-area coordinates (x, y) of the active tab have target=_blank?
pub fn blank_target_at(app: &App, x: f32, y: f32) -> bool {
    let (x, y) = app.page_xy(x, y);
    let tab = &app.tabs[app.active];
    let (Some(a), Some(r)) = (tab.arena(), tab.root()) else { return false };
    a.enter(|| {
        let doc = &r.doc;
        let Some(hit) = doc.hit(x, y + r.scroll as f32) else { return false };
        let mut n = Some(hit.node_id);
        while let Some(node) = n.and_then(|id| doc.get_node(id)) {
            if node.element_data().is_some_and(|e| e.name.local == local_name!("a")) && node.attr(local_name!("href")).is_some() {
                return node.attr(local_name!("target")).is_some_and(|t| t.trim().eq_ignore_ascii_case("_blank"));
            }
            n = node.parent;
        }
        false
    })
}

/// The engine's scrolling keys for a key the page did not take. True if it was one.
pub fn scroll_key(app: &mut App, key: &str, shift: bool, page: f64) -> bool {
    let dy = match key {
        "ArrowDown" => 40.0,
        "ArrowUp" => -40.0,
        "PageDown" => page,
        "PageUp" => -page,
        " " => if shift { -page } else { page },
        "Home" => -1e9,
        "End" => 1e9,
        _ => return false,
    };
    app.scroll_by(dy);
    true
}
