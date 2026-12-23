//! What the chrome does: commands (element ids of the chrome documents double as command
//! names), pointer handling over the chrome, the address bar and find field editors, and the
//! keyboard shortcuts. Window-system independent: the shell passes window pixels, mouse
//! buttons (0 left, 1 middle, 2 right) and minifb key names (`format!("{key:?}")`), so the
//! headless test (selftest.rs) drives exactly what the window does.

use super::html::{scroll_to_active, tab_at};
use super::pages::{BOOKMARKS, DOWNLOADS, HISTORY, NEWTAB};
use super::{Drag, Menu, MenuKind, ZOOMS, is_loading, tab_of};
use crate::engine::{App, CHROME_H, HOME, State, mb, normalize_url};
use crate::input::Mods;
use std::time::Instant;

/// Closed tabs remembered for Ctrl+Shift+T.
const CLOSED_MAX: usize = 25;

/// Id of the element whose hover style changes (tab parts share their tab's).
fn hover_key(id: String) -> String {
    match tab_of(&id) {
        Some(i) if !id.starts_with("close-") => format!("tab-{i}"),
        _ => id,
    }
}

fn byte_at(s: &str, chars: usize) -> usize {
    s.char_indices().nth(chars).map_or(s.len(), |(b, _)| b)
}

impl App {
    fn wc(&self) -> f32 {
        self.w as f32 / self.ui_scale()
    }

    /// Run a chrome command (an element id of the chrome or a menu entry).
    pub fn command(&mut self, id: &str) {
        let i = self.active;
        if id != "menu" {
            self.shell.menu = None;
        }
        self.chrome_dirty = true;
        let n = |p: &str| id.strip_prefix(p).and_then(|v| v.parse::<usize>().ok()).filter(|&k| k < self.tabs.len());
        match id {
            "new" | "m-new" => {
                self.new_tab(NEWTAB);
                self.focus_address();
            }
            "m-history" => self.open_page(HISTORY),
            "m-downloads" | "dl" => self.open_page(DOWNLOADS),
            "m-bookmarks" => self.open_page(BOOKMARKS),
            "star" | "m-star" => self.toggle_bookmark(),
            "m-bmbar" => self.settings_command("s-bmbar"),
            "back" => self.go(i, -1),
            "fwd" => self.go(i, 1),
            "reload" => self.reload(i),
            "stop" => self.stop(i),
            "url" => self.focus_address(),
            "hib" | "m-roundtrip" | "p-roundtrip" => self.round_trip(),
            "m-sleep-bg" => self.sleep_background(),
            "panel" | "m-panel" => self.toggle_panel(),
            "panel-close" if self.shell.panel => self.toggle_panel(),
            "errors" if !self.shell.panel => self.toggle_panel(),
            "menu" => {
                let open = self.shell.menu.is_some_and(|m| m.kind == MenuKind::Main);
                self.shell.menu = (!open).then(|| Menu { kind: MenuKind::Main, x: self.wc() - 270.0, y: CHROME_H as f32 - 20.0 });
            }
            "m-find" => self.find_open(),
            "m-zoom-in" => self.zoom_step(1),
            "m-zoom-out" => self.zoom_step(-1),
            "zoom-reset" | "m-zoom-reset" => self.set_zoom(self.shell.settings.zoom),
            "m-theme" => {
                let mut s = self.shell.settings.clone();
                s.theme = if self.shell.dark { "light" } else { "dark" };
                self.apply_settings(s);
            }
            "settings" | "m-settings" => self.open_settings(),
            "m-hud" => self.settings_command("s-hud"),
            s if s.starts_with("s-") => self.settings_command(s),
            "m-reopen" => self.reopen_tab(),
            "tabs-left" => self.shell.tab_scroll = self.shell.tab_scroll.saturating_sub(1),
            "tabs-right" => self.shell.tab_scroll += 1,
            "find-q" => self.find_open(),
            "find-next" => self.find_step(1),
            "find-prev" => self.find_step(-1),
            "find-close" => self.find_close(),
            "p-clear" => {
                super::panel::clear_console();
                self.shell.console_scroll = 0;
            }
            "p-copy" => crate::input::clip_set(&super::panel::console_text()),
            // Log summary of the last 3 days (src/logging/summary.rs) for bug reports.
            "m-diag" => {
                log::logger().flush();
                crate::input::clip_set(&crate::logging::summary::summary(&self.dir.join("logs"), 3));
            }
            _ => {
                if let Some(k) = id.strip_prefix("om-").and_then(|v| v.parse().ok()) {
                    self.omni_go(k, false);
                } else if let Some(url) = id.strip_prefix("bm-").and_then(|v| v.parse::<usize>().ok()).and_then(|k| self.shell.profile.bookmarks.get(k)).map(|b| b.url.clone()) {
                    self.navigate_user(&url, false);
                } else if let Some(k) = n("m-reload-") {
                    self.reload(k);
                } else if let Some(k) = n("m-dup-") {
                    let url = self.tabs[k].url().to_string();
                    self.new_tab(&url);
                    let t = self.tabs.pop().unwrap();
                    self.tabs.insert(k + 1, t);
                    self.active = k + 1;
                } else if let Some(k) = n("m-wake-") {
                    match self.wake(k) {
                        Ok(ms) => self.status = format!("tab revived in {ms:.2} ms"),
                        Err(e) => self.status = e,
                    }
                } else if let Some(k) = n("m-sleep-") {
                    match self.sleep(k) {
                        Ok((ms, b)) => self.status = format!("tab hibernated: {} in {ms:.1} ms", mb(b)),
                        Err(e) => self.status = e,
                    }
                } else if let Some(k) = n("m-close-").or_else(|| n("close-")) {
                    self.close_tab_remembered(k);
                } else if let Some(k) = n("m-others-") {
                    let keep = self.tabs[k].id;
                    while let Some(j) = self.tabs.iter().position(|t| t.id != keep) {
                        self.close_tab_remembered(j);
                    }
                } else if let Some(k) = tab_of(id).filter(|&k| k < self.tabs.len()) {
                    self.activate(k);
                }
            }
        }
        let wc = self.wc();
        scroll_to_active(self, wc);
    }

