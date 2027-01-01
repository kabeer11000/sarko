//! Settings: the values, their commands and their storage in `<data>/ui.txt` with the window
//! prefs (win.rs). The page that shows them is `sarko://settings` (settings_page.rs; Ctrl+comma
//! or the menu).
//!
//! Precedence: environment variables (testing knobs) > settings > built-in defaults. Settings
//! that only exist as environment knobs today (`SARKO_RENDER`, `SARKO_LAYERS`) are applied by
//! filling the variable in when it is unset (`apply_env`, before the renderer exists), so every
//! reader of the knob, including content processes, sees the same value.

use super::Browser;
use super::pages::{NEWTAB, SETTINGS};
use super::{ZOOMS, win};
use crate::engine::{mb};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

/// Search engines: (name, URL the encoded query is appended to, public suggest endpoint that
/// answers OpenSearch JSON for the encoded query appended to it).
pub const ENGINES: [(&str, &str, &str); 4] = [
    ("DuckDuckGo", "https://html.duckduckgo.com/html/?q=", "https://duckduckgo.com/ac/?type=list&q="),
    ("Google", "https://www.google.com/search?q=", "https://suggestqueries.google.com/complete/search?client=firefox&ie=utf-8&oe=utf-8&q="),
    ("Bing", "https://www.bing.com/search?q=", "https://api.bing.com/osjson.aspx?query="),
    ("Brave", "https://search.brave.com/search?q=", "https://search.brave.com/api/suggest?q="),
];
/// Default search engine (Google, as Chromium).
const DEFAULT_SEARCH: usize = 1;
/// Background tab hibernates after this long without being shown (seconds; 0 = never).
pub const IDLE: [u64; 6] = [30, 90, 300, 900, 3600, 0];
/// Live (not hibernated) tabs at most (0 = no limit).
pub const LIVE: [u32; 5] = [0, 2, 4, 8, 16];
pub const THEMES: [&str; 3] = ["system", "light", "dark"];

/// The search engine of `normalize_url` (engine.rs), outside every arena: an index, no memory.
static SEARCH: AtomicUsize = AtomicUsize::new(DEFAULT_SEARCH);

/// Search URL for an already URL-encoded query.
pub fn search_url(query: &str) -> String {
    format!("{}{query}", ENGINES[SEARCH.load(Relaxed).min(ENGINES.len() - 1)].1)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub search: usize,
    /// Startup: restore the last session (else open `home`).
    pub restore: bool,
    /// Home page ("" = the start page).
    pub home: String,
    pub idle_secs: u64,
    pub max_live: u32,
    /// CPU renderer instead of the GPU (restart).
    pub cpu: bool,
    /// Retained page layers on the GPU (restart).
    pub layers: bool,
    /// Default page zoom.
    pub zoom: f32,
    pub theme: &'static str,
    /// Debug HUD (Ctrl+Shift+F).
    pub hud: bool,
    /// Remote search suggestions in the address bar.
    pub suggest: bool,
    /// Bookmarks bar (Ctrl+Shift+B) in place of the status row.
    pub bookmarks_bar: bool,
    /// Anonymous usage statistics and error reports (src/telemetry.rs; restart).
    pub telemetry: bool,
    /// Install new releases automatically (src/update.rs).
    pub updates: bool,
    /// Each web page in its own process (src/remote.rs; restart). Only with the GPU renderer: a
    /// content process shows no video on the CPU one.
    pub process_tabs: bool,
}

/// ponytail: Windows only until the Linux content process is tested; macOS has no sandbox yet.
const PROCESS_TABS: bool = cfg!(windows);

impl Default for Settings {
    fn default() -> Self {
        Settings { search: DEFAULT_SEARCH, restore: true, home: String::new(), idle_secs: 90, max_live: 0, cpu: false, layers: true, zoom: 1.0, theme: "system", hud: false, suggest: true, bookmarks_bar: false, telemetry: true, updates: true, process_tabs: PROCESS_TABS }
    }
}

pub fn load(dir: &Path) -> Settings {
    let d = Settings::default();
    let get = |k: &str| win::pref(dir, k);
    let num = |k: &str| get(k).and_then(|v| v.parse::<f64>().ok());
    Settings {
        search: num("search").map_or(d.search, |v| (v as usize).min(ENGINES.len() - 1)),
        restore: get("startup").map_or(d.restore, |v| v != "home"),
        home: get("home").unwrap_or(d.home),
        idle_secs: num("idle").map_or(d.idle_secs, |v| v as u64),
        max_live: num("max-live").map_or(d.max_live, |v| v as u32),
        cpu: get("renderer").map_or(d.cpu, |v| v == "cpu"),
        layers: get("layers").map_or(d.layers, |v| v != "off"),
        zoom: num("zoom").map_or(d.zoom, |v| v as f32).clamp(ZOOMS[0], ZOOMS[ZOOMS.len() - 1]),
        theme: get("theme").and_then(|v| THEMES.into_iter().find(|t| *t == v)).unwrap_or(d.theme),
        hud: get("hud").is_some_and(|v| v == "on"),
        suggest: get("suggest").is_none_or(|v| v != "off"),
        bookmarks_bar: get("bookmarks-bar").is_some_and(|v| v == "on"),
        telemetry: get("telemetry").is_none_or(|v| v != "off"),
        updates: get("updates").is_none_or(|v| v != "off"),
        // Not "process-tabs": every save wrote that as "off" while off was the default.
        process_tabs: get("tab-processes").map_or(d.process_tabs, |v| v != "off"),
    }
}

