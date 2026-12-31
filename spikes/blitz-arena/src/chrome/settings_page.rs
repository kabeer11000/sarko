//! `sarko://settings`: an internal page like the others (pages.rs), one section at a time with
//! the sections listed at the left, plus a search over every row. No script: switches, choices
//! and buttons are links to `sarko://settings/do?c=<command>`, which pages::intercept runs
//! (`Browser::settings_command`, ids "s-...") before showing the section again. Only the chrome and
//! internal pages can reach those URLs.

use super::Browser;
use super::pages::{SETTINGS, enc};
use super::settings::{ENGINES, IDLE, LIVE, THEMES};
use super::ZOOMS;
use crate::engine::{esc};
use crate::update::{self, Status};

/// (path, title). The first is what `sarko://settings` shows.
pub const SECTIONS: [(&str, &str); 5] =
    [("general", "Search and startup"), ("appearance", "Appearance"), ("performance", "Performance"), ("privacy", "Privacy and data"), ("about", "About sarko")];

struct Row {
    /// Element id of the row.
    id: &'static str,
    label: &'static str,
    note: String,
    control: String,
}

/// Link that runs `cmd` and returns to the page (`back`: its query).
fn action(back: &str, cmd: &str) -> String {
    format!("{SETTINGS}/do?c={cmd}&{back}")
}

fn button(back: &str, cmd: &str, label: &str, primary: bool) -> String {
    let class = if primary { "btn primary" } else { "btn" };
    format!("<a class='{class}' id='{cmd}' href='{}'>{}</a>", esc(&action(back, cmd)), esc(label))
}

fn switch(back: &str, id: &str, cmd: &str, on: bool) -> String {
    let class = if on { "sw on" } else { "sw" };
    format!("<a class='{class}' id='{id}' title='{}' href='{}'><span></span></a>", if on { "On" } else { "Off" }, esc(&action(back, cmd)))
}

/// Segmented choice: (command, label, chosen).
fn seg(back: &str, options: impl IntoIterator<Item = (String, String, bool)>) -> String {
    let mut out = String::from("<span class='seg'>");
    for (cmd, label, on) in options {
        let class = if on { "o on" } else { "o" };
        out += &format!("<a class='{class}' id='{cmd}' href='{}'>{}</a>", esc(&action(back, &cmd)), esc(&label));
    }
    out + "</span>"
}

fn choices<T: PartialEq + Copy>(back: &str, prefix: &str, values: &[T], cur: T, label: impl Fn(T) -> String) -> String {
    seg(back, values.iter().enumerate().map(|(k, &v)| (format!("{prefix}{k}"), label(v), v == cur)))
}

fn ago(d: std::time::Duration) -> String {
    match d.as_secs() {
        s if s < 90 => "just now".into(),
        s if s < 5400 => format!("{} minutes ago", s / 60),
        s => format!("{} hours ago", s / 3600),
    }
}

/// The update row: what the updater is doing and the button that goes with it.
fn update_row(back: &str) -> Row {
    let checked = update::checked_ago().map_or(String::new(), |d| format!(" Last checked {}.", ago(d)));
    let check = button(back, "s-update-check", "Check for updates", false);
    let (note, control) = match (update::disabled(), update::status()) {
        (_, Status::Ready(tag)) => {
            let busy = if crate::downloads::running() { " Downloads in progress will be stopped." } else { "" };
            (format!("sarko {tag} is ready. Restart to use it; your tabs are restored.{busy}"), button(back, "s-restart", "Restart to update", true))
        }
        (Some(why), Status::Idle) => (why.to_string(), String::new()),
        (None, Status::Idle) => ("Not checked yet.".into(), check),
        (_, Status::Checking) => ("Checking for updates...".into(), String::new()),
        (_, Status::UpToDate) => (format!("sarko is up to date.{checked}"), check),
        (_, Status::Downloading(tag, pct)) => (format!("Downloading sarko {tag}: {pct}%"), format!("<span class='bar'><span style='width:{pct}%'></span></span>")),
        (_, Status::Failed(e)) => (format!("The update check failed: {e}.{checked}"), button(back, "s-update-check", "Try again", false)),
    };
    Row { id: "update", label: "Software update", note, control }
}

