//! A view's geometry and input: device-pixel rectangles and events from an embedder, mapped
//! onto the engine's (CSS px, content area starting at y = CHROME_H; see input.rs).

use crate::engine::{App, CHROME_H};
use crate::input::Mods;
use blitz_dom::local_name;
use blitz_traits::shell::{ColorScheme, Viewport};
use serde::Deserialize;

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

    /// Device px of the view -> the engine's input coordinates (CSS px before zoom, offset by
    /// the browser's chrome strip, which input.rs subtracts again).
    pub fn engine_xy(&self, x: f32, y: f32) -> (f32, f32) {
        (x / self.scale, y / self.scale + CHROME_H as f32)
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

/// Does the link under engine coordinates (x, y) of the active tab have target=_blank?
pub fn blank_target_at(app: &App, x: f32, y: f32) -> bool {
    let (x, y) = app.page_xy(x, y);
    let tab = &app.tabs[app.active];
    let (Some(a), Some(r)) = (tab.arena(), tab.root()) else { return false };
    a.enter(|| {
        let doc = &r.doc;
        let Some(hit) = doc.hit(x, y - CHROME_H as f32 + r.scroll as f32) else { return false };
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
