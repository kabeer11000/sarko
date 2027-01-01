//! What the chrome does: commands (element ids of the chrome documents double as command
//! names) and the tab operations behind them. Pointer handling is in mouse.rs, shortcuts and
//! the address bar and find field editors in keys.rs. All window-system independent: the shell passes window pixels, mouse
//! buttons (0 left, 1 middle, 2 right) and minifb key names (`format!("{key:?}")`), so the
//! headless test (selftest.rs) drives exactly what the window does.

use super::Browser;
use super::html::scroll_to_active;
use super::pages::{BOOKMARKS, DOWNLOADS, HISTORY, NEWTAB};
use super::{Menu, MenuKind, ZOOMS, tab_of};
use super::chrome_h;
use crate::api::{Input, Life, send};
use crate::engine::{App, HOME, mb};
use std::time::Instant;
use crate::input::Mods;

/// Closed tabs remembered for Ctrl+Shift+T.
const CLOSED_MAX: usize = 25;

const CTRL: Mods = Mods { ctrl: true, shift: false, alt: false };

impl Browser {
    pub(super) fn wc(&self) -> f32 {
        self.app.w as f32
    }

    /// Run a chrome command (an element id of the chrome or a menu entry).
    pub fn command(&mut self, id: &str) {
        let i = self.app.active;
        if id != "menu" {
            self.shell.menu = None;
        }
        self.app.invalidate_chrome();
        let n = |p: &str| id.strip_prefix(p).and_then(|v| v.parse::<usize>().ok()).filter(|&k| k < self.app.tab_count());
        match id {
            "new" | "m-new" => {
                self.open_tab_url(NEWTAB);
                self.focus_address();
            }
            "m-history" => self.open_page(HISTORY),
            "m-downloads" | "dl" => self.open_page(DOWNLOADS),
            "m-bookmarks" => self.open_page(BOOKMARKS),
            "star" | "m-star" => self.toggle_bookmark(),
            "m-bmbar" => self.settings_command("s-bmbar"),
            "back" => self.app.go(i, -1),
            "fwd" => self.app.go(i, 1),
            "reload" => self.app.reload(i),
            "stop" => self.stop_load(i),
            "url" => self.focus_address(),
            "hib" | "m-roundtrip" | "p-roundtrip" => self.app.round_trip(),
            "m-sleep-bg" => self.sleep_background(),
            "panel" | "m-panel" => self.toggle_panel(),
            "m-devtools" => self.open_devtools(None, "elements"),
            "m-inspect" => self.open_devtools(Some(self.shell.ctx_at), "elements"),
            "m-back" => self.app.go(i, -1),
            "m-fwd" => self.app.go(i, 1),
            "m-page-reload" => self.app.reload(i),
            "m-link-tab" => {
                let url = self.shell.ctx_link.clone();
                self.open_from_page(&url);
                self.switch_tab(i);
            }
            "m-link-copy" => crate::input::clip_set(&self.shell.ctx_link),
            "m-copy" => crate::input::clip_set(&self.shell.ctx_text),
            "m-search-sel" => {
                let q: String = url::form_urlencoded::byte_serialize(self.shell.ctx_text.trim().as_bytes()).collect();
                self.app.new_tab(&super::settings::search_url(&q));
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
                // The scale only maps pointer coordinates; keys have none.
                for ev in [Input::KeyDown { key, code, mods: CTRL }, Input::KeyUp { key, code, mods: CTRL }] {
                    send(&mut self.app, 1.0, &ev);
                }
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
                crate::console::clear_console();
                self.shell.console_scroll = 0;
            }
            "p-copy" => crate::input::clip_set(&crate::console::console_text()),
            // Log summary of the last 3 days (src/logging/summary.rs) for bug reports.
            "m-diag" => {
                log::logger().flush();
                crate::input::clip_set(&crate::logging::summary::summary(&self.app.dir.join("logs"), 3));
            }
            _ => {
                if let Some(k) = id.strip_prefix("om-").and_then(|v| v.parse().ok()) {
                    self.omni_go(k, false);
                } else if let Some(url) = id.strip_prefix("bm-").and_then(|v| v.parse::<usize>().ok()).and_then(|k| self.shell.profile.bookmarks.get(k)).map(|b| b.url.clone()) {
                    self.navigate_user(&url, false);
                } else if let Some(k) = n("m-reload-") {
                    self.app.reload(k);
                } else if let Some(k) = n("m-dup-") {
                    let Some(url) = self.app.tab_info(k).map(|t| t.url.to_string()) else { return };
                    self.open_tab_url(&url);
                    let to = (k + 1).max(self.pinned());
                    self.app.move_tab(self.app.tab_count() - 1, to); // the new one, still active
                } else if let Some(k) = n("m-pin-") {
                    self.toggle_pin(k);
                } else if let Some(k) = n("m-wake-") {
                    match self.app.wake(k) {
                        Ok(ms) => self.app.set_status(format!("tab revived in {ms:.2} ms")),
                        Err(e) => self.app.set_status(e),
                    }
                } else if let Some(k) = n("m-sleep-") {
                    match self.app.sleep(k) {
                        Ok((ms, b)) => self.app.set_status(format!("tab hibernated: {} in {ms:.1} ms", mb(b))),
                        Err(e) => self.app.set_status(e),
                    }
                } else if let Some(k) = n("m-close-").or_else(|| n("close-")) {
                    self.close_tab_remembered(k);
                } else if let Some(k) = n("m-others-") {
                    let Some(keep) = self.app.tab_info(k).map(|t| t.id) else { return };
                    while let Some(j) = (self.pinned()..self.app.tab_count()).find(|&j| self.app.tab_info(j).is_some_and(|t| t.id != keep)) {
                        self.close_tab_remembered(j);
                    }
                } else if let Some(k) = tab_of(id).filter(|&k| k < self.app.tab_count()) {
                    self.switch_tab(k);
                }
            }
        }
        let wc = self.wc();
        scroll_to_active(self, wc);
    }