fn rows(app: &Browser, section: &str, back: &str) -> Vec<Row> {
    let s = &app.shell.settings;
    let row = |id, label, note: String, control| Row { id, label, note, control };
    let sw = |id, cmd: &str, on| switch(back, id, cmd, on);
    match section {
        "general" => {
            let home = format!(
                "<form action='{SETTINGS}/home' method='get'><input id='home' name='url' value='{}' placeholder='New tab page' autocomplete='off'></form>{}",
                esc(&s.home),
                if s.home.is_empty() { String::new() } else { button(back, "s-home-reset", "Reset", false) }
            );
            vec![
                row("search", "Search engine", "Used by the address bar".into(), choices(back, "s-search-", &[0, 1, 2, 3], s.search, |k| ENGINES[k].0.to_string())),
                row("suggest", "Search suggestions", "Sends what you type in the address bar to the search engine".into(), sw("sw-suggest", "s-suggest", s.suggest)),
                row(
                    "startup",
                    "On startup",
                    String::new(),
                    seg(back, [("s-start-restore".into(), "Restore tabs".into(), s.restore), ("s-start-home".into(), "Open home page".into(), !s.restore)]),
                ),
                row("homepage", "Home page", "Type an address and press Enter; empty is the new tab page".into(), home),
            ]
        }
        "appearance" => {
            let theme = THEMES.iter().position(|t| *t == s.theme).unwrap_or(0);
            let zoom = format!(
                "{}<span class='val'>{:.0}%</span>{}",
                if s.zoom > ZOOMS[0] { button(back, "s-zoom-dec", "\u{2212}", false) } else { String::new() },
                s.zoom * 100.0,
                if s.zoom < ZOOMS[ZOOMS.len() - 1] { button(back, "s-zoom-inc", "+", false) } else { String::new() }
            );
            vec![
                row("theme", "Theme", "System follows Windows when sarko starts".into(), choices(back, "s-theme-", &[0, 1, 2], theme, |k| ["System", "Light", "Dark"][k].to_string())),
                row("bmbar", "Bookmarks bar", "Ctrl+Shift+B".into(), sw("sw-bmbar", "s-bmbar", s.bookmarks_bar)),
                row("zoom", "Default page zoom", "Sites you zoomed keep their own".into(), zoom),
            ]
        }
        "performance" => {
            let idle = |v: u64| match v {
                0 => "Never".to_string(),
                v if v < 60 => format!("{v} s"),
                v if v % 60 == 0 => format!("{} min", v / 60),
                v => format!("{:.1} min", v as f64 / 60.0),
            };
            let gpu_now = app.app.renderer.as_ref().is_some_and(|r| r.backend().starts_with("gpu"));
            let mut renderer = seg(back, [("s-gpu".into(), "GPU".into(), !s.cpu), ("s-cpu".into(), "CPU".into(), s.cpu)]);
            let mut note = String::new();
            if gpu_now == s.cpu {
                note = "Applies after a restart".into();
                renderer = button(back, "s-restart", "Restart now", false) + &renderer;
            }
            vec![
                row("idle", "Hibernate background tabs after", "Idle tabs go to disk and come back in milliseconds".into(), choices(back, "s-idle-", &IDLE, s.idle_secs, idle)),
                row("live", "Tabs kept in memory at most", "Older background tabs hibernate".into(), choices(back, "s-live-", &LIVE, s.max_live, |v| if v == 0 { "No limit".into() } else { v.to_string() })),
                row("renderer", "Renderer", note, renderer),
                row("layers", "Page layers (GPU)", "Retained layers make scrolling cheap. Applies after a restart".into(), sw("sw-layers", if s.layers { "s-layers-off" } else { "s-layers-on" }, s.layers)),
                row("process", "Process per tab", "A busy or crashing page cannot stop the other tabs. Needs the GPU renderer; applies after a restart".into(), sw("sw-process", "s-process", s.process_tabs)),
                row("hud", "Debug overlay", "Frame times, memory and tabs; Ctrl+Shift+F".into(), sw("sw-hud", "s-hud", s.hud)),
            ]
        }
        "privacy" => {
            let clear = if back.ends_with("confirm=1") {
                button("s=privacy", "s-clear", "Delete", true) + &format!("<a class='btn' href='{SETTINGS}/privacy'>Cancel</a>")
            } else {
                format!("<a class='btn' id='s-clear-ask' href='{SETTINGS}/privacy?confirm=1'>Clear data...</a>")
            };
            let note = if app.app.status.starts_with("cleared") { app.app.status.clone() } else { "History, cookies, cached files and site storage. You are signed out of sites".into() };
            vec![
                row("clear", "Clear browsing data", note, clear),
                row("telemetry", "Usage statistics and error reports", "Anonymous start and slow-frame times, GPU and window size, crashes and error counts; never addresses or page content. Applies after a restart".into(), sw("sw-telemetry", "s-telemetry", s.telemetry)),
            ]
        }
        "about" => {
            let backend = app.app.renderer.as_ref().map_or("legacy (in-arena raster)", |r| r.backend());
            let live = app.app.tab_infos().filter(|t| t.life == crate::api::Life::Live).count();
            let value = |v: String| format!("<span class='muted'>{}</span>", esc(&v));
            let profile = if cfg!(debug_assertions) { "debug" } else { "optimised" };
            let mut v = vec![
                row("version", "Version", format!("{profile} build, {} {}", std::env::consts::OS, std::env::consts::ARCH), value(update::version().to_string())),
                update_row(back),
                row("updates", "Automatic updates", "Check every few hours and install in the background".into(), sw("sw-updates", "s-updates", s.updates)),
                row("diag", "Diagnostics", "Errors and warnings of the last 3 days, for a bug report".into(), button(back, "s-diag", "Copy to clipboard", false)),
                row("engine", "Engines", format!("JavaScript: {}. Renderer: {backend}, scale {:.2}", crate::js::engine_name(), app.app.scale()), value(format!("{} tabs, {live} in memory", app.app.tab_count()))),
                row("data", "Data folder", app.app.dir.display().to_string(), String::new()),
            ];
            if update::disabled().is_some() {
                v.retain(|r| r.id != "updates"); // nothing to switch on such a build
            }
            v
        }
        _ => Vec::new(),
    }
}

