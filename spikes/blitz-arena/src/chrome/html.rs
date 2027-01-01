//! HTML of the chrome bar and its popups (menus, find bar, tooltip), with the theme CSS and
//! the icons (inline SVG paths drawn for sarko; no third-party artwork).

use super::Browser;
use crate::api::Life;
use super::{MenuKind, Shell};
use crate::engine::{esc};

/// Theme colours: (name, light, dark). Emitted as CSS custom properties.
const THEME: [(&str, &str, &str); 16] = [
    ("strip", "#dfe3e9", "#17181b"),
    ("tab-hover", "#eceff3", "#24262a"),
    ("bar", "#fcfcfd", "#2b2d31"),
    ("text", "#171a20", "#e9ebf0"),
    ("muted", "#5a6272", "#9aa2b1"),
    ("faint", "#b4bac6", "#4a4d54"),
    ("field", "#eff1f4", "#1d1e21"),
    ("field-hover", "#e7eaef", "#222427"),
    ("btn-hover", "#e8ebef", "#3a3d43"),
    ("btn-down", "#d9dde4", "#464a51"),
    ("accent", "#2463eb", "#6c9dff"),
    ("sel", "#d3e1fd", "#2e4674"),
    ("info", "#f4f6f9", "#22252b"),
    ("line", "#dfe2e7", "#3d4046"),
    ("pop", "#ffffff", "#262a31"),
    ("warn", "#b3261e", "#ff8a80"),
];

/// Icon paths on a 16x16 grid, stroked unless listed in FILLED.
fn path(name: &str) -> &'static str {
    match name {
        "back" => "M13 8H3.5M7.5 3.5 3 8l4.5 4.5",
        "fwd" => "M3 8h9.5M8.5 3.5 13 8l-4.5 4.5",
        "reload" => "M13 8a5 5 0 1 1-1.6-3.7M13.2 2.6v3h-3",
        "stop" => "M4 4l8 8M12 4l-8 8",
        "close" => "M5 5l6 6M11 5l-6 6",
        "plus" => "M8 3v10M3 8h10",
        "moon" => "M12.8 10.2A5.6 5.6 0 0 1 5.8 3.2a5.6 5.6 0 1 0 7 7z",
        "lock" => "M4.5 7.5h7v5.5h-7zM6 7.5V5.6a2 2 0 0 1 4 0v1.9",
        "info" => "M8 2.2a5.8 5.8 0 1 0 0 11.6A5.8 5.8 0 0 0 8 2.2zM8 7.3v3.8M8 5v.2",
        "file" => "M4.5 2.5h4.8l2.7 2.7v8.3H4.5zM9.3 2.5v2.7H12",
        "dots" => "M3.4 8h.2M7.9 8h.2M12.4 8h.2",
        "search" => "M7 2.8a4.2 4.2 0 1 0 0 8.4 4.2 4.2 0 0 0 0-8.4zM10.2 10.2 13.5 13.5",
        "up" => "M4 10l4-4 4 4",
        "down" => "M4 6l4 4 4-4",
        "left" => "M10 4 6 8l4 4",
        "right" => "M6 4l4 4-4 4",
        "globe" => "M8 2.2a5.8 5.8 0 1 0 0 11.6A5.8 5.8 0 0 0 8 2.2zM2.4 8h11.2M8 2.2c-3 3.2-3 8.4 0 11.6M8 2.2c3 3.2 3 8.4 0 11.6",
        "spark" => "M8 2v12M2 8h12M3.8 3.8l8.4 8.4M12.2 3.8l-8.4 8.4",
        "win-min" => "M3 8h10",
        "win-max" => "M3.5 3.5h9v9h-9z",
        "win-restore" => "M5.5 3.5h7v7M3.5 5.5h7v7h-7z",
        "win-close" => "M3.5 3.5l9 9M12.5 3.5l-9 9",
        "gear" => "M8 5.6a2.4 2.4 0 1 0 0 4.8 2.4 2.4 0 0 0 0-4.8zM8 1.8v1.6M8 12.6v1.6M1.8 8h1.6M12.6 8h1.6M3.6 3.6l1.1 1.1M11.3 11.3l1.1 1.1M3.6 12.4l1.1-1.1M11.3 4.7l1.1-1.1",
        "update" => "M8 2.2a5.8 5.8 0 1 0 0 11.6A5.8 5.8 0 0 0 8 2.2zM8 11V5.4M5.6 7.6 8 5.2l2.4 2.4",
        "star" | "star-on" => "M8 2.2l1.75 3.6 3.95.55-2.85 2.75.7 3.9L8 11.15 4.45 13l.7-3.9L2.3 6.35l3.95-.55z",
        "tab" => "M2.5 4h11v8.5h-11zM2.5 6.8h11",
        "download" => "M8 2.5v8M4.6 7.2 8 10.6l3.4-3.4M3 13.5h10",
        "history" => "M8 2.2a5.8 5.8 0 1 0 0 11.6A5.8 5.8 0 0 0 8 2.2zM8 5v3.3l2.2 1.4",
        _ => "",
    }
}