    /// The stop button and Escape: `stop`, and the load bar ends at once. (A tab in its own
    /// process reports its own end.)
    pub(super) fn stop_load(&mut self, i: usize) {
        let remote = self.app.tab_info(i).is_some_and(|t| matches!(t.life, Life::Remote { .. }));
        self.app.stop(i);
        if !remote {
            self.finish_load(i);
        }
    }

    pub fn close_tab_remembered(&mut self, i: usize) {
        if self.app.tab_count() == 1 {
            self.open_tab_url(NEWTAB); // the window keeps a tab: a new tab page, not the engine's HOME
        }
        let Some(t) = self.app.tab_info(i) else { return };
        let id = t.id;
        if (t.url != HOME && t.url != NEWTAB) || t.back + t.forward > 0 {
            if let Some((history, hist)) = self.app.history(i).map(|(h, at)| (h.to_vec(), at)) {
                if self.shell.closed.len() == CLOSED_MAX {
                    self.shell.closed.remove(0);
                }
                self.shell.closed.push((history, hist));
            }
        }
        self.app.reset_tab_zoom(id);
        self.shell.pinned.remove(&id);
        self.app.close_tab(i);
        self.edit = None;
        self.sync_pins();
    }

    /// Activate tab `i` for the user: the find bar and the address being typed stay behind.
    pub fn switch_tab(&mut self, i: usize) {
        if i < self.app.tab_count() {
            if i != self.app.active {
                self.find_close(); // its matches belong to the tab being left
            }
            self.edit = None;
        }
        self.app.activate(i);
    }

    /// How many tabs lead the strip pinned.
    pub fn pinned(&self) -> usize {
        self.app.tab_infos().take_while(|t| self.shell.pinned.contains(&t.id)).count()
    }

    /// Keep the session's `pinned` line current.
    pub(super) fn sync_pins(&mut self) {
        let n = self.pinned();
        let line = (n > 0).then(|| format!("pinned\t{n}"));
        if self.app.host_lines.iter().find(|l| l.starts_with("pinned\t")) != line.as_ref() {
            self.app.host_lines.retain(|l| !l.starts_with("pinned\t"));
            self.app.host_lines.extend(line);
        }
    }

    /// `restore_session_after` with the browser's own line of the session: the pinned tabs.
    pub fn restore_browser_session(&mut self, strikes: u32, listed: impl FnOnce(&mut Self)) -> bool {
        App::restore_session_into(self, strikes, |br| {
            let n = br.app.host_lines.iter().find_map(|l| l.strip_prefix("pinned\t")?.parse().ok()).unwrap_or(0);
            br.shell.pinned = br.app.tab_infos().take(n).map(|t| t.id).collect();
            // The session names tabs by their address: history knows their titles.
            for i in 0..br.app.tab_count() {
                let title = br.app.tab_info(i).and_then(|t| br.shell.profile.entry(t.url)).map(|v| v.title.clone());
                if let Some(title) = title.filter(|t| !t.is_empty()) {
                    br.app.name_tab(i, title);
                }
            }
            listed(br);
        })
    }

    /// Pin tab `k` (it moves to the end of the pinned ones) or unpin it (to their right).
    pub fn toggle_pin(&mut self, k: usize) {
        let n = self.pinned();
        let pin = k >= n;
        let Some(id) = self.app.tab_info(k).map(|t| t.id) else { return };
        if pin {
            self.shell.pinned.insert(id);
        } else {
            self.shell.pinned.remove(&id);
        }
        self.app.move_tab(k, if pin { n } else { n - 1 });
        self.sync_pins();
        self.app.invalidate_chrome();
    }

    /// Switch to the tab showing internal page `url`, else open it in a new tab.
    pub fn open_page(&mut self, url: &str) {
        let shown = self.app.tab_infos().position(|t| t.url.split('?').next() == Some(url));
        match shown {
            Some(k) => {
                self.switch_tab(k);
                self.app.reload(k); // regenerate from the current profile
            }
            None => self.open_tab_url(url),
        }
    }

    /// Ctrl+D / the star: bookmark the current page, or remove its bookmark.
    pub fn toggle_bookmark(&mut self) {
        let t = self.app.active_tab();
        if !super::profile::recordable(t.url) {
            return;
        }
        let (url, title) = (t.url.to_string(), t.title.to_string());
        let on = self.shell.profile.toggle_bookmark(&url, &title);
        self.app.set_status(if on { format!("bookmarked {title}") } else { "bookmark removed".into() });
    }

