//! Omnibox: suggestions under the address bar while typing. Local matches (history, bookmarks,
//! open tabs, ranked by frecency) are computed synchronously on every edit without allocating
//! per candidate; remote search suggestions come from the search engine's public suggest
//! endpoint and are merged in when they arrive (never blocking a keystroke). Inline
//! autocompletion completes the best URL prefix match to its host, as Chromium does.
//!
//! Privacy: a remote request carries only the typed text, only when it reads as a search (a
//! URL being typed is never sent), only when the setting is on, without cookies and outside
//! the HTTP cache (net.rs kind "suggest").
//!
//! State lives in `Shell::omni` on the system heap; the dropdown is a chrome layer.

use super::html::{base_css, colour, icon};
use super::profile::{self, frecency};
use crate::engine::{App, esc, normalize_url};
use crate::input::Mods;
use crate::net::Fetcher;
use std::time::Instant;

/// Rows shown at most, and of those at most this many local matches.
const ROWS: usize = 8;
const LOCAL: usize = 5;
/// Dropdown row height (CSS px).
pub const ROW_H: f32 = 34.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// Navigate to what was typed (a URL).
    Url,
    /// Search for the text.
    Search,
    History,
    Bookmark,
    /// Switch to an open tab.
    Tab,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub kind: Kind,
    pub title: String,
    /// Where Enter goes.
    pub url: String,
    /// Text the field shows while the row is selected with the arrow keys.
    pub fill: String,
}

#[derive(Default)]
pub struct Omni {
    /// What the user typed (Escape returns to it after arrowing through rows).
    pub typed: String,
    pub items: Vec<Item>,
    pub sel: usize,
    /// Inline completion shown selected after the typed text.
    pub inline: String,
    local: Vec<Item>,
    remote: Vec<String>,
    fetcher: Option<Fetcher>,
    /// Request id whose answer is still wanted, when it was sent and for which text.
    want: Option<(u32, Instant, String)>,
    next: u32,
    /// Keystroke-to-local-suggestions and send-to-merge of the last remote answer (ms).
    pub local_ms: f64,
    pub remote_ms: f64,
}

impl Omni {
    pub fn clear(&mut self) {
        self.items.clear();
        self.local.clear();
        self.remote.clear();
        self.inline.clear();
        self.sel = 0;
        self.want = None;
    }

    pub fn pending(&self) -> bool {
        self.want.is_some()
    }
}

/// Byte offset of `needle` (already lower case ASCII-wise) in `hay`, ASCII case-insensitive.
pub fn find_ci(hay: &str, needle: &str) -> Option<usize> {
    let (h, n) = (hay.as_bytes(), needle.as_bytes());
    if n.is_empty() {
        return Some(0);
    }
    if n.len() > h.len() {
        return None;
    }
    (0..=h.len() - n.len()).find(|&i| h[i..i + n.len()].iter().zip(n).all(|(a, b)| a.to_ascii_lowercase() == *b))
}

fn starts_ci(hay: &str, needle: &str) -> bool {
    hay.len() >= needle.len() && hay.as_bytes()[..needle.len()].iter().zip(needle.as_bytes()).all(|(a, b)| a.to_ascii_lowercase() == *b)
}

/// Byte offset where a URL's typed form starts (after the scheme and "www.").
fn stripped_at(url: &str) -> usize {
    let after = url.find("://").map_or(0, |i| i + 3);
    after + if url[after..].starts_with("www.") { 4 } else { 0 }
}

/// What-you-typed: (navigation target, true if it is a search).
pub fn classify(text: &str) -> (String, bool) {
    let t = text.trim();
    let target = normalize_url(t);
    let q: String = url::form_urlencoded::byte_serialize(t.as_bytes()).collect();
    let search = target == super::settings::search_url(&q);
    (target, search)
}