const FILLED: [&str; 2] = ["moon", "star-on"];

/// An inline SVG icon. Colours are literal: Blitz hands the subtree to usvg, which does not
/// see the page's `color`, so `currentColor` would be black.
pub fn icon(name: &str, colour: &str, size: u32) -> String {
    let (fill, stroke) = if FILLED.contains(&name) { (colour, "none") } else { ("none", colour) };
    let w = if name == "dots" { 2.4 } else { 1.5 };
    format!(
        "<svg width='{size}' height='{size}' viewBox='0 0 16 16'><path d='{}' fill='{fill}' stroke='{stroke}' stroke-width='{w}' stroke-linecap='round' stroke-linejoin='round'/></svg>",
        path(name)
    )
}

/// The value of a theme colour for the current theme.
pub fn colour(shell: &Shell, name: &str) -> &'static str {
    colour_in(shell.dark, name)
}

pub fn colour_in(dark: bool, name: &str) -> &'static str {
    THEME.iter().find(|t| t.0 == name).map_or("#ff00ff", |t| if dark { t.2 } else { t.1 })
}

/// Shared CSS: theme variables, fonts, buttons.
pub fn base_css(shell: &Shell) -> String {
    let mut vars = String::new();
    for (name, light, dark) in THEME {
        vars += &format!("--{name}:{};", if shell.dark { dark } else { light });
    }
    format!(
        r#"html {{ {vars} }}
body {{ margin: 0; font-family: "Segoe UI", sans-serif; font-size: 12px; color: var(--text); overflow: hidden; }}
.btn {{ width: 32px; height: 32px; border-radius: 8px; display: flex; align-items: center; justify-content: center; flex-shrink: 0 }}
.btn.hov {{ background: var(--btn-hover) }}
.btn.off {{ opacity: 0.35 }}
.btn.on {{ background: var(--sel) }}
"#
    )
}

/// Room around a popup card for its shadow (CSS px): left and right, above, below.
pub const PAD: (f32, f32, f32) = (12.0, 6.0, 18.0);

/// A popup's region, grown by the room its shadow takes.
pub fn padded((x, y, w, h): (f32, f32, f32, f32)) -> (f32, f32, f32, f32) {
    (x - PAD.0, y - PAD.1, w + 2.0 * PAD.0, h + PAD.1 + PAD.2)
}

/// A rounded popup over the page or the bar. The document has no background of its own, so the
/// corners and the shadow show what is under it.
pub fn card(shell: &Shell, css: &str, body: &str) -> String {
    let (x, top, bottom) = PAD;
    format!(
        r#"<html><head><style>{base}
.card {{ position: absolute; left: {x}px; right: {x}px; top: {top}px; bottom: {bottom}px; box-sizing: border-box;
  background: var(--pop); border: 1px solid var(--line); border-radius: 12px; overflow: hidden;
  box-shadow: 0 8px 14px rgba(8, 10, 16, 0.22), 0 1px 3px rgba(8, 10, 16, 0.18) }}
{css}
</style></head><body>{body}</body></html>"#,
        base = base_css(shell)
    )
}

/// Spinner: a 3/4 arc rotated by the shell's frame counter.
fn spinner(shell: &Shell) -> String {
    let a = (shell.spin % 12) * 30;
    format!(
        "<svg width='16' height='16' viewBox='0 0 16 16'><path d='M8 2.5a5.5 5.5 0 1 1-5.5 5.5' fill='none' stroke='{}' stroke-width='1.8' stroke-linecap='round' transform='rotate({a} 8 8)'/></svg>",
        colour(shell, "accent")
    )
}

/// The load line and spinners are painted over the bar (progress.rs `paint_loads`).
pub fn loads_painted(app: &Browser) -> bool {
    app.app.renderer.as_ref().is_some_and(|r| r.draws_scenes())
}

