//! Popup menus (main, tab, strip, page, address bar), their keyboard navigation and the
//! toolbar tooltips.

use super::Browser;
use super::html::{ellipsize};
use super::MenuKind;
use crate::api::Life;
use crate::engine::{esc};

/// What a toolbar button does, for its tooltip.
pub fn hint(id: &str) -> Option<&'static str> {
    Some(match id {
        "back" => "Back (Alt+Left)",
        "fwd" => "Forward (Alt+Right)",
        "reload" => "Reload (Ctrl+R)",
        "stop" => "Stop loading (Esc)",
        "new" => "New tab (Ctrl+T)",
        "dl" => "Downloads (Ctrl+J)",
        "menu" => "Menu (Alt+F)",
        "star" => "Bookmark this tab (Ctrl+D)",
        "zoom" => "Zoom (Ctrl+0 resets)",
        "update" => "Restart to update sarko",
        _ => return None,
    })
}

impl Browser {
    /// A key while a menu is open: arrows, Home, End move the highlight, Enter picks it,
    /// Escape closes. Other keys keep their shortcuts.
    pub(super) fn menu_key(&mut self, key: &str) -> bool {
        let Some(m) = self.shell.menu else { return false };
        let ids: Vec<String> = entries(self, m.kind).into_iter().filter(|e| e.3 && !e.0.is_empty()).map(|e| e.0).collect();
        let at = self.shell.hover.as_ref().and_then(|h| ids.iter().position(|i| i == h));
        let n = ids.len();
        let to = match key {
            "Down" => at.map_or(0, |i| (i + 1) % n.max(1)),
            "Up" => at.map_or(n.saturating_sub(1), |i| (i + n - 1) % n),
            "Home" => 0,
            "End" => n.saturating_sub(1),
            "Enter" | "NumPadEnter" => {
                if let Some(i) = at {
                    self.command(&ids[i]);
                }
                return true;
            }
            "Escape" => {
                self.shell.menu = None;
                self.app.chrome_dirty = true;
                return true;
            }
            _ => return false,
        };
        self.shell.hover = ids.get(to).cloned();
        self.shell.hover_since = None;
        self.app.chrome_dirty = true;
        true
    }
}

