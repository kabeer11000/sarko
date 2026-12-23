//! Settings: a chrome popup (Ctrl+comma, the menu, or `sarko://settings` in the address bar)
//! over the page, built like the other chrome documents and stored in `<data>/ui.txt` with the
//! window prefs (win.rs). Never in a tab arena.
//!
//! Precedence: environment variables (testing knobs) > settings > built-in defaults. Settings
//! that only exist as environment knobs today (`SARKO_RENDER`, `SARKO_LAYERS`) are applied by
//! filling the variable in when it is unset (`apply_env`, before the renderer exists), so every
//! reader of the knob, including content processes, sees the same value.

use super::html::{base_css, colour, icon};
use super::{Shell, ZOOMS, win};
use crate::engine::{App, State, esc, mb};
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
const IDLE: [u64; 6] = [30, 90, 300, 900, 3600, 0];
/// Live (not hibernated) tabs at most (0 = no limit).
const LIVE: [u32; 5] = [0, 2, 4, 8, 16];
const THEMES: [&str; 3] = ["system", "light", "dark"];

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
}

impl Default for Settings {
    fn default() -> Self {
        Settings { search: DEFAULT_SEARCH, restore: true, home: String::new(), idle_secs: 90, max_live: 0, cpu: false, layers: true, zoom: 1.0, theme: "system", hud: false, suggest: true, bookmarks_bar: false, telemetry: true, updates: true }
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
        ],
    );
}

/// At startup, before the renderer and any thread that reads them: settings become the
/// environment knobs they map to, unless the variable is already set.
pub fn apply_env(s: &Settings) {
    SEARCH.store(s.search, Relaxed);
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
}

