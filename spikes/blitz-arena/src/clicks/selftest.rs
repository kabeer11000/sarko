//! `browser --selftest --clicks [--clicks-live] [--clicks-only <name>]`: clicks UI controls
//! the way a user does (pointer move/down/up through `App::pointer_*`, i.e. Blitz's event
//! driver and the JS bridge) at the centre of an element's box, then checks the DOM and
//! layout change. Fixture: tests/clicks.html. `--clicks-live` adds real sites (network).
//! `CLICKS_PNG=<dir>` writes a screenshot after every live click. Never touches the desktop.

use crate::engine::{App, CHROME_H};
use crate::js;
use blitz_dom::{BaseDocument, NodeId};
use std::time::{Duration, Instant};

fn doc(app: &App) -> &BaseDocument {
    &app.tabs[app.active].root().expect("tab live").doc
}

/// Pump network, timers, focus requests and rendering for `ms` (rendering resolves style
/// and layout, like a browser frame).
pub fn settle(app: &mut App, ms: u64) {
    let t0 = Instant::now();
    let mut buf = vec![0u32; app.w * app.h];
    loop {
        app.pump_network();
        app.tick_js();
        app.tick_input();
        app.content_dirty = true;
        app.render_content(&mut buf);
        if t0.elapsed() >= Duration::from_millis(ms) {
            break;
        }
        std::thread::sleep(Duration::from_millis(16));
    }
}

