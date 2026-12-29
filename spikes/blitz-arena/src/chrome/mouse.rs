//! Pointer handling over the chrome and the page scrollbar (window pixels, mouse buttons 0
//! left, 1 middle, 2 right).

use super::html::{scroll_to_active, tab_at};
use super::{Drag, Menu, MenuKind, tab_of};
use crate::engine::{App, chrome_h};
use std::time::Instant;

/// Id of the element whose hover style changes (tab parts share their tab's).
fn hover_key(id: String) -> String {
    match tab_of(&id) {
        Some(i) if !id.starts_with("close-") => format!("tab-{i}"),
        _ => id,
    }
}

impl App {
    /// Mouse button pressed over the chrome (window pixels).
    pub fn chrome_down(&mut self, x: f32, y: f32, button: u8) {
        let id = self.chrome_hit(x, y);
        self.chrome_dirty = true;
        let in_menu = id.as_deref().is_some_and(|d| d.starts_with("m-") || d.starts_with("off-"));
        if self.shell.menu.is_some() && !in_menu && id.as_deref() != Some("menu") {
            self.shell.menu = None; // a click outside an open menu only closes it
            return;
        }
        let Some(id) = id else { return };
        if id != "url" && !id.starts_with("om-") && !id.starts_with("m-ed-") {
            self.edit = None;
        }
        if !id.starts_with("find") {
            if let Some(f) = &mut self.shell.find {
                f.focused = false;
            }
        }
        let tab = tab_of(&id).filter(|&k| k < self.tabs.len());
        match (button, tab) {
            (0, Some(k)) if !id.starts_with("close-") => {
                self.activate(k);
                self.shell.drag = Some(Drag { tab: k, x0: x, moved: false });
            }
            (1, Some(k)) => self.close_tab_remembered(k),
            (1, None) if id.starts_with("bm-") => {
                if let Some(url) = id[3..].parse::<usize>().ok().and_then(|k| self.shell.profile.bookmarks.get(k)).map(|b| b.url.clone()) {
                    let i = self.active;
                    self.navigate_user(&url, true);
                    self.activate(i);
                }
            }
            (2, Some(k)) => self.shell.menu = Some(Menu { kind: MenuKind::Tab(k), x: x / self.ui_scale(), y: y / self.ui_scale() }),
            (2, None) if matches!(id.as_str(), "strip" | "new") => self.shell.menu = Some(Menu { kind: MenuKind::Strip, x: x / self.ui_scale(), y: y / self.ui_scale() }),
            (0, None) if id == "url" && self.edit.is_some() => {
                // The first click selected everything; later ones place the caret and drag.
                let at = self.url_index(x);
                let suggested = std::mem::take(&mut self.shell.omni.inline);
                if let Some(e) = &mut self.edit {
                    e.push_str(&suggested);
                    let c = at.unwrap_or_else(|| e.chars().count());
                    (self.shell.caret, self.shell.anchor, self.shell.select_all) = (c, Some(c), false);
                    self.shell.url_drag = true;
                }
            }
            (2, None) if id == "url" => {
                if self.edit.is_none() {
                    self.focus_address();
                }
                self.shell.menu = Some(Menu { kind: MenuKind::Address, x: x / self.ui_scale(), y: y / self.ui_scale() });
            }
            (0, _) if !id.starts_with("off-") => self.command(&id),
            _ => {}
        }
        let wc = self.wc();
        scroll_to_active(self, wc);
    }

    /// Pointer moved (window pixels); `left` = left button held. Hover, tab drag, scrollbar.
    pub fn chrome_move(&mut self, x: f32, y: f32, left: bool) {
        if let Some((y0, s0)) = self.shell.sb_drag {
            if let Some((_, _, track_h, _, thumb_h, max)) = self.scrollbar() {
                let per_px = max / (track_h - thumb_h).max(1.0) as f64;
                let to = (s0 + (y - y0) as f64 * per_px).clamp(0.0, max);
                if let Some(r) = self.tabs[self.active].root() {
                    r.scroll = to;
                    self.content_dirty = true;
                }
            }
            return;
        }
        if self.shell.url_drag && left {
            if let Some(c) = self.url_index(x).filter(|&c| c != self.shell.caret) {
                self.shell.caret = c;
                self.chrome_dirty = true;
            }
            return;
        }
        if let Some(mut d) = self.shell.drag.filter(|_| left) {
            if (x - d.x0).abs() > 6.0 {
                d.moved = true;
            }
            if d.moved {
                let to = tab_at(self, self.wc(), x / self.ui_scale());
                // A drag stays among the pinned tabs or among the others.
                let p = self.shell.pinned;
                let to = if d.tab < p { to.min(p - 1) } else { to.max(p) };
                if to != d.tab {
                    let t = self.tabs.remove(d.tab);
                    self.tabs.insert(to, t);
                    self.active = to;
                    d.tab = to;
                }
                self.chrome_dirty = true;
            }
            self.shell.drag = Some(d);
        }
        let id = if x >= 0.0 && self.over_chrome(x, y) { self.chrome_hit(x, y).map(hover_key) } else { None };
        if id != self.shell.hover {
            self.shell.hover = id;
            self.shell.hover_since = Some(Instant::now());
            self.chrome_dirty = true;
        }
    }

    pub fn chrome_up(&mut self) {
        self.shell.url_drag = false;
        if self.shell.drag.take().is_some_and(|d| d.moved) || self.shell.sb_drag.take().is_some() {
            self.chrome_dirty = true;
            self.content_dirty = true;
        }
    }

    /// Press on the page scrollbar (window pixels): thumb drag or page jump. True if taken.
    pub fn scrollbar_down(&mut self, x: f32, y: f32) -> bool {
        let Some((sx, _, _, ty, th, _)) = self.scrollbar() else { return false };
        if x < sx || y < chrome_h() as f32 {
            return false;
        }
        let Some(r) = self.tabs[self.active].root() else { return false };
        if y >= ty && y < ty + th {
            self.shell.sb_drag = Some((y, r.scroll));
        } else {
            let page = self.view().1 as f64 / self.zoom() as f64 / self.ui_scale() as f64 * 0.9;
            self.scroll_by(if y < ty { -page } else { page });
        }
        self.content_dirty = true;
        true
    }

    /// Wheel over the chrome: scrolls an overflowing tab strip. True if taken.
    pub fn chrome_wheel(&mut self, _x: f32, y: f32, dy: f32) -> bool {
        // Over the diagnostics panel: scroll the console history (3 lines per notch).
        if self.shell.panel && y >= (chrome_h() + self.view().1 as usize) as f32 {
            let max = crate::console::console_len().saturating_sub(1);
            self.shell.console_scroll = if dy > 0.0 { (self.shell.console_scroll + 3).min(max) } else { self.shell.console_scroll.saturating_sub(3) };
            self.chrome_dirty = true;
            return true;
        }
        if y >= 38.0 * self.ui_scale() {
            return false;
        }
        self.shell.tab_scroll = self.shell.tab_scroll.max(self.shell.pinned);
        if dy > 0.0 {
            self.shell.tab_scroll = self.shell.tab_scroll.saturating_sub(1);
        } else if dy < 0.0 {
            self.shell.tab_scroll += 1;
        }
        self.chrome_dirty = true;
        true
    }
}
