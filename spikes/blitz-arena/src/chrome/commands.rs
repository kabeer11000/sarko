//! What the chrome does: commands (element ids of the chrome documents double as command
//! names) and the tab operations behind them. Pointer handling is in mouse.rs, shortcuts and
//! the address bar and find field editors in keys.rs. All window-system independent: the shell passes window pixels, mouse
//! buttons (0 left, 1 middle, 2 right) and minifb key names (`format!("{key:?}")`), so the
//! headless test (selftest.rs) drives exactly what the window does.

use super::html::scroll_to_active;
use super::pages::{BOOKMARKS, DOWNLOADS, HISTORY, NEWTAB};
use super::{Menu, MenuKind, ZOOMS, is_loading, tab_of};
use crate::engine::{App, chrome_h, HOME, State, mb};
use std::time::Instant;
use crate::input::Mods;

/// Closed tabs remembered for Ctrl+Shift+T.
const CLOSED_MAX: usize = 25;

const CTRL: Mods = Mods { ctrl: true, shift: false, alt: false };

impl App {
    pub(super) fn wc(&self) -> f32 {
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
            "m-devtools" => self.open_devtools(None, "elements"),
            "m-inspect" => self.open_devtools(Some(self.shell.ctx_at), "elements"),
            "m-back" => self.go(i, -1),
            "m-fwd" => self.go(i, 1),
            "m-page-reload" => self.reload(i),
            "m-link-tab" => {
                let url = self.shell.ctx_link.clone();
                self.new_tab(&url);
                self.activate(i);
            }
            "m-link-copy" => crate::input::clip_set(&self.shell.ctx_link),
            "m-copy" => crate::input::clip_set(&self.shell.ctx_text),
            "m-search-sel" => {
                let q: String = url::form_urlencoded::byte_serialize(self.shell.ctx_text.trim().as_bytes()).collect();
                self.new_tab(&super::settings::search_url(&q));
            }
            "m-ed-cut" => self.address_key("X", CTRL),
            "m-ed-copy" => self.address_key("C", CTRL),
            "m-ed-paste" => self.address_key("V", CTRL),
            "m-ed-all" => self.address_key("A", CTRL),
            "m-ed-go" => {
                for (key, mods) in [("A", CTRL), ("V", CTRL), ("Enter", Mods::default())] {
                    self.address_key(key, mods);
                }
            }
            // ponytail: the page sees the Ctrl+X / Ctrl+V keydown too; add paste and cut
            // entry points in input/keyboard.rs if a site cares.
            "m-cut" | "m-paste" => {
                let (key, code) = if id == "m-cut" { ("x", "KeyX") } else { ("v", "KeyV") };
                self.key_down(key, code, CTRL);
                self.key_up(key, code, CTRL);
            }
            "m-source" => self.view_source(),
            "m-save" => self.save_page(&crate::forms::downloads_dir()),
            "panel-close" if self.shell.panel => self.toggle_panel(),
            "menu" => {
                let open = self.shell.menu.is_some_and(|m| m.kind == MenuKind::Main);
                self.shell.menu = (!open).then(|| Menu { kind: MenuKind::Main, x: self.wc() - 270.0, y: chrome_h() as f32 - 20.0 });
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
            "m-about" => self.open_page("sarko://settings/about"),
            "m-restart" => self.shell.restart = true,
            // The toolbar's update button opens the menu, whose first entry restarts.
            "update" => self.command("menu"),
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
                    let to = (k + 1).max(self.shell.pinned);
                    self.tabs.insert(to, t);
                    self.active = to;
                } else if let Some(k) = n("m-pin-") {
                    self.toggle_pin(k);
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
                    while let Some(j) = self.tabs.iter().enumerate().position(|(j, t)| j >= self.shell.pinned && t.id != keep) {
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
        if self.remote_go(i, delta) {
            return;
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
        let stop = crate::ipc::Msg::Page { op: crate::ipc::page_op::STOP, n: 0.0, text: String::new() };
        if self.remote_with(i, |tabs, j| tabs.send(j, &stop)).is_some() {
            return;
        }
        let id = self.tabs[i].id;
        if let Some(req) = self.tabs[i].doc_req.take() {
            self.doc_reqs.remove(&req);
            self.refresh_title(i);
        }
        self.forget_handlers(id);
        self.finish_load(i);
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
        self.overrides.zoom.remove(&t.id);
        self.close_tab(i);
    }

    /// Pin tab `k` (it moves to the end of the pinned ones) or unpin it (to their right).
    pub fn toggle_pin(&mut self, k: usize) {
        let active = self.tabs[self.active].id;
        let pin = k >= self.shell.pinned;
        let t = self.tabs.remove(k);
        self.shell.pinned = if pin { self.shell.pinned + 1 } else { self.shell.pinned - 1 };
        let to = if pin { self.shell.pinned - 1 } else { self.shell.pinned };
        self.tabs.insert(to, t);
        self.active = self.tabs.iter().position(|t| t.id == active).unwrap_or(to);
        self.chrome_dirty = true;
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
            if j != self.active && (matches!(self.tabs[j].state, State::Live(_)) || self.remote_live(j)) {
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

    /// DevTools for the active tab: the browser loop starts the server on demand and opens
    /// the front end (src/devtools `Devtools::open_ui`).
    pub fn open_devtools(&mut self, at: Option<(f32, f32)>, panel: &'static str) {
        let tab = self.tabs[self.active].id;
        self.shell.inspect = Some(crate::devtools::Request { tab, at, panel });
    }

    /// The page's context menu, at window pixels (x, y).
    pub fn page_menu(&mut self, x: f32, y: f32) {
        self.shell.ctx_at = (x, y);
        self.shell.ctx_link = self.link_at(x, y - chrome_h() as f32).or_else(|| self.hover_link()).unwrap_or_default();
        (self.shell.ctx_text, self.shell.ctx_editable) = self.page_context();
        // A page in its own process answers later (remote.rs `remote_tick` fills the menu).
        self.remote_input(|| crate::ipc::Msg::Page { op: crate::ipc::page_op::CONTEXT, n: 0.0, text: String::new() });
        self.shell.menu = Some(Menu { kind: MenuKind::Page, x: x / self.ui_scale(), y: y / self.ui_scale() });
        self.chrome_dirty = true;
    }

    /// The active page's selected text, and whether its focus takes text.
    pub(crate) fn page_context(&self) -> (String, bool) {
        let t = &self.tabs[self.active];
        let text = match (t.arena(), t.root()) {
            (Some(a), Some(r)) => a.enter(|| r.doc.get_selected_text().map(|s| crate::engine::outside_copy(&s))).unwrap_or_default(),
            _ => String::new(),
        };
        let editable = self.editable_focus() || matches!((t.arena(), t.root()), (Some(a), Some(r)) if a.enter(|| r.doc.caret.is_some()));
        (text, editable)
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
        self.overrides.zoom.remove(&id); // an embedder's per-tab zoom gives way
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
        self.shell.anchor = None;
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

    /// The current state as one line per tab (tests, debugging).
    pub fn tabs_summary(&self) -> String {
        let mut s = String::new();
        for (k, t) in self.tabs.iter().enumerate() {
            let st = match t.state {
                State::Live(_) => "live",
                State::Asleep(_) => "asleep",
                State::Blank => "blank",
                State::Remote(_) if self.remote_live(k) => "remote",
                State::Remote(_) => "remote-asleep",
            };
            let busy = if is_loading(t) { " loading" } else { "" };
            s += &format!("{}{k} {st}{busy} {}\n", if k == self.active { "*" } else { " " }, t.url());
        }
        s
    }
}
