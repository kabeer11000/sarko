//! `--selftest --chrome`, continued: the page context menu and shortcuts, the chrome height and
//! status bubble, and the load indicator against a slow local server.

use super::Browser;
use super::selftest::{CTRL, Checks, click, find, frame, page_click, page_click_start, settle, shot};
use crate::engine::{CHROME_H};
use std::io::{Read, Write};
use std::time::{Duration, Instant};

pub(super) fn run(app: &mut Browser, c: &mut Checks) {
    basics(app, c);
    address(app, c);
    bubble(app, c);
    menus(app, c);
    find_after_navigation(app, c);
    source_and_save(app, c);
    loading(app, c);
}

/// Page context menu, and the shortcuts a browser is expected to have.
fn basics(app: &mut Browser, c: &mut Checks) {
    app.app.new_tab("data:text/html,<body style='margin:0'><a href='https://example.net/x' style='display:block;font-size:40px'>a link</a>");
    settle(app);
    frame(app);
    let n = app.app.tabs.len();
    app.page_menu(20.0, CHROME_H as f32 + 20.0);
    frame(app);
    shot(app, "context-menu");
    let copied = click(app, "m-link-copy", 0) && crate::input::clip_get().as_deref() == Some("https://example.net/x");
    app.page_menu(20.0, CHROME_H as f32 + 20.0);
    frame(app);
    let here = app.app.active;
    let opened = click(app, "m-link-tab", 0) && app.app.tabs.len() == n + 1 && app.app.active == here && app.app.tabs[n].url() == "https://example.net/x";
    c.check("page context menu: copy link, open link in a background tab", copied && opened, format!("copy {copied} open {opened}"));
    app.stop_load(n);
    app.close_tab_remembered(n);
    app.shell_key("PageUp", CTRL);
    let prev = app.app.active;
    app.shell_key("PageDown", CTRL);
    c.check("Ctrl+PageUp / PageDown switch tabs", prev != here && app.app.active == here, format!("{here} -> {prev} -> {}", app.app.active));
    app.find_open();
    app.switch_tab(0);
    c.check("switching tabs closes find", app.shell.find.is_none(), "");
    app.app.activate(here);
    app.close_tab_remembered(here);
    app.app.activate(0);
}

/// Mouse in the address bar and the edit menus.
fn address(app: &mut Browser, c: &mut Checks) {
    app.app.new_tab("data:text/html,<body style='margin:0'><input id=i value=word style='display:block;width:300px;height:40px'>");
    settle(app);
    app.edit = None;
    // An earlier tooltip would lie over the address bar.
    (app.shell.hover, app.shell.hover_since, app.shell.tip) = (None, None, None);
    app.app.chrome_dirty = true;
    frame(app);
    let url = app.app.tabs[app.app.active].url().to_string();
    let first = click(app, "url", 0) && app.url_selection() == Some((0, url.chars().count()));
    // Press in the middle of the field's text, drag to its left end.
    let y = find(app, "url").map_or(0.0, |p| p.1);
    let x = (0..app.app.w).step_by(2).map(|x| x as f32).filter(|&x| app.chrome_hit(x, y).as_deref() == Some("url")).collect::<Vec<_>>();
    let (left, mid) = (x.first().copied().unwrap_or(0.0) + 40.0, x.first().copied().unwrap_or(0.0) + 150.0);
    app.chrome_down(mid, y, 0);
    let at = app.shell.caret;
    let placed = app.url_selection().is_none() && at > 0 && at < url.chars().count();
    frame(app);
    app.chrome_move(left, y, true);
    app.chrome_up();
    frame(app);
    let sel = app.url_selection();
    let dragged = sel.is_some_and(|(a, b)| a < at && b == at);
    c.check("address bar: click selects all, then places the caret and drags", first && placed && dragged, format!("first {first} caret {at} selection {sel:?}"));
    app.chrome_down(mid, y, 2);
    app.chrome_up();
    frame(app);
    shot(app, "address-menu");
    let want: String = sel.map(|(a, b)| url.chars().skip(a).take(b - a).collect()).unwrap_or_default();
    let copied = click(app, "m-ed-copy", 0) && crate::input::clip_get().as_deref() == Some(want.as_str()) && app.edit.is_some();
    crate::input::clip_set("XY");
    app.chrome_down(mid, y, 2);
    app.chrome_up();
    frame(app);
    let pasted = click(app, "m-ed-paste", 0) && app.edit.as_ref().is_some_and(|e| e.contains("XY") && !e.contains(&want));
    c.check("address bar menu: copy and paste act on the selection", copied && pasted, format!("copy {copied} paste {pasted} {:?}", app.edit));
    app.edit = None;

    let value = |app: &Browser| {
        let t = &app.app.tabs[app.app.active];
        let (Some(a), Some(r)) = (t.arena(), t.root()) else { return String::new() };
        a.enter(|| {
            let id = r.doc.query_selector("#i").ok().flatten();
            id.and_then(|id| r.doc.get_node(id)?.element_data()?.text_input_data().map(|t| crate::engine::outside_copy(&t.editor.text().to_string()))).unwrap_or_default()
        })
    };
    let (x, y) = (100.0, 20.0);
    app.app.pointer_move(x, y, Default::default());
    app.app.pointer_down(x, y, 2, Default::default());
    app.app.pointer_up(x, y, 2, Default::default());
    app.page_menu(x, CHROME_H as f32 + y);
    frame(app);
    shot(app, "field-menu");
    let ok = click(app, "m-paste", 0) && value(app).contains("XY");
    c.check("page text field menu: paste", ok, value(app));
    app.close_tab_remembered(app.app.active);
    app.app.activate(0);
}

