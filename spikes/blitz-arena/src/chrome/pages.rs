//! Internal pages (`sarko://newtab`, `history`, `bookmarks`, `downloads`, `settings`) and the network
//! error page. Each is plain HTML generated from the profile when the tab loads it and parsed
//! into the tab's arena like any page, so it hibernates and revives like one (and is cheap to
//! regenerate: a reload). No script: searches are GET forms, deletions are links to action URLs
//! (`sarko://history/delete?u=...`) that `intercept` runs before the page is regenerated.
//!
//! Web pages cannot reach these URLs: `Browser::load_mode` only hands them to the chrome
//! (`TabEvent::HostPage`) from a tab already on one; the chrome's own navigations come here
//! first (`Browser::visit`, `Browser::open_tab_url`). window.open is refused (forms/nav.rs).

use super::Browser;
use super::html::colour_in;
use super::profile::{self, Visit};
use super::settings_page;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use crate::engine::{esc, is_host_url, normalize_url};

pub const NEWTAB: &str = "sarko://newtab";
pub const HISTORY: &str = "sarko://history";
pub const BOOKMARKS: &str = "sarko://bookmarks";
pub const DOWNLOADS: &str = "sarko://downloads";
pub const SETTINGS: &str = "sarko://settings";
/// History rows shown at most (a search narrows them).
const HISTORY_ROWS: usize = 400;

pub fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// (path, query parameter lookup) of a `sarko://` URL.
fn split(url: &str) -> (String, Vec<(String, String)>) {
    let rest = url.get(6..).unwrap_or("").trim_start_matches('/');
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let params = url::form_urlencoded::parse(query.as_bytes()).into_owned().collect();
    (path.trim_end_matches('/').to_string(), params)
}

fn param<'a>(p: &'a [(String, String)], k: &str) -> &'a str {
    p.iter().find(|(n, _)| n == k).map_or("", |(_, v)| v.as_str())
}

/// Run the action a `sarko://` URL names. Returns the URL to load and whether it replaces the
/// current history entry, or None when nothing is loaded.
pub fn intercept(app: &mut Browser, url: &str) -> Option<(String, bool)> {
    let (path, p) = split(url);
    let q = param(&p, "q");
    let back = |page: &str| if q.is_empty() { page.to_string() } else { format!("{page}?q={}", enc(q)) };
    match path.as_str() {
        "search" => {
            let q = q.trim();
            if q.is_empty() {
                return None;
            }
            app.shell.profile.typed(&normalize_url(q));
            Some((normalize_url(q), true))
        }
        "settings/do" => {
            app.settings_command(param(&p, "c"));
            app.shell.pages_stale = false; // the page is regenerated right here
            Some((settings_page::url(param(&p, "s"), q), true))
        }
        "settings/home" => {
            let mut s = app.shell.settings.clone();
            let typed = param(&p, "url").trim();
            s.home = if typed.is_empty() { String::new() } else { normalize_url(typed) };
            app.apply_settings(s);
            app.shell.pages_stale = false;
            Some((settings_page::url("general", ""), true))
        }
        "history/delete" => {
            app.shell.profile.forget(param(&p, "u"));
            Some((back(HISTORY), true))
        }
        "history/clear" => {
            let n = app.shell.profile.clear_history();
            app.app.set_status(format!("cleared {n} history entries"));
            Some((HISTORY.into(), true))
        }
        "bookmarks/delete" => {
            let u = param(&p, "u").to_string();
            if app.shell.profile.bookmarked(&u) {
                app.shell.profile.toggle_bookmark(&u, "");
            }
            Some((BOOKMARKS.into(), true))
        }
        "downloads/show" | "downloads/open" => {
            if let Some(d) = param(&p, "id").parse().ok().and_then(crate::api::downloads::get) {
                if path == "downloads/open" { crate::api::downloads::open(&d.path) } else { crate::api::downloads::show_in_folder(&d.path) }
            }
            None
        }
        "downloads/cancel" => {
            if let Ok(id) = param(&p, "id").parse() {
                crate::api::downloads::cancel(id);
            }
            Some((DOWNLOADS.into(), true))
        }
        "downloads/clear" => {
            crate::api::downloads::clear_finished();
            Some((DOWNLOADS.into(), true))
        }
        _ => Some((url.to_string(), false)),
    }
}

