//! HTML of the chrome bar and its popups (menus, find bar, tooltip), with the theme CSS and
//! the icons (inline SVG paths drawn for sarko; no third-party artwork).

use super::{MenuKind, Shell, is_loading};
use crate::engine::{App, State, esc, mb};

/// Theme colours: (name, light, dark). Emitted as CSS custom properties.
const THEME: [(&str, &str, &str); 17] = [
    ("strip", "#e3e6eb", "#1c1e22"),
    ("tab", "#ffffff", "#2d3036"),
    ("tab-hover", "#eef0f3", "#25282d"),
    ("bar", "#ffffff", "#2d3036"),
    ("text", "#1f2328", "#e8eaed"),
    ("muted", "#5f6672", "#a2a8b1"),
    ("faint", "#b9bec6", "#5b616b"),
    ("field", "#eef1f5", "#1f2125"),
    ("field-hover", "#e5e9ef", "#24272b"),
    ("btn-hover", "#e9ecf0", "#3a3e45"),
    ("btn-down", "#dadee5", "#464b53"),
    ("accent", "#2f6fde", "#7aa7ff"),
    ("sel", "#cfe0fb", "#2f4a78"),
    ("info", "#f5f6f8", "#25282d"),
    ("line", "#d9dde3", "#3a3e45"),
    ("pop", "#ffffff", "#2b2e33"),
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
        "pulse" => "M1.8 8.5h2.6l1.8-4.6 3 8.2 1.9-3.6h3.1",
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
    THEME.iter().find(|t| t.0 == name).map_or("#ff00ff", |t| if shell.dark { t.2 } else { t.1 })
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
.btn {{ width: 30px; height: 30px; border-radius: 6px; display: flex; align-items: center; justify-content: center; flex-shrink: 0 }}
.btn.hov {{ background: var(--btn-hover) }}
.btn.off {{ opacity: 0.35 }}
.btn.on {{ background: var(--sel) }}
"#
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

/// Strip width the frameless window keeps for its caption and buttons (CSS px).
fn reserved() -> f32 {
    if super::frame::active() { 3.0 * super::frame::BUTTON_W + super::frame::MIN_DRAG } else { 0.0 }
}

/// Tab strip geometry (CSS px): (first x, tab width, first visible, visible count, overflow).
fn strip(app: &App, wc: f32) -> (f32, f32, usize, usize, bool) {
    let n = app.tabs.len().max(1);
    let avail = (wc - 8.0 - 44.0 - reserved()).max(60.0);
    let tw = (avail / n as f32).clamp(64.0, 232.0);
    if tw * n as f32 <= avail + 0.5 {
        return (8.0, tw, 0, n, false);
    }
    let avail = avail - 56.0; // scroll arrows
    let tw = 64f32.max(avail / (avail / 120.0).floor().max(1.0));
    let visible = ((avail / tw).floor() as usize).max(1);
    let first = app.shell.tab_scroll.min(n.saturating_sub(visible));
    (8.0, tw, first, visible, true)
}

/// Right edge of the strip's last control (the new-tab button), CSS px: the caption starts there.
pub fn strip_end(app: &App, wc: f32) -> f32 {
    let (x0, tw, first, visible, overflow) = strip(app, wc);
    let shown = visible.min(app.tabs.len().saturating_sub(first));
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
pub fn tab_x(app: &App, wc: f32, i: usize) -> (f32, f32) {
    let (x0, tw, first, ..) = strip(app, wc);
    (x0 + (i as f32 - first as f32) * tw, tw)
}

/// Tab index under strip x (CSS px), clamped to the visible range (drag target).
pub fn tab_at(app: &App, wc: f32, x: f32) -> usize {
    let (x0, tw, first, visible, _) = strip(app, wc);
    let k = ((x - x0) / tw).floor().max(0.0) as usize;
    (first + k.min(visible - 1)).min(app.tabs.len() - 1)
}

/// Keep the active tab inside the visible part of an overflowing strip.
pub fn scroll_to_active(app: &mut App, wc: f32) {
    let (_, _, first, visible, overflow) = strip(app, wc);
    if !overflow {
        app.shell.tab_scroll = 0;
    } else if app.active < first {
        app.shell.tab_scroll = app.active;
    } else if app.active >= first + visible {
        app.shell.tab_scroll = app.active + 1 - visible;
    } else {
        app.shell.tab_scroll = first;
    }
}

fn ellipsize(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('\u{2026}');
    out
}

/// Favicon of tab i: spinner, fetched icon, or a letter tile.
fn tab_icon(app: &App, i: usize) -> String {
    let t = &app.tabs[i];
    if is_loading(t) {
        return spinner(&app.shell);
    }
    if t.url().starts_with("sarko:") {
        return icon("spark", colour(&app.shell, "accent"), 16);
    }
    if let Some(src) = super::favicon::src(&app.shell.icons, t.url()) {
        return format!("<img src='{}' width='16' height='16'>", esc(&src));
    }
    let host = url::Url::parse(t.url()).ok().and_then(|u| u.host_str().map(str::to_owned));
    match host {
        Some(h) => {
            let h = h.trim_start_matches("www.");
            let letter = h.chars().next().unwrap_or('?').to_ascii_uppercase();
            let hue = h.bytes().fold(7u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32)) % 360;
            format!("<span class='tile' style='background: hsl({hue}, 55%, 46%)'>{}</span>", esc(&letter.to_string()))
        }
        None if t.url().starts_with("about:") => icon("spark", colour(&app.shell, "accent"), 16),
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

pub fn bar(app: &App, wc: f32) -> String {
    let sh = &app.shell;
    let hov = |id: &str| if sh.hover.as_deref() == Some(id) { " hov" } else { "" };
    let (x0, tw, first, visible, overflow) = strip(app, wc);
    let mut tabs = String::new();
    let max_chars = ((tw - 62.0) / 6.4).max(1.0) as usize;
    for i in first..(first + visible).min(app.tabs.len()) {
        let t = &app.tabs[i];
        let mut class = String::from("tab");
        if i == app.active {
            class += " active";
        } else if sh.hover.as_deref().and_then(super::tab_of) == Some(i) {
            class += " hov";
        }
        let asleep = matches!(t.state, State::Asleep(_));
        if asleep {
            class += " sleep";
        }
        if sh.drag.is_some_and(|d| d.moved && d.tab == i) {
            class += " drag";
        }
        let zz = if asleep { format!("<span class='zz'>{}</span>", icon("moon", colour(sh, "muted"), 12)) } else { String::new() };
        let show_x = i == app.active || tw >= 100.0;
        let x = if show_x {
            format!("<span class='x{}' id='close-{i}'>{}</span>", hov(&format!("close-{i}")), icon("close", colour(sh, "muted"), 14))
        } else {
            String::new()
        };
        tabs += &format!(
            "<div class='{class}' id='tab-{i}'><span class='ic' id='icon-{i}'>{}</span>{zz}<span class='t' id='tab-{i}-t'>{}</span>{x}</div>",
            tab_icon(app, i),
            esc(&ellipsize(&t.title, max_chars))
        );
    }
    let arrows = if overflow {
        let n = app.tabs.len();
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

    let tab = &app.tabs[app.active];
    let loading = is_loading(tab);
    let text = colour(sh, "text");
    let off = |on: bool| if on { "" } else { " off" };
    let (url_html, url_class) = match &app.edit {
        Some(e) if sh.select_all && !e.is_empty() => (format!("<span class='selall'>{}</span><span class='caret'></span>", esc(e)), "edit"),
        Some(e) if !sh.omni.inline.is_empty() => (format!("{}<span class='selall'>{}</span>", esc(e), esc(&sh.omni.inline)), "edit"),
        Some(e) if e.is_empty() => (format!("<span class='caret'></span><span class='ph'>{}</span>", esc(&placeholder(app))), "edit"),
        Some(e) => {
            let c = sh.caret.min(e.chars().count());
            let (a, b): (String, String) = (e.chars().take(c).collect(), e.chars().skip(c).collect());
            (format!("{}<span class='caret'></span>{}", esc(&a), esc(&b)), "edit")
        }
        None if tab.url() == super::pages::NEWTAB => (format!("<span class='ph'>{}</span>", esc(&placeholder(app))), if sh.hover.as_deref() == Some("url") { "hov" } else { "" }),
        None => {
            // Host in full colour, the rest muted (like other browsers do).
            let u = tab.url();
            let shown = match url::Url::parse(u) {
                Ok(p) if p.host_str().is_some() => {
                    let host = p.host_str().unwrap_or_default().to_string();
                    let (pre, post) = u.split_once(&host).unwrap_or(("", u));
                    format!("<span class='dim'>{}</span>{}<span class='dim'>{}</span>", esc(pre), esc(&host), esc(post))
                }
                _ => esc(u),
            };
            (shown, if sh.hover.as_deref() == Some("url") { "hov" } else { "" })
        }
    };
    let (sicon, slabel, scol) = scheme(tab.url());
    let slabel = if slabel.is_empty() { String::new() } else { format!("<span class='slabel' style='color:{}'>{slabel}</span>", colour(sh, scol)) };
    let zoom = app.zoom();
    let zoom_badge = if (zoom - sh.settings.zoom).abs() > 0.001 {
        format!("<span class='badge{}' id='zoom-reset'>{:.0}%</span>", hov("zoom-reset"), zoom * 100.0)
    } else {
        String::new()
    };
    let status = match &app.hover {
        Some(h) => esc(h),
        None => esc(&app.status_line()),
    };
    let errors = tab.root().map_or(0, |r| r.js.errors);
    let errors = if errors > 0 {
        format!("<span class='err{}' id='errors'>{} JS error{}</span>", hov("errors"), errors, if errors == 1 { "" } else { "s" })
    } else {
        String::new()
    };
    let reload = if loading { ("stop", "stop") } else { ("reload", "reload") };
    let star = if app.edit.is_none() && super::profile::recordable(tab.url()) {
        let on = sh.profile.bookmarked(tab.url());
        let ink = if on { colour(sh, "accent") } else { colour(sh, "muted") };
        format!("<span class='star{}' id='star'>{}</span>", hov("star"), icon(if on { "star-on" } else { "star" }, ink, 16))
    } else {
        String::new()
    };
    let progress = match load_progress(app) {
        Some(p) => format!("<div class='prog' style='width:{:.1}%'></div>", p * 100.0),
        None => String::new(),
    };
    let dl = match super::downloads::summary() {
        (false, ..) => String::new(),
        (true, running, frac) => {
            let ink = if running > 0 { colour(sh, "accent") } else { text };
            let bar = if running == 0 { String::new() } else { format!("<span class='dlbar'><span style='width:{:.0}%'></span></span>", frac.unwrap_or(0.3) * 100.0) };
            format!("<span class='btn{}' id='dl'>{}{bar}</span>", hov("dl"), icon("download", ink, 16))
        }
    };
    let info = if sh.settings.bookmarks_bar { bookmarks_bar(app) } else { format!("<div class=\"info\"><span class=\"status\">{status}</span>{errors}</div>") };
    format!(
        r#"<html><head><style>{base}
body {{ background: var(--strip); }}
.tabs {{ display: flex; height: 38px; align-items: flex-end; padding: 0 0 0 {x0}px; position: relative }}
.wb {{ position: absolute; right: 0; top: 0; display: flex }}
.w {{ width: 46px; height: 38px; display: flex; align-items: center; justify-content: center }}
.w.hov {{ background: var(--btn-hover) }}
.w.down {{ background: var(--btn-down) }}
#win-close.hov {{ background: #c42b1c }}
#win-close.down {{ background: #b22a1d }}
.tab {{ width: {tw}px; height: 32px; border-radius: 8px 8px 0 0; display: flex; align-items: center;
  padding: 0 6px 0 10px; box-sizing: border-box; white-space: nowrap; overflow: hidden; color: var(--muted); flex-shrink: 0 }}
.tab.hov {{ background: var(--tab-hover) }}
.tab.active {{ background: var(--tab); color: var(--text) }}
.tab.drag {{ background: var(--sel) }}
.tab.sleep .t, .tab.sleep .ic {{ opacity: 0.5 }}
.ic {{ width: 16px; height: 16px; flex-shrink: 0; margin-right: 8px; display: flex }}
.tile {{ width: 16px; height: 16px; border-radius: 4px; color: #fff; font-size: 10px; font-weight: 600;
  line-height: 16px; text-align: center; display: block }}
.zz {{ margin: 2px 4px 0 -2px; display: flex }}
.t {{ flex: 1; overflow: hidden; }}
.x {{ width: 20px; height: 20px; border-radius: 10px; display: flex; align-items: center; justify-content: center; flex-shrink: 0 }}
.x.hov {{ background: var(--btn-hover) }}
.btn.sm {{ width: 26px; height: 26px; margin: 0 0 3px 2px }}
#new {{ margin: 0 0 3px 6px; width: 28px; height: 28px; border-radius: 14px }}
.bar {{ display: flex; height: 38px; background: var(--bar); align-items: center; padding: 0 6px; }}
.bar .btn {{ margin-right: 2px }}
#url {{ flex: 1; height: 28px; background: var(--field); border-radius: 14px; margin: 0 6px; display: flex;
  align-items: center; padding: 0 12px 0 10px; white-space: nowrap; overflow: hidden; font-size: 13.5px;
  box-sizing: border-box; border: 2px solid var(--field) }}
#url.hov {{ background: var(--field-hover); border-color: var(--field-hover) }}
#url.edit {{ background: var(--bar); border-color: var(--accent) }}
.scheme {{ display: flex; align-items: center; margin-right: 8px; flex-shrink: 0 }}
.slabel {{ margin-left: 4px; font-size: 12px }}
.dim {{ color: var(--muted) }}
.selall {{ background: var(--sel) }}
.caret {{ display: inline-block; width: 1px; height: 16px; background: var(--text); margin: 0 0 -3px 0 }}
.badge {{ font-size: 11px; color: var(--muted); border: 1px solid var(--line); border-radius: 9px; padding: 0 7px; margin-left: 8px }}
.badge.hov {{ background: var(--btn-hover) }}
.info {{ height: 18px; background: var(--info); border-bottom: 1px solid var(--line); box-sizing: border-box;
  display: flex; align-items: center; padding: 0 10px; font-size: 11px; color: var(--muted); white-space: nowrap }}
.status {{ flex: 1; overflow: hidden }}
.err {{ color: var(--warn); margin-left: 12px }}
.err.hov {{ text-decoration: underline }}
.ph {{ color: var(--muted) }}
.star {{ margin-left: auto; padding-left: 8px; display: flex; flex-shrink: 0 }}
.star.hov {{ opacity: 0.7 }}
.bar {{ position: relative }}
.prog {{ position: absolute; left: 0; bottom: 0; height: 2px; background: var(--accent) }}
#dl {{ position: relative }}
.dlbar {{ position: absolute; left: 6px; right: 6px; bottom: 3px; height: 2px; background: var(--line) }}
.dlbar span {{ display: block; height: 2px; background: var(--accent) }}
.bmbar {{ padding: 0 4px }}
.bmi {{ display: flex; align-items: center; height: 16px; padding: 0 6px; border-radius: 4px; margin-right: 2px; color: var(--text); max-width: 160px; overflow: hidden }}
.bmi.hov {{ background: var(--btn-hover) }}
.bmi img, .bmi svg {{ margin-right: 4px; flex-shrink: 0 }}
.bmhint {{ flex: 1; text-align: right; overflow: hidden }}
</style></head><body>
<div class="tabs" id="strip">{tabs}{arrows}<span class="btn{new_hov}" id="new">{plus}</span>{winb}</div>
<div class="bar">
<span class="btn{back_off}{back_hov}" id="back">{back}</span><span class="btn{fwd_off}{fwd_hov}" id="fwd">{fwd}</span><span class="btn{rl_hov}" id="{rl_id}">{rl}</span>
<div id="url" class="{url_class}"><span class="scheme">{sicon}{slabel}</span>{url_html}{zoom_badge}{star}</div>
{dl}<span class="btn{hib_hov}" id="hib">{moon}</span><span class="btn{panel_on}{panel_hov}" id="panel">{pulse}</span><span class="btn{menu_on}{menu_hov}" id="menu">{dots}</span>{progress}
</div>
{info}
</body></html>"#,
        base = base_css(sh),
        winb = window_buttons(sh),
        new_hov = hov("new"),
        plus = icon("plus", text, 16),
        back_off = off(tab.hist > 0),
        back_hov = hov("back"),
        back = icon("back", text, 16),
        fwd_off = off(tab.hist + 1 < tab.history.len()),
        fwd_hov = hov("fwd"),
        fwd = icon("fwd", text, 16),
        rl_hov = hov(reload.0),
        rl_id = reload.0,
        rl = icon(reload.1, text, 16),
        sicon = icon(sicon, colour(sh, scol), 14),
        hib_hov = hov("hib"),
        moon = icon("moon", text, 16),
        panel_on = if sh.panel { " on" } else { "" },
        panel_hov = hov("panel"),
        pulse = icon("pulse", text, 16),
        menu_on = if sh.menu.is_some_and(|m| m.kind == MenuKind::Main) { " on" } else { "" },
        menu_hov = hov("menu"),
        dots = icon("dots", text, 16),
    )
}

/// Menu entries: (id, label, shortcut, enabled); id "" is a separator.
fn entries(app: &App, kind: MenuKind) -> Vec<(String, String, &'static str, bool)> {
    let e = |id: &str, label: &str, key: &'static str, on: bool| (id.to_string(), label.to_string(), key, on);
    let sep = || (String::new(), String::new(), "", true);
    let others_live = app.tabs.iter().enumerate().any(|(j, t)| j != app.active && matches!(t.state, State::Live(_)));
    let reopen = !app.shell.closed.is_empty();
    match kind {
        MenuKind::Tab(i) => {
            let t = &app.tabs[i];
            let asleep = matches!(t.state, State::Asleep(_));
            let mut v = vec![e(&format!("m-reload-{i}"), "Reload", if i == app.active { "Ctrl+R" } else { "" }, true), e(&format!("m-dup-{i}"), "Duplicate", "", true)];
            v.push(sep());
            if asleep {
                v.push(e(&format!("m-wake-{i}"), "Wake tab", "", true));
            } else if i == app.active {
                v.push(e("m-roundtrip", "Hibernate and revive", "Ctrl+Alt+H", !is_loading(t)));
            } else {
                v.push(e(&format!("m-sleep-{i}"), "Hibernate tab", "", matches!(t.state, State::Live(_)) && !is_loading(t)));
            }
            v.push(e("m-sleep-bg", "Hibernate background tabs", "Ctrl+Shift+H", others_live));
            v.push(sep());
            v.push(e(&format!("m-close-{i}"), "Close tab", if i == app.active { "Ctrl+W" } else { "" }, true));
            v.push(e(&format!("m-others-{i}"), "Close other tabs", "", app.tabs.len() > 1));
            v.push(e("m-reopen", "Reopen closed tab", "Ctrl+Shift+T", reopen));
            v
        }
        MenuKind::Strip => vec![e("m-new", "New tab", "Ctrl+T", true), e("m-reopen", "Reopen closed tab", "Ctrl+Shift+T", reopen), sep(), e("m-sleep-bg", "Hibernate background tabs", "Ctrl+Shift+H", others_live)],
        MenuKind::Main => vec![
            e("m-new", "New tab", "Ctrl+T", true),
            e("m-reopen", "Reopen closed tab", "Ctrl+Shift+T", reopen),
            sep(),
            e("m-history", "History", "Ctrl+H", true),
            e("m-downloads", "Downloads", "Ctrl+J", true),
            e("m-bookmarks", "Bookmarks", "Ctrl+Shift+O", true),
            e("m-star", if app.shell.profile.bookmarked(app.tabs[app.active].url()) { "Remove bookmark" } else { "Bookmark this tab" }, "Ctrl+D", super::profile::recordable(app.tabs[app.active].url())),
            e("m-bmbar", if app.shell.settings.bookmarks_bar { "Hide bookmarks bar" } else { "Show bookmarks bar" }, "Ctrl+Shift+B", true),
            sep(),
            e("m-roundtrip", "Hibernate and revive this tab", "Ctrl+Alt+H", !is_loading(&app.tabs[app.active])),
            e("m-sleep-bg", "Hibernate background tabs", "Ctrl+Shift+H", others_live),
            sep(),
            e("m-find", "Find in page", "Ctrl+F", true),
            e("m-zoom-out", "Zoom out", "Ctrl+-", true),
            e("m-zoom-in", "Zoom in", "Ctrl++", true),
            e("m-zoom-reset", &format!("Reset zoom ({:.0}%)", app.zoom() * 100.0), "Ctrl+0", (app.zoom() - app.shell.settings.zoom).abs() > 0.001),
            sep(),
            e("m-panel", if app.shell.panel { "Hide diagnostics" } else { "Diagnostics and console" }, "F12", true),
            e("m-diag", "Copy diagnostics", "", true),
            e("m-theme", if app.shell.dark { "Light theme" } else { "Dark theme" }, "", true),
            e("m-hud", if app.shell.settings.hud { "Hide debug HUD" } else { "Debug HUD" }, "Ctrl+Shift+F", true),
            e("m-settings", "Settings", "Ctrl+,", true),
        ],
    }
}

/// Menu document and its height (CSS px).
pub fn menu(app: &App, kind: MenuKind) -> (String, f32) {
    let sh = &app.shell;
    let mut items = String::new();
    let mut h = 10.0;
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
        h += 28.0;
    }
    let html = format!(
        r#"<html><head><style>{base}
html, body {{ background: var(--pop); height: 100% }}
body {{ border: 1px solid var(--line); box-sizing: border-box; padding: 4px 0 }}
.item {{ height: 28px; display: flex; align-items: center; padding: 0 14px; font-size: 12.5px }}
.item.hov {{ background: var(--btn-hover) }}
.item.off {{ color: var(--faint) }}
.l {{ flex: 1 }}
.k {{ color: var(--muted); font-size: 11.5px }}
.sep {{ height: 1px; background: var(--line); margin: 4px 0 }}
</style></head><body>{items}</body></html>"#,
        base = base_css(sh)
    );
    (html, h)
}

pub fn find_bar(app: &App, f: &super::find::Find) -> String {
    let sh = &app.shell;
    let hov = |id: &str| if sh.hover.as_deref() == Some(id) { " hov" } else { "" };
    let text = colour(sh, "text");
    let count = match (f.count, f.query.is_empty()) {
        (_, true) => String::new(),
        (0, false) => "No results".into(),
        (n, false) => format!("{}/{n}", f.index.min(n - 1) + 1),
    };
    let none = if f.count == 0 && !f.query.is_empty() { " none" } else { "" };
    format!(
        r#"<html><head><style>{base}
html, body {{ background: var(--pop); height: 100% }}
body {{ border: 1px solid var(--line); border-top: 0; box-sizing: border-box; display: flex; align-items: center; padding: 0 8px }}
#find-q {{ flex: 1; height: 28px; display: flex; align-items: center; padding: 0 10px; background: var(--field);
  border-radius: 6px; font-size: 13px; white-space: nowrap; overflow: hidden; box-sizing: border-box; border: 2px solid var(--field) }}
#find-q.focus {{ border-color: var(--accent) }}
#find-q.none {{ border-color: var(--warn) }}
.count {{ color: var(--muted); margin: 0 6px 0 10px; width: 64px; text-align: right }}
.caret {{ display: inline-block; width: 1px; height: 16px; background: var(--text); margin: 0 0 -3px 0 }}
.btn {{ width: 28px; height: 28px }}
</style></head><body>
<span class="scheme">{search}</span>
<div id="find-q" class="{focus}{none}">&nbsp;{q}{caret}</div><span class="count">{count}</span>
<span class="btn{hp}" id="find-prev">{up}</span><span class="btn{hn}" id="find-next">{down}</span><span class="btn{hc}" id="find-close">{close}</span>
</body></html>"#,
        base = base_css(sh),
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
    )
}

