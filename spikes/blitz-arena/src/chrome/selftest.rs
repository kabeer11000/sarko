//! Headless chrome test: `browser --selftest --chrome` (SARKO_DATA = scratch folder). Drives
//! the chrome through the same entry points the window uses (window pixels, minifb key
//! names), renders with the CPU renderer and checks state and hit testing. With SARKO_SHOT set
//! to a folder it also writes full-window PNGs (light, dark + panel + find, menu).

use crate::engine::{App, CHROME_H, State, normalize_url};
use crate::input::Mods;
use crate::render::{Renderer, Want};
use std::time::{Duration, Instant};

struct Checks(u32, u32);

impl Checks {
    fn check(&mut self, name: &str, ok: bool, detail: impl std::fmt::Display) {
        println!("  {} {name}: {detail}", if ok { "PASS" } else { "FAIL" });
        if ok { self.0 += 1 } else { self.1 += 1 }
    }
}

const NONE: Mods = Mods { ctrl: false, shift: false, alt: false };
const CTRL: Mods = Mods { ctrl: true, shift: false, alt: false };
const CTRL_SHIFT: Mods = Mods { ctrl: true, shift: true, alt: false };

fn settle(app: &mut App) {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(15) {
        app.pump_network();
        app.tick_js();
        if app.tabs.iter().all(|t| !super::is_loading(t)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// One frame as the window loop paints it; returns the pixels.
fn frame(app: &mut App) -> Vec<u32> {
    if app.chrome_dirty {
        app.render_chrome();
    }
    let mut buf = vec![0u32; app.w * app.h];
    app.content_dirty = true;
    app.render_content(&mut buf);
    app.paint_scrollbar();
    app.paint_chrome();
    app.renderer.as_mut().and_then(|r| r.present()).map(|p| p.to_vec()).unwrap_or(buf)
}

/// Window position of the first chrome element with this id (scan every 3 px).
fn find(app: &App, id: &str) -> Option<(f32, f32)> {
    for y in (1..app.h).step_by(3) {
        for x in (1..app.w).step_by(3) {
            let (x, y) = (x as f32, y as f32);
            if app.over_chrome(x, y) && app.chrome_hit(x, y).as_deref() == Some(id) {
                return Some((x + 1.0, y + 1.0));
            }
        }
    }
    None
}

fn click(app: &mut App, id: &str, button: u8) -> bool {
    let Some((x, y)) = find(app, id) else { return false };
    app.chrome_down(x, y, button);
    app.chrome_up();
    frame(app);
    true
}

fn shot(app: &mut App, name: &str) {
    let Ok(dir) = std::env::var("SARKO_SHOT") else { return };
    let px = frame(app);
    let rgb: Vec<u8> = px.iter().flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8]).collect();
    let path = std::path::Path::new(&dir).join(format!("{name}.png"));
    let Ok(f) = std::fs::File::create(&path) else { return };
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), app.w as u32, app.h as u32);
    enc.set_color(png::ColorType::Rgb);
    if let Ok(mut w) = enc.write_header() {
        let _ = w.write_image_data(&rgb);
        println!("  screenshot {}", path.display());
    }
}