/// The HTML of an internal page, None if `url` is not one.
pub fn html(app: &Browser, url: &str) -> Option<String> {
    if !is_host_url(url) {
        return None;
    }
    let (path, p) = split(url);
    let q = param(&p, "q");
    let library = |current: &str, title: &str, content: String| (title.to_string(), sidebar(current), content);
    let (title, side, content) = match path.as_str() {
        "newtab" | "" => return Some(document(app.shell.dark, "New tab", "", &newtab(app))),
        "source" => return Some(source(app, param(&p, "tab"))),
        "history" => library("history", "History", history(app, q)),
        "bookmarks" => library("bookmarks", "Bookmarks", bookmarks(app)),
        "downloads" => library("downloads", "Downloads", downloads()),
        s if s == "settings" || s.starts_with("settings/") => settings_page::parts(app, &path, q, !param(&p, "confirm").is_empty()),
        _ => {
            let body = format!("<div class='page'><h1>Not found</h1><p class='muted'>{} is not a sarko page.</p></div>", esc(url));
            return Some(document(app.shell.dark, "Not found", "", &body));
        }
    };
    Some(document(app.shell.dark, &title, &side, &content))
}

/// View source: the current document of the tab it was asked for.
fn source(app: &Browser, tab: &str) -> String {
    let i = tab.parse::<u64>().ok().and_then(|id| app.app.tab_index(id));
    let body = match i.and_then(|i| Some((app.app.tab_info(i)?.url, app.app.page_html(i)?))) {
        Some((url, src)) => format!(
            "<div class='page'><p class='muted'>Current document of {}</p><pre style='white-space:pre-wrap;word-break:break-all;font-size:12px'>{}</pre></div>",
            esc(url),
            esc(&src)
        ),
        None => "<div class='page'><p class='muted'>That tab is closed or hibernated. Open it and press Ctrl+U again.</p></div>".to_string(),
    };
    document(app.shell.dark, "Page source", "", &body)
}

/// Section navigation of the history, bookmarks and downloads pages.
fn sidebar(current: &str) -> String {
    let mut out = String::new();
    for (id, label) in [("history", "History"), ("bookmarks", "Bookmarks"), ("downloads", "Downloads"), ("settings", "Settings")] {
        let on = if id == current { " on" } else { "" };
        out += &format!("<a class='nav{on}' id='nav-{id}' href='sarko://{id}'>{label}</a>");
    }
    out
}