/// The page gets the height the status strip had; links and messages show in a bubble.
fn bubble(app: &mut Browser, c: &mut Checks) {
    let vh = app.app.view().1 as usize;
    c.check("the page starts right under the toolbar", CHROME_H == 84 && vh == app.app.h - CHROME_H, format!("content height {vh} of {}", app.app.h));
    app.hover = Some("https://example.com/a/link".into());
    app.app.chrome_dirty = true;
    frame(app);
    let y = app.app.h as f32 - 8.0;
    c.check("a hovered link's address shows over the page without taking the pointer", app.shell.bubble && !app.over_chrome(20.0, y), app.shell.bubble);
    shot(app, "bubble");
    app.hover = None;
    app.app.status.clear();
    app.app.chrome_dirty = true;
    frame(app);
}

/// Menus by keyboard, and the toolbar tooltips.
fn menus(app: &mut Browser, c: &mut Checks) {
    let none = Default::default();
    let hov = |app: &Browser| app.shell.hover.clone().unwrap_or_default();
    app.shell_key("F10", none);
    let first = app.shell.menu.is_some() && hov(app) == "m-new";
    app.shell_key("Up", none);
    let last = hov(app);
    app.shell_key("Down", none);
    let wrapped = hov(app) == "m-new";
    frame(app);
    shot(app, "menu-keys");
    app.shell_key("End", none);
    app.shell_key("Escape", none);
    let closed = app.shell.menu.is_none();
    let n = app.app.tabs.len();
    app.shell_key("F10", none);
    app.shell_key("Enter", none);
    let ran = app.app.tabs.len() == n + 1 && app.shell.menu.is_none();
    c.check("menus work from the keyboard", first && last == "m-about" && wrapped && closed && ran, format!("{first} {last} {wrapped} {closed} {ran}"));
    app.edit = None;
    app.close_tab_remembered(app.app.active);
    app.app.activate(0);
    app.shell.hover = Some("back".into());
    app.shell.hover_since = Instant::now().checked_sub(Duration::from_millis(700));
    app.chrome_tick();
    frame(app);
    shot(app, "tooltip");
    c.check("a toolbar button shows its tooltip", app.shell.tip.as_deref() == Some("back") && app.shell.has_overlay(), format!("{:?}", app.shell.tip));
    app.shell.hover = None;
    app.chrome_tick();
    frame(app);
}

/// The find bar's count follows the page.
fn find_after_navigation(app: &mut Browser, c: &mut Checks) {
    app.app.new_tab("data:text/html,<p>cat cat cat</p>");
    settle(app);
    frame(app);
    app.find_open();
    app.shell_text("cat");
    app.chrome_tick();
    let before = app.shell.find.as_ref().map_or(0, |f| f.count);
    let i = app.app.active;
    app.app.load(i, "data:text/html,<p>one cat</p>".into(), true);
    settle(app);
    for _ in 0..3 {
        app.chrome_tick();
        frame(app);
    }
    let after = app.shell.find.as_ref().map_or(0, |f| f.count);
    c.check("find recounts after a navigation", before == 3 && after == 1, format!("{before} -> {after}"));
    app.find_close();
    app.close_tab_remembered(i);
    app.app.activate(0);
}