/// The visible tabs' icons: (tab, left, top) in CSS px, 16 px square.
pub fn icons(app: &Browser, wc: f32) -> impl Iterator<Item = (usize, f32, f32)> {
    let (_, _, first, visible, _) = strip(app, wc);
    let (pinned, n) = (app.pinned().min(app.app.tab_count()), app.app.tab_count());
    (0..pinned).chain(first..(first + visible).min(n)).map(move |i| {
        let (x, _) = tab_x(app, wc, i);
        let pad = if i < pinned { (PIN_W - 16.0) / 2.0 } else { 12.0 };
        (i, (x + pad).round(), TAB_MID - 8.0)
    })
}

/// Middle of the tabs' content in the strip (CSS px).
const TAB_MID: f32 = 23.0;

/// Strip width the frameless window keeps for its caption and buttons (CSS px).
fn reserved() -> f32 {
    if super::frame::active() { 3.0 * super::frame::BUTTON_W + super::frame::MIN_DRAG } else { 0.0 }
}

/// Width of a pinned tab (CSS px).
const PIN_W: f32 = 40.0;

/// Tab strip geometry (CSS px): (first x, tab width, first visible, visible count, overflow)
/// of the unpinned tabs; pinned ones sit left of `first x` and never scroll.
fn strip(app: &Browser, wc: f32) -> (f32, f32, usize, usize, bool) {
    let p = app.pinned().min(app.app.tab_count());
    let n = (app.app.tab_count() - p).max(1);
    let x0 = 8.0 + p as f32 * PIN_W;
    let avail = (wc - x0 - 44.0 - reserved()).max(60.0);
    let tw = (avail / n as f32).clamp(64.0, 232.0);
    if tw * n as f32 <= avail + 0.5 {
        return (x0, tw, p, n, false);
    }
    let avail = avail - 56.0; // scroll arrows
    let tw = 64f32.max(avail / (avail / 120.0).floor().max(1.0));
    let visible = ((avail / tw).floor() as usize).max(1);
    let first = p + app.shell.tab_scroll.saturating_sub(p).min(n.saturating_sub(visible));
    (x0, tw, first, visible, true)
}

/// Right edge of the strip's last control (the new-tab button), CSS px: the caption starts there.
pub fn strip_end(app: &Browser, wc: f32) -> f32 {
    let (x0, tw, first, visible, overflow) = strip(app, wc);
    let shown = visible.min(app.app.tab_count().saturating_sub(first));
    x0 + tw * shown as f32 + if overflow { 56.0 } else { 0.0 } + 6.0 + 28.0 + 4.0
}

/// Window buttons of the frameless window (chrome/frame.rs), right of the tab strip.
fn window_buttons(sh: &Shell) -> String {
    if !super::frame::active() {
        return String::new();
    }
    let (hot, down) = super::frame::hover();
    let max = if super::frame::maximized() { "win-restore" } else { "win-max" };
    let mut out = String::from("<div class='wb'>");
    for (k, (id, glyph)) in [("win-min", "win-min"), ("win-max", max), ("win-close", "win-close")].into_iter().enumerate() {
        let on = hot as usize == k + 1;
        let class = match (on, down) {
            (true, true) => " down",
            (true, false) => " hov",
            _ => "",
        };
        let ink = if on && id == "win-close" { "#ffffff" } else { colour(sh, "text") };
        out += &format!("<span class='w{class}' id='{id}'>{}</span>", icon(glyph, ink, 12));
    }
    out + "</div>"
}

/// Left edge and width of tab i in the strip (CSS px), for tooltips and drags.
pub fn tab_x(app: &Browser, wc: f32, i: usize) -> (f32, f32) {
    let (x0, tw, first, ..) = strip(app, wc);
    if i < app.pinned() {
        return (8.0 + i as f32 * PIN_W, PIN_W);
    }
    (x0 + (i as f32 - first as f32) * tw, tw)
}

/// Tab index under strip x (CSS px), clamped to the visible range (drag target).
pub fn tab_at(app: &Browser, wc: f32, x: f32) -> usize {
    let (x0, tw, first, visible, _) = strip(app, wc);
    if x < x0 && app.pinned() > 0 {
        return (((x - 8.0) / PIN_W).max(0.0) as usize).min(app.pinned() - 1);
    }
    let k = ((x - x0) / tw).floor().max(0.0) as usize;
    (first + k.min(visible - 1)).min(app.app.tab_count() - 1)
}