/// Shared shell of the internal pages: theme colours from the chrome (light or dark), and with
/// a `side` the two-column layout (navigation left, `body` right).
fn document(dark: bool, title: &str, side: &str, body: &str) -> String {
    let bg = if dark { "#202124" } else { "#f6f7f9" };
    let card = if dark { "#2b2e33" } else { "#ffffff" };
    let body = if side.is_empty() {
        body.to_string()
    } else {
        format!("<div class='layout'><div class='side'><div class='brand'>sarko</div>{side}</div><div class='main'>{body}</div></div>")
    };
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><title>{title}</title><style>
html {{ background: {bg}; color: {text} }}
body {{ margin: 0; font-family: "Segoe UI", sans-serif; font-size: 14px }}
a {{ color: {accent}; text-decoration: none }}
.muted {{ color: {muted} }}
.page {{ max-width: 860px; margin: 0 auto; padding: 28px 24px 48px }}
.layout {{ display: flex; align-items: flex-start }}
.side {{ width: 232px; flex-shrink: 0; padding: 22px 0 24px }}
.brand {{ font-size: 20px; font-weight: 600; color: {accent}; padding: 0 24px 16px }}
.side form {{ margin: 0 12px 14px }}
.side input {{ width: 100% }}
.nav {{ display: block; padding: 9px 24px; margin: 2px 12px 2px 0; border-radius: 0 20px 20px 0; color: {text} }}
.nav:hover {{ background: {hover} }}
.nav.on {{ background: {sel}; font-weight: 600 }}
.main {{ flex: 1; min-width: 0; max-width: 720px; padding: 26px 24px 48px }}
h1 {{ font-size: 22px; font-weight: 600; margin: 0 0 16px }}
h2 {{ font-size: 13px; font-weight: 600; color: {muted}; margin: 22px 0 8px }}
.card {{ background: {card}; border: 1px solid {line}; border-radius: 10px; overflow: hidden }}
.row {{ display: flex; align-items: center; min-height: 44px; padding: 0 14px; border-top: 1px solid {line} }}
.row:first-child {{ border-top: 0 }}
.row .t {{ flex: 1; min-width: 0; white-space: nowrap; overflow: hidden; color: {text} }}
.row .u {{ color: {muted}; margin-left: 10px; font-size: 12px; white-space: nowrap; overflow: hidden; max-width: 260px }}
.row .x {{ margin-left: 12px; color: {muted}; font-size: 12px; flex-shrink: 0 }}
.lab {{ flex: 1; min-width: 0; padding: 11px 16px 11px 0; overflow: hidden }}
.note {{ color: {muted}; font-size: 12.5px; margin-top: 2px }}
.ctl {{ display: flex; align-items: center; justify-content: flex-end; flex-shrink: 0; max-width: 60% }}
.ctl form {{ margin: 0 }}
.ctl input {{ width: 240px }}
.sw {{ display: block; width: 36px; height: 20px; border-radius: 10px; background: {faint}; padding: 3px; box-sizing: border-box }}
.sw span {{ display: block; width: 14px; height: 14px; border-radius: 7px; background: #ffffff }}
.sw.on {{ background: {accent} }}
.sw.on span {{ margin-left: 16px }}
.seg {{ display: flex; border: 1px solid {line}; border-radius: 8px; overflow: hidden }}
.o {{ padding: 5px 9px; border-left: 1px solid {line}; color: {text}; font-size: 13px; white-space: nowrap }}
.o:first-child {{ border-left: 0 }}
.o:hover {{ background: {hover} }}
.o.on {{ background: {sel}; font-weight: 600 }}
.val {{ width: 56px; text-align: center }}
.fi {{ width: 16px; height: 16px; border-radius: 4px; margin-right: 12px; flex-shrink: 0; color: #fff; font-size: 10px;
  font-weight: 600; line-height: 16px; text-align: center; display: block }}
.top {{ display: flex; align-items: center; margin-bottom: 14px }}
.top h1 {{ flex: 1; margin: 0 }}
input {{ font: inherit; color: {text}; background: {card}; border: 1px solid {line}; border-radius: 20px; height: 36px;
  padding: 0 16px; box-sizing: border-box; outline: none }}
input:focus {{ border-color: {accent} }}
.btn {{ border: 1px solid {line}; border-radius: 6px; padding: 5px 12px; margin-left: 8px; color: {text}; font-size: 13px; white-space: nowrap }}
.btn:hover {{ background: {hover} }}
.btn.primary {{ background: {accent}; border-color: {accent}; color: {on_accent}; font-weight: 600 }}
.bar {{ display: block; height: 6px; background: {line}; border-radius: 3px; overflow: hidden; margin-top: 4px }}
.ctl .bar {{ width: 140px }}
.bar span {{ display: block; height: 6px; background: {accent} }}
</style></head><body>{body}</body></html>"#,
        title = esc(title),
        text = colour_in(dark, "text"),
        muted = colour_in(dark, "muted"),
        faint = colour_in(dark, "faint"),
        accent = colour_in(dark, "accent"),
        line = colour_in(dark, "line"),
        hover = colour_in(dark, "btn-hover"),
        sel = colour_in(dark, "sel"),
        on_accent = if dark { "#202124" } else { "#ffffff" },
    )
}

/// Letter tile for a URL without a favicon (same as the tab strip's).
fn letter_tile(url: &str) -> String {
    let host = profile::site(url).trim_start_matches("www.");
    let letter = host.chars().next().unwrap_or('?').to_ascii_uppercase();
    let hue = host.bytes().fold(7u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32)) % 360;
    format!("<span class='fi' style='background: hsl({hue}, 55%, 46%)'>{}</span>", esc(&letter.to_string()))
}

/// Favicon (data: URL, so the page needs nothing from the shell after a revive) or letter tile.
fn icon_img(app: &Browser, url: &str, size: u32) -> String {
    match super::favicon::data_url(&app.shell.icons, url) {
        Some(src) => format!("<img class='fi' src='{src}' width='{size}' height='{size}'>"),
        None => letter_tile(url),
    }
}

fn label(v: &Visit) -> &str {
    if v.title.is_empty() { profile::site(&v.url) } else { &v.title }
}