/// Pinned tabs: icon only at the left, kept by "close other tabs" and saved with the session.
pub(super) fn pinned(app: &mut Browser, c: &mut Checks) {
    app.app.new_tab("data:text/html,<title>pin me</title>");
    settle(app);
    let id = app.app.tabs[app.app.active].id;
    app.command(&format!("m-pin-{}", app.app.active));
    frame(app);
    shot(app, "pinned");
    let moved = app.pinned() == 1 && app.app.tabs[0].id == id && app.app.active == 0;
    let narrow = find(app, "close-0").is_none() && find(app, "icon-0").is_some_and(|p| p.0 < 50.0);
    app.app.save_session();
    let saved = std::fs::read_to_string(app.app.dir.join("session.txt")).is_ok_and(|s| s.contains("pinned\t1"));
    app.app.new_tab("about:blank");
    let n = app.app.tabs.len();
    app.command(&format!("m-others-{}", n - 1));
    let kept = app.app.tabs.len() == 2 && app.app.tabs[0].id == id;
    app.close_tab_remembered(0);
    c.check("pinned tabs", moved && narrow && saved && kept && app.pinned() == 0, format!("moved {moved} narrow {narrow} saved {saved} kept {kept}"));
}

/// Ctrl+U and Ctrl+S.
fn source_and_save(app: &mut Browser, c: &mut Checks) {
    app.app.new_tab("data:text/html,<title>keep me</title><p id=m>marker-text</p>");
    settle(app);
    let from = app.app.active;
    app.shell_key("U", CTRL);
    settle(app);
    frame(app);
    shot(app, "view-source");
    let src = crate::chrome::pages::html(app, app.app.tabs[app.app.active].url()).unwrap_or_default();
    let shown = app.app.active != from && app.app.tabs[app.app.active].url().starts_with("sarko://source") && src.contains("&lt;p id=&quot;m&quot;&gt;marker-text");
    c.check("Ctrl+U shows the page's source", shown, app.app.tabs[app.app.active].url().to_string());
    app.close_tab_remembered(app.app.active);
    app.app.activate(from);
    let dir = app.app.dir.join("saved");
    app.save_page(&dir);
    let saved = std::fs::read_to_string(dir.join("keep me.html")).is_ok_and(|s| s.contains("marker-text"));
    c.check("Save page writes the document and lists it", saved && crate::downloads::list().iter().any(|d| d.name == "keep me.html"), app.app.status.clone());
    app.app.status.clear();
    app.close_tab_remembered(from);
    app.app.activate(0);
}

/// Pages that ask for something that is never answered: `load` fires all the same, except on
/// the last, which the log must be able to explain.
const STUCK: [(&str, &str); 4] = [
    ("a removed style sheet", "<script>setTimeout(() => document.getElementById('l').remove(), 100)</script><link id=l rel=stylesheet href='/hang.css'><script>1</script>"),
    ("a lazy image", "<div style='height:5000px'></div><img loading=lazy src='/hang.png'>"),
    ("an image whose source was taken away", "<img id=i src='/hang.png'><script>document.getElementById('i').removeAttribute('src')</script>"),
    ("", "<img src='/hang.png?q=typed'>"),
];

fn stuck(app: &mut Browser, c: &mut Checks, base: &str) {
    for (n, (what, _)) in STUCK.iter().enumerate() {
        let url = format!("{base}/stuck{n}");
        app.app.new_tab(&url);
        let (i, t0) = (app.app.active, Instant::now());
        let fired = |app: &Browser| app.app.tabs[i].root().is_some_and(|r| r.doc.url().as_str() == url && r.js.load_fired());
        while !fired(app) && t0.elapsed() < Duration::from_secs(if what.is_empty() { 1 } else { 5 }) {
            app.app.pump_network();
            app.app.tick_js();
            app.chrome_tick();
            frame(app);
            std::thread::sleep(Duration::from_millis(20));
        }
        if what.is_empty() {
            let report = app.app.load_report(i).join("\n");
            let named = report.contains("still waiting: img http://127.0.0.1") && report.contains("/hang.png") && !report.contains("typed");
            c.check("a slow load names what it waits for, without query strings", !fired(app) && named, report);
        } else {
            c.check(&format!("load fires despite {what}"), fired(app), "");
        }
        app.close_tab_remembered(i);
    }
}