pub fn save(dir: &Path, s: &Settings) {
    let on = |b: bool| if b { "on" } else { "off" }.to_string();
    win::set_prefs(
        dir,
        &[
            ("search", s.search.to_string()),
            ("startup", if s.restore { "restore" } else { "home" }.into()),
            ("home", s.home.clone()),
            ("idle", s.idle_secs.to_string()),
            ("max-live", s.max_live.to_string()),
            ("renderer", if s.cpu { "cpu" } else { "gpu" }.into()),
            ("layers", on(s.layers)),
            ("zoom", s.zoom.to_string()),
            ("theme", s.theme.into()),
            ("hud", on(s.hud)),
            ("suggest", on(s.suggest)),
            ("bookmarks-bar", on(s.bookmarks_bar)),
            ("telemetry", on(s.telemetry)),
            ("updates", on(s.updates)),
            ("tab-processes", on(s.process_tabs)),
        ],
    );
}

/// At startup, before the renderer and any thread that reads them: settings become the
/// environment knobs they map to, unless the variable is already set.
pub fn apply_env(s: &Settings) {
    SEARCH.store(s.search, Relaxed);
        crate::engine::set_search(ENGINES[s.search.min(ENGINES.len() - 1)].1);
    super::set_bookmarks_bar(s.bookmarks_bar);
    let fill = |k: &str, v: &str| {
        if std::env::var_os(k).is_none() {
            // SAFETY: Windows' environment block is guarded by the OS and std's env lock; the
            // POSIX getenv race does not exist there. Called once from main before the renderer.
            unsafe { std::env::set_var(k, v) };
        }
    };
    if s.cpu {
        fill("SARKO_RENDER", "cpu");
    }
    if !s.layers {
        fill("SARKO_LAYERS", "0");
    }
    // Headless runs (tests, tools) paint on the CPU too.
    let cpu = std::env::var("SARKO_RENDER").is_ok_and(|v| v == "cpu");
    if s.process_tabs && !cpu && !std::env::args().any(|a| a == "--headless") {
        fill("SARKO_PROCESS", "1");
    }
}