    /// Back/forward (history.go(delta) too; 0 reloads): the page kept in the back/forward
    /// cache, else the document from the HTTP cache even if stale (Fetch "force-cache").
    pub fn go(&mut self, i: usize, delta: isize) {
        if delta == 0 {
            return self.reload(i);
        }
        let t = &mut self.tabs[i];
        let to = t.hist as isize + delta;
        if to < 0 || to as usize >= t.history.len() {
            return;
        }
        t.hist = to as usize;
        let url = t.url().to_string();
        self.load_mode(i, url, false, None, crate::net::CacheMode::ForceCache);
    }

    /// F5 / Ctrl+R: the document is revalidated, its sub-resources come from the cache while
    /// fresh (Fetch "no-cache" for the document only, as Chromium does).
    pub fn reload(&mut self, i: usize) {
        let url = self.tabs[i].url().to_string();
        self.load_mode(i, url, false, None, crate::net::CacheMode::NoCache);
    }

    /// Ctrl+Shift+R / Shift+F5 / Ctrl+F5: everything from the network (Fetch "reload"; the
    /// responses still refresh the cache).
    pub fn reload_hard(&mut self, i: usize) {
        let url = self.tabs[i].url().to_string();
        self.load_mode(i, url, false, None, crate::net::CacheMode::Reload);
    }

    /// Stop loading: drop the document request (the old page stays) and every pending
    /// sub-resource. ponytail: page fetch()/XHR and scripts already requested still arrive.
    pub fn stop(&mut self, i: usize) {
        let id = self.tabs[i].id;
        if let Some(req) = self.tabs[i].doc_req.take() {
            self.doc_reqs.remove(&req);
            self.refresh_title(i);
        }
        self.forget_handlers(id);
        self.chrome_dirty = true;
    }

    pub fn close_tab_remembered(&mut self, i: usize) {
        if self.tabs.len() == 1 {
            self.new_tab(NEWTAB); // the window keeps a tab: a new tab page, not the engine's HOME
        }
        let t = &self.tabs[i];
        if (t.url() != HOME && t.url() != NEWTAB) || t.history.len() > 1 {
            if self.shell.closed.len() == CLOSED_MAX {
                self.shell.closed.remove(0);
            }
            self.shell.closed.push((t.history.clone(), t.hist));
        }
        self.shell.zoom.remove(&t.id);
        self.close_tab(i);
    }

    /// Switch to the tab showing internal page `url`, else open it in a new tab.
    pub fn open_page(&mut self, url: &str) {
        match self.tabs.iter().position(|t| t.url().split('?').next() == Some(url)) {
            Some(k) => {
                self.activate(k);
                self.reload(k); // regenerate from the current profile
            }
            None => self.new_tab(url),
        }
    }

    /// Ctrl+D / the star: bookmark the current page, or remove its bookmark.
    pub fn toggle_bookmark(&mut self) {
        let t = &self.tabs[self.active];
        if !super::profile::recordable(t.url()) {
            return;
        }
        let (url, title) = (t.url().to_string(), t.title.clone());
        let on = self.shell.profile.toggle_bookmark(&url, &title);
        self.status = if on { format!("bookmarked {title}") } else { "bookmark removed".into() };
    }