/// A slow server: the document after 300 ms, its image after 500 ms more.
fn serve() -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").expect("test server");
    let base = format!("http://{}", l.local_addr().expect("test server address"));
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || {
                let mut s = s;
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                // Never answered (within the test).
                if buf.starts_with(b"GET /hang") {
                    std::thread::sleep(Duration::from_secs(60));
                    return;
                }
                let page = buf.strip_prefix(b"GET /stuck").and_then(|r| STUCK.get(usize::from(r[0].wrapping_sub(b'0'))));
                let slow = buf[..n].windows(5).any(|w| w == b"/slow");
                std::thread::sleep(Duration::from_millis(if slow { 500 } else { 200 }));
                let body = if let Some((_, page)) = page {
                    page.to_string()
                } else if slow {
                    String::new()
                } else {
                    "<title>slow</title><body style='margin:0'><a href='/next' style='display:block;height:40px'>next</a>\
<form method='post' action='/post'><button style='display:block;width:200px;height:40px'>send</button></form><img src='/slow.png'>".to_string()
                };
                let kind = if slow { "image/png" } else { "text/html" };
                // Headers first, the body later: two milestones.
                let _ = write!(s, "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncache-control: no-store\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
                let _ = s.flush();
                if !slow {
                    std::thread::sleep(Duration::from_millis(300));
                }
                let _ = s.write_all(body.as_bytes());
            });
        }
    });
    base
}