fn newtab(app: &Browser) -> String {
    let sh = &app.shell;
    let engine = super::settings::ENGINES[sh.settings.search.min(super::settings::ENGINES.len() - 1)].0;
    let mut tiles = String::new();
    for v in sh.profile.top_sites(8) {
        let name: String = label(v).chars().take(24).collect();
        tiles += &format!("<a class='tile' href='{}'><span class='ic'>{}</span><span class='tn'>{}</span></a>", esc(&v.url), icon_img(app, &v.url, 24), esc(&name));
    }
    if tiles.is_empty() {
        tiles = "<p class='muted hint'>Sites you visit often will appear here.</p>".into();
    }
    let mut marks = String::new();
    for b in sh.profile.bookmarks.iter().take(12) {
        let name: String = (if b.title.is_empty() { profile::site(&b.url) } else { &b.title }).chars().take(28).collect();
        marks += &format!("<a class='bm' href='{}'>{}<span>{}</span></a>", esc(&b.url), icon_img(app, &b.url, 16), esc(&name));
    }
    let marks = if marks.is_empty() { String::new() } else { format!("<div class='bms'>{marks}</div>") };
    let tile_bg = if sh.dark { "#2b2e33" } else { "#ffffff" };
    let tile_hover = colour_in(sh.dark, "btn-hover");
    format!(
        r#"<style>
.nt {{ max-width: 720px; margin: 0 auto; padding: 14vh 24px 40px; display: flex; flex-direction: column; align-items: center }}
.logo {{ font-size: 46px; font-weight: 600; letter-spacing: -1px; color: {accent}; margin-bottom: 26px }}
.logo {{ display: flex; align-items: center; justify-content: center }}
.logo svg {{ width: 52px; height: 52px; margin-right: 12px }}
form {{ width: 100%; max-width: 584px; margin: 0 }}
#q {{ width: 100%; height: 46px; border-radius: 23px; font-size: 16px; padding: 0 22px; background: {tile_bg}; border: 1px solid {line} }}
#q:focus {{ border-color: {accent} }}
.tiles {{ display: flex; flex-wrap: wrap; justify-content: center; margin-top: 34px; width: 100% }}
.tile {{ width: 112px; height: 112px; margin: 4px; border-radius: 12px; display: flex; flex-direction: column; align-items: center; justify-content: center }}
.tile:hover {{ background: {tile_hover} }}
.tile .ic {{ width: 48px; height: 48px; border-radius: 24px; background: {tile_bg}; border: 1px solid {line}; display: flex; align-items: center; justify-content: center }}
.tile .ic .fi {{ margin: 0; width: 24px; height: 24px; line-height: 24px; font-size: 13px; border-radius: 6px }}
.tn {{ margin-top: 10px; font-size: 12.5px; color: {text}; max-width: 100px; white-space: nowrap; overflow: hidden }}
.hint {{ margin-top: 8px }}
.bms {{ display: flex; flex-wrap: wrap; justify-content: center; margin-top: 18px }}
.bm {{ display: flex; align-items: center; padding: 4px 10px; margin: 3px; border-radius: 14px; border: 1px solid {line}; color: {text}; font-size: 12.5px }}
.bm .fi {{ margin-right: 6px }}
.links {{ margin-top: 40px; font-size: 12.5px }}
.links a {{ margin: 0 10px; color: {muted} }}
</style><div class="nt">
<div class="logo">{logo}sarko</div>
<form action="sarko://search" method="get"><input id="q" name="q" placeholder="Search {engine} or type a URL" autocomplete="off"></form>
<div class="tiles">{tiles}</div>{marks}
<div class="links"><a href="sarko://history">History</a><a href="sarko://bookmarks">Bookmarks</a><a href="sarko://downloads">Downloads</a><a href="sarko://settings">Settings</a></div>
</div>"#,
        accent = colour_in(sh.dark, "accent"),
        line = colour_in(sh.dark, "line"),
        text = colour_in(sh.dark, "text"),
        muted = colour_in(sh.dark, "muted"),
        logo = include_str!("../../assets/logo.svg"),
    )
}

/// "Today", "Yesterday" or the date of a Unix time. ponytail: UTC days (no time zone
/// lookup yet); use the local offset when a time zone helper exists.
fn day_label(t: u64, now: u64) -> String {
    let (d, today) = ((t / 86400) as i64, (now / 86400) as i64);
    match today - d {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        _ => {
            let (y, m, dd) = crate::html::civil_from_days(d);
            format!("{y}-{m:02}-{dd:02}")
        }
    }
}

/// Every word of `q` (lower case) occurs in the title or URL, ASCII case-insensitively.
pub fn matches_words(q: &str, title: &str, url: &str) -> bool {
    q.split_whitespace().all(|w| super::omnibox::find_ci(title, w).is_some() || super::omnibox::find_ci(url, w).is_some())
}