    pub fn reopen_tab(&mut self) {
        let Some((history, hist)) = self.shell.closed.pop() else { return };
        self.new_tab(&history[hist]);
        let t = self.tabs.last_mut().unwrap();
        t.history = history;
        t.hist = hist;
    }

    pub fn sleep_background(&mut self) {
        let t0 = Instant::now();
        let (mut n, mut bytes, mut busy) = (0, 0, 0);
        for j in 0..self.tabs.len() {
            if j != self.active && matches!(self.tabs[j].state, State::Live(_)) {
                match self.sleep(j) {
                    Ok((_, b)) => {
                        n += 1;
                        bytes += b;
                    }
                    Err(_) => busy += 1,
                }
            }
        }
        let busy = if busy > 0 { format!(", {busy} still loading") } else { String::new() };
        self.status = format!("hibernated {n} background tabs ({}) in {:.1} ms{busy}", mb(bytes), t0.elapsed().as_secs_f64() * 1000.0);
        self.chrome_dirty = true;
    }

    pub fn toggle_panel(&mut self) {
        self.shell.panel = !self.shell.panel;
        self.content_dirty = true;
        self.chrome_dirty = true;
    }

    /// Zoom the active tab's site (remembered per site in the profile, as Chromium does).
    pub fn set_zoom(&mut self, z: f32) {
        let t = &self.tabs[self.active];
        let (id, url) = (t.id, t.url().to_string());
        self.shell.zoom.remove(&id); // an embedder's per-tab zoom gives way
        let default = (z - self.shell.settings.zoom).abs() < 0.001;
        self.shell.profile.set_site_zoom(&url, (!default).then_some(z));
        self.status = format!("zoom {:.0}%", z * 100.0);
        self.content_dirty = true;
        self.chrome_dirty = true;
    }

    pub fn zoom_step(&mut self, dir: isize) {
        let z = self.zoom();
        let k = ZOOMS.iter().position(|&v| v >= z - 0.001).unwrap_or(ZOOMS.len() - 1) as isize;
        let k = if dir > 0 && (ZOOMS[k as usize] - z).abs() > 0.001 { k } else { k + dir };
        self.set_zoom(ZOOMS[k.clamp(0, ZOOMS.len() as isize - 1) as usize]);
    }

    pub fn focus_address(&mut self) {
        let url = self.tabs[self.active].url();
        let text = if url == HOME || url == NEWTAB { String::new() } else { url.to_string() };
        self.shell.caret = text.chars().count();
        self.shell.select_all = !text.is_empty();
        self.edit = Some(text);
        self.omni_reset();
        if let Some(f) = &mut self.shell.find {
            f.focused = false;
        }
        self.chrome_dirty = true;
    }