    pub fn reopen_tab(&mut self) {
        let Some((history, hist)) = self.shell.closed.pop() else { return };
        let url = history[hist].clone();
        self.app.push_active_tab(history, hist);
        self.visit(self.app.active, url, false);
    }

    pub fn sleep_background(&mut self) {
        let t0 = Instant::now();
        let (mut n, mut bytes, mut busy) = (0, 0, 0);
        for j in 0..self.app.tab_count() {
            if j != self.app.active && (self.app.tab_info(j).is_some_and(|t| t.life == Life::Live) || self.app.remote_live(j)) {
                match self.app.sleep(j) {
                    Ok((_, b)) => {
                        n += 1;
                        bytes += b;
                    }
                    Err(_) => busy += 1,
                }
            }
        }
        let busy = if busy > 0 { format!(", {busy} still loading") } else { String::new() };
        log::info!(target: "chrome", "hibernated {n} background tabs ({}) in {:.1} ms{busy}", mb(bytes), t0.elapsed().as_secs_f64() * 1000.0);
        self.app.set_status(format!("{n} background tab{} put to sleep{busy}", if n == 1 { "" } else { "s" }));
        self.app.invalidate_chrome();
    }

    /// DevTools for the active tab: the browser loop starts the server on demand and opens
    /// the front end (src/devtools `Devtools::open_ui`).
    pub fn open_devtools(&mut self, at: Option<(f32, f32)>, panel: &'static str) {
        let tab = self.app.active_tab().id;
        self.shell.inspect = Some(crate::devtools::Request { tab, at, panel });
    }

    /// The page's context menu, at window pixels (x, y).
    pub fn page_menu(&mut self, x: f32, y: f32) {
        self.shell.ctx_at = (x, y);
        self.shell.ctx_link = self.app.link_at(x, y - chrome_h() as f32).or_else(|| self.app.hover_link()).unwrap_or_default();
        (self.shell.ctx_text, self.shell.ctx_editable) = self.app.selection();
        // A page in its own process answers later (remote.rs `remote_tick` fills the menu).
        self.app.remote_input(|| crate::ipc::Msg::Page { op: crate::ipc::page_op::CONTEXT, n: 0.0, text: String::new() });
        self.shell.menu = Some(Menu { kind: MenuKind::Page, x: x, y: y });
        self.app.invalidate_chrome();
    }

    pub fn toggle_panel(&mut self) {
        self.shell.panel = !self.shell.panel;
        self.sync_insets();
        self.app.invalidate_content();
        self.app.invalidate_chrome();
    }

    /// Zoom the active tab's site (remembered per site in the profile, as Chromium does).
    pub fn set_zoom(&mut self, z: f32) {
        let t = self.app.active_tab();
        let (id, url) = (t.id, t.url.to_string());
        self.app.reset_tab_zoom(id); // an embedder's per-tab zoom gives way
        let default = (z - self.shell.settings.zoom).abs() < 0.001;
        self.shell.profile.set_site_zoom(&url, (!default).then_some(z));
        self.sync_zoom();
        self.app.set_status(format!("zoom {:.0}%", z * 100.0));
        self.app.invalidate_content();
        self.app.invalidate_chrome();
    }

    pub fn zoom_step(&mut self, dir: isize) {
        let z = self.app.zoom();
        let k = ZOOMS.iter().position(|&v| v >= z - 0.001).unwrap_or(ZOOMS.len() - 1) as isize;
        let k = if dir > 0 && (ZOOMS[k as usize] - z).abs() > 0.001 { k } else { k + dir };
        self.set_zoom(ZOOMS[k.clamp(0, ZOOMS.len() as isize - 1) as usize]);
    }

    pub fn focus_address(&mut self) {
        let url = self.app.active_tab().url;
        let text = if url == HOME || url == NEWTAB { String::new() } else { url.to_string() };
        self.shell.caret = text.chars().count();
        self.shell.select_all = !text.is_empty();
        self.shell.anchor = None;
        self.edit = Some(text);
        self.omni_reset();
        if let Some(f) = &mut self.shell.find {
            f.focused = false;
        }
        self.app.invalidate_chrome();
    }

    /// A press on the page: chrome fields lose focus, menus close.
    pub fn page_pressed(&mut self) {
        if self.edit.is_some() || self.shell.menu.is_some() || self.shell.find.as_ref().is_some_and(|f| f.focused) {
            self.app.invalidate_chrome();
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
        for (k, t) in self.app.tab_infos().enumerate() {
            let st = match t.life {
                Life::Live => "live",
                Life::Asleep => "asleep",
                Life::Blank => "blank",
                Life::Remote { .. } if self.app.remote_live(k) => "remote",
                Life::Remote { .. } => "remote-asleep",
            };
            let busy = if t.loading { " loading" } else { "" };
            s += &format!("{}{k} {st}{busy} {}\n", if k == self.app.active { "*" } else { " " }, t.url);
        }
        s
    }
}