fn history(app: &Browser, q: &str) -> String {
    let now = profile::now();
    let ql = q.to_lowercase();
    let mut v: Vec<&Visit> = app.shell.profile.history.iter().filter(|v| ql.is_empty() || matches_words(&ql, &v.title, &v.url)).collect();
    v.sort_by(|a, b| b.last.cmp(&a.last));
    let total = v.len();
    let mut out = String::new();
    let mut day = String::new();
    for e in v.iter().take(HISTORY_ROWS) {
        let d = day_label(e.last, now);
        if d != day {
            if !day.is_empty() {
                out += "</div>";
            }
            out += &format!("<h2>{}</h2><div class='card'>", esc(&d));
            day = d;
        }
        let del = format!("sarko://history/delete?u={}{}", enc(&e.url), if q.is_empty() { String::new() } else { format!("&q={}", enc(q)) });
        out += &format!(
            "<div class='row'>{}<a class='t' href='{u}'>{}</a><span class='u'>{}</span><a class='x' href='{}' title='Remove from history'>Remove</a></div>",
            letter_tile(&e.url),
            esc(label(e)),
            esc(profile::site(&e.url)),
            esc(&del),
            u = esc(&e.url),
        );
    }
    if !day.is_empty() {
        out += "</div>";
    }
    if total == 0 {
        out = format!("<p class='muted'>{}</p>", if q.is_empty() { "Pages you visit will appear here." } else { "No history entries match your search." });
    } else if total > HISTORY_ROWS {
        out += &format!("<p class='muted'>{} more entries; search to narrow them down.</p>", total - HISTORY_ROWS);
    }
    format!(
        "<div class='top'><h1>History</h1><a class='btn' id='clear' href='sarko://history/clear'>Clear history</a></div>\
<form action='sarko://history' method='get'><input name='q' value='{}' placeholder='Search history' style='width:100%'></form>{out}",
        esc(q)
    )
}

fn bookmarks(app: &Browser) -> String {
    let mut rows = String::new();
    for b in &app.shell.profile.bookmarks {
        let name = if b.title.is_empty() { profile::site(&b.url) } else { &b.title };
        rows += &format!(
            "<div class='row'>{}<a class='t' href='{u}'>{}</a><span class='u'>{}</span><a class='x' href='sarko://bookmarks/delete?u={}'>Delete</a></div>",
            icon_img(app, &b.url, 16),
            esc(name),
            esc(profile::site(&b.url)),
            enc(&b.url),
            u = esc(&b.url),
        );
    }
    let list = if rows.is_empty() { "<p class='muted'>No bookmarks yet. Press Ctrl+D or the star in the address bar to add the current page.</p>".to_string() } else { format!("<div class='card'>{rows}</div>") };
    format!("<h1>Bookmarks</h1>{list}")
}

fn downloads() -> String {
    let list = crate::api::downloads::list();
    let mut rows = String::new();
    for d in list.iter().rev() {
        let (state, bar) = match &d.state {
            crate::api::downloads::DlState::Running => {
                let pct = d.total.filter(|&t| t > 0).map(|t| (d.received as f64 / t as f64 * 100.0).min(100.0));
                let size = match d.total {
                    Some(t) => format!("{} of {}", crate::engine::mb(d.received as usize), crate::engine::mb(t as usize)),
                    None => crate::engine::mb(d.received as usize),
                };
                (size, format!("<div class='bar'><span style='width:{:.0}%'></span></div>", pct.unwrap_or(30.0)))
            }
            crate::api::downloads::DlState::Done if !d.path.exists() => ("Deleted".to_string(), String::new()),
            crate::api::downloads::DlState::Done => (crate::engine::mb(d.received as usize), String::new()),
            crate::api::downloads::DlState::Failed(e) if e == "cancelled" => ("Cancelled".to_string(), String::new()),
            crate::api::downloads::DlState::Failed(e) => (format!("Failed: {e}"), String::new()),
        };
        let link = |what: &str, label: &str| format!("<a class='x' href='sarko://downloads/{what}?id={}'>{label}</a>", d.id);
        let show = match d.state {
            crate::api::downloads::DlState::Running => link("cancel", "Cancel"),
            crate::api::downloads::DlState::Done if d.path.exists() => link("open", "Open") + &link("show", "Show in folder"),
            _ => String::new(),
        };
        rows += &format!(
            "<div class='row' style='height:auto;padding:10px 12px'><div class='t'><div>{}</div><div class='muted' style='font-size:12px'>{} \u{b7} {}</div>{bar}</div>{show}</div>",
            esc(&d.name),
            esc(&state),
            esc(&d.url),
        );
    }
    let list = if rows.is_empty() { "<p class='muted'>Files you download will appear here.</p>".to_string() } else { format!("<div class='card'>{rows}</div>") };
    format!("<div class='top'><h1>Downloads</h1><a class='btn' href='sarko://downloads/clear'>Clear list</a></div>{list}")
}