/// Keep the active tab inside the visible part of an overflowing strip.
pub fn scroll_to_active(app: &mut Browser, wc: f32) {
    let (_, _, first, visible, overflow) = strip(app, wc);
    if !overflow {
        app.shell.tab_scroll = 0;
    } else if app.app.active < app.pinned() {
        // pinned tabs are always visible
    } else if app.app.active < first {
        app.shell.tab_scroll = app.app.active;
    } else if app.app.active >= first + visible {
        app.shell.tab_scroll = app.app.active + 1 - visible;
    } else {
        app.shell.tab_scroll = first;
    }
}

pub(super) fn ellipsize(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('\u{2026}');
    out
}

/// Favicon of tab i: spinner, fetched icon, or a letter tile.
fn tab_icon(app: &Browser, i: usize) -> String {
    let t = app.app.tab_info(i).expect("strip index");
    if app.busy(i) {
        return if loads_painted(app) { String::new() } else { spinner(&app.shell) };
    }
    if t.url.starts_with("sarko:") {
        return icon("spark", colour(&app.shell, "accent"), 16);
    }
    if let Some(src) = super::favicon::src(&app.shell.icons, t.url) {
        return format!("<img src='{}' width='16' height='16'>", esc(&src));
    }
    let host = url::Url::parse(t.url).ok().and_then(|u| u.host_str().map(str::to_owned));
    match host {
        Some(h) => {
            let h = h.trim_start_matches("www.");
            let letter = h.chars().next().unwrap_or('?').to_ascii_uppercase();
            let hue = h.bytes().fold(7u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32)) % 360;
            format!("<span class='tile' style='background: hsl({hue}, 55%, 46%)'>{}</span>", esc(&letter.to_string()))
        }
        None if t.url.starts_with("about:") => icon("spark", colour(&app.shell, "accent"), 16),
        None => icon("file", colour(&app.shell, "muted"), 16),
    }
}

/// Scheme indicator in the address bar: (icon, label, colour name).
fn scheme(url: &str) -> (&'static str, &'static str, &'static str) {
    if url.starts_with("https:") {
        ("lock", "", "muted")
    } else if url.starts_with("http:") {
        ("info", "Not secure", "warn")
    } else if url.starts_with("file:") {
        ("file", "File", "muted")
    } else {
        ("spark", "sarko", "accent")
    }
}

