//! Headless chrome test: `browser --selftest --chrome` (SARKO_DATA = scratch folder). Drives
//! the chrome through the same entry points the window uses (window pixels, minifb key
//! names), renders with the CPU renderer and checks state and hit testing. With SARKO_SHOT set
//! to a folder it also writes full-window PNGs (light, dark + panel + find, menu, new tab
//! page, omnibox, history). The browser-ux checks (`ux`) cover URL/search detection, history
//! persistence, omnibox ranking and latency, internal pages and their cross-process revive.

use super::Browser;
use crate::api::Life;
use super::CHROME_H;
use crate::engine::{State, normalize_url};
use crate::input::Mods;
use crate::render::{Renderer, Want};
use std::time::{Duration, Instant};

pub(super) struct Checks(u32, u32);

impl Checks {
    pub(super) fn check(&mut self, name: &str, ok: bool, detail: impl std::fmt::Display) {
        println!("  {} {name}: {detail}", if ok { "PASS" } else { "FAIL" });
        if ok { self.0 += 1 } else { self.1 += 1 }
    }
}

pub(super) const NONE: Mods = Mods { ctrl: false, shift: false, alt: false };
pub(super) const SHIFT: Mods = Mods { ctrl: false, shift: true, alt: false };
pub(super) const CTRL: Mods = Mods { ctrl: true, shift: false, alt: false };
const CTRL_SHIFT: Mods = Mods { ctrl: true, shift: true, alt: false };

pub(super) fn settle(app: &mut Browser) {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(15) {
        app.app.pump_network();
        app.app.tick_js();
        app.chrome_tick(); // the load indicators finish and fade
        if app.app.tab_infos().all(|t| !t.loading) && app.shell.loads.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// One frame as the window loop paints it; returns the pixels.
pub(super) fn frame(app: &mut Browser) -> Vec<u32> {
    app.apply_tab_events();
    if app.app.chrome_dirty {
        app.render_chrome();
    }
    let mut buf = vec![0u32; app.app.w * app.app.h];
    app.app.content_dirty = true;
    app.app.render_content(&mut buf);
    app.paint_scrollbar();
    app.paint_chrome();
    app.app.renderer.as_mut().and_then(|r| r.present()).map(|p| p.to_vec()).unwrap_or(buf)
}

/// Window position of the first chrome element with this id (scan every 3 px).
pub(super) fn find(app: &Browser, id: &str) -> Option<(f32, f32)> {
    for y in (1..app.app.h).step_by(3) {
        for x in (1..app.app.w).step_by(3) {
            let (x, y) = (x as f32, y as f32);
            if app.over_chrome(x, y) && app.chrome_hit(x, y).as_deref() == Some(id) {
                return Some((x + 1.0, y + 1.0));
            }
        }
    }
    None
}

pub(super) fn click(app: &mut Browser, id: &str, button: u8) -> bool {
    let Some((x, y)) = find(app, id) else { return false };
    app.chrome_down(x, y, button);
    app.chrome_up();
    frame(app);
    true
}

pub(super) fn shot(app: &mut Browser, name: &str) {
    let Ok(dir) = std::env::var("SARKO_SHOT") else { return };
    let px = frame(app);
    let rgb: Vec<u8> = px.iter().flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8]).collect();
    let path = std::path::Path::new(&dir).join(format!("{name}.png"));
    let Ok(f) = std::fs::File::create(&path) else { return };
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), app.app.w as u32, app.app.h as u32);
    enc.set_color(png::ColorType::Rgb);
    if let Ok(mut w) = enc.write_header() {
        let _ = w.write_image_data(&rgb);
        println!("  screenshot {}", path.display());
    }
}

/// A press on a tab is outlined by the renderer alone, and the outline goes once a frame made
/// after the engine took the press is shown (src/press.rs). GPU only.
fn press_outline(app: &mut Browser, c: &mut Checks) {
    let gpu = Renderer::offscreen(Want::Gpu, app.app.w as u32, app.app.h as u32);
    if gpu.backend().starts_with("cpu") {
        println!("  (press outline: no GPU adapter, skipped)");
        return;
    }
    let old = app.app.renderer.replace(gpu);
    let shot = |app: &mut Browser| {
        app.app.content_dirty = true;
        app.app.chrome_dirty = true;
        app.render_chrome();
        let mut buf = vec![0u32; app.app.w * app.app.h];
        app.app.render_content(&mut buf);
        app.paint_chrome();
        app.app.renderer.as_mut().and_then(|r| r.present().map(|p| p[..app.app.w * super::chrome_h()].to_vec())).unwrap_or_default()
    };
    let before = shot(app);
    let at = find(app, "tab-0").unwrap_or_default();
    let seq = crate::press::down(at.0, at.1);
    let pressed = shot(app);
    crate::press::take(seq);
    let after = shot(app);
    let changed = before.iter().zip(&pressed).filter(|(a, b)| a != b).count();
    c.check("press on a tab outlined before the engine takes it, gone after", seq > 0 && changed > 100 && !before.is_empty() && after == before, format!("press {seq}, {changed} px outlined, restored {}", after == before));
    app.app.renderer = old;
}