/// Open `url` in a new tab and wait until the document, its scripts and `extra_ms` more
/// have passed (live pages keep hydrating after load).
pub fn load(app: &mut App, url: &str, secs: u64, extra_ms: u64) {
    app.new_tab(url);
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(secs) {
        app.pump_network();
        app.tick_js();
        let t = &app.tabs[app.active];
        if t.doc_req.is_none() && t.pending == 0 && t.root().is_some_and(|r| !r.js.busy()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    settle(app, extra_ms);
}

const HELPERS: &str = r#"
globalThis.__ck_q = (_, s) => { try { const e = document.querySelector(s); return e ? e.__id : -1; } catch (e) { return -1; } };
globalThis.__ck_s = (_, s) => { let v; try { v = String((0, eval)(s)); } catch (e) { v = 'throw ' + e; } return document.createTextNode(v).__id; };
"#;

fn with_js<R>(app: &App, f: impl FnOnce(*mut js::Context) -> R) -> Option<R> {
    let tab = &app.tabs[app.active];
    let (a, r) = (tab.arena()?, tab.root()?);
    if !r.js.has_ctx() {
        return None;
    }
    let ctx = r.js.ctx as *mut js::Context;
    Some(a.enter(|| {
        js::eval(ctx, HELPERS, "clicks-selftest");
        f(ctx)
    }))
}

/// Evaluate a JS expression in the page; its String() value.
pub fn js_str(app: &App, expr: &str) -> String {
    let id = with_js(app, |ctx| js::call(ctx, "__ck_s", 0.0, Some(expr))).unwrap_or(-1.0);
    if id <= 0.0 {
        return "<no js>".into();
    }
    doc(app).get_node(NodeId::from_u64(id as u64)).map(|n| n.text_content()).unwrap_or_default()
}

/// Node of the first element matching a CSS selector (through page JS).
pub fn query(app: &App, sel: &str) -> Option<NodeId> {
    let id = with_js(app, |ctx| js::call(ctx, "__ck_q", 0.0, Some(sel)))?;
    (id > 0.0).then(|| NodeId::from_u64(id as u64))
}

fn describe(doc: &BaseDocument, id: NodeId) -> String {
    let Some(n) = doc.get_node(id) else { return format!("#{}?", id.as_u64()) };
    let n = if n.element_data().is_none() { n.parent.and_then(|p| doc.get_node(p)).unwrap_or(n) } else { n };
    match n.element_data() {
        Some(e) => {
            let mut s = e.name.local.to_string();
            if let Some(i) = e.id.as_ref() {
                s += &format!("#{i}");
            }
            if let Some(c) = e.attr(blitz_dom::local_name!("class")) {
                s += &format!(".{}", c.split_whitespace().take(2).collect::<Vec<_>>().join("."));
            }
            s
        }
        None => format!("node {}", n.id.as_u64()),
    }
}

/// Click the centre of the first element matching `sel` like a user: scroll it into view if
/// needed, move, press, release, then settle. Returns what was hit (diagnostics) or why not.
pub fn click(app: &mut App, sel: &str) -> Result<String, String> {
    let id = query(app, sel).ok_or_else(|| format!("no element {sel}"))?;
    let vh = (app.h - CHROME_H) as f64;
    let rect = |app: &App| doc(app).get_client_bounding_rect(id);
    let r = rect(app).ok_or("no layout box")?;
    if r.width <= 0.0 || r.height <= 0.0 {
        return Err(format!("not rendered ({}x{})", r.width, r.height));
    }
    if r.y < 0.0 || r.y + r.height > vh {
        if let Some(root) = app.tabs[app.active].root() {
            root.scroll = (root.scroll + r.y - vh / 3.0).max(0.0);
        }
        settle(app, 50);
    }
    let r = rect(app).ok_or("no layout box")?;
    let (x, y) = ((r.x + r.width / 2.0) as f32, (r.y + r.height / 2.0) as f32);
    let scroll = app.tabs[app.active].root().map_or(0.0, |r| r.scroll) as f32;
    let hit = doc(app).hit(x, y + scroll).map(|h| h.node_id);
    let inside = hit.is_some_and(|mut h| loop {
        if h == id {
            break true;
        }
        match doc(app).get_node(h).and_then(|n| n.parent) {
            Some(p) => h = p,
            None => break false,
        }
    });
    let hit_desc = hit.map_or("nothing".to_string(), |h| describe(doc(app), h));
    let (wx, wy) = (x, y + CHROME_H as f32);
    let none = crate::input::Mods::default();
    app.pointer_move(wx, wy, none);
    app.pointer_down(wx, wy, 0, none);
    app.pointer_up(wx, wy, 0, none);
    settle(app, 300);
    Ok(format!("hit {hit_desc}{}", if inside { "" } else { " (outside target)" }))
}

pub fn png(app: &mut App, path: &str) {
    let mut buf = vec![0u32; app.w * app.h];
    app.content_dirty = true;
    app.render_content(&mut buf);
    let (w, h) = (app.w, app.h - CHROME_H);
    let px: Vec<u8> = buf[CHROME_H * app.w..].iter().flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8]).collect();
    let Ok(f) = std::fs::File::create(path) else { return };
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), w as u32, h as u32);
    enc.set_color(png::ColorType::Rgb);
    if let Ok(mut wr) = enc.write_header() {
        let _ = wr.write_image_data(&px);
    }
}

struct Report {
    fails: usize,
    total: usize,
}

impl Report {
    fn check(&mut self, name: &str, ok: bool, detail: String) {
        self.total += 1;
        if !ok {
            self.fails += 1;
        }
        println!("  {} {name} {detail}", if ok { "PASS" } else { "FAIL" });
    }
}

/// Element's rendered height (0 when display:none).
fn height(app: &App, sel: &str) -> f64 {
    query(app, sel).and_then(|id| doc(app).get_client_bounding_rect(id)).map_or(0.0, |r| r.height)
}