pub fn bar(app: &Browser, wc: f32) -> String {
    let sh = &app.shell;
    let hov = |id: &str| if sh.hover.as_deref() == Some(id) { " hov" } else { "" };
    let (_, tw, first, visible, overflow) = strip(app, wc);
    let mut tabs = String::new();
    let active = app.app.active;
    let hot = sh.hover.as_deref().and_then(super::tab_of);
    let max_chars = ((tw - 66.0) / 6.4).max(1.0) as usize;
    let pinned = app.pinned().min(app.app.tab_count());
    for i in (0..pinned).chain(first..(first + visible).min(app.app.tab_count())) {
        let t = app.app.tab_info(i).expect("strip index");
        let (x, w) = tab_x(app, wc, i);
        if i == active {
            // The tab's lower corners curve out into the toolbar.
            let ink = colour(sh, "bar");
            tabs += &format!(
                "<svg class='curve' style='left:{}px' width='8' height='8' viewBox='0 0 8 8'><path d='M8 0A8 8 0 0 1 0 8H8z' fill='{ink}'/></svg>\
<svg class='curve' style='left:{}px' width='8' height='8' viewBox='0 0 8 8'><path d='M0 0A8 8 0 0 0 8 8H0z' fill='{ink}'/></svg>",
                x - 6.0,
                x + w - 2.0
            );
        } else if ![Some(i), Some(i + 1)].contains(&hot) && i + 1 != active && i + 1 < app.app.tab_count() {
            tabs += &format!("<span class='sep' style='left:{}px'></span>", x + w - 0.5);
        }
        let mut class = String::from("tab");
        if i == app.app.active {
            class += " active";
        } else if hot == Some(i) {
            class += " hov";
        }
        if i < pinned {
            class += " pin";
        }
        let asleep = matches!(t.life, Life::Asleep | Life::Remote { asleep: true });
        if asleep {
            class += " sleep";
        }
        if sh.drag.is_some_and(|d| d.moved && d.tab == i) {
            class += " drag";
        }
        let zz = if asleep { format!("<span class='zz'>{}</span>", icon("moon", colour(sh, "muted"), 12)) } else { String::new() };
        let show_x = i >= pinned && (i == app.app.active || tw >= 100.0);
        let x = if show_x {
            format!("<span class='x{}' id='close-{i}'>{}</span>", hov(&format!("close-{i}")), icon("close", colour(sh, "muted"), 14))
        } else {
            String::new()
        };
        if i < pinned {
            tabs += &format!("<div class='{class}' id='tab-{i}'><span class='ic' id='icon-{i}'>{}</span></div>", tab_icon(app, i));
            continue;
        }
        tabs += &format!(
            "<div class='{class}' id='tab-{i}'><span class='ic' id='icon-{i}'>{}</span>{zz}<span class='t' id='tab-{i}-t'>{}</span>{x}</div>",
            tab_icon(app, i),
            esc(&ellipsize(if t.title == t.url { &t.url[super::omnibox::stripped_at(t.url)..] } else { t.title }, max_chars))
        );
    }
    let arrows = if overflow {
        let n = app.app.tab_count();
        format!(
            "<span class='btn sm{}{}' id='tabs-left'>{}</span><span class='btn sm{}{}' id='tabs-right'>{}</span>",
            hov("tabs-left"),
            if first == 0 { " off" } else { "" },
            icon("left", colour(sh, "text"), 14),
            hov("tabs-right"),
            if first + visible >= n { " off" } else { "" },
            icon("right", colour(sh, "text"), 14)
        )
    } else {
        String::new()
    };

    let tab = app.app.active_tab();
    let loading = app.busy(app.app.active);
    let text = colour(sh, "text");
    let off = |on: bool| if on { "" } else { " off" };
    let (url_html, url_class) = match &app.edit {
        Some(e) if app.url_selection().is_some() => {
            let (a, b) = app.url_selection().unwrap_or_default();
            let part = |from: usize, n: usize| esc(&e.chars().skip(from).take(n).collect::<String>());
            let caret = "<span class='caret'></span>";
            let (before, after) = if !sh.select_all && sh.caret == a { (caret, "") } else { ("", caret) };
            (format!("{}{before}<span class='selall'>{}</span>{after}{}", part(0, a), part(a, b - a), part(b, usize::MAX)), "edit")
        }
        Some(e) if !sh.omni.inline.is_empty() => (format!("{}<span class='selall'>{}</span>", esc(e), esc(&sh.omni.inline)), "edit"),
        Some(e) if e.is_empty() => (format!("<span class='caret'></span><span class='ph'>{}</span>", esc(&placeholder(app))), "edit"),
        Some(e) => {
            let c = sh.caret.min(e.chars().count());
            let (a, b): (String, String) = (e.chars().take(c).collect(), e.chars().skip(c).collect());
            (format!("{}<span class='caret'></span>{}", esc(&a), esc(&b)), "edit")
        }
        None if tab.url == super::pages::NEWTAB => (format!("<span class='ph'>{}</span>", esc(&placeholder(app))), if sh.hover.as_deref() == Some("url") { "hov" } else { "" }),
        None => {
            // Host in full colour, the rest muted (like other browsers do).
            let u = tab.url;
            let shown = match url::Url::parse(u) {
                Ok(p) if p.host_str().is_some() => {
                    let host = p.host_str().unwrap_or_default();
                    let (pre, post) = u.split_once(host).unwrap_or(("", u));
                    // The scheme and "www." come back when the field is edited; the icon and
                    // "Not secure" tell http from https meanwhile.
                    let pre = if matches!(pre, "https://" | "http://") { "" } else { pre };
                    let post = if post == "/" { "" } else { post };
                    format!("<span class='dim'>{}</span>{}<span class='dim'>{}</span>", esc(pre), esc(host.strip_prefix("www.").unwrap_or(host)), esc(post))
                }
                _ => esc(u),
            };
            (shown, if sh.hover.as_deref() == Some("url") { "hov" } else { "" })
        }
    };
    let (sicon, slabel, scol) = scheme(tab.url);
    let slabel = if slabel.is_empty() { String::new() } else { format!("<span class='slabel' style='color:{}'>{slabel}</span>", colour(sh, scol)) };
    let zoom = app.app.zoom();
    let zoom_badge = if (zoom - sh.settings.zoom).abs() > 0.001 {
        format!("<span class='badge{}' id='zoom-reset'>{:.0}%</span>", hov("zoom-reset"), zoom * 100.0)
    } else {
        String::new()
    };
    let reload = if loading { ("stop", "stop") } else { ("reload", "reload") };
    let star = if app.edit.is_none() && super::profile::recordable(tab.url) {
        let on = sh.profile.bookmarked(tab.url);
        let ink = if on { colour(sh, "accent") } else { colour(sh, "muted") };
        format!("<span class='star{}' id='star'>{}</span>", hov("star"), icon(if on { "star-on" } else { "star" }, ink, 16))
    } else {
        String::new()
    };
    let progress = sh.loads.get(&tab.id).filter(|_| !loads_painted(app)).map_or(String::new(), |b| format!("<div class='load' style='width:{:.1}%;opacity:{:.2}'></div>", b.shown * 100.0, b.opacity()));
    let dl = match crate::downloads::summary() {
        (false, ..) => String::new(),
        (true, running, frac) => {
            let ink = if running > 0 { colour(sh, "accent") } else { text };
            let bar = if running == 0 { String::new() } else { format!("<span class='dlbar'><span style='width:{:.0}%'></span></span>", frac.unwrap_or(0.3) * 100.0) };
            format!("<span class='btn{}' id='dl'>{}{bar}</span>", hov("dl"), icon("download", ink, 16))
        }
    };
    let update = if crate::update::ready() {
        format!("<span class='upd{}' id='update'>{}<span>Update</span></span>", hov("update"), icon("update", colour(sh, "accent"), 16))
    } else {
        String::new()
    };
    let info = if sh.settings.bookmarks_bar { bookmarks_bar(app) } else { String::new() };
    format!(
        r#"<html><head><style>{base}
body {{ background: var(--strip); }}
.tabs {{ display: flex; height: 40px; align-items: flex-end; padding: 0 0 0 8px; position: relative; box-sizing: border-box }}
.curve {{ position: absolute; top: 32px; display: block }}
.sep {{ position: absolute; top: 15px; width: 1px; height: 16px; background: var(--faint) }}
.wb {{ position: absolute; right: 0; top: 0; display: flex }}
.w {{ width: 46px; height: 40px; display: flex; align-items: center; justify-content: center }}
.w.hov {{ background: var(--btn-hover) }}
.w.down {{ background: var(--btn-down) }}
#win-close.hov {{ background: #c42b1c }}
#win-close.down {{ background: #b22a1d }}
.tab {{ width: {tabw}px; margin: 0 2px 3px; height: 28px; border-radius: 8px; display: flex; align-items: center;
  padding: 0 6px 0 10px; box-sizing: border-box; white-space: nowrap; overflow: hidden; color: var(--muted); flex-shrink: 0 }}
.tab.pin {{ width: 36px; flex-shrink: 0; justify-content: center; padding: 0 }}
.tab.pin .ic {{ margin: 0 }}
.tab.hov {{ background: var(--tab-hover) }}
.tab.active {{ background: var(--bar); color: var(--text); height: 34px; margin-bottom: 0; border-radius: 10px 10px 0 0 }}
.tab.drag {{ background: var(--sel) }}
.tab.sleep .t, .tab.sleep .ic {{ opacity: 0.5 }}
.ic {{ width: 16px; height: 16px; flex-shrink: 0; margin-right: 8px; display: flex }}
.tile {{ width: 16px; height: 16px; border-radius: 4px; color: #fff; font-size: 10px; font-weight: 600;
  line-height: 16px; text-align: center; display: block }}
.zz {{ margin: 2px 4px 0 -2px; display: flex }}
.t {{ flex: 1; overflow: hidden; }}
.x {{ width: 20px; height: 20px; border-radius: 10px; display: flex; align-items: center; justify-content: center; flex-shrink: 0 }}
.x.hov {{ background: var(--btn-hover) }}
.btn.sm {{ width: 26px; height: 26px; margin: 0 0 4px 2px }}
#new {{ margin: 0 0 3px 4px; width: 28px; height: 28px }}
.bar {{ display: flex; height: 44px; background: var(--bar); align-items: center; padding: 0 8px; }}
.bar .btn {{ margin-right: 2px }}
#url {{ flex: 1; position: relative; height: 32px; background: var(--field); border-radius: 16px; margin: 0 6px; display: flex;
  align-items: center; padding: 0 12px 0 10px; white-space: nowrap; overflow: hidden; font-size: 14px;
  box-sizing: border-box; border: 2px solid var(--field) }}