pub fn run(app: &mut Browser, child: bool) -> bool {
    crate::input::use_fake_clipboard();
    app.app.renderer = Some(Renderer::offscreen(if std::env::var_os("SARKO_SHOT_GPU").is_some() { Want::Gpu } else { Want::Cpu }, app.app.w as u32, app.app.h as u32));
    if child {
        if std::env::var_os("OLD_SESSION").is_some() {
            return old_session_child(app);
        }
        return revive_child(app);
    }
    let path = crate::tests_dir().join("chrome.html");
    let url = format!("file:///{}", path.display().to_string().replace('\\', "/"));
    let mut c = Checks(0, 0);
    app.app.new_tab(&url);
    settle(app);
    frame(app);

    // Bar layout and hit testing.
    let ids = ["back", "fwd", "reload", "url", "menu", "new", "tab-0", "close-0"];
    let missing: Vec<&str> = ids.iter().copied().filter(|id| find(app, id).is_none()).collect();
    c.check("toolbar and tab strip hit testing", missing.is_empty(), format!("missing {missing:?}"));
    c.check("tab title from <title>", app.app.tabs[0].title == "Chrome UI fixture", &app.app.tabs[0].title);
    app.app.chrome_dirty = false;
    app.chrome_tick();
    c.check("no chrome repaint when idle", !app.app.chrome_dirty, "chrome_tick left chrome_dirty false");
    press_outline(app, &mut c);

    // Console capture.
    let slot = app.app.tabs[0].arena().map(|a| a.slot()).unwrap_or(0);
    let lines = crate::console::console_of(slot);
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
    c.check("Escape reverts", app.edit.is_none() && app.app.tabs[0].url() == url, app.app.tabs[0].url());
    let n1 = normalize_url("rust browser engine");
    let n2 = normalize_url("localhost:8080/x");
    c.check("search fallback and localhost", n1.starts_with("https://www.google.com/search?q=rust") && n2 == "http://localhost:8080/x", format!("{n1} | {n2}"));

    // Find in page.
    app.shell_key("F", CTRL);
    app.shell_text("needle");
    let f = app.shell.find.clone().unwrap_or_default();
    c.check("find counts matches (case-insensitive)", f.count == 3 && f.index == 0, format!("{}/{}", f.index, f.count));
    let before = app.app.tabs[0].root().map_or(0.0, |r| r.scroll);
    app.shell_key("F3", NONE);
    app.shell_key("Enter", NONE);
    let f = app.shell.find.clone().unwrap_or_default();
    let sel = app.app.tabs[0].root().is_some_and(|r| r.doc.has_text_selection());
    let after = app.app.tabs[0].root().map_or(0.0, |r| r.scroll);
    c.check("F3/Enter step, select and scroll to the match", f.index == 2 && sel && after > before, format!("index {} selection {sel} scroll {before} -> {after}", f.index));
    frame(app);
    shot(app, "find");
    app.shell_key("Escape", NONE);
    c.check("Escape closes find", app.shell.find.is_none(), "");
    app.app.scroll_by(-1e9);

    // Zoom.
    app.shell_key("Equal", CTRL);
    app.shell_key("Equal", CTRL);
    frame(app);
    let scale = app.app.tabs[0].root().map_or(0.0, |r| r.doc.viewport().zoom);
    c.check("Ctrl+= zooms the page", (app.app.zoom() - 1.25).abs() < 0.001 && (scale - 1.25).abs() < 0.001, format!("zoom {} viewport scale {scale}", app.app.zoom()));
    let (px, py) = app.app.page_xy(125.0, 125.0);
    c.check("pointer coordinates follow zoom", (px - 100.0).abs() < 0.01 && (py - 100.0).abs() < 0.01, format!("({px}, {py})"));
    app.shell_key("Key0", CTRL);
    c.check("Ctrl+0 resets zoom", app.app.zoom() == 1.0, app.app.zoom());

    // Scrollbar drag.
    frame(app);
    match app.scrollbar() {
        Some((x, _, _, ty, th, _)) => {
            let (x, y) = (x + 4.0, ty + th / 2.0);
            let took = app.scrollbar_down(x, y);
            app.chrome_move(x, y + 200.0, true);
            app.chrome_up();
            let s = app.app.tabs[0].root().map_or(0.0, |r| r.scroll);
            c.check("scrollbar thumb drag scrolls", took && s > 100.0, format!("scroll {s}"));
        }
        None => c.check("scrollbar shown for a long page", false, "none"),
    }
    app.app.scroll_by(-1e9);

    // Tabs: new, close, reopen, switch, drag, middle click.
    app.shell_key("T", CTRL);
    c.check("Ctrl+T opens a tab and focuses the address bar", app.app.tabs.len() == 2 && app.app.active == 1 && app.edit.as_deref() == Some(""), app.tabs_summary());
    app.shell_key("Escape", NONE);
    let url2 = format!("{url}?second");
    app.app.load(1, url2.clone(), true);
    settle(app);
    app.shell_key("W", CTRL);
    c.check("Ctrl+W closes", app.app.tabs.len() == 1, app.tabs_summary());
    app.shell_key("T", CTRL_SHIFT);
    settle(app);
    c.check("Ctrl+Shift+T reopens with history", app.app.tabs.len() == 2 && app.app.tabs[1].url() == url2 && app.app.tabs[1].history.len() == 2, app.tabs_summary());
    app.shell_key("Key1", CTRL);
    c.check("Ctrl+1 switches", app.app.active == 0, app.app.active);
    frame(app);
    let (Some(a), Some(b)) = (find(app, "tab-0"), find(app, "tab-1")) else {
        c.check("both tabs visible", false, "");
        return false;
    };
    app.chrome_down(a.0 + 20.0, a.1, 0);
    app.chrome_move(a.0 + 60.0, a.1, true);
    app.chrome_move(b.0 + 40.0, b.1, true);
    app.chrome_up();
    c.check("drag reorders tabs", app.app.tabs[1].url() == url && app.app.tabs[0].url() == url2 && app.app.active == 1, app.tabs_summary());

    // Context menu: hibernate and wake a background tab.
    frame(app);
    app.app.activate(1);
    frame(app);
    let tab0 = find(app, "tab-0").unwrap_or_default();
    app.chrome_down(tab0.0 + 20.0, tab0.1, 2);
    frame(app);
    shot(app, "menu");
    let hit = click(app, "m-sleep-0", 0);
    c.check("tab menu: Hibernate tab", hit && matches!(app.app.tabs[0].state, State::Asleep(_)) && app.shell.menu.is_none(), app.tabs_summary());
    frame(app);
    app.chrome_down(tab0.0 + 20.0, tab0.1, 2);
    frame(app);
    let hit = click(app, "m-wake-0", 0);
    let id0 = app.app.tabs[0].id;
    c.check("tab menu: Wake tab", hit && matches!(app.app.tabs[0].state, State::Live(_)) && app.shell.hib.get(&id0).is_some_and(|h| h.wake_ms.is_some()), app.tabs_summary());
    app.shell_key("H", CTRL_SHIFT);
    c.check("Ctrl+Shift+H hibernates background tabs", matches!(app.app.tabs[0].state, State::Asleep(_)) && matches!(app.app.tabs[1].state, State::Live(_)), &app.app.status);
    let blank = app.app.push_tab(vec!["a:1".into(), "a:2".into(), "a:3".into()], 1);
    let b = app.app.tab_info(blank).map(|t| (t.url == "a:2", t.back, t.forward, t.life == Life::Blank, t.loading));
    app.app.close_tab(blank);
    let lives = (app.app.tab_info(0).map(|t| (t.life, t.back + t.forward)), app.app.tab_info(1).map(|t| t.life));
    c.check("tab info: history counts; blank, asleep and live", b == Some((true, 1, 1, true, false)) && lives == (Some((Life::Asleep, 1)), Some(Life::Live)), format!("{b:?} {lives:?}"));
    frame(app);
    shot(app, "light");

    // Diagnostics panel.
    let vh = app.app.view().1;
    app.shell_key("F12", SHIFT);
    frame(app);
    let shrunk = vh - app.app.view().1;
    let hit = click(app, "p-roundtrip", 0);
    let id1 = app.app.tabs[1].id;
    c.check("Shift+F12 panel takes space; its Hibernate + revive works", shrunk == super::PANEL_H as u32 && hit && app.shell.hib.get(&id1).is_some_and(|h| h.wake_ms.is_some()), format!("content {vh} -> {}", app.app.view().1));
    // Console history: wheel over the panel scrolls it; "Copy all" puts every line on the clipboard.
    for k in 0..100 {
        crate::console::log(None, 2, &format!("bulk error {k}"));
    }
    let panel_y = (CHROME_H as u32 + app.app.view().1 + 40) as f32;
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
    app.shell_key("F12", SHIFT);

    // F12 and the page menu's Inspect ask the browser loop for DevTools (started on demand).
    app.shell_key("F12", NONE);
    let tab = app.app.tabs[app.app.active].id;
    let asked = app.shell.inspect.take().is_some_and(|r| r.tab == tab && r.at.is_none());
    let at = (20.0, CHROME_H as f32 + 20.0);
    app.page_menu(at.0, at.1);
    frame(app);
    let hit = click(app, "m-inspect", 0);
    let req = app.shell.inspect.take();
    let inspect = req.as_ref().is_some_and(|r| r.tab == tab && r.at == Some(at));
    c.check("F12 and the page menu's Inspect ask for DevTools", asked && hit && inspect && !app.shell.panel, format!("F12 {asked} click {hit} inspect {inspect}"));

    // What the browser loop does with the request: an on-demand server and a DevTools tab; F12
    // there closes it again.
    let n = app.app.tabs.len();
    let server = crate::devtools::Devtools::start(&mut app.app, 0, true, false, || {});
    let (mut opened, mut closed) = (false, false);
    if let (Ok(mut d), Some(r)) = (server, req) {
        d.open_ui(&mut app.app, r);
        opened = app.app.tabs.len() == n + 1 && crate::devtools::is_ui_url(app.app.tabs[app.app.active].url());
        app.shell_key("F12", NONE);
        if let Some(r) = app.shell.inspect.take() {
            d.open_ui(&mut app.app, r);
            closed = app.app.tabs.len() == n && app.app.tabs[app.app.active].id == tab;
        }
    }
    c.check("DevTools opens in a tab and F12 closes it", opened && closed, format!("opened {opened} closed {closed}"));

    // Middle click closes.
    frame(app);
    let n = app.app.tabs.len();
    click(app, "tab-0", 1);
    c.check("middle click closes a tab", app.app.tabs.len() == n - 1, app.tabs_summary());

    settings(app, &mut c);
    super::selftest_basics::run(app, &mut c);

    // Debug HUD: Ctrl+Shift+F shows it and refreshes it; hidden it costs no chrome work.
    settle(app);
    frame(app);
    app.chrome_tick(); // one-off upkeep left from the steps above (favicons, spinner)
    frame(app);
    app.app.chrome_dirty = false;
    app.chrome_tick();
    let idle_off = !app.app.chrome_dirty;
    app.shell_key("F", CTRL_SHIFT);
    frame(app);
    let shown = find(app, "hud").is_some() && super::settings::load(&app.app.dir).hud;
    shot(app, "hud");
    std::thread::sleep(Duration::from_millis(550));
    app.app.chrome_dirty = false;
    app.chrome_tick();
    let refreshes = app.app.chrome_dirty;
    app.shell_key("F", CTRL_SHIFT);
    frame(app);
    app.app.chrome_dirty = false;
    app.chrome_tick();
    c.check("Ctrl+Shift+F toggles the HUD; hidden it costs nothing", idle_off && shown && refreshes && !app.app.chrome_dirty && find(app, "hud").is_none(), format!("idle {idle_off} shown {shown} refresh {refreshes}"));

    ux(app, &mut c, &url);
    super::selftest_basics::host_pages(app, &mut c);
    super::selftest_basics::pinned(app, &mut c); // last: it closes the other tabs

    println!("chrome selftest: {} passed, {} failed", c.0, c.1);
    c.1 == 0
}