pub fn tooltip(app: &App, i: usize) -> String {
    let t = &app.tabs[i];
    let state = match &t.state {
        State::Live(a) => format!("Live, arena {}", mb(a.used())),
        State::Asleep(h) => {
            let snap = std::fs::metadata(app.snap_path(h.slot())).map(|m| mb(m.len() as usize)).unwrap_or_default();
            format!("Hibernated, snapshot {snap}")
        }
        State::Blank => "Not loaded".into(),
    };
    format!(
        r#"<html><head><style>{base}
html, body {{ background: var(--pop); height: 100% }}
body {{ border: 1px solid var(--line); box-sizing: border-box; padding: 6px 10px; }}
div {{ white-space: nowrap; overflow: hidden }}
.u, .s {{ color: var(--muted); font-size: 11px; margin-top: 2px }}
</style></head><body><div><b>{}</b></div><div class="u">{}</div><div class="s">{}</div></body></html>"#,
        esc(&t.title),
        esc(t.url()),
        esc(&state),
        base = base_css(&app.shell)
    )
}

/// Address bar hint while it is empty.
fn placeholder(app: &App) -> String {
    let engine = super::settings::ENGINES[app.shell.settings.search.min(super::settings::ENGINES.len() - 1)].0;
    format!("Search {engine} or type a URL")
}

/// Load progress of the active tab, 0..1, None when it is not loading. The document request
/// counts for the first 30%, the sub-resources (pending vs the most seen pending) for the rest.
fn load_progress(app: &App) -> Option<f64> {
    let t = &app.tabs[app.active];
    if !is_loading(t) {
        return None;
    }
    if t.doc_req.is_some() {
        return Some(0.12 + (app.shell.spin % 12) as f64 * 0.01);
    }
    let max = app.shell.load_max.get(&t.id).copied().unwrap_or(t.pending).max(t.pending).max(1);
    Some(0.3 + 0.7 * (1.0 - t.pending as f64 / max as f64))
}

/// The bookmarks bar, in the status row's place (the chrome height is fixed): one chip per
/// bookmark, the hovered link's URL at the right.
fn bookmarks_bar(app: &App) -> String {
    let sh = &app.shell;
    let mut out = String::from("<div class='info bmbar'>");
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
    let hint = app.hover.as_deref().map(esc).unwrap_or_default();
    out + &format!("<span class='bmhint'>{hint}</span></div>")
}