/// Idle time before a background tab hibernates: `SARKO_IDLE_SECS`, else the setting.
pub fn idle_after(s: &Settings) -> Duration {
    let secs = std::env::var("SARKO_IDLE_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(s.idle_secs);
    // "Never": far enough in the future without overflowing Instant arithmetic.
    Duration::from_secs(if secs == 0 { 10 * 365 * 86400 } else { secs })
}

/// URL a new window starts with when the session is not restored.
pub fn home_url(s: &Settings) -> String {
    if s.home.is_empty() { NEWTAB.to_string() } else { s.home.clone() }
}

impl Browser {
    /// Hibernate the least recently shown background tabs above the live-tab limit.
    pub fn enforce_live_limit(&mut self) {
        let max = self.shell.settings.max_live as usize;
        if max == 0 {
            return;
        }
        loop {
            // A process tab counts until it is told to hibernate (it writes and exits later; one
            // that refuses, still loading, counts again and is asked again).
            let live: Vec<usize> = (0..self.app.tab_count()).filter(|&i| self.app.in_memory(i)).collect();
            if live.len() <= max {
                return;
            }
            let victim = live
                .into_iter()
                .filter_map(|i| Some((i, self.app.tab_info(i)?)))
                .filter(|&(i, t)| i != self.app.active && !t.loading && !self.app.remote_audible(i))
                .min_by_key(|(_, t)| t.last_active)
                .map(|(i, _)| i);
            match victim.map(|i| self.app.sleep(i)) {
                Some(Ok(_)) => {}
                _ => return, // only loading or failing tabs left over the limit
            }
        }
    }

    /// Show `sarko://settings`: the tab already on it, the new tab page in place, else a new tab.
    pub fn open_settings(&mut self) {
        self.shell.menu = None;
        self.app.invalidate_chrome();
        let shown = self.app.tab_infos().position(|t| t.url.starts_with(SETTINGS));
        if let Some(k) = shown {
            self.switch_tab(k);
        } else if self.app.active_tab().url == NEWTAB {
            self.navigate_user(SETTINGS, false);
        } else {
            self.open_tab_url(SETTINGS);
        }
    }

    /// Settings commands (ids "s-...": the page's links and the chrome's shortcuts).
    pub fn settings_command(&mut self, id: &str) {
        let mut s = self.shell.settings.clone();
        let arg = |p: &str| id.strip_prefix(p).and_then(|v| v.parse::<usize>().ok());
        match id {
            "s-update-check" => crate::update::check_now(),
            "s-restart" => self.shell.restart = true,
            "s-diag" => self.command("m-diag"),
            "s-start-restore" => s.restore = true,
            "s-start-home" => s.restore = false,
            "s-home-reset" => s.home.clear(),
            "s-cpu" => s.cpu = true,
            "s-gpu" => s.cpu = false,
            "s-layers-on" => s.layers = true,
            "s-layers-off" => s.layers = false,
            "s-hud" => s.hud = !s.hud,
            "s-suggest" => s.suggest = !s.suggest,
            "s-bmbar" => s.bookmarks_bar = !s.bookmarks_bar,
            "s-telemetry" => s.telemetry = !s.telemetry,
            "s-updates" => s.updates = !s.updates,
            "s-process" => s.process_tabs = !s.process_tabs,
            "s-zoom-dec" | "s-zoom-inc" => {
                let k = ZOOMS.iter().position(|&z| z >= s.zoom - 0.001).unwrap_or(7) as isize + if id == "s-zoom-inc" { 1 } else { -1 };
                s.zoom = ZOOMS[k.clamp(0, ZOOMS.len() as isize - 1) as usize];
            }
            "s-clear" => {
                let cleared = clear_browsing_data(self);
                self.app.set_status(cleared);
                self.shell.closed.clear();
            }
            _ => {
                if let Some(k) = arg("s-search-").filter(|&k| k < ENGINES.len()) {
                    s.search = k;
                } else if let Some(k) = arg("s-idle-").filter(|&k| k < IDLE.len()) {
                    s.idle_secs = IDLE[k];
                } else if let Some(k) = arg("s-live-").filter(|&k| k < LIVE.len()) {
                    s.max_live = LIVE[k];
                } else if let Some(k) = arg("s-theme-").filter(|&k| k < THEMES.len()) {
                    s.theme = THEMES[k];
                }
            }
        }
        if s != self.shell.settings {
            self.apply_settings(s);
        }
    }

    /// Make `s` current: persist it and update everything that follows it at run time.
    pub fn apply_settings(&mut self, s: Settings) {
        save(&self.app.dir, &s);
        SEARCH.store(s.search, Relaxed);
        crate::engine::set_search(ENGINES[s.search.min(ENGINES.len() - 1)].1);
        if s.bookmarks_bar != self.shell.settings.bookmarks_bar {
            super::set_bookmarks_bar(s.bookmarks_bar);
            self.app.invalidate_content(); // the page area moves and resizes
        }
        crate::update::set_auto(s.updates);
        self.shell.pages_stale = true;
        self.app.set_idle_after(idle_after(&s));
        if s.theme != self.shell.settings.theme {
            self.shell.dark = match s.theme {
                "dark" => true,
                "light" => false,
                _ => win::system_dark(),
            };
            win::title_bar(super::frame::window(), self.shell.dark);
            super::pages::DARK.store(self.shell.dark, std::sync::atomic::Ordering::Relaxed);
        }
        if s.zoom != self.shell.settings.zoom {
            self.app.invalidate_content(); // tabs without their own zoom follow the default
        }
        self.shell.settings = s;
        self.sync_insets();
        self.sync_zoom();
        self.enforce_live_limit();
        self.app.invalidate_chrome();
    }
}

/// Delete everything inside `dir` (folders too; not `dir` itself) and return the bytes freed.
/// Links are removed, never followed.
fn remove_contents(dir: &std::path::Path) -> usize {
    let mut bytes = 0;
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(kind) = e.file_type() else { continue };
        if kind.is_dir() {
            bytes += remove_contents(&e.path());
            let _ = std::fs::remove_dir(e.path());
        } else {
            let len = e.metadata().map_or(0, |m| m.len() as usize);
            if std::fs::remove_file(e.path()).is_ok() {
                bytes += len;
            }
        }
    }
    bytes
}

/// Cookies, the HTTP cache and site storage on disk. Returns a status line.
/// ponytail: localStorage areas a live page already opened stay in memory until it reloads.
fn clear_browsing_data(app: &mut Browser) -> String {
    let visits = app.shell.profile.clear_history();
    let cookies = crate::net::remove_cookies(None, None);
    crate::web::flush_profile(); // writes the now empty jar
    crate::web::forget_cache_files();
    let mut bytes = 0;
    for sub in ["http-cache", "webstorage", "cachestorage", "serviceworkers"] {
        bytes += remove_contents(&app.app.dir.join(sub));
    }
    format!("cleared {visits} history entries, {cookies} cookies and {} of cache and site storage", mb(bytes))
}

#[cfg(test)]
#[test]
fn clearing_removes_nested_folders() {
    let root = std::env::temp_dir().join(format!("sarko-clear-{}", std::process::id()));
    std::fs::create_dir_all(root.join("origin/scripts")).unwrap();
    std::fs::write(root.join("top"), b"12").unwrap();
    std::fs::write(root.join("origin/scripts/sw.js"), b"345").unwrap();
    assert_eq!(remove_contents(&root), 5);
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
    std::fs::remove_dir(&root).unwrap();
}