pub fn run(app: &mut App) -> bool {
    crate::input::use_fake_clipboard();
    app.renderer = Some(Renderer::offscreen(Want::Cpu, app.w as u32, app.h as u32));
    let path = crate::tests_dir().join("chrome.html");
    let url = format!("file:///{}", path.display().to_string().replace('\\', "/"));
    let mut c = Checks(0, 0);
    app.new_tab(&url);
    settle(app);
    frame(app);

    // Bar layout and hit testing.
    let ids = ["back", "fwd", "reload", "url", "hib", "panel", "menu", "new", "tab-0", "close-0"];
    let missing: Vec<&str> = ids.iter().copied().filter(|id| find(app, id).is_none()).collect();
    c.check("toolbar and tab strip hit testing", missing.is_empty(), format!("missing {missing:?}"));
    c.check("tab title from <title>", app.tabs[0].title == "Chrome UI fixture", &app.tabs[0].title);
    app.chrome_dirty = false;
    app.chrome_tick();
    c.check("no chrome repaint when idle", !app.chrome_dirty, "chrome_tick left chrome_dirty false");

    // Console capture.
    let slot = app.tabs[0].arena().map(|a| a.slot()).unwrap_or(0);
    let lines = super::panel::console_of(slot);
    c.check("console lines captured per page", lines.iter().any(|l| l == "hello console") && lines.iter().any(|l| l == "an error line"), format!("{lines:?}"));

    // Address bar: focus selects all, typing replaces, Escape reverts.
    app.shell_key("L", CTRL);
    c.check("Ctrl+L selects the URL", app.edit.as_deref() == Some(url.as_str()) && app.shell.select_all, format!("{:?}", app.edit));
    app.shell_text("example");
    app.shell_key("Left", NONE);
    app.shell_key("Backspace", NONE);
    c.check("typing replaces the selection, caret edits", app.edit.as_deref() == Some("exampe"), format!("{:?}", app.edit));
    crate::input::clip_set("org");
    app.shell_key("End", NONE);
    app.shell_text(".");
    app.shell_key("V", CTRL);
    c.check("paste into the address bar", app.edit.as_deref() == Some("exampe.org"), format!("{:?}", app.edit));
    app.shell_key("Escape", NONE);
    c.check("Escape reverts", app.edit.is_none() && app.tabs[0].url() == url, app.tabs[0].url());
    let n1 = normalize_url("rust browser engine");
    let n2 = normalize_url("localhost:8080/x");
    c.check("search fallback and localhost", n1.starts_with("https://html.duckduckgo.com/html/?q=rust") && n2 == "http://localhost:8080/x", format!("{n1} | {n2}"));

    // Find in page.
    app.shell_key("F", CTRL);
    app.shell_text("needle");
    let f = app.shell.find.clone().unwrap_or_default();
    c.check("find counts matches (case-insensitive)", f.count == 3 && f.index == 0, format!("{}/{}", f.index, f.count));
    let before = app.tabs[0].root().map_or(0.0, |r| r.scroll);
    app.shell_key("F3", NONE);
    app.shell_key("Enter", NONE);
    let f = app.shell.find.clone().unwrap_or_default();
    let sel = app.tabs[0].root().is_some_and(|r| r.doc.has_text_selection());
    let after = app.tabs[0].root().map_or(0.0, |r| r.scroll);
    c.check("F3/Enter step, select and scroll to the match", f.index == 2 && sel && after > before, format!("index {} selection {sel} scroll {before} -> {after}", f.index));
    frame(app);
    shot(app, "find");
    app.shell_key("Escape", NONE);
    c.check("Escape closes find", app.shell.find.is_none(), "");
    app.scroll_by(-1e9);

    // Zoom.
    app.shell_key("Equal", CTRL);
    app.shell_key("Equal", CTRL);
    frame(app);
    let scale = app.tabs[0].root().map_or(0.0, |r| r.doc.viewport().zoom);
    c.check("Ctrl+= zooms the page", (app.zoom() - 1.25).abs() < 0.001 && (scale - 1.25).abs() < 0.001, format!("zoom {} viewport scale {scale}", app.zoom()));
    let (px, py) = app.page_xy(125.0, CHROME_H as f32 + 125.0);
    c.check("pointer coordinates follow zoom", (px - 100.0).abs() < 0.01 && (py - CHROME_H as f32 - 100.0).abs() < 0.01, format!("({px}, {py})"));
    app.shell_key("Key0", CTRL);
    c.check("Ctrl+0 resets zoom", app.zoom() == 1.0, app.zoom());

    // Scrollbar drag.
    frame(app);
    match app.scrollbar() {
        Some((x, _, _, ty, th, _)) => {
            let (x, y) = (x + 4.0, ty + th / 2.0);
            let took = app.scrollbar_down(x, y);
            app.chrome_move(x, y + 200.0, true);
            app.chrome_up();
            let s = app.tabs[0].root().map_or(0.0, |r| r.scroll);
            c.check("scrollbar thumb drag scrolls", took && s > 100.0, format!("scroll {s}"));
        }
        None => c.check("scrollbar shown for a long page", false, "none"),
    }
    app.scroll_by(-1e9);

    // Tabs: new, close, reopen, switch, drag, middle click.
    app.shell_key("T", CTRL);
    c.check("Ctrl+T opens a tab and focuses the address bar", app.tabs.len() == 2 && app.active == 1 && app.edit.as_deref() == Some(""), app.tabs_summary());
    app.shell_key("Escape", NONE);
    let url2 = format!("{url}?second");
    app.load(1, url2.clone(), true);
    settle(app);
    app.shell_key("W", CTRL);
    c.check("Ctrl+W closes", app.tabs.len() == 1, app.tabs_summary());
    app.shell_key("T", CTRL_SHIFT);
    settle(app);
    c.check("Ctrl+Shift+T reopens with history", app.tabs.len() == 2 && app.tabs[1].url() == url2 && app.tabs[1].history.len() == 2, app.tabs_summary());
    app.shell_key("Key1", CTRL);
    c.check("Ctrl+1 switches", app.active == 0, app.active);
    frame(app);
    let (Some(a), Some(b)) = (find(app, "tab-0"), find(app, "tab-1")) else {
        c.check("both tabs visible", false, "");
        return false;
    };
    app.chrome_down(a.0 + 20.0, a.1, 0);
    app.chrome_move(a.0 + 60.0, a.1, true);
    app.chrome_move(b.0 + 40.0, b.1, true);
    app.chrome_up();
    c.check("drag reorders tabs", app.tabs[1].url() == url && app.tabs[0].url() == url2 && app.active == 1, app.tabs_summary());

    // Context menu: hibernate and wake a background tab.
    frame(app);
    app.activate(1);
    frame(app);
    let tab0 = find(app, "tab-0").unwrap_or_default();
    app.chrome_down(tab0.0 + 20.0, tab0.1, 2);
    frame(app);
    shot(app, "menu");
    let hit = click(app, "m-sleep-0", 0);
    c.check("tab menu: Hibernate tab", hit && matches!(app.tabs[0].state, State::Asleep(_)) && app.shell.menu.is_none(), app.tabs_summary());
    frame(app);
    app.chrome_down(tab0.0 + 20.0, tab0.1, 2);
    frame(app);
    let hit = click(app, "m-wake-0", 0);
    let id0 = app.tabs[0].id;
    c.check("tab menu: Wake tab", hit && matches!(app.tabs[0].state, State::Live(_)) && app.shell.hib.get(&id0).is_some_and(|h| h.wake_ms.is_some()), app.tabs_summary());
    app.shell_key("H", CTRL_SHIFT);
    c.check("Ctrl+Shift+H hibernates background tabs", matches!(app.tabs[0].state, State::Asleep(_)) && matches!(app.tabs[1].state, State::Live(_)), &app.status);
    frame(app);
    shot(app, "light");

    // Diagnostics panel.
    let vh = app.view().1;
    app.shell_key("F12", NONE);
    frame(app);
    let shrunk = vh - app.view().1;
    let hit = click(app, "p-roundtrip", 0);
    let id1 = app.tabs[1].id;
    c.check("F12 panel takes space; its Hibernate + revive works", shrunk == super::PANEL_H as u32 && hit && app.shell.hib.get(&id1).is_some_and(|h| h.wake_ms.is_some()), format!("content {vh} -> {}", app.view().1));
    // Console history: wheel over the panel scrolls it; "Copy all" puts every line on the clipboard.
    for k in 0..100 {
        super::panel::log(None, 2, &format!("bulk error {k}"));
    }
    let panel_y = (CHROME_H as u32 + app.view().1 + 40) as f32;
    let took = app.chrome_wheel(400.0, panel_y, 1.0) && app.chrome_wheel(400.0, panel_y, 1.0);
    let more = super::panel::html(app, 1100.0).contains("6 newer lines below");
    app.command("p-copy");
    let copied = crate::input::clip_get().unwrap_or_default();
    c.check("console scrolls (wheel over panel) and copies", took && app.shell.console_scroll == 6 && more && copied.contains("bulk error 0") && copied.contains("bulk error 99"), format!("scroll {}", app.shell.console_scroll));
    app.chrome_wheel(400.0, panel_y, -1.0);
    app.chrome_wheel(400.0, panel_y, -1.0);
    app.command("m-theme");
    app.find_open();
    app.shell_text("needle");
    frame(app);
    shot(app, "dark");
    app.command("m-theme");
    app.find_close();
    app.shell_key("F12", NONE);

    // Middle click closes.
    frame(app);
    let n = app.tabs.len();
    click(app, "tab-0", 1);
    c.check("middle click closes a tab", app.tabs.len() == n - 1, app.tabs_summary());

    // Settings: sarko://settings opens the popup; choices apply at once and persist.
    app.shell_key("L", CTRL);
    app.shell_text("sarko://settings");
    app.shell_key("Enter", NONE);
    frame(app);
    c.check("sarko://settings opens settings", app.shell.settings_open && find(app, "s-search-1").is_some(), app.tabs[app.active].url());
    shot(app, "settings");
    let hit = ["s-search-1", "s-zoom-inc", "s-idle-4", "s-live-2", "s-theme-2"].iter().all(|id| click(app, id, 0));
    let s = app.shell.settings.clone();
    let stored = super::settings::load(&app.dir);
    let applied = normalize_url("a b").starts_with("https://www.google.com/search?q=a") && (app.zoom() - 1.1).abs() < 0.001 && app.idle_after.as_secs() == 3600 && app.shell.dark;
    c.check("settings apply and persist in the data folder", hit && applied && s.max_live == 4 && stored == s, format!("{s:?}"));
    app.shell_key("Escape", NONE);
    c.check("Escape closes settings", !app.shell.settings_open, "");
    app.apply_settings(super::settings::Settings::default());
    c.check("defaults restored", normalize_url("a b").starts_with("https://html.duckduckgo.com/") && super::settings::load(&app.dir) == super::settings::Settings::default(), "");

    // Debug HUD: Ctrl+Shift+F shows it and refreshes it; hidden it costs no chrome work.
    settle(app);
    frame(app);
    app.chrome_tick(); // one-off upkeep left from the steps above (favicons, spinner)
    frame(app);
    app.chrome_dirty = false;
    app.chrome_tick();
    let idle_off = !app.chrome_dirty;
    app.shell_key("F", CTRL_SHIFT);
    frame(app);
    let shown = find(app, "hud").is_some() && super::settings::load(&app.dir).hud;
    shot(app, "hud");
    std::thread::sleep(Duration::from_millis(550));
    app.chrome_dirty = false;
    app.chrome_tick();
    let refreshes = app.chrome_dirty;
    app.shell_key("F", CTRL_SHIFT);
    frame(app);
    app.chrome_dirty = false;
    app.chrome_tick();
    c.check("Ctrl+Shift+F toggles the HUD; hidden it costs nothing", idle_off && shown && refreshes && !app.chrome_dirty && find(app, "hud").is_none(), format!("idle {idle_off} shown {shown} refresh {refreshes}"));

    println!("chrome selftest: {} passed, {} failed", c.0, c.1);
    c.1 == 0
}