/// Menu entries: (id, label, shortcut, enabled); id "" is a separator.
fn entries(app: &Browser, kind: MenuKind) -> Vec<(String, String, &'static str, bool)> {
    let e = |id: &str, label: &str, key: &'static str, on: bool| (id.to_string(), label.to_string(), key, on);
    let sep = || (String::new(), String::new(), "", true);
    let others_live = app.app.tab_infos().enumerate().any(|(j, t)| j != app.app.active && (t.life == Life::Live || app.app.remote_live(j)));
    let reopen = !app.shell.closed.is_empty();
    match kind {
        MenuKind::Tab(i) => {
            let t = app.app.tab_info(i).expect("menu tab");
            let asleep = t.life == Life::Asleep;
            let pin = if i < app.pinned() { "Unpin tab" } else { "Pin tab" };
            let mut v = vec![e(&format!("m-reload-{i}"), "Reload", if i == app.app.active { "Ctrl+R" } else { "" }, true), e(&format!("m-dup-{i}"), "Duplicate", "", true), e(&format!("m-pin-{i}"), pin, "", true)];
            v.push(sep());
            if asleep {
                v.push(e(&format!("m-wake-{i}"), "Wake tab", "", true));
            } else if i == app.app.active {
                v.push(e("m-roundtrip", "Hibernate and revive", "Ctrl+Alt+H", !t.loading));
            } else {
                v.push(e(&format!("m-sleep-{i}"), "Hibernate tab", "", (t.life == Life::Live || app.app.remote_live(i)) && !t.loading));
            }
            v.push(e("m-sleep-bg", "Hibernate background tabs", "Ctrl+Shift+H", others_live));
            v.push(sep());
            v.push(e(&format!("m-close-{i}"), "Close tab", if i == app.app.active { "Ctrl+W" } else { "" }, true));
            v.push(e(&format!("m-others-{i}"), "Close other tabs", "", app.app.tab_count() > 1));
            v.push(e("m-reopen", "Reopen closed tab", "Ctrl+Shift+T", reopen));
            v
        }
        MenuKind::Page => {
            let t = app.app.active_tab();
            let mut v = Vec::new();
            if !app.shell.ctx_link.is_empty() {
                v.extend([e("m-link-tab", "Open link in new tab", "", true), e("m-link-copy", "Copy link address", "", true), sep()]);
            }
            let text = app.shell.ctx_text.trim();
            if !text.is_empty() {
                let engine = super::settings::ENGINES[app.shell.settings.search.min(super::settings::ENGINES.len() - 1)].0;
                let short = ellipsize(&text.split_whitespace().collect::<Vec<_>>().join(" "), 14);
                v.extend([e("m-copy", "Copy", "Ctrl+C", true), e("m-search-sel", &format!("Search {engine} for \u{201c}{short}\u{201d}"), "", true), sep()]);
            }
            if app.shell.ctx_editable {
                v.extend([e("m-cut", "Cut", "Ctrl+X", !text.is_empty()), e("m-paste", "Paste", "Ctrl+V", true), sep()]);
            }
            v.extend([e("m-back", "Back", "Alt+Left", t.back > 0), e("m-fwd", "Forward", "Alt+Right", t.forward > 0), e("m-page-reload", "Reload", "Ctrl+R", true), sep(), e("m-save", "Save page", "Ctrl+S", !t.url.starts_with("sarko:")), e("m-source", "View page source", "Ctrl+U", !t.url.starts_with("sarko:")), e("m-inspect", "Inspect", "", true)]);
            v
        }
        MenuKind::Address => {
            let sel = app.url_selection().is_some();
            vec![e("m-ed-cut", "Cut", "Ctrl+X", sel), e("m-ed-copy", "Copy", "Ctrl+C", sel), e("m-ed-paste", "Paste", "Ctrl+V", true), e("m-ed-go", "Paste and go", "", true), sep(), e("m-ed-all", "Select all", "Ctrl+A", true)]
        }
        MenuKind::Strip => vec![e("m-new", "New tab", "Ctrl+T", true), e("m-reopen", "Reopen closed tab", "Ctrl+Shift+T", reopen), sep(), e("m-sleep-bg", "Hibernate background tabs", "Ctrl+Shift+H", others_live)],
        MenuKind::Main => {
            let mut v = vec![
            e("m-new", "New tab", "Ctrl+T", true),
            e("m-reopen", "Reopen closed tab", "Ctrl+Shift+T", reopen),
            sep(),
            e("m-history", "History", "Ctrl+H", true),
            e("m-downloads", "Downloads", "Ctrl+J", true),
            e("m-bookmarks", "Bookmarks", "Ctrl+Shift+O", true),
            e("m-star", if app.shell.profile.bookmarked(app.app.active_tab().url) { "Remove bookmark" } else { "Bookmark this tab" }, "Ctrl+D", super::profile::recordable(app.app.active_tab().url)),
            e("m-bmbar", if app.shell.settings.bookmarks_bar { "Hide bookmarks bar" } else { "Show bookmarks bar" }, "Ctrl+Shift+B", true),
            sep(),
            e("m-find", "Find in page", "Ctrl+F", true),
            e("m-save", "Save page", "Ctrl+S", !app.app.active_tab().url.starts_with("sarko:")),
            e("m-zoom-out", "Zoom out", "Ctrl+-", true),
            e("m-zoom-in", "Zoom in", "Ctrl++", true),
            e("m-zoom-reset", &format!("Reset zoom ({:.0}%)", app.app.zoom() * 100.0), "Ctrl+0", (app.app.zoom() - app.shell.settings.zoom).abs() > 0.001),
            sep(),
            e("m-devtools", "Developer tools", "F12", true),
            e("m-panel", if app.shell.panel { "Hide diagnostics" } else { "Diagnostics and console" }, "Shift+F12", true),
            e("m-theme", if app.shell.dark { "Light theme" } else { "Dark theme" }, "", true),
            e("m-settings", "Settings", "Ctrl+,", true),
            e("m-about", "About sarko", "", true),
            ];
            if crate::update::ready() {
                v.splice(0..0, [e("m-restart", "Restart to update sarko", "", true), sep()]);
            }
            v
        }
    }
}

/// Menu document and its height (CSS px).
pub fn menu(app: &Browser, kind: MenuKind) -> (String, f32) {
    let sh = &app.shell;
    let mut items = String::new();
    let mut h = 14.0;
    for (id, label, key, on) in entries(app, kind) {
        if id.is_empty() {
            items += "<div class='sep'></div>";
            h += 9.0;
            continue;
        }
        let class = if !on {
            "item off"
        } else if sh.hover.as_deref() == Some(id.as_str()) {
            "item hov"
        } else {
            "item"
        };
        let id = if on { id } else { format!("off-{id}") };
        items += &format!("<div class='{class}' id='{id}'><span class='l'>{}</span><span class='k'>{key}</span></div>", esc(&label));
        h += 30.0;
    }
    let css = r#".card { padding: 5px 0 }
.item { height: 30px; display: flex; align-items: center; margin: 0 5px; padding: 0 10px; border-radius: 7px; font-size: 12.5px }
.item.hov { background: var(--btn-hover) }
.item.off { color: var(--faint) }
.l { flex: 1 }
.k { color: var(--muted); font-size: 11.5px }
.sep { height: 1px; background: var(--line); margin: 4px 10px }"#;
    let html = super::html::card(sh, css, &format!("<div class='card'>{items}</div>"));
    (html, h)
}