/// Idle time before a background tab hibernates: `SARKO_IDLE_SECS`, else the setting.
pub fn idle_after(s: &Settings) -> Duration {
    let secs = std::env::var("SARKO_IDLE_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(s.idle_secs);
    // "Never": far enough in the future without overflowing Instant arithmetic.
    Duration::from_secs(if secs == 0 { 10 * 365 * 86400 } else { secs })
}

/// URL a new window starts with when the session is not restored.
pub fn home_url(s: &Settings) -> String {
    if s.home.is_empty() { super::pages::NEWTAB.to_string() } else { s.home.clone() }
}

impl App {
    /// Hibernate the least recently shown background tabs above the live-tab limit.
    pub fn enforce_live_limit(&mut self) {
        let max = self.shell.settings.max_live as usize;
        if max == 0 {
            return;
        }
        loop {
            let live: Vec<usize> = (0..self.tabs.len()).filter(|&i| matches!(self.tabs[i].state, State::Live(_))).collect();
            if live.len() <= max {
                return;
            }
            let victim = live.into_iter().filter(|&i| i != self.active && !super::is_loading(&self.tabs[i])).min_by_key(|&i| self.tabs[i].last_active);
            match victim.map(|i| self.sleep(i)) {
                Some(Ok(_)) => {}
                _ => return, // only loading or failing tabs left over the limit
            }
        }
    }

    pub fn open_settings(&mut self) {
        self.shell.settings_open = true;
        self.shell.menu = None;
        self.chrome_dirty = true;
        self.content_dirty = true;
    }

    /// Settings popup commands (element ids "s-...").
    pub fn settings_command(&mut self, id: &str) {
        let mut s = self.shell.settings.clone();
        let arg = |p: &str| id.strip_prefix(p).and_then(|v| v.parse::<usize>().ok());
        match id {
            "s-close" => {
                self.shell.settings_open = false;
                self.content_dirty = true;
                return;
            }
            "s-start-restore" => s.restore = true,
            "s-start-home" => s.restore = false,
            "s-home-current" => s.home = self.tabs[self.active].url().to_string(),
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
            "s-zoom-dec" | "s-zoom-inc" => {
                let k = ZOOMS.iter().position(|&z| z >= s.zoom - 0.001).unwrap_or(7) as isize + if id == "s-zoom-inc" { 1 } else { -1 };
                s.zoom = ZOOMS[k.clamp(0, ZOOMS.len() as isize - 1) as usize];
            }
            "s-clear" => {
                self.status = clear_browsing_data(self);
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
        save(&self.dir, &s);
        SEARCH.store(s.search, Relaxed);
        self.idle_after = idle_after(&s);
        if s.theme != self.shell.settings.theme {
            self.shell.dark = match s.theme {
                "dark" => true,
                "light" => false,
                _ => win::system_dark(),
            };
            win::title_bar(super::frame::window(), self.shell.dark);
        }
        if s.zoom != self.shell.settings.zoom {
            self.content_dirty = true; // tabs without their own zoom follow the default
        }
        self.shell.settings = s;
        self.enforce_live_limit();
        self.chrome_dirty = true;
    }
}

/// Cookies, the HTTP cache and site storage on disk. Returns a status line.
/// ponytail: localStorage areas a live page already opened stay in memory until it reloads.
fn clear_browsing_data(app: &mut App) -> String {
    let visits = app.shell.profile.clear_history();
    let cookies = crate::net::remove_cookies(None, None);
    crate::web::flush_profile(); // writes the now empty jar
    let mut bytes = 0;
    for sub in ["http-cache", "webstorage"] {
        let dir = app.dir.join(sub);
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let len = e.metadata().map_or(0, |m| m.len() as usize);
            if std::fs::remove_file(e.path()).is_ok() {
                bytes += len;
            }
        }
    }
    format!("cleared {visits} history entries, {cookies} cookies and {} of cache and site storage", mb(bytes))
}

fn seg(sh: &Shell, ids: &[(String, String, bool)]) -> String {
    let hov = |id: &str| sh.hover.as_deref() == Some(id);
    let mut out = String::from("<span class='seg'>");
    for (id, label, on) in ids {
        let class = if *on { "o on" } else if hov(id) { "o hov" } else { "o" };
        out += &format!("<span class='{class}' id='{id}'>{}</span>", esc(label));
    }
    out + "</span>"
}

fn row(label: &str, note: &str, control: String) -> String {
    let note = if note.is_empty() { String::new() } else { format!("<div class='n'>{}</div>", esc(note)) };
    format!("<div class='row'><div class='lab'><div>{}</div>{note}</div>{control}</div>", esc(label))
}

fn opts<T: PartialEq + Copy>(prefix: &str, values: &[T], cur: T, label: impl Fn(T) -> String) -> Vec<(String, String, bool)> {
    values.iter().enumerate().map(|(k, &v)| (format!("{prefix}{k}"), label(v), v == cur)).collect()
}

/// Settings popup size (CSS px) in a `wc` x `hc` window.
pub fn size(wc: f32, hc: f32) -> (f32, f32) {
    (880f32.min(wc - 24.0).max(200.0), 530f32.min(hc - crate::engine::CHROME_H as f32 - 16.0).max(100.0))
}

/// The settings popup document.
pub fn html(app: &App) -> String {
    let sh = &app.shell;
    let s = &sh.settings;
    let hov = |id: &str| if sh.hover.as_deref() == Some(id) { " hov" } else { "" };
    let b = |id: &str, label: &str| format!("<span class='b{}' id='{id}'>{}</span>", hov(id), esc(label));
    let pair = |a: (&str, &str), z: (&str, &str), first: bool| seg(sh, &[(a.0.into(), a.1.into(), first), (z.0.into(), z.1.into(), !first)]);
    let idle = |v: u64| match v {
        0 => "Never".to_string(),
        v if v < 60 => format!("{v} s"),
        v if v % 60 == 0 => format!("{} min", v / 60),
        v => format!("{:.1} min", v as f64 / 60.0),
    };
    let restart = |on_now: bool| if on_now { "" } else { "Applies after a restart" };
    let gpu_now = app.renderer.as_ref().is_some_and(|r| r.backend().starts_with("gpu"));
    let home = if s.home.is_empty() { "Start page".to_string() } else { s.home.clone() };
    let mut body = String::from("<div class='col'>");
    body += "<h2>Search and startup</h2>";
    body += &row("Search engine", "Address bar searches", seg(sh, &opts("s-search-", &[0, 1, 2, 3], s.search, |k| ENGINES[k].0.to_string())));
    body += &row("On startup", "", pair(("s-start-restore", "Restore tabs"), ("s-start-home", "Open home page"), s.restore));
    body += &row("Search suggestions", "Sends what you type in the address bar to the search engine", seg(sh, &[("s-suggest".into(), if s.suggest { "On" } else { "Off" }.into(), s.suggest)]));
    body += &row("Home page", &home, format!("{}{}", b("s-home-current", "Use current page"), b("s-home-reset", "Reset")));
    body += "<h2>Hibernation</h2>";
    body += &row("Hibernate after", "Idle background tabs go to disk", seg(sh, &opts("s-idle-", &IDLE, s.idle_secs, idle)));
    body += &row("Live tabs at most", "Older background tabs sleep", seg(sh, &opts("s-live-", &LIVE, s.max_live, |v| if v == 0 { "No limit".into() } else { v.to_string() })));
    body += "<h2>Appearance</h2>";
    body += &row("Theme", "", seg(sh, &opts("s-theme-", &[0, 1, 2], THEMES.iter().position(|t| *t == s.theme).unwrap_or(0), |k| ["System", "Light", "Dark"][k].to_string())));
    body += &row("Bookmarks bar", "Ctrl+Shift+B", seg(sh, &[("s-bmbar".into(), if s.bookmarks_bar { "Shown" } else { "Hidden" }.into(), s.bookmarks_bar)]));
    body += &row("Default zoom", "", format!("{}<span class='val'>{:.0}%</span>{}", b("s-zoom-dec", "\u{2212}"), s.zoom * 100.0, b("s-zoom-inc", "+")));
    body += "</div><div class='col'><h2>Rendering</h2>";
    body += &row("Renderer", restart(gpu_now != s.cpu), pair(("s-gpu", "GPU"), ("s-cpu", "CPU"), !s.cpu));
    body += &row("Page layers (GPU)", "Retained layers make scrolling cheap", pair(("s-layers-on", "On"), ("s-layers-off", "Off"), s.layers));
    body += &row("Debug HUD", "Frame times, memory, tabs; Ctrl+Shift+F", seg(sh, &[("s-hud".into(), if s.hud { "Shown" } else { "Hidden" }.into(), s.hud)]));
    body += "<h2>Privacy</h2>";
    body += &row("Clear browsing data", "History, cookies, cached files and site storage", b("s-clear", "Clear now"));
    body += &row("Usage statistics", "Anonymous start times, crashes and error counts; never URLs or page content", seg(sh, &[("s-telemetry".into(), if s.telemetry { "On" } else { "Off" }.into(), s.telemetry)]));
    body += &row("Automatic updates", "New releases install in the background", seg(sh, &[("s-updates".into(), if s.updates { "On" } else { "Off" }.into(), s.updates)]));
    body += "<h2>About sarko</h2>";
    let backend = app.renderer.as_ref().map_or("legacy (in-arena raster)", |r| r.backend());
    let profile = if cfg!(debug_assertions) { "debug" } else { "release" };
    let live = app.tabs.iter().filter(|t| matches!(t.state, State::Live(_))).count();
    for (k, v) in [
        ("Version", format!("{} ({profile}, {} {})", crate::update::version(), std::env::consts::OS, std::env::consts::ARCH)),
        ("JavaScript", crate::js::engine_name().to_string()),
        ("Renderer", format!("{backend}, scale {:.2}", app.scale())),
        ("Tabs", format!("{} open, {live} live", app.tabs.len())),
        ("Data folder", app.dir.display().to_string()),
    ] {
        body += &format!("<div class='ab'><span class='k'>{k}</span><span>{}</span></div>", esc(&v));
    }
    body += "</div>";
    let text = colour(sh, "text");
    format!(
        r#"<html><head><style>{base}
html, body {{ background: var(--pop); height: 100% }}
body {{ border: 1px solid var(--line); border-radius: 8px; box-sizing: border-box; overflow: hidden }}
.head {{ height: 44px; display: flex; align-items: center; padding: 0 8px 0 18px; border-bottom: 1px solid var(--line) }}
.title {{ font-size: 15px; font-weight: 600; flex: 1 }}
.main {{ padding: 2px 6px 12px; display: flex }}
.col {{ flex: 1; min-width: 0; padding: 0 12px }}
h2 {{ font-size: 12px; font-weight: 600; color: var(--accent); margin: 14px 0 4px }}
.row {{ display: flex; align-items: center; min-height: 34px; border-bottom: 1px solid var(--info) }}
.lab {{ flex: 1; min-width: 0; padding: 3px 8px 3px 0; white-space: nowrap; overflow: hidden }}
.n {{ color: var(--muted); font-size: 11px; overflow: hidden }}
.seg {{ display: flex; border: 1px solid var(--line); border-radius: 6px; overflow: hidden; flex-shrink: 0 }}
.o {{ padding: 4px 9px; border-left: 1px solid var(--line) }}
.o:first-child {{ border-left: 0 }}
.o.hov {{ background: var(--btn-hover) }}
.o.on {{ background: var(--sel); color: var(--text) }}
.b {{ padding: 4px 10px; border: 1px solid var(--line); border-radius: 6px; margin-left: 6px; flex-shrink: 0 }}
.b.hov {{ background: var(--btn-hover) }}
.val {{ width: 52px; text-align: center }}
.ab {{ display: flex; height: 20px; white-space: nowrap; overflow: hidden }}
.ab .k {{ width: 90px; color: var(--muted); flex-shrink: 0 }}
</style></head><body>
<div class="head"><span class="title">Settings</span><span class="btn{hc}" id="s-close">{close}</span></div>
<div class="main">{body}</div>
</body></html>"#,
        base = base_css(sh),
        hc = hov("s-close"),
        close = icon("close", text, 16),
    )
}