    /// A press on the page: chrome fields lose focus, menus close.
    pub fn page_pressed(&mut self) {
        if self.edit.is_some() || self.shell.menu.is_some() || self.shell.find.as_ref().is_some_and(|f| f.focused) {
            self.chrome_dirty = true;
        }
        self.edit = None;
        self.shell.menu = None;
        if let Some(f) = &mut self.shell.find {
            f.focused = false;
        }
    }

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
        if id != "url" && !id.starts_with("om-") {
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
            (2, Some(k)) => self.shell.menu = Some(Menu { kind: MenuKind::Tab(k), x: x / self.ui_scale(), y: y / self.ui_scale() }),
            (2, None) if matches!(id.as_str(), "strip" | "new") => self.shell.menu = Some(Menu { kind: MenuKind::Strip, x: x / self.ui_scale(), y: y / self.ui_scale() }),
            (0, None) if id == "url" && self.edit.is_some() => {
                // Second click: caret to the end. ponytail: no caret placement by x.
                self.shell.select_all = false;
                self.shell.caret = self.edit.as_ref().map_or(0, |e| e.chars().count());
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
        if let Some(mut d) = self.shell.drag.filter(|_| left) {
            if (x - d.x0).abs() > 6.0 {
                d.moved = true;
            }
            if d.moved {
                let to = tab_at(self, self.wc(), x / self.ui_scale());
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
        if self.shell.drag.take().is_some_and(|d| d.moved) || self.shell.sb_drag.take().is_some() {
            self.chrome_dirty = true;
            self.content_dirty = true;
        }
    }

    /// Press on the page scrollbar (window pixels): thumb drag or page jump. True if taken.
    pub fn scrollbar_down(&mut self, x: f32, y: f32) -> bool {
        let Some((sx, _, _, ty, th, _)) = self.scrollbar() else { return false };
        if x < sx || y < CHROME_H as f32 {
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
        if self.shell.panel && y >= (CHROME_H + self.view().1 as usize) as f32 {
            let max = super::panel::console_len().saturating_sub(1);
            self.shell.console_scroll = if dy > 0.0 { (self.shell.console_scroll + 3).min(max) } else { self.shell.console_scroll.saturating_sub(3) };
            self.chrome_dirty = true;
            return true;
        }
        if y >= 38.0 * self.ui_scale() {
            return false;
        }
        if dy > 0.0 {
            self.shell.tab_scroll = self.shell.tab_scroll.saturating_sub(1);
        } else if dy < 0.0 {
            self.shell.tab_scroll += 1;
        }
        self.chrome_dirty = true;
        true
    }

    /// Typed text for the address bar or the find field. True if taken.
    pub fn shell_text(&mut self, text: &str) -> bool {
        if text.is_empty() {
            return false;
        }
        if self.edit.is_some() {
            self.address_insert(text);
            return true;
        }
        if let Some(f) = self.shell.find.as_mut().filter(|f| f.focused) {
            f.query.push_str(text);
            f.index = 0;
            self.find_step(0);
            return true;
        }
        false
    }

    fn address_insert(&mut self, text: &str) {
        let Some(e) = &mut self.edit else { return };
        if self.shell.select_all {
            e.clear();
            self.shell.caret = 0;
            self.shell.select_all = false;
        }
        let text: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        let at = byte_at(e, self.shell.caret);
        e.insert_str(at, &text);
        self.shell.caret += text.chars().count();
        self.chrome_dirty = true;
        self.omni_changed(true);
    }

    /// A key press (minifb key name). True when the chrome took it.
    pub fn shell_key(&mut self, key: &str, m: Mods) -> bool {
        let i = self.active;
        let digit = key.strip_prefix("Key").and_then(|d| d.parse::<usize>().ok());
        let taken = match key {
            "T" if m.ctrl && m.shift => {
                self.reopen_tab();
                true
            }
            "T" if m.ctrl => {
                self.command("new");
                true
            }
            "W" | "F4" if m.ctrl => {
                self.close_tab_remembered(i);
                true
            }
            "Tab" if m.ctrl => {
                let n = self.tabs.len();
                self.activate(if m.shift { (i + n - 1) % n } else { (i + 1) % n });
                true
            }
            _ if m.ctrl && !m.shift && digit.is_some_and(|d| d >= 1) => {
                let d = digit.unwrap();
                let k = if d == 9 { self.tabs.len() - 1 } else { d - 1 };
                if k < self.tabs.len() {
                    self.activate(k);
                }
                true
            }
            "L" if m.ctrl => {
                self.focus_address();
                true
            }
            "D" if m.alt => {
                self.focus_address();
                true
            }
            "F6" => {
                self.focus_address();
                true
            }
            "F" if m.ctrl && m.shift => {
                self.settings_command("s-hud");
                true
            }
            "F" if m.ctrl => {
                self.find_open();
                true
            }
            "Comma" if m.ctrl => {
                self.open_settings();
                true
            }
            "Escape" if self.shell.settings_open && self.edit.is_none() => {
                self.settings_command("s-close");
                true
            }
            "F3" => {
                self.find_open();
                self.find_step(if m.shift { -1 } else { 1 });
                true
            }
            "G" if m.ctrl => {
                self.find_open();
                self.find_step(if m.shift { -1 } else { 1 });
                true
            }
            "F5" | "R" if (key == "F5" && (m.shift || m.ctrl)) || (key == "R" && m.ctrl && m.shift) => {
                self.reload_hard(i);
                true
            }
            "F5" => {
                self.reload(i);
                true
            }
            "R" if m.ctrl => {
                self.reload(i);
                true
            }
            "F12" => {
                self.toggle_panel();
                true
            }
            "I" | "J" if m.ctrl && m.shift => {
                self.toggle_panel();
                true
            }
            "Equal" | "NumPadPlus" if m.ctrl => {
                self.zoom_step(1);
                true
            }
            "Minus" | "NumPadMinus" if m.ctrl => {
                self.zoom_step(-1);
                true
            }
            "Key0" | "NumPad0" if m.ctrl => {
                self.set_zoom(self.shell.settings.zoom);
                true
            }
            "H" if m.ctrl && m.shift => {
                self.sleep_background();
                true
            }
            "H" if m.ctrl && m.alt => {
                self.round_trip();
                true
            }
            "H" if m.ctrl => {
                self.open_page(HISTORY);
                true
            }
            "J" if m.ctrl && !m.shift => {
                self.open_page(DOWNLOADS);
                true
            }
            "O" if m.ctrl && m.shift => {
                self.open_page(BOOKMARKS);
                true
            }
            "D" if m.ctrl && !m.shift => {
                self.toggle_bookmark();
                true
            }
            "B" if m.ctrl && m.shift => {
                self.settings_command("s-bmbar");
                true
            }
            "Left" if m.alt => {
                self.go(i, -1);
                true
            }
            "Right" if m.alt => {
                self.go(i, 1);
                true
            }
            "Escape" if self.shell.menu.is_some() => {
                self.shell.menu = None;
                true
            }
            _ => false,
        };
        if taken {
            self.chrome_dirty = true;
            let wc = self.wc();
            scroll_to_active(self, wc);
            return true;
        }
        if self.edit.is_some() {
            self.address_key(key, m);
            return true;
        }
        if self.shell.find.as_ref().is_some_and(|f| f.focused) {
            self.find_key(key, m);
            return true;
        }
        false
    }

    fn address_key(&mut self, key: &str, m: Mods) {
        if self.omni_key(key, m) {
            self.chrome_dirty = true;
            return;
        }
        let Some(e) = self.edit.clone() else { return };
        let len = e.chars().count();
        let sel = self.shell.select_all;
        self.chrome_dirty = true;
        match key {
            "Enter" | "NumPadEnter" => {
                self.edit = None;
                if e.trim().is_empty() {
                    return;
                }
                if matches!(e.trim(), "sarko://settings" | "about:settings") {
                    self.open_settings();
                    return;
                }
                let url = normalize_url(&e);
                self.shell.profile.typed(&url);
                self.navigate_user(&url, m.alt);
            }
            "Escape" => self.edit = None,
            "Backspace" | "Delete" if sel => {
                self.edit = Some(String::new());
                self.shell.caret = 0;
                self.shell.select_all = false;
                self.omni_changed(false);
            }
            "Backspace" if self.shell.caret > 0 => {
                let mut e = e;
                let at = byte_at(&e, self.shell.caret - 1);
                e.remove(at);
                self.shell.caret -= 1;
                self.edit = Some(e);
                self.omni_changed(false);
            }
            "Delete" if self.shell.caret < len => {
                let mut e = e;
                e.remove(byte_at(&e, self.shell.caret));
                self.edit = Some(e);
                self.omni_changed(false);
            }
            "Left" => {
                self.shell.caret = if sel { 0 } else { self.shell.caret.saturating_sub(1) };
                self.shell.select_all = false;
            }
            "Right" => {
                self.shell.caret = if sel { len } else { (self.shell.caret + 1).min(len) };
                self.shell.select_all = false;
            }
            "Home" => {
                self.shell.caret = 0;
                self.shell.select_all = false;
            }
            "End" => {
                self.shell.caret = len;
                self.shell.select_all = false;
            }
            "A" if m.ctrl => self.shell.select_all = true,
            "C" if m.ctrl => crate::input::clip_set(&e),
            "X" if m.ctrl => {
                crate::input::clip_set(&e);
                self.edit = Some(String::new());
                self.shell.caret = 0;
                self.shell.select_all = false;
                self.omni_changed(false);
            }
            "V" if m.ctrl => {
                if let Some(t) = crate::input::clip_get() {
                    self.address_insert(t.trim());
                }
            }
            _ => {}
        }
    }

    fn find_key(&mut self, key: &str, m: Mods) {
        let Some(f) = self.shell.find.as_mut() else { return };
        self.chrome_dirty = true;
        match key {
            "Enter" | "NumPadEnter" => self.find_step(if m.shift { -1 } else { 1 }),
            "Escape" => self.find_close(),
            "Backspace" => {
                f.query.pop();
                f.index = 0;
                self.find_step(0);
            }
            "V" if m.ctrl => {
                if let Some(t) = crate::input::clip_get() {
                    f.query.push_str(t.lines().next().unwrap_or_default());
                    self.find_step(0);
                }
            }
            _ => {}
        }
    }

    /// The current state as one line per tab (tests, debugging).
    pub fn tabs_summary(&self) -> String {
        let mut s = String::new();
        for (k, t) in self.tabs.iter().enumerate() {
            let st = match t.state {
                State::Live(_) => "live",
                State::Asleep(_) => "asleep",
                State::Blank => "blank",
            };
            let busy = if is_loading(t) { " loading" } else { "" };
            s += &format!("{}{k} {st}{busy} {}\n", if k == self.active { "*" } else { " " }, t.url());
        }
        s
    }
}