#url.hov {{ background: var(--field-hover); border-color: var(--field-hover) }}
#url.edit {{ background: var(--bar); border-color: var(--accent) }}
.scheme {{ position: relative; display: flex; align-items: center; margin-right: 8px; flex-shrink: 0 }}
.slabel {{ margin-left: 4px; font-size: 12px }}
.dim {{ color: var(--muted) }}
.ut {{ position: relative; overflow: hidden; min-width: 0 }}
.selall {{ background: var(--sel) }}
.caret {{ display: inline-block; width: 1px; height: 16px; background: var(--text); margin: 0 0 -3px 0 }}
.badge {{ position: relative; font-size: 11px; color: var(--muted); border: 1px solid var(--line); border-radius: 9px; padding: 0 7px; margin-left: 8px }}
.badge.hov {{ background: var(--btn-hover) }}
.ph {{ color: var(--muted) }}
.star {{ position: relative; margin-left: auto; padding-left: 8px; display: flex; flex-shrink: 0 }}
.star.hov {{ opacity: 0.7 }}
.bar {{ position: relative; box-sizing: border-box; border-bottom: 1px solid var(--line) }}
.load {{ position: absolute; left: 0; bottom: -1px; height: 2px; background: var(--accent) }}
#dl {{ position: relative }}
.upd {{ display: flex; align-items: center; height: 26px; padding: 0 10px 0 7px; margin-right: 4px; border-radius: 13px;
  border: 1px solid var(--accent); color: var(--accent); font-weight: 600; flex-shrink: 0 }}
