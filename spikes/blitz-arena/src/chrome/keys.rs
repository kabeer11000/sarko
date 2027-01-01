//! Typed text and keyboard shortcuts (minifb key names, `format!("{key:?}")`), and the
//! address bar and find field editors.

use super::Browser;
use super::html::scroll_to_active;
use super::pages::{BOOKMARKS, DOWNLOADS, HISTORY};
use crate::engine::{normalize_url};
use crate::input::Mods;

fn byte_at(s: &str, chars: usize) -> usize {
    s.char_indices().nth(chars).map_or(s.len(), |(b, _)| b)
}

impl Browser {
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
        self.delete_selection();
        let Some(e) = &mut self.edit else { return };
        let text: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        let at = byte_at(e, self.shell.caret);
        e.insert_str(at, &text);
        self.shell.caret += text.chars().count();
        self.app.invalidate_chrome();
        self.omni_changed(true);
    }

    fn delete_selection(&mut self) -> bool {
        let range = self.url_selection();
        (self.shell.anchor, self.shell.select_all) = (None, false);
        let (Some((a, b)), Some(e)) = (range, &mut self.edit) else { return false };
        e.replace_range(byte_at(e, a)..byte_at(e, b), "");
        self.shell.caret = a;
        true
    }

    /// Caret movement; `shift` extends the selection, otherwise it collapses to the side moved to.
    fn move_caret(&mut self, key: &str, shift: bool) {
        let len = self.edit.as_ref().map_or(0, |e| e.chars().count());
        let c = self.shell.caret.min(len);
        let sel = self.url_selection();
        if shift {
            if self.shell.select_all {
                self.shell.caret = len;
                self.shell.anchor = Some(0);
            } else if self.shell.anchor.is_none() {
                self.shell.anchor = Some(c);
            }
        } else {
            self.shell.anchor = None;
        }
        self.shell.select_all = false;
        let c = if shift { self.shell.caret.min(len) } else { c };
        self.shell.caret = match (key, sel.filter(|_| !shift)) {
            ("Left", Some((a, _))) => a,
            ("Right", Some((_, b))) => b,
            ("Left", None) => c.saturating_sub(1),
            ("Right", None) => (c + 1).min(len),
            ("Home", _) => 0,
            _ => len,
        };
    }

    /// A key press (minifb key name). True when the chrome took it.
    pub fn shell_key(&mut self, key: &str, m: Mods) -> bool {
        if self.menu_key(key) {
            return true;
        }
        let i = self.app.active;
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
                let n = self.app.tab_count();
                self.switch_tab(if m.shift { (i + n - 1) % n } else { (i + 1) % n });
                true
            }
            _ if m.ctrl && !m.shift && digit.is_some_and(|d| d >= 1) => {
                let d = digit.unwrap();
                let k = if d == 9 { self.app.tab_count() - 1 } else { d - 1 };
                if k < self.app.tab_count() {
                    self.switch_tab(k);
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
            "F10" if !m.shift => {
                self.command("menu");
                self.menu_key("Down");
                true
            }
            "F" | "E" if m.alt && !m.ctrl => {
                self.command("menu");
                self.menu_key("Down");
                true
            }
            "U" if m.ctrl && !m.shift && !m.alt => {
                self.view_source();
                true
            }
            // ponytail: the page does not get Ctrl+S first; offer it (and preventDefault) if an
            // editor site needs it.
            "S" if m.ctrl && !m.shift && !m.alt => {
                self.save_page(&crate::api::downloads::downloads_dir());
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
                self.app.reload_hard(i);
                true
            }
            "F5" => {
                self.app.reload(i);
                true
            }
            "R" if m.ctrl => {
                self.app.reload(i);
                true
            }
            "F12" if m.shift => {
                self.toggle_panel();
                true
            }
            "F12" => {
                self.open_devtools(None, "elements");
                true
            }
            "I" if m.ctrl && m.shift => {
                self.open_devtools(None, "elements");
                true
            }
            "J" if m.ctrl && m.shift => {
                self.open_devtools(None, "console");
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
            "PageDown" | "PageUp" if m.ctrl => {
                let n = self.app.tab_count();
                self.switch_tab((i + if key == "PageDown" { 1 } else { n - 1 }) % n);
                true
            }
            "Delete" if m.ctrl && m.shift => {
                self.navigate_user("sarko://settings/privacy?confirm=1", true);
                true
            }
            "Home" if m.alt => {
                let home = super::settings::home_url(&self.shell.settings);
                self.navigate_user(&home, false);
                true
            }
            "Escape" if self.shell.menu.is_none() && self.edit.is_none() && self.busy(i) && !self.shell.find.as_ref().is_some_and(|f| f.focused) => {
                self.stop_load(i);
                true
            }
            "H" if m.ctrl && m.shift => {
                self.sleep_background();
                true
            }
            "H" if m.ctrl && m.alt => {
                self.app.round_trip();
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
                self.app.go(i, -1);
                true
            }
            "Right" if m.alt => {
                self.app.go(i, 1);
                true
            }
            _ => false,
        };
        if taken {
            self.app.invalidate_chrome();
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

    pub(super) fn address_key(&mut self, key: &str, m: Mods) {
        if self.omni_key(key, m) {
            self.app.invalidate_chrome();
            return;
        }
        let Some(e) = self.edit.clone() else { return };
        let len = e.chars().count();
        self.app.invalidate_chrome();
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
            "Backspace" | "Delete" if self.delete_selection() => self.omni_changed(false),
            "Backspace" if self.shell.caret > 0 => {
                let mut e = e;
                e.remove(byte_at(&e, self.shell.caret - 1));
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
            "Left" | "Right" | "Home" | "End" => self.move_caret(key, m.shift),
            "A" if m.ctrl => {
                self.shell.select_all = true;
                self.shell.anchor = None;
                self.shell.caret = len;
            }
            "C" | "X" if m.ctrl => {
                let Some((a, b)) = self.url_selection() else { return };
                crate::api::clip_set(&e[byte_at(&e, a)..byte_at(&e, b)]);
                if key == "X" && self.delete_selection() {
                    self.omni_changed(false);
                }
            }
            "V" if m.ctrl => {
                if let Some(t) = crate::api::clip_get() {
                    self.address_insert(t.trim());
                }
            }
            _ => {}
        }
    }

    fn find_key(&mut self, key: &str, m: Mods) {
        let Some(f) = self.shell.find.as_mut() else { return };
        self.app.invalidate_chrome();
        match key {
            "Enter" | "NumPadEnter" => self.find_step(if m.shift { -1 } else { 1 }),
            "Escape" => self.find_close(),
            "Backspace" => {
                f.query.pop();
                f.index = 0;
                self.find_step(0);
            }
            "V" if m.ctrl => {
                if let Some(t) = crate::api::clip_get() {
                    f.query.push_str(t.lines().next().unwrap_or_default());
                    self.find_step(0);
                }
            }
            _ => {}
        }
    }
}