/// Page shown when a document request failed: what went wrong in words, the technical error,
/// and a Retry link (the page's own URL, a plain navigation).
fn error_page(dark: bool, url: &str, err: &str) -> String {
    let e = err.to_ascii_lowercase();
    let host = profile::site(url);
    let (title, what, code) = if e.contains("dns error") || e.contains("no such host") || e.contains("failed to lookup") || e.contains("name or service not known") {
        ("This site can't be reached", format!("{host}'s server address could not be found."), "DNS_PROBE_FINISHED_NXDOMAIN")
    } else if e.contains("certificate") || e.contains("tls") || e.contains("handshake") || e.contains("ssl") {
        ("Your connection is not private", format!("A secure connection to {host} could not be set up: its certificate or TLS settings were rejected."), "ERR_SSL_PROTOCOL_ERROR")
    } else if e.contains("timed out") || e.contains("timeout") {
        ("This site can't be reached", format!("{host} took too long to respond."), "ERR_TIMED_OUT")
    } else if e.contains("refused") {
        ("This site can't be reached", format!("{host} refused to connect."), "ERR_CONNECTION_REFUSED")
    } else if e.contains("reset") || e.contains("closed") || e.contains("connect") {
        ("This site can't be reached", format!("The connection to {host} was interrupted."), "ERR_CONNECTION_FAILED")
    } else if e.contains("unsupported url scheme") {
        ("This address can't be opened", "sarko does not know how to open this kind of address.".to_string(), "ERR_UNKNOWN_URL_SCHEME")
    } else {
        ("Problem loading page", "The page could not be loaded.".to_string(), "ERR_FAILED")
    };
    let body = format!(
        "<div class='page' style='padding-top:14vh;max-width:600px'><h1 style='font-size:26px'>{}</h1><p>{}</p><p class='muted' style='font-size:12px'>{code}<br>{}</p>\
<p style='margin-top:26px'><a class='btn' id='retry' href='{}' style='margin:0;background:{};color:#fff;border:0;padding:8px 18px'>Retry</a></p></div>",
        esc(title),
        esc(&what),
        esc(err),
        esc(url),
        colour_in(dark, "accent"),
    );
    document(dark, title, "", &body)
}

/// The theme of the error page, which is asked for without the `App` (chrome_tick keeps it).
pub(super) static DARK: AtomicBool = AtomicBool::new(false);

struct Pages;

impl crate::api::policy::Policy for Pages {
    fn error_page(&mut self, _tab: u64, url: &str, error: &str) -> Option<String> {
        Some(error_page(DARK.load(Relaxed), url, error))
    }
}

/// Show failed loads as the browser's styled error page.
pub fn install_error_page() {
    crate::api::policy::install(Some(Box::new(Pages)));
}

impl Browser {
    /// A navigation of tab `i` that the chrome or one of its pages asked for: `sarko:` URLs
    /// run their action and show the page here; anything else is a load.
    pub fn visit(&mut self, i: usize, url: String, push: bool) {
        if !is_host_url(&url) {
            return self.app.load(i, url, push);
        }
        let Some((url, replace)) = intercept(self, &url) else { return };
        let push = push && !replace;
        match html(self, &url) {
            Some(page) => self.app.load_html(i, url, page, push),
            None => self.app.load(i, url, push), // the action led to a web page
        }
    }

    /// A new foreground tab for a URL the user chose in the chrome, `sarko:` pages included.
    pub fn open_tab_url(&mut self, url: &str) {
        if !is_host_url(url) {
            return self.app.new_tab(url);
        }
        self.app.push_active_tab(vec![url.to_string()], 0);
        self.visit(self.app.active, url.to_string(), false);
    }

    /// A new tab for a link of the active tab's page: `sarko:` only from one of our pages.
    pub fn open_from_page(&mut self, url: &str) {
        if self.app.on_host_page(self.app.active) { self.open_tab_url(url) } else { self.app.new_tab(url) }
    }
}