.upd span {{ margin-left: 5px }}
.upd.hov {{ background: var(--btn-hover) }}
.dlbar {{ position: absolute; left: 6px; right: 6px; bottom: 3px; height: 2px; background: var(--line) }}
.dlbar span {{ display: block; height: 2px; background: var(--accent) }}
.bmbar {{ display: flex; height: 28px; align-items: center; padding: 0 6px; background: var(--bar); border-bottom: 1px solid var(--line); box-sizing: border-box; overflow: hidden }}
.bmi {{ display: flex; align-items: center; height: 22px; white-space: nowrap; padding: 0 6px; border-radius: 4px; margin-right: 2px; color: var(--text); max-width: 160px; overflow: hidden }}
.bmi.hov {{ background: var(--btn-hover) }}
.bmi img, .bmi svg {{ margin-right: 4px; flex-shrink: 0 }}
</style></head><body>
<div class="tabs" id="strip">{tabs}{arrows}<span class="btn{new_hov}" id="new">{plus}</span>{winb}</div>
<div class="bar">
<span class="btn{back_off}{back_hov}" id="back">{back}</span><span class="btn{fwd_off}{fwd_hov}" id="fwd">{fwd}</span><span class="btn{rl_hov}" id="{rl_id}">{rl}</span>
<div id="url" class="{url_class}"><span class="scheme">{sicon}{slabel}</span><span class="ut">{url_html}</span>{zoom_badge}{star}</div>
{dl}{update}<span class="btn{menu_on}{menu_hov}" id="menu">{dots}</span>{progress}
</div>
{info}
</body></html>"#,
        base = base_css(sh),
        tabw = tw - 4.0,
        winb = window_buttons(sh),
        new_hov = hov("new"),
        plus = icon("plus", text, 16),
        back_off = off(tab.back > 0),
        back_hov = hov("back"),
        back = icon("back", text, 16),
        fwd_off = off(tab.forward > 0),
        fwd_hov = hov("fwd"),
        fwd = icon("fwd", text, 16),
        rl_hov = hov(reload.0),
        rl_id = reload.0,
        rl = icon(reload.1, text, 16),
        sicon = icon(sicon, colour(sh, scol), 14),
        menu_on = if sh.menu.is_some_and(|m| m.kind == MenuKind::Main) { " on" } else { "" },
        menu_hov = hov("menu"),
        dots = icon("dots", text, 16),
    )
}