/// Local matches for `q` (lower case, trimmed), best first, plus the inline completion
/// (the completed text after `q`, and the URL Enter then goes to).
fn rank(app: &App, q: &str) -> (Vec<Item>, Option<(String, String)>) {
    let now = profile::now();
    let p = &app.shell.profile;
    let one_word = !q.contains(char::is_whitespace);
    let mut scored: Vec<(f64, Kind, &str, &str)> = Vec::new();
    let mut best_prefix: Option<(f64, &str)> = None;
    for v in &p.history {
        let s = &v.url[stripped_at(&v.url)..];
        let prefix = one_word && starts_ci(s, q);
        if !prefix && !super::pages::matches_words(q, &v.title, s) {
            continue;
        }
        let title_word = find_ci(&v.title, q).is_some_and(|i| i == 0 || !v.title.as_bytes()[i - 1].is_ascii_alphanumeric());
        let mut score = frecency(v, now).max(0.1) * if prefix { 4.0 } else if title_word { 2.0 } else { 1.0 };
        if p.bookmarked(&v.url) {
            score *= 1.5;
        }
        if prefix && best_prefix.is_none_or(|(b, _)| score > b) {
            best_prefix = Some((score, v.url.as_str()));
        }
        scored.push((score, Kind::History, v.url.as_str(), v.title.as_str()));
    }
    for b in &p.bookmarks {
        if p.entry(&b.url).is_some() {
            continue; // scored with its history entry
        }
        let s = &b.url[stripped_at(&b.url)..];
        let prefix = one_word && starts_ci(s, q);
        if prefix || super::pages::matches_words(q, &b.title, s) {
            let score = if prefix { 6.0 } else { 1.5 };
            if prefix && best_prefix.is_none_or(|(x, _)| score > x) {
                best_prefix = Some((score, b.url.as_str()));
            }
            scored.push((score, Kind::Bookmark, b.url.as_str(), b.title.as_str()));
        }
    }
    for (i, t) in app.tabs.iter().enumerate() {
        if i != app.active && t.url().starts_with("http") && super::pages::matches_words(q, &t.title, &t.url()[stripped_at(t.url())..]) {
            let score = p.entry(t.url()).map_or(1.0, |v| frecency(v, now)).max(1.0) * 3.0;
            scored.push((score, Kind::Tab, t.url(), t.title.as_str()));
        }
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    // Inline completion: the best prefix match, completed to the end of its host unless the
    // typed text already reaches into the path.
    let inline = best_prefix.and_then(|(_, url)| {
        let at = stripped_at(url);
        let s = &url[at..];
        let end = if q.contains('/') { s.len() } else { s.find('/').map_or(s.len(), |i| i + 1) };
        let done = &s[..end];
        (done.len() > q.len()).then(|| (done[q.len()..].to_string(), format!("{}{done}", &url[..at])))
    });
    let mut items: Vec<Item> = Vec::new();
    for (_, kind, url, title) in scored {
        if items.len() == LOCAL {
            break;
        }
        // One row per URL; a tab row beats a history row for the same page.
        if let Some(j) = items.iter().position(|it| it.url == url) {
            if kind == Kind::Tab && items[j].kind != Kind::Tab {
                items[j].kind = Kind::Tab;
            }
            continue;
        }
        let shown = if title.is_empty() { profile::site(url).to_string() } else { title.to_string() };
        items.push(Item { kind, title: shown, url: url.to_string(), fill: url.to_string() });
    }
    (items, inline)
}

impl App {
    /// The address bar got focus: start with no suggestions.
    pub fn omni_reset(&mut self) {
        self.shell.omni.clear();
        self.shell.omni.typed = self.edit.clone().unwrap_or_default();
    }

    /// The typed text changed. `allow_inline`: the edit added text (inline completion is not
    /// offered after deleting, so Backspace removes what the user typed).
    pub fn omni_changed(&mut self, allow_inline: bool) {
        let t0 = Instant::now();
        let text = self.edit.clone().unwrap_or_default();
        let o = &mut self.shell.omni;
        o.typed = text.clone();
        o.sel = 0;
        o.inline.clear();
        let q = text.trim().to_lowercase();
        if q.is_empty() {
            o.clear();
            return;
        }
        let caret_at_end = self.shell.caret >= text.chars().count();
        let (local, inline) = rank(self, &q);
        let (target, search) = classify(&text);
        let typed_item = Item { kind: if search { Kind::Search } else { Kind::Url }, title: text.trim().to_string(), url: target, fill: text.clone() };
        let mut items = Vec::new();
        let o = &mut self.shell.omni;
        if let Some((rest, url)) = inline.filter(|_| allow_inline && caret_at_end && !text.ends_with(char::is_whitespace)) {
            // The row Enter takes: the completed URL (its history title if known).
            let title = self.shell.profile.entry(&url).map(|v| v.title.clone()).filter(|t| !t.is_empty()).unwrap_or_else(|| format!("{text}{rest}"));
            items.push(Item { kind: Kind::History, title, fill: url.clone(), url });
            o.inline = rest;
        }
        items.push(typed_item);
        o.local = local;
        o.remote.clear();
        o.items = items;
        self.omni_merge();
        self.shell.omni.local_ms = t0.elapsed().as_secs_f64() * 1000.0;
        // Remote suggestions for searches only.
        let o = &mut self.shell.omni;
        o.want = None;
        if search && self.shell.settings.suggest {
            let engine = super::settings::ENGINES[self.shell.settings.search.min(super::settings::ENGINES.len() - 1)];
            let q: String = url::form_urlencoded::byte_serialize(text.trim().as_bytes()).collect();
            let id = o.next;
            o.next = o.next.wrapping_add(1);
            o.want = Some((id, Instant::now(), text.clone()));
            o.fetcher.get_or_insert_with(Fetcher::new).start_kind(0, id, format!("{}{q}", engine.2), "suggest");
        }
    }

    /// Rows = the first rows (inline match, what-you-typed) + local matches + remote ones.
    fn omni_merge(&mut self) {
        let o = &mut self.shell.omni;
        let fixed = o.items.iter().position(|it| matches!(it.kind, Kind::Url | Kind::Search)).map_or(o.items.len(), |i| i + 1);
        o.items.truncate(fixed);
        for it in &o.local {
            if o.items.len() >= ROWS {
                break;
            }
            if !o.items.iter().any(|x| x.url == it.url) {
                o.items.push(it.clone());
            }
        }
        let typed = o.typed.trim().to_lowercase();
        for s in &o.remote {
            if o.items.len() >= ROWS {
                break;
            }
            if s.to_lowercase() == typed {
                continue;
            }
            let q: String = url::form_urlencoded::byte_serialize(s.as_bytes()).collect();
            let url = super::settings::search_url(&q);
            if !o.items.iter().any(|x| x.url == url) {
                o.items.push(Item { kind: Kind::Search, title: s.clone(), url, fill: s.clone() });
            }
        }
        o.sel = o.sel.min(o.items.len().saturating_sub(1));
    }

    /// Take a remote answer. True if the rows changed.
    pub fn omni_tick(&mut self) -> bool {
        let o = &mut self.shell.omni;
        let Some(f) = &o.fetcher else { return false };
        let mut changed = false;
        for (_, id, res) in f.poll() {
            let Some((want, sent, text)) = o.want.clone() else { continue };
            if id != want {
                continue;
            }
            o.want = None;
            if self.edit.as_deref() != Some(text.as_str()) && o.typed != text {
                continue; // the text moved on
            }
            let list = res.ok().filter(|r| r.status < 400).map(|r| parse_suggest(&r.body)).unwrap_or_default();
            o.remote = list;
            o.remote_ms = sent.elapsed().as_secs_f64() * 1000.0;
            changed = true;
        }
        if changed && self.edit.is_some() {
            self.omni_merge();
            self.chrome_dirty = true;
        }
        changed
    }

    /// Keys the dropdown takes before the field editor. True if taken.
    pub fn omni_key(&mut self, key: &str, m: Mods) -> bool {
        let n = self.shell.omni.items.len();
        match key {
            "Down" | "Up" | "Tab" if n > 0 => {
                let up = key == "Up" || (key == "Tab" && m.shift);
                let o = &mut self.shell.omni;
                o.sel = if up { (o.sel + n - 1) % n } else { (o.sel + 1) % n };
                o.inline.clear();
                let fill = o.items[o.sel].fill.clone();
                self.shell.caret = fill.chars().count();
                self.shell.select_all = false;
                self.shell.anchor = None;
                self.edit = Some(fill);
                true
            }
            // After arrowing through rows, Escape returns to the typed text; otherwise it
            // leaves the field (the editor's own Escape).
            "Escape" if n > 0 && self.edit.as_deref() != Some(self.shell.omni.typed.as_str()) => {
                let typed = self.shell.omni.typed.clone();
                self.shell.omni.clear();
                self.shell.caret = typed.chars().count();
                self.edit = Some(typed);
                true
            }
            "Delete" if m.shift && n > 0 => {
                let it = self.shell.omni.items[self.shell.omni.sel].clone();
                if matches!(it.kind, Kind::History | Kind::Tab) && self.shell.profile.forget(&it.url) {
                    let typed = self.shell.omni.typed.clone();
                    self.shell.caret = typed.chars().count();
                    self.edit = Some(typed);
                    self.omni_changed(false);
                }
                true
            }
            "Right" | "End" if !self.shell.omni.inline.is_empty() => {
                let full = format!("{}{}", self.edit.as_deref().unwrap_or_default(), self.shell.omni.inline);
                self.shell.caret = full.chars().count();
                self.edit = Some(full);
                self.omni_changed(false);
                true
            }
            "Backspace" | "Delete" if !self.shell.omni.inline.is_empty() => {
                self.omni_changed(false); // drops the completion only
                true
            }
            "Enter" | "NumPadEnter" if n > 0 => {
                let k = self.shell.omni.sel;
                self.omni_go(k, m.alt);
                true
            }
            _ => false,
        }
    }

    /// Go where row `k` points (a click or Enter).
    pub fn omni_go(&mut self, k: usize, new_tab: bool) {
        let Some(it) = self.shell.omni.items.get(k).cloned() else { return };
        self.edit = None;
        self.shell.omni.clear();
        self.chrome_dirty = true;
        if it.kind == Kind::Tab {
            if let Some(j) = self.tabs.iter().position(|t| t.url() == it.url) {
                return self.activate(j);
            }
        }
        if it.kind != Kind::Search {
            self.shell.profile.typed(&it.url);
        }
        self.navigate_user(&it.url, new_tab);
    }

    /// A navigation the user asked for in the chrome (may go to sarko:// pages).
    pub fn navigate_user(&mut self, url: &str, new_tab: bool) {
        self.shell.user_nav = true;
        if new_tab {
            self.new_tab(url);
        } else {
            let i = self.active;
            self.load(i, url.to_string(), true);
        }
        self.shell.user_nav = false;
    }
}

/// OpenSearch suggestions JSON: `["query", ["s1", "s2", ...], ...]`.
pub fn parse_suggest(body: &[u8]) -> Vec<String> {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) else { return Vec::new() };
    v.get(1).and_then(|a| a.as_array()).map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_owned)).take(ROWS).collect()).unwrap_or_default()
}