/// Run the loop until the load bar is gone; the values it went through.
fn watch(app: &mut Browser, shot_name: &str) -> Vec<f32> {
    let id = app.app.tabs[app.app.active].id;
    let (t0, mut seen, mut shot_taken) = (Instant::now(), Vec::new(), false);
    while t0.elapsed() < Duration::from_secs(10) {
        app.app.pump_network();
        app.app.tick_js();
        app.chrome_tick();
        frame(app);
        let Some(b) = app.shell.loads.get(&id) else { break };
        seen.push(b.value);
        if !shot_taken && b.value > 0.6 && !shot_name.is_empty() {
            shot(app, shot_name);
            shot_taken = true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    seen
}

fn loading(app: &mut Browser, c: &mut Checks) {
    let dir = app.app.dir.join("downloads");
    app.app.fetcher.set_interceptor(Some(crate::forms::download_interceptor(Some(dir))));
    let base = serve();
    app.app.new_tab(&base);
    app.chrome_tick();
    frame(app);
    let i = app.app.active;
    let at_once = app.busy(i) && app.shell.loads.values().any(|b| b.value >= 0.1) && super::selftest::find(app, "stop").is_some();
    c.check("load indicator at once: spinner, stop button, progress bar", at_once, "");
    let v = watch(app, "loading");
    let forward = v.windows(2).all(|w| w[1] >= w[0]);
    let milestones = v.iter().any(|&x| x < 0.35) && v.iter().any(|&x| (0.35..0.6).contains(&x)) && v.iter().any(|&x| (0.6..1.0).contains(&x)) && v.last() == Some(&1.0);
    c.check("progress: request, headers, document, subresources, full; never back", forward && milestones && !app.busy(i), format!("forward {forward} milestones {milestones} ({} samples, {:?} .. {:?})", v.len(), v.first(), v.last()));
    frame(app);
    c.check("the bar is gone and reload is back after the load", app.shell.loads.is_empty() && super::selftest::find(app, "reload").is_some(), "");

    app.app.reload(i);
    let reload = app.busy(i);
    watch(app, "");
    let link = page_click_start(app, "a") && app.busy(i) && app.app.tabs[i].url().ends_with("/next");
    watch(app, "");
    app.app.go(i, -1);
    // A back/forward cache hit is instant and shows no bar; a fetch shows one.
    let back = app.busy(i) || !app.app.tabs[i].url().ends_with("/next");
    watch(app, "");
    settle(app);
    app.chrome_tick();
    let posted = page_click(app, "button") || {
        let t0 = Instant::now();
        while !app.busy(i) && t0.elapsed() < Duration::from_secs(3) {
            app.app.tick_js();
        }
        app.busy(i)
    };
    watch(app, "");
    let form = posted && app.app.tabs[i].url().ends_with("/post");
    c.check("load indicator for reload, link click, back and form submit", reload && link && back && form, format!("reload {reload} link {link} back {back} form {form}"));

    app.app.reload(i);
    frame(app);
    let stopped = click(app, "stop", 0);
    watch(app, "");
    c.check("stop ends the load indicator", stopped && !app.busy(i) && app.shell.loads.is_empty(), "");

    // While a navigation waits, a stylesheet the shown page adds must not blank it (Blitz
    // paints nothing while one blocks; the frames flashed white). Nothing is pumped here, so
    // the sheet cannot arrive first.
    watch(app, "");
    frame(app);
    app.app.tabs[i].load.navigate();
    let added = crate::embed::page::eval(&app.app.tabs[i], "const l = document.createElement('link'); l.rel = 'stylesheet'; l.href = 'late.css'; document.head.appendChild(l)").is_ok();
    app.app.content_dirty = true;
    frame(app);
    let held = app.app.tabs[i].root().is_none_or(|r| r.doc.has_pending_critical_resources());
    c.check("a stylesheet added during a navigation does not blank the page", added && !held, format!("added {added} held {held}"));
    app.close_tab_remembered(i);
    stuck(app, c, &base);
    app.app.activate(0);
}

/// `sarko:` pages change settings: no route from a web page may reach them, while the
/// chrome's own ways back to them (history, a restored tab) still work.
pub(super) fn host_pages(app: &mut Browser, c: &mut Checks) {
    const GO: &str = "sarko://settings/do?c=s-bmbar";
    let form = "<form id=f action='sarko://settings/do'><input name=c value=s-bmbar></form>";
    let routes = [
        ("link", format!("<a id=l href='{GO}'>x</a>")),
        ("target=_blank link", format!("<a id=l target=_blank href='{GO}'>x</a>")),
        ("location", format!("<script>location.href='{GO}'</script>")),
        ("location.replace", format!("<script>location.replace('{GO}')</script>")),
        ("meta refresh", format!("<meta http-equiv=refresh content=\"0;url={GO}\">")),
        ("GET form", format!("{form}<script>f.submit()</script>")),
        ("POST form", format!("{}<script>f.submit()</script>", form.replace("<form", "<form method=post"))),
        ("iframe", format!("<iframe src='{GO}'></iframe>")),
        ("window.open", format!("<script>window.open('{GO}')</script>")),
    ];
    let before = app.shell.settings.bookmarks_bar;
    let mut reached = Vec::new();
    for (name, body) in &routes {
        let tabs = app.app.tabs.len();
        app.app.new_tab(&format!("data:text/html,{body}"));
        settle(app);
        if body.contains("id=l") {
            page_click(app, "#l");
        }
        settle(app);
        if app.shell.settings.bookmarks_bar != before || app.app.tabs[tabs..].iter().any(|t| crate::engine::is_host_url(t.url())) {
            reached.push(*name);
        }
        while app.app.tabs.len() > tabs {
            app.close_tab_remembered(tabs);
        }
    }
    app.app.new_tab("data:text/html,x");
    settle(app);
    let tabs = app.app.tabs.len();
    app.open_from_page(GO); // ctrl+click and middle click
    settle(app);
    if app.shell.settings.bookmarks_bar != before || crate::engine::is_host_url(app.app.tabs[app.app.active].url()) {
        reached.push("new background tab");
    }
    while app.app.tabs.len() >= tabs {
        app.close_tab_remembered(app.app.tabs.len() - 1);
    }
    c.check("a web page reaches sarko: pages by no route", reached.is_empty(), format!("{reached:?}"));

    app.open_tab_url(super::pages::NEWTAB);
    settle(app);
    let i = app.app.active;
    app.app.load(i, "data:text/html,away".into(), true);
    settle(app);
    app.app.go(i, -1);
    settle(app);
    let back = app.app.tabs[i].url() == super::pages::NEWTAB && has_node(app, i, "input#q");
    // As a restored tab without a snapshot: blank until shown.
    let j = app.app.push_tab(vec![super::pages::NEWTAB.into()], 0);
    app.switch_tab(j);
    settle(app);
    c.check("back and a restored tab bring a sarko: page back", back && has_node(app, j, "input#q"), format!("back {back}"));
    app.close_tab_remembered(j);
    app.close_tab_remembered(i);

    app.command("m-theme");
    app.app.new_tab("https://sarko-no-such-host.invalid/");
    settle(app);
    let e = app.app.active;
    let dark = app.shell.dark;
    let html = app.app.page_html(e).unwrap_or_default();
    c.check("the error page follows the theme", html.contains(if dark { "#202124" } else { "#f6f7f9" }) && has_node(app, e, "#retry"), format!("dark {dark}"));
    app.close_tab_remembered(e);
    app.command("m-theme");

    let url = "data:text/html,<script>document.write('<title>w' + innerWidth + '</title>')</script>";
    app.shell.profile.set_site_zoom(url, Some(1.5));
    app.sync_zoom();
    app.app.new_tab(url);
    settle(app);
    let j = app.app.active;
    let want = format!("w{}", (app.app.view().0 as f32 / 1.5).round());
    let got = app.app.tabs[j].title.clone();
    c.check("a site's zoom is there for a new document's first script", got == want, format!("{got} want {want}"));
    app.shell.profile.set_site_zoom(url, None);
    app.sync_zoom();
    app.close_tab_remembered(j);
}

fn has_node(app: &Browser, i: usize, sel: &str) -> bool {
    let t = &app.app.tabs[i];
    t.arena().zip(t.root()).is_some_and(|(a, r)| a.enter(|| r.doc.query_selector(sel).ok().flatten().is_some()))
}