fn fixture(app: &mut App, rep: &mut Report) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("clicks.html");
    let url = format!("file:///{}", path.display().to_string().replace('\\', "/"));
    load(app, &url, 10, 100);
    let log = |app: &App| js_str(app, "__log.join(' ')");
    let clear = |app: &App| js_str(app, "__log.length = 0");
    let mut step = |app: &mut App, rep: &mut Report, name: &str, sel: &str, check: &str| {
        clear(app);
        let hit = click(app, sel);
        let ok = js_str(app, check) == "true";
        rep.check(name, ok && hit.is_ok(), format!("[{}] {}", hit.unwrap_or_else(|e| e), log(app)));
    };

    step(app, rep, "checkbox hack: <label for> opens menu", "#hack-label", "document.getElementById('hack').checked");
    rep.check("checkbox hack: :checked restyles sibling", height(app, "#hack-menu") == 50.0, format!("h {}", height(app, "#hack-menu")));
    rep.check("label click dispatches click+change on control", log(app).contains("hack-click:hack") && log(app).contains("hack-change:true"), log(app));
    step(app, rep, "checkbox hack: second click closes", "#hack-label", "!document.getElementById('hack').checked");
    rep.check("checkbox hack: menu hidden again", height(app, "#hack-menu") == 0.0, format!("h {}", height(app, "#hack-menu")));

    step(app, rep, "vector dropdown: click on transparent checkbox", "#vdrop-label", "document.getElementById('vdrop-check').checked");
    rep.check("vector dropdown: content shown", height(app, "#vdrop-content") == 60.0, format!("h {}", height(app, "#vdrop-content")));
    js_str(app, "document.getElementById('vdrop-check').checked = false");
    settle(app, 50);
    rep.check("JS .checked = false closes dropdown (:checked restyle)", height(app, "#vdrop-content") == 0.0, format!("h {}", height(app, "#vdrop-content")));

    step(app, rep, "label wrapping checkbox", "#wrap-label", "document.getElementById('wrap-check').checked");
    step(app, rep, "label for radio", "#r2-label", "document.getElementById('r2').checked && !document.getElementById('r1').checked");

    step(app, rep, "details/summary opens", "#sum", "document.getElementById('det').open");
    rep.check("details body laid out", height(app, "#det-body") == 20.0, format!("h {}", height(app, "#det-body")));
    settle(app, 50);
    rep.check("details toggle event", log(app).contains("toggle:true"), log(app));

    step(app, rep, "aria-expanded button opens sidebar (target is inner span)", "#menu-icon", "document.getElementById('sidebar').classList.contains('open') && document.getElementById('menu-btn').getAttribute('aria-expanded') === 'true'");
    rep.check("sidebar laid out after class toggle", height(app, "#sidebar") == 300.0, format!("h {}", height(app, "#sidebar")));
    rep.check("click target is the inner span", log(app).contains("menu:menu-icon:true"), log(app));

    step(app, rep, "event sequence", "#seq", "__log.filter(s => s.startsWith('seq:')).join() === 'seq:pointerdown,seq:mousedown,seq:focus,seq:pointerup,seq:mouseup,seq:click'");
    let ev = js_str(app, "JSON.stringify(__seqev)");
    let ok = js_str(
        app,
        "(() => { const e = __seqev, r = document.getElementById('seq').getBoundingClientRect(); return e.cls === 'MouseEvent' && e.trusted && e.detail === 1 && e.target === 'seq' && Math.abs(e.x - (r.left + r.width / 2)) <= 1 && Math.abs(e.ox - r.width / 2) <= 1 && Math.abs(e.oy - r.height / 2) <= 1 && e.py === e.y + scrollY; })()",
    );
    rep.check("click coordinates (client/offset/page)", ok == "true", ev);

    step(app, rep, "stopPropagation stops bubbling", "#inner", "__log.includes('inner') && !__log.includes('outer') && !__log.includes('doc:inner')");
    step(app, rep, "preventDefault on checkbox click keeps it unchecked", "#nocheck", "!document.getElementById('nocheck').checked");

    clear(app);
    js_str(app, "document.getElementById('hack-label').click()");
    settle(app, 50);
    rep.check("el.click() on <label> toggles control", js_str(app, "document.getElementById('hack').checked") == "true" && height(app, "#hack-menu") == 50.0, log(app));
    js_str(app, "document.getElementById('sum').click()");
    settle(app, 50);
    rep.check("el.click() on <summary> toggles details", js_str(app, "document.getElementById('det').open") == "false", String::new());
    let r = js_str(app, "(() => { let c; const b = document.getElementById('seq'); b.addEventListener('click', e => c = e.constructor.name + ':' + e.isTrusted + ':' + e.bubbles, { once: true }); b.click(); return c; })()");
    rep.check("el.click() dispatches an untrusted bubbling MouseEvent", r == "MouseEvent:false:true", r);

    step(app, rep, "dialog showModal", "#dlg-btn", "document.getElementById('dlg').open");
    let d = query(app, "#dlg").and_then(|id| doc(app).get_client_bounding_rect(id));
    let centred = d.is_some_and(|r| r.height > 0.0 && (r.x + r.width / 2.0 - app.w as f64 / 2.0).abs() < 4.0);
    rep.check("modal dialog rendered centred in the viewport", centred, format!("{d:?}"));
    step(app, rep, "dialog close button", "#dlg-close", "!document.getElementById('dlg').open && __log.includes('dlg-close')");

    step(app, rep, "popovertarget opens popover", "#pop-btn", "document.getElementById('pop').matches(':popover-open')");
    rep.check("popover rendered", height(app, "#pop") == 40.0, format!("h {}", height(app, "#pop")));
    js_str(app, "document.getElementById('pop').hidePopover()");
    settle(app, 50);
    rep.check("hidePopover hides it", height(app, "#pop") == 0.0, format!("h {}", height(app, "#pop")));

    // Hit testing.
    step(app, rep, "hit test: transformed element", "#tx", "__log.includes('hit:tx')");
    clear(app);
    let zr = query(app, "#zhigh").and_then(|id| doc(app).get_client_bounding_rect(id)).map_or((0.0, 0.0), |r| (r.x, r.y + r.height / 2.0));
    let (zx, zy) = ((zr.0 + 25.0) as f32, zr.1 as f32 + CHROME_H as f32);
    let none = crate::input::Mods::default();
    app.pointer_move(zx, zy, none);
    app.pointer_down(zx, zy, 0, none);
    app.pointer_up(zx, zy, 0, none);
    settle(app, 50);
    rep.check("hit test: higher z-index wins on overlap", log(app).contains("hit:zhigh"), log(app));
    step(app, rep, "hit test: pointer-events:none passes through", "#pe-over", "__log.includes('hit:pe-under')");
    let ok = js_str(app, "(() => { const r = document.getElementById('zhigh').getBoundingClientRect(); const e = document.elementFromPoint(r.left + r.width - 5, r.top + 5); return e && e.id; })()");
    rep.check("document.elementFromPoint", ok == "zhigh", ok);

    clear(app);
    js_str(app, "document.getElementById('far').scrollIntoView()");
    settle(app, 50);
    let y = js_str(app, "Math.round(document.getElementById('far').getBoundingClientRect().top)");
    rep.check("scrollIntoView scrolls the viewport", y == "0", format!("top {y}"));
    step(app, rep, "hit test: position:fixed after scrolling", "#fixedbtn", "__log.includes('hit:fixedbtn')");
}