/// Dropdown geometry (CSS px): (x, width) of the address field in a `wc` wide window.
pub fn field_x(wc: f32) -> (f32, f32) {
    // .bar padding 6 + three 30 px buttons with 2 px margins + the field's 6 px margin; the
    // same on the right for the three buttons there.
    let x = 6.0 + 3.0 * 32.0 + 6.0;
    (x, (wc - 2.0 * x).max(200.0))
}

/// The dropdown document and its height (CSS px).
pub fn html(app: &App) -> (String, f32) {
    let sh = &app.shell;
    let o = &sh.omni;
    let engine = super::settings::ENGINES[sh.settings.search.min(super::settings::ENGINES.len() - 1)].0;
    let mut rows = String::new();
    for (k, it) in o.items.iter().enumerate() {
        let id = format!("om-{k}");
        let class = if k == o.sel {
            "r sel"
        } else if sh.hover.as_deref() == Some(id.as_str()) {
            "r hov"
        } else {
            "r"
        };
        let muted = colour(sh, "muted");
        let ic = match it.kind {
            Kind::Search => icon("search", muted, 16),
            Kind::Url => icon("globe", muted, 16),
            Kind::Bookmark => icon("star", muted, 16),
            Kind::Tab => icon("tab", muted, 16),
            Kind::History => match super::favicon::src(&sh.icons, &it.url) {
                Some(src) => format!("<img src='{}' width='16' height='16'>", esc(&src)),
                None => icon("globe", muted, 16),
            },
        };
        let sub = match it.kind {
            Kind::Search => format!("{engine} Search"),
            Kind::Tab => "Switch to this tab".to_string(),
            _ => it.url[stripped_at(&it.url)..].trim_end_matches('/').to_string(),
        };
        let del = if matches!(it.kind, Kind::History) && k == o.sel { "<span class='k'>Shift+Del removes</span>" } else { "" };
        rows += &format!("<div class='{class}' id='{id}'><span class='i'>{ic}</span><span class='t'>{}</span><span class='s'>\u{2013} {}</span>{del}</div>", esc(&it.title), esc(&sub));
    }
    let h = 8.0 + o.items.len() as f32 * ROW_H;
    let html = format!(
        r#"<html><head><style>{base}
html, body {{ background: var(--pop); height: 100% }}
body {{ border: 1px solid var(--line); border-radius: 0 0 12px 12px; box-sizing: border-box; padding: 4px 0; font-size: 13.5px }}
.r {{ height: {ROW_H}px; display: flex; align-items: center; padding: 0 14px; white-space: nowrap; overflow: hidden }}
.r.hov {{ background: var(--btn-hover) }}
.r.sel {{ background: var(--sel) }}
.i {{ width: 16px; height: 16px; margin-right: 12px; display: flex; flex-shrink: 0 }}
.t {{ flex-shrink: 1; overflow: hidden; min-width: 0 }}
.s {{ color: var(--muted); margin-left: 6px; overflow: hidden; flex: 1; min-width: 0 }}
.k {{ color: var(--muted); font-size: 11px; margin-left: 8px; flex-shrink: 0 }}
</style></head><body>{rows}</body></html>"#,
        base = base_css(sh)
    );
    (html, h)
}