/// The section a `sarko://settings/...` path names (the first one otherwise).
fn section_of(path: &str) -> (&'static str, &'static str) {
    let name = path.strip_prefix("settings/").unwrap_or("");
    SECTIONS.into_iter().find(|s| s.0 == name).unwrap_or(SECTIONS[0])
}

/// The page to show again after an action whose query was (`s` section, `q` search).
pub fn url(section: &str, q: &str) -> String {
    if q.is_empty() { format!("{SETTINGS}/{}", section_of(&format!("settings/{section}")).0) } else { format!("{SETTINGS}?q={}", enc(q)) }
}

fn card(rows: &[Row]) -> String {
    let mut out = String::from("<div class='card'>");
    for r in rows {
        let note = if r.note.is_empty() { String::new() } else { format!("<div class='note'>{}</div>", esc(&r.note)) };
        out += &format!("<div class='row' id='row-{}'><div class='lab'><div>{}</div>{note}</div><div class='ctl'>{}</div></div>", r.id, esc(r.label), r.control);
    }
    out + "</div>"
}

/// (title, sidebar, content) of the settings page for `path` ("settings" or "settings/<s>").
pub fn parts(app: &Browser, path: &str, q: &str, confirm: bool) -> (String, String, String) {
    let q = q.trim();
    let (current, title) = section_of(path);
    let mut side = format!("<form action='{SETTINGS}' method='get'><input id='find' name='q' value='{}' placeholder='Search settings' autocomplete='off'></form>", esc(q));
    for (id, label) in SECTIONS {
        let on = if q.is_empty() && id == current { " on" } else { "" };
        side += &format!("<a class='nav{on}' id='nav-{id}' href='{SETTINGS}/{id}'>{label}</a>");
    }
    let content = if q.is_empty() {
        let back = format!("s={current}{}", if confirm { "&confirm=1" } else { "" });
        format!("<h1>{title}</h1>{}", card(&rows(app, current, &back)))
    } else {
        let ql = q.to_lowercase();
        let back = format!("q={}", enc(q));
        let mut out = format!("<h1>Results for \u{201c}{}\u{201d}</h1>", esc(q));
        let mut found = false;
        for (id, label) in SECTIONS {
            let mut hit = rows(app, id, &back);
            hit.retain(|r| super::pages::matches_words(&ql, r.label, &format!("{} {label}", r.note)));
            if !hit.is_empty() {
                found = true;
                out += &format!("<h2>{label}</h2>{}", card(&hit));
            }
        }
        if !found {
            out += "<p class='muted'>No settings match your search.</p>";
        }
        out
    };
    ("Settings".into(), side, content)
}