/// Click the middle of the active page's element matching `sel` and follow the link it is.
pub(super) fn page_click(app: &mut Browser, sel: &str) -> bool {
    let ok = page_click_start(app, sel);
    if ok {
        settle(app);
        frame(app);
    }
    ok
}

/// The click and the start of the navigation it caused, without waiting for the load.
pub(super) fn page_click_start(app: &mut Browser, sel: &str) -> bool {
    frame(app);
    let t = &app.app.tabs[app.app.active];
    let (Some(a), Some(r)) = (t.arena(), t.root()) else { return false };
    let rect = a.enter(|| r.doc.query_selector(sel).ok().flatten().and_then(|id| r.doc.get_client_bounding_rect(id)));
    let Some(rect) = rect else { return false };
    let z = app.app.zoom();
    let (x, y) = ((rect.x + rect.width / 2.0) as f32 * z, (rect.y + rect.height / 2.0) as f32 * z);
    app.app.pointer_move(x, y, NONE);
    app.app.pointer_down(x, y, 0, NONE);
    app.app.pointer_up(x, y, 0, NONE);
    app.app.tick_js();
    let Some((i, url)) = app.app.take_navigation() else { return false };
    app.app.load(i, url, true);
    true
}

/// `sarko://settings`: navigation, controls, search, persistence, and the update UI.
fn settings(app: &mut Browser, c: &mut Checks) {
    use crate::update::{self, Status};
    let before = app.app.tabs.len();
    app.shell_key("Comma", CTRL);
    settle(app);
    frame(app);
    let i = app.app.active;
    c.check("Ctrl+, opens sarko://settings in a tab", app.app.tabs.len() == before + 1 && app.app.tabs[i].url() == "sarko://settings" && app.app.tabs[i].title == "Settings" && has(app, i, "#nav-about"), app.app.tabs[i].url());
    app.shell_key("Comma", CTRL);
    c.check("Ctrl+, again reuses the tab", app.app.tabs.len() == before + 1, app.app.tabs.len());
    shot(app, "settings");
    let steps = ["#s-search-2", "#nav-appearance", "#s-zoom-inc", "#s-theme-2", "#nav-performance", "#s-idle-4", "#s-live-2"];
    let missed: Vec<&str> = steps.iter().copied().filter(|sel| !page_click(app, sel)).collect();
    let s = app.shell.settings.clone();
    let stored = super::settings::load(&app.app.dir);
    let applied = normalize_url("a b").starts_with("https://www.bing.com/search?q=a") && (app.app.zoom() - 1.1).abs() < 0.001 && app.app.idle_after.as_secs() == 3600 && app.shell.dark;
    c.check("settings apply and persist in the data folder", missed.is_empty() && applied && s.max_live == 4 && stored == s, format!("missed {missed:?} {s:?}"));
    let url = app.app.tabs[app.app.active].url().to_string();
    c.check("a settings action returns to its section without a history entry", url == "sarko://settings/performance" && app.app.tabs[app.app.active].history.len() == 3, format!("{url} {:?}", app.app.tabs[app.app.active].history));
    shot(app, "settings-performance-dark");
    page_click(app, "#nav-appearance");
    shot(app, "settings-appearance-dark");
    app.apply_settings(super::settings::Settings::default());
    app.chrome_tick();
    c.check("defaults restored", normalize_url("a b").starts_with("https://www.google.com/") && super::settings::load(&app.app.dir) == super::settings::Settings::default(), "");

    let i = app.app.active;
    app.visit(i, "sarko://settings?q=zoom".into(), true);
    frame(app);
    let found = count(app, i, ".row");
    let hit = page_click(app, "#s-zoom-inc");
    c.check("settings search finds rows whose controls work", found == 1 && hit && (app.shell.settings.zoom - 1.1).abs() < 0.001 && app.app.tabs[i].url() == "sarko://settings?q=zoom", format!("{found} rows, {}", app.app.tabs[i].url()));
    shot(app, "settings-search");
    app.apply_settings(super::settings::Settings::default());
    app.visit(i, "sarko://settings/general".into(), true);
    app.visit(i, "sarko://settings/home?url=example.com".into(), true);
    c.check("home page can be typed", app.shell.settings.home == "https://example.com", &app.shell.settings.home);
    app.visit(i, "sarko://settings/home?url=".into(), true);

    app.visit(i, "sarko://settings/about".into(), true);
    frame(app);
    let dev = app.app.tabs[i].arena().zip(app.app.tabs[i].root()).is_some_and(|(a, r)| {
        a.enter(|| r.doc.get_element_by_id("row-update").and_then(|n| r.doc.get_node(n)).is_some_and(|n| n.text_content().contains("development build")))
    });
    c.check("about says a development build does not update", update::TAG.is_some() || dev, dev);
    shot(app, "about");
    for (name, state) in [("about-checking", Status::Checking), ("about-downloading", Status::Downloading("alpha-20990101-1".into(), 42)), ("about-failed", Status::Failed("dns error".into()))] {
        update::set_status(state);
        app.chrome_tick();
        shot(app, name);
    }
    c.check("no update button until an update is ready", find(app, "update").is_none(), "");
    update::set_status(Status::Ready("alpha-20990101-1".into()));
    app.chrome_tick();
    frame(app);
    c.check("a ready update shows in the toolbar and on the about page", find(app, "update").is_some() && has(app, i, "#s-restart"), "");
    shot(app, "about-ready");
    click(app, "update", 0);
    shot(app, "update-menu");
    let asked = click(app, "m-restart", 0) && std::mem::take(&mut app.shell.restart);
    let again = page_click(app, "#s-restart");
    c.check("Restart to update from the menu and the about page", asked && again && std::mem::take(&mut app.shell.restart), format!("menu {asked}"));
    update::set_status(Status::Idle);
    app.chrome_tick();
    app.command("menu");
    frame(app);
    shot(app, "main-menu");
    app.command("menu");
    let i = app.app.active;
    app.close_tab_remembered(i);
    app.app.activate(0);
}