/// Live sites: (name, url, viewport width, [(click selector, check expression)]).
type Site = (&'static str, &'static str, usize, &'static [(&'static str, &'static str)]);
const SITES: &[Site] = &[
    (
        "wikipedia main menu",
        "https://en.wikipedia.org/wiki/Hibernation_(computing)",
        1100,
        &[("#vector-main-menu-dropdown-checkbox", "document.getElementById('vector-main-menu-dropdown-checkbox').checked && document.querySelector('#vector-main-menu-dropdown .vector-dropdown-content').getBoundingClientRect().height > 50")],
    ),
    (
        "wikipedia appearance",
        "https://en.wikipedia.org/wiki/Hibernation_(computing)",
        1000,
        &[("#vector-appearance-dropdown-checkbox", "document.querySelector('#vector-appearance-dropdown .vector-dropdown-content').getBoundingClientRect().height > 50")],
    ),
    (
        "wikipedia language menu",
        "https://en.wikipedia.org/wiki/Hibernation_(computing)",
        1100,
        &[("#p-lang-btn-checkbox", "document.getElementById('p-lang-btn-checkbox').checked && document.querySelector('#p-lang-btn .vector-dropdown-content').getBoundingClientRect().height > 30")],
    ),
    (
        "wikipedia TOC toggle",
        "https://en.wikipedia.org/wiki/Hibernation_(computing)",
        1100,
        &[(".vector-toc-toggle", "document.querySelector('.vector-toc-toggle').getAttribute('aria-expanded') !== null && document.querySelector('#toc-Uses .vector-toc-list, .vector-toc-level-1-active') !== null")],
    ),
    (
        "mobile wikipedia section",
        "https://en.m.wikipedia.org/wiki/Hibernation_(computing)",
        420,
        &[(".section-heading", "document.querySelector('.section-heading').classList.contains('open-block')")],
    ),
    (
        "github header menu",
        "https://github.com/rust-lang/rust",
        1100,
        &[("summary[aria-label], details.details-overlay > summary, button[aria-label='Open global navigation menu']", "!!document.querySelector('details[open], [role=dialog]:not([hidden]), .Overlay--visible, dialog[open]')")],
    ),
    (
        "github code button",
        "https://github.com/rust-lang/rust",
        1100,
        &[("button[data-variant=primary], get-repo summary, button.btn-primary", "!!document.querySelector('details[open], [role=dialog], .Overlay, dialog[open], [data-component=AnchoredOverlay]')")],
    ),
    (
        "youtube guide button",
        "https://www.youtube.com/",
        1100,
        &[("#guide-button button, yt-icon-button#guide-button, #guide-button", "(() => { const d = document.querySelector('tp-yt-app-drawer#guide'); const a = document.querySelector('ytd-app'); return !!((d && d.hasAttribute('opened')) || (a && a.hasAttribute('guide-persistent-and-visible'))); })()")],
    ),
];

fn live(app: &mut App, rep: &mut Report, only: Option<&str>) {
    let png_dir = std::env::var("CLICKS_PNG").ok();
    for (i, &(name, url, w, steps)) in SITES.iter().enumerate() {
        if only.is_some_and(|o| !name.contains(o)) {
            continue;
        }
        let (w0, h0) = (app.w, app.h);
        app.w = w;
        load(app, url, 30, 3000);
        if let Some(dir) = &png_dir {
            png(app, &format!("{dir}/{i}-before.png"));
        }
        for &(sel, check) in steps {
            let hit = click(app, sel);
            settle(app, 700);
            let ok = js_str(app, check) == "true";
            rep.check(&format!("live {name}"), ok && hit.is_ok(), format!("[{}]", hit.unwrap_or_else(|e| e)));
        }
        if let Some(dir) = &png_dir {
            png(app, &format!("{dir}/{i}-after.png"));
        }
        let n = app.tabs.len();
        app.close_tab(n - 1);
        app.w = w0;
        app.h = h0;
    }
}

pub fn run(app: &mut App) -> bool {
    crate::input::use_fake_clipboard();
    let args: Vec<String> = std::env::args().collect();
    let only = args.iter().position(|a| a == "--clicks-only").and_then(|i| args.get(i + 1)).map(String::as_str);
    let mut rep = Report { fails: 0, total: 0 };
    if only.is_none() {
        fixture(app, &mut rep);
    }
    if args.iter().any(|a| a == "--clicks-live") {
        live(app, &mut rep, only);
    }
    println!("clicks: {}/{} passed", rep.total - rep.fails, rep.total);
    rep.fails == 0
}