pub fn find_bar(app: &Browser, f: &super::find::Find) -> String {
    let sh = &app.shell;
    let hov = |id: &str| if sh.hover.as_deref() == Some(id) { " hov" } else { "" };
    let text = colour(sh, "text");
    let count = match (f.count, f.query.is_empty()) {
        (_, true) => String::new(),
        (0, false) => "No results".into(),
        (n, false) => format!("{}/{n}", f.index.min(n - 1) + 1),
    };
    let none = if f.count == 0 && !f.query.is_empty() { " none" } else { "" };
    let css = r#".card { display: flex; align-items: center; padding: 0 8px 0 12px }
#find-q { flex: 1; height: 28px; display: flex; align-items: center; padding: 0 10px; background: var(--field);
  border-radius: 8px; font-size: 13px; white-space: nowrap; overflow: hidden; box-sizing: border-box; border: 2px solid var(--field) }
#find-q.focus { border-color: var(--accent) }
#find-q.none { border-color: var(--warn) }
.count { color: var(--muted); margin: 0 6px 0 10px; width: 64px; text-align: right }
.caret { display: inline-block; width: 1px; height: 16px; background: var(--text); margin: 0 0 -3px 0 }
.btn { width: 28px; height: 28px }
"#;
    let body = format!(
        r#"<div class="card"><span class="scheme">{search}</span>
<div id="find-q" class="{focus}{none}">&nbsp;{q}{caret}</div><span class="count">{count}</span>
<span class="btn{hp}" id="find-prev">{up}</span><span class="btn{hn}" id="find-next">{down}</span><span class="btn{hc}" id="find-close">{close}</span>
</div>"#,
        search = icon("search", colour(sh, "muted"), 16),
        focus = if f.focused { "focus" } else { "" },
        q = esc(&f.query),
        caret = if f.focused { "<span class='caret'></span>" } else { "" },
        hp = hov("find-prev"),
        hn = hov("find-next"),
        hc = hov("find-close"),
        up = icon("up", text, 16),
        down = icon("down", text, 16),
        close = icon("close", text, 16),
    );
    card(sh, css, &body)
}

pub fn tooltip(app: &Browser, i: usize) -> String {
    let t = app.app.tab_info(i).expect("strip index");
    let state = match t.life {
        Life::Asleep => "Inactive tab",
        Life::Blank => "Not loaded",
        Life::Live | Life::Remote { .. } => "",
    };
    let css = ".card { padding: 7px 12px } .card div { white-space: nowrap; overflow: hidden } .u, .s { color: var(--muted); font-size: 11px; margin-top: 2px }";
    let body = format!(r#"<div class="card"><div><b>{}</b></div><div class="u">{}</div><div class="s">{}</div></div>"#, esc(t.title), esc(t.url), esc(state));
    card(&app.shell, css, &body)
}

/// Address bar hint while it is empty.
fn placeholder(app: &Browser) -> String {
    let engine = super::settings::ENGINES[app.shell.settings.search.min(super::settings::ENGINES.len() - 1)].0;
    format!("Search {engine} or type a URL")
}

/// The status bubble: a hovered link's address, or a short message.
pub fn bubble(app: &Browser, text: &str) -> String {
    format!(
        r#"<html><head><style>{base}
html, body {{ background: var(--info); height: 100% }}
body {{ border-top: 1px solid var(--line); border-right: 1px solid var(--line); box-sizing: border-box; border-radius: 0 6px 0 0;
  padding: 2px 8px; font-size: 11.5px; color: var(--muted); white-space: nowrap; overflow: hidden }}
</style></head><body>{}</body></html>"#,
        esc(text),
        base = base_css(&app.shell)
    )
}

/// The bookmarks bar, a row under the toolbar: one chip per bookmark.
fn bookmarks_bar(app: &Browser) -> String {
    let sh = &app.shell;
    let mut out = String::from("<div class='bmbar'>");
    for (k, b) in sh.profile.bookmarks.iter().enumerate().take(30) {
        let id = format!("bm-{k}");
        let ic = match super::favicon::src(&sh.icons, &b.url) {
            Some(src) => format!("<img src='{}' width='12' height='12'>", esc(&src)),
            None => icon("globe", colour(sh, "muted"), 12),
        };
        let name = if b.title.is_empty() { super::profile::site(&b.url) } else { &b.title };
        let hov = if sh.hover.as_deref() == Some(id.as_str()) { " hov" } else { "" };
        out += &format!("<span class='bmi{hov}' id='{id}'>{ic}{}</span>", esc(&ellipsize(name, 24)));
    }
    if sh.profile.bookmarks.is_empty() {
        out += "<span>Bookmarks appear here: press Ctrl+D or the star to add one.</span>";
    }
    out + "</div>"
}