/// True if the tab's document has an element matching `sel`.
pub(super) fn has(app: &Browser, i: usize, sel: &str) -> bool {
    let t = &app.app.tabs[i];
    let (Some(a), Some(r)) = (t.arena(), t.root()) else { return false };
    a.enter(|| r.doc.query_selector(sel).ok().flatten().is_some())
}

pub(super) fn count(app: &Browser, i: usize, sel: &str) -> usize {
    let t = &app.app.tabs[i];
    let (Some(a), Some(r)) = (t.arena(), t.root()) else { return 0 };
    a.enter(|| r.doc.query_selector_all(sel).map_or(0, |v| v.len()))
}

/// Hash of the content area of the active tab as painted.
fn content_hash(app: &mut Browser) -> u64 {
    use std::hash::{Hash, Hasher};
    // No tooltip or popup over the content (the child has none).
    app.shell.hover = None;
    app.shell.hover_since = None;
    app.shell.tip = None;
    app.app.status.clear(); // no status bubble over the page
    app.app.chrome_dirty = true;
    let px = frame(app);
    let mut h = std::collections::hash_map::DefaultHasher::new();
    px[CHROME_H * app.app.w..].hash(&mut h);
    h.finish()
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

/// browser-ux: new tab page, omnibox, history, bookmarks, internal pages, error page.
fn ux(app: &mut Browser, c: &mut Checks, fixture: &str) {
    use super::pages::{HISTORY, NEWTAB};
    use super::profile::Profile;
    // URL vs search detection.
    let cases = [
        ("example.com", "https://example.com"),
        ("example.com/a b", "https://www.google.com/search?q=example.com%2Fa+b"),
        ("3.14", "https://www.google.com/search?q=3.14"),
        ("192.168.1.1:8080", "https://192.168.1.1:8080"),
        ("?foo.com", "https://www.google.com/search?q=foo.com"),
        ("localhost", "http://localhost"),
        ("sarko://history", "sarko://history"),
        ("file.1", "https://www.google.com/search?q=file.1"),
        ("what is rust", "https://www.google.com/search?q=what+is+rust"),
    ];
    let bad: Vec<String> = cases.iter().filter(|(i, o)| normalize_url(i) != *o).map(|(i, _)| format!("{i} -> {}", normalize_url(i))).collect();
    c.check("URL vs search detection (default engine Google)", bad.is_empty(), format!("{bad:?}"));

    // History: the fixture visit is recorded with its title and survives a restart.
    app.shell.profile.flush();
    let v = app.shell.profile.entry(fixture).cloned();
    let stored = Profile::load(&app.app.dir).entry(fixture).cloned();
    c.check("history records visits with titles, persists across restart", v.as_ref().is_some_and(|v| v.visits >= 1 && v.title == "Chrome UI fixture") && stored == v, format!("{v:?}"));

    // Omnibox ranking: frecency, prefix matches, inline completion to the host, open tabs.
    for _ in 0..5 {
        app.shell.profile.visit("https://example.com/", "Example Domain");
    }
    app.shell.profile.visit("https://example.org/docs/intro", "Getting started docs");
    for _ in 0..3 {
        app.shell.profile.visit("https://www.rust-lang.org/learn", "Learn Rust");
    }
    app.shell.profile.typed("https://www.rust-lang.org/learn");
    app.shell.profile.visit("https://www.rust-lang.org/learn", "Learn Rust");
    app.shell_key("L", CTRL);
    app.shell_text("exa");
    let o = &app.shell.omni;
    let first = o.items.first().map(|i| (i.kind, i.url.clone()));
    c.check("omnibox: top prefix match first, inline-completed to its host", first == Some((super::omnibox::Kind::History, "https://example.com/".into())) && o.inline == "mple.com/", format!("{:?} inline {:?}", o.items.iter().map(|i| &i.url).collect::<Vec<_>>(), o.inline));
    app.shell_key("Backspace", NONE);
    c.check("omnibox: Backspace drops the completion, not a typed char", app.edit.as_deref() == Some("exa") && app.shell.omni.inline.is_empty(), format!("{:?}", app.edit));
    app.shell_key("Escape", NONE);
    app.shell_key("Escape", NONE);
    app.shell_key("L", CTRL);
    app.shell_text("rust");
    let has_rust = app.shell.omni.items.iter().position(|i| i.url == "https://www.rust-lang.org/learn");
    for _ in 0..has_rust.unwrap_or(1) {
        app.shell_key("Down", NONE);
    }
    let filled = app.edit.clone().unwrap_or_default();
    c.check("omnibox: words match titles, Down fills the field", has_rust.is_some() && filled == "https://www.rust-lang.org/learn", format!("{filled:?} {:?}", app.shell.omni.items.iter().map(|i| &i.title).collect::<Vec<_>>()));
    app.shell_key("Escape", NONE);
    c.check("omnibox: Escape after arrowing returns to the typed text", app.edit.as_deref() == Some("rust"), format!("{:?}", app.edit));
    app.shell_text(" ");
    app.shell_key("Backspace", NONE);
    shot(app, "omnibox");
    // Shift+Delete removes the selected history entry.
    let k = app.shell.omni.items.iter().position(|i| i.url == "https://www.rust-lang.org/learn");
    if let Some(k) = k {
        app.shell.omni.sel = k;
    }
    app.shell_key("Delete", Mods { ctrl: false, shift: true, alt: false });
    c.check("omnibox: Shift+Delete removes a history entry", app.shell.profile.entry("https://www.rust-lang.org/learn").is_none() && !app.shell.omni.items.iter().any(|i| i.url.contains("rust-lang")), "");
    app.shell_key("Escape", NONE);
    app.shell_key("Escape", NONE);
    // Remote suggestions: parsing; privacy (URLs are never sent) and the toggle.
    let parsed = super::omnibox::parse_suggest(br#"["rust",["rust lang","rust book"],[],{}]"#);
    app.shell_key("L", CTRL);
    app.shell_text("example.org/do");
    let url_sent = app.shell.omni.pending();
    app.shell_key("Escape", NONE);
    app.shell_key("Escape", NONE);
    let mut s = app.shell.settings.clone();
    s.suggest = false;
    app.apply_settings(s);
    app.shell_key("L", CTRL);
    app.shell_text("weather");
    let off_sent = app.shell.omni.pending();
    app.shell_key("Escape", NONE);
    app.shell_key("Escape", NONE);
    app.apply_settings(super::settings::Settings::default());
    c.check("remote suggestions: parsed; never for URLs; off when the setting is off", parsed == ["rust lang", "rust book"] && !url_sent && !off_sent, format!("{parsed:?} url {url_sent} off {off_sent}"));

    // Keystroke-to-local-suggestions latency with a full history (5000 entries).
    for k in 0..5000 {
        app.shell.profile.visit(&format!("https://site{k}.example.net/page/{k}"), &format!("Page number {k} about things"));
    }
    let mut ms = Vec::new();
    for q in ["s", "si", "sit", "site", "site4", "page", "things 12", "zzz"] {
        app.shell_key("L", CTRL);
        app.shell_text(q);
        ms.push(app.shell.omni.local_ms);
        app.shell_key("Escape", NONE);
        app.shell_key("Escape", NONE);
    }
    let med = median(ms.clone());
    let max = ms.iter().cloned().fold(0.0, f64::max);
    c.check("omnibox local suggestions under 5 ms (5000 history entries)", max < 5.0, format!("median {med:.2} ms, max {max:.2} ms"));

    // New tab page: Ctrl+T opens it (address bar focused, empty) with most-visited tiles.
    // Open time against the engine's built-in start page (about:blitz, same path, static HTML).
    let mut open = |app: &mut Browser, url: &str| {
        let mut v = Vec::new();
        for _ in 0..7 {
            let t0 = Instant::now();
            app.app.new_tab(url);
            v.push(t0.elapsed().as_secs_f64() * 1000.0);
            let i = app.app.tabs.len() - 1;
            app.close_tab_remembered(i);
        }
        median(v)
    };
    let (home_ms, nt_ms) = (open(app, crate::engine::HOME), open(app, NEWTAB));
    app.shell_key("T", CTRL);
    let i = app.app.active;
    frame(app);
    let tiles = count(app, i, "a.tile");
    c.check("Ctrl+T opens the new tab page with most-visited tiles and focus", app.app.tabs[i].url() == NEWTAB && app.edit.as_deref() == Some("") && tiles >= 2 && has(app, i, "input#q") && app.app.tabs[i].title == "New tab", format!("tiles {tiles} title {:?}", app.app.tabs[i].title));
    c.check("new tab page opens as fast as the built-in start page", nt_ms < home_ms * 1.5 + 5.0, format!("median {nt_ms:.2} ms (about:blitz {home_ms:.2} ms)"));
    shot(app, "newtab");
    app.command("m-theme");
    app.app.reload(i);
    shot(app, "newtab-dark");
    app.command("m-theme");
    app.shell_key("Escape", NONE);

    // The NTP search box submits to sarko://search (a GET form).
    let before = app.app.tabs[i].history.len();
    app.visit(i, "sarko://search?q=example.com".into(), true);
    let went = app.app.tabs[i].url().to_string();
    c.check("new tab search box: sarko://search goes where the address bar would", went == "https://example.com" && app.app.tabs[i].history.len() == before, &went);
    app.stop_load(i);

    // History page: lists, searches and deletes; web pages cannot reach sarko:// URLs.
    app.open_page(HISTORY);
    let h = app.app.active;
    let rows = count(app, h, ".row");
    app.visit(h, format!("{HISTORY}?q=Example+Domain"), true);
    let found = count(app, h, ".row");
    app.visit(h, "sarko://history/delete?u=https%3A%2F%2Fexample.com%2F".into(), true);
    let gone = app.shell.profile.entry("https://example.com/").is_none() && app.app.tabs[h].url() == HISTORY;
    c.check("sarko://history lists, searches and deletes", rows > 10 && found == 1 && gone, format!("rows {rows} search {found} deleted {gone}"));
    shot(app, "history");
    app.app.activate(0);
    let n = app.shell.profile.history.len();
    app.app.load(0, "sarko://history/clear".into(), true);
    c.check("a web page cannot navigate to sarko:// URLs", app.shell.profile.history.len() == n && !app.app.tabs[0].url().starts_with("sarko:"), app.app.tabs[0].url());

    // Bookmarks: Ctrl+D toggles, persists, shows on the star, the page and the bar.
    app.app.activate(0);
    frame(app);
    let u0 = app.app.tabs[0].url().to_string();
    app.shell_key("D", CTRL);
    frame(app);
    let on = app.shell.profile.bookmarked(&u0) && Profile::load(&app.app.dir).bookmarked(&u0) && find(app, "star").is_some();
    app.shell_key("B", CTRL_SHIFT);
    frame(app);
    let bar = find(app, "bm-0").is_some();
    app.shell_key("B", CTRL_SHIFT);
    app.shell_key("O", CTRL_SHIFT);
    let b = app.app.active;
    let listed = count(app, b, ".row") == 1;
    app.app.activate(0);
    app.shell_key("D", CTRL);
    c.check("bookmarks: Ctrl+D, star, bar, sarko://bookmarks, persisted", on && bar && listed && !app.shell.profile.bookmarked(&u0), format!("on {on} bar {bar} listed {listed}"));

    // Per-site zoom: remembered for the site, applies to another tab of it, persists.
    app.shell_key("Equal", CTRL);
    app.app.new_tab(&format!("{fixture}?zoom"));
    settle(app);
    let z = app.app.zoom();
    let stored = Profile::load(&app.app.dir).site_zoom(fixture);
    let j = app.app.active;
    app.close_tab_remembered(j);
    app.app.activate(0);
    app.shell_key("Key0", CTRL);
    c.check("zoom is remembered per site", (z - 1.1).abs() < 0.001 && stored.is_some_and(|s| (s - 1.1).abs() < 0.001) && Profile::load(&app.app.dir).site_zoom(fixture).is_none(), format!("{z} {stored:?}"));

    // Error page for a DNS failure, with a Retry link.
    app.app.new_tab("https://sarko-no-such-host.invalid/");
    settle(app);
    let e = app.app.active;
    let title = app.app.tabs[e].title.clone();
    c.check("network error page with Retry", title == "This site can't be reached" && has(app, e, "#retry"), &title);
    app.close_tab_remembered(e);

    // Internal pages hibernate and revive in another process, pixel-identical.
    app.app.activate(0);
    app.open_tab_url(NEWTAB);
    frame(app);
    let hash = content_hash(app);
    shot(app, "revive-parent");
    let nt = app.app.active;
    let slept = app.app.sleep(nt).is_ok() && app.app.wake(nt).is_ok() && content_hash(app) == hash;
    app.app.save_session();
    let out = std::process::Command::new(crate::common::child_exe()).args(["--selftest-child", "--chrome"]).env("EXPECT", hash.to_string()).env("EXPECT_TAB", nt.to_string()).output();
    let ok = out.as_ref().is_ok_and(|o| o.status.success());
    if let Ok(o) = &out {
        print!("{}", String::from_utf8_lossy(&o.stdout));
    }
    c.check("sarko://newtab hibernates and revives (same and cross-process)", slept && ok, format!("same-process {slept}"));

    let _ = std::fs::write(app.app.dir.join("session.txt"), "active\t2\n-\t0\thttps://example.com/\n-\t1\tdata:text/html,b\u{1f}data:text/html,c\n-\t0\tsarko://history\npinned\t2\n");
    let out = std::process::Command::new(crate::common::child_exe()).args(["--selftest-child", "--chrome"]).env("OLD_SESSION", "1").output();
    let ok = out.as_ref().is_ok_and(|o| o.status.success());
    if let Ok(o) = &out {
        print!("{}", String::from_utf8_lossy(&o.stdout));
    }
    c.check("a session file of an earlier build restores, pinned tabs included", ok, "");

    // Clear browsing data asks first.
    app.shell.profile.visit("https://example.com/", "Example Domain");
    app.open_page("sarko://settings/privacy");
    let asked = page_click(app, "#s-clear-ask") && !app.shell.profile.history.is_empty();
    shot(app, "privacy-confirm");
    let cleared = page_click(app, "#s-clear") && app.shell.profile.history.is_empty();
    c.check("clear browsing data asks, then clears", asked && cleared, &app.app.status);
    shot(app, "privacy-cleared");
}

/// Child process: a session.txt as earlier builds wrote it restores, pins included.
fn old_session_child(app: &mut Browser) -> bool {
    app.shell.profile.visit("https://example.com/", "Example Domain");
    app.shell.profile.title("https://example.com/", "https://example.com/"); // as while it loads
    let restored = app.restore_browser_session(0, |_| {});
    let urls: Vec<&str> = app.app.tabs.iter().map(|t| t.url()).collect();
    let ok = restored && app.app.tabs[0].title == "Example Domain" && urls == ["https://example.com/", "data:text/html,c", "sarko://history"] && app.pinned() == 2 && app.app.active == 2 && app.app.tabs[1].hist == 1;
    println!("  {} child: an old session file restores, tabs by their titles (pinned {}, {urls:?}, {:?})", if ok { "PASS" } else { "FAIL" }, app.pinned(), app.app.tabs[0].title);
    ok
}

/// Child of the cross-process check: revive the parent's new tab page from its snapshot.
fn revive_child(app: &mut Browser) -> bool {
    let want: u64 = std::env::var("EXPECT").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    let tab: usize = std::env::var("EXPECT_TAB").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    if !app.restore_browser_session(0, |_| {}) || tab >= app.app.tabs.len() {
        println!("  FAIL child: no session");
        return false;
    }
    app.app.activate(tab);
    // restore_session revives the active tab; its note tells a revive from a reload.
    let revived = app.app.tabs[tab].note.contains("revived");
    let live = matches!(app.app.tabs[tab].state, State::Live(_));
    let tiles = count(app, tab, "a.tile");
    let same = content_hash(app) == want;
    shot(app, "revive-child");
    println!("  {} child: new tab page revived from disk ({:?}, live {live}, tiles {tiles}, pixels equal {same})", if revived && live && same { "PASS" } else { "FAIL" }, app.app.tabs[tab].note);
    revived && live && same
}
