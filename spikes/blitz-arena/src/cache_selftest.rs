//! `browser --selftest --cache`: the HTTP cache (net/cache.rs) and the back/forward cache
//! (bfcache.rs) through the real engine against a loopback server that logs what reaches
//! it: document caching and revalidation, reload (document revalidated, sub-resources from
//! the cache), hard reload (everything from the network), page fetch() cache modes,
//! stale-while-revalidate, Vary, then back/forward: a kept page comes back with its JS state,
//! typed input and scroll, pagehide/pageshow with persisted = true and no request; pages
//! with an unload listener or an open BroadcastChannel are loaded again instead.

use crate::engine::App;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Requests the server saw: "path|if-none-match|cache-control|pragma".
static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

const SUB: &str = "window.__sub = (window.__sub || 0) + 1;";

const KEPT: &str = r#"<!doctype html><title>kept</title><input id=t><div style="height:3000px">tall</div>
<script src=/sub.js></script><script>
window.__state = Math.random();
window.__ev = [];
addEventListener('pagehide', (e) => __ev.push('pagehide:' + e.persisted));
addEventListener('pageshow', (e) => __ev.push('pageshow:' + e.persisted));
</script>"#;

fn route(path: &str, inm: Option<&str>) -> (u16, Vec<(&'static str, String)>, Vec<u8>) {
    let p = path.split('?').next().unwrap_or(path);
    let etag = format!("\"{}\"", p.len());
    let (cc, ty, body): (&str, &str, String) = match p {
        "/page" => ("no-cache", "text/html", "<!doctype html><title>page</title><p>page<script src=/sub.js></script>".into()),
        "/kept" => ("no-cache", "text/html", KEPT.into()),
        "/unload" => ("no-cache", "text/html", "<!doctype html><title>unload</title><script>window.__state = Math.random(); addEventListener('unload', () => {});</script>".into()),
        "/bc" => ("no-cache", "text/html", "<!doctype html><title>bc</title><script>window.__state = Math.random(); window.__bc = new BroadcastChannel('x');</script>".into()),
        "/sub.js" => ("max-age=3600", "text/javascript", SUB.into()),
        "/fresh.txt" => ("max-age=3600", "text/plain", "fresh".into()),
        "/stale.txt" => ("max-age=0", "text/plain", "stale".into()),
        "/swr.txt" => ("max-age=0, stale-while-revalidate=60", "text/plain", "swr".into()),
        "/vary" => ("max-age=3600", "text/plain", "vary".into()),
        "/log" => ("no-store", "text/plain", LOG.lock().unwrap().join("\n")),
        _ => return (404, Vec::new(), Vec::new()),
    };
    let mut h = vec![("content-type", ty.to_string()), ("cache-control", cc.to_string())];
    if p != "/log" {
        h.push(("etag", etag.clone()));
    }
    if p == "/vary" {
        h.push(("vary", "x-v".into()));
    }
    if inm == Some(etag.as_str()) {
        return (304, h, Vec::new());
    }
    (200, h, body.into_bytes())
}

fn serve(l: TcpListener) {
    for s in l.incoming().flatten() {
        std::thread::spawn(move || handle(s));
    }
}

fn handle(mut s: TcpStream) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let head = String::from_utf8_lossy(&buf).into_owned();
    let mut lines = head.lines();
    let path = lines.next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("/").to_string();
    let hdr = |name: &str| head.lines().skip(1).find_map(|l| l.split_once(':').filter(|(k, _)| k.trim().eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_string()));
    let inm = hdr("if-none-match");
    if !path.starts_with("/log") {
        let line = format!("{path}|{}|{}|{}", inm.clone().unwrap_or_default(), hdr("cache-control").unwrap_or_default(), hdr("pragma").unwrap_or_default());
        LOG.lock().unwrap().push(line);
    }
    let (code, headers, body) = route(&path, inm.as_deref());
    let mut out = format!("HTTP/1.1 {code} X\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
    for (k, v) in headers {
        out += &format!("{k}: {v}\r\n");
    }
    out += "\r\n";
    let _ = s.write_all(out.as_bytes());
    let _ = s.write_all(&body);
}

/// The requests logged since `from` whose path starts with `p`.
fn seen(from: usize, p: &str) -> Vec<String> {
    LOG.lock().unwrap()[from..].iter().filter(|l| l.starts_with(p)).cloned().collect()
}

fn mark() -> usize {
    LOG.lock().unwrap().len()
}

fn pump(app: &mut App, ms: u64) {
    let t0 = Instant::now();
    let mut buf = vec![0u32; app.w * app.h];
    while t0.elapsed() < Duration::from_millis(ms) {
        app.pump_network();
        app.tick_js();
        if app.content_dirty {
            app.render_content(&mut buf);
            app.content_dirty = false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Pump until tab 0 shows a committed, painted-ready document with nothing in flight.
fn settle(app: &mut App) -> bool {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(15) {
        pump(app, 20);
        let t = &app.tabs[0];
        if t.doc_req.is_none() && t.pending == 0 && t.load.gate.is_none() && t.root().is_some_and(|r| !r.js.busy()) {
            pump(app, 60); // the released previous page is hibernated on the next frame
            return true;
        }
    }
    false
}

/// `String(expr)` in tab 0's page (through document.title).
fn eval(app: &mut App, expr: &str) -> String {
    let tab = &app.tabs[0];
    let (Some(a), Some(r)) = (tab.arena(), tab.root()) else { return "<no tab>".into() };
    if !r.js.has_ctx() {
        return "<no js>".into();
    }
    let ctx = r.js.ctx as *mut crate::js::Context;
    let code = format!("try {{ document.title = 'R:' + String({expr}); }} catch (e) {{ document.title = 'R:ERR ' + e; }}");
    a.enter(|| crate::js::eval(ctx, &code, "cache-selftest"));
    let doc = &app.tabs[0].root().unwrap().doc;
    let t = doc.query_selector("title").ok().flatten().and_then(|n| doc.get_node(n)).map(|n| n.text_content()).unwrap_or_default();
    t.strip_prefix("R:").unwrap_or(&t).to_string()
}

/// Start an async expression in the page; `await_eval` reads its result.
fn start(app: &mut App, name: &str, promise: &str) {
    eval(app, &format!("(window.{name} = 'pending', ({promise}).then((v) => {{ window.{name} = v; }}, (e) => {{ window.{name} = 'ERR ' + e.name; }}), 1)"));
}

fn await_eval(app: &mut App, name: &str) -> String {
    let t0 = Instant::now();
    loop {
        pump(app, 20);
        let v = eval(app, &format!("window.{name}"));
        if v != "pending" || t0.elapsed() > Duration::from_secs(10) {
            return v;
        }
    }
}

struct Checks(u32, u32);
impl Checks {
    fn check(&mut self, name: &str, ok: bool, detail: impl AsRef<str>) {
        let d: String = detail.as_ref().chars().take(300).collect();
        println!("  {} {name} {}", if ok { "PASS" } else { "FAIL" }, d.replace('\n', "\\n"));
        if ok { self.0 += 1 } else { self.1 += 1 }
    }
}

pub fn run(app: &mut App) -> bool {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let base = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
    std::thread::spawn(move || serve(l));
    app.tick_js(); // first frame: profile store and HTTP cache folder
    let mut c = Checks(0, 0);
    println!("cache selftest against {base}");

    // 1. Documents are cached and revalidated; fresh sub-resources are not requested again.
    app.new_tab(&format!("{base}/page"));
    app.active = 0;
    c.check("page loads", settle(app), app.tabs[0].url());
    let m = mark();
    app.load(0, format!("{base}/kept"), true);
    settle(app);
    app.load(0, format!("{base}/page"), true);
    settle(app);
    let (doc, sub) = (seen(m, "/page"), seen(m, "/sub.js"));
    c.check("revisit: no-cache document revalidated (If-None-Match), fresh script not requested", doc.len() == 1 && doc[0].contains("|\"5\"|") && sub.is_empty(), format!("{doc:?} {sub:?}"));

    // 2. Reload: the document revalidated with max-age=0, sub-resources from the cache.
    let m = mark();
    app.reload(0);
    settle(app);
    let (doc, sub) = (seen(m, "/page"), seen(m, "/sub.js"));
    c.check("reload: document revalidated with Cache-Control: max-age=0, script from cache", doc.len() == 1 && doc[0].contains("|\"5\"|max-age=0|") && sub.is_empty(), format!("{doc:?} {sub:?}"));

    // 3. Hard reload: everything from the network, no validators, no-cache headers.
    let m = mark();
    app.reload_hard(0);
    settle(app);
    let (doc, sub) = (seen(m, "/page"), seen(m, "/sub.js"));
    let plain = |v: &Vec<String>| v.len() == 1 && v[0].ends_with("||no-cache|no-cache");
    c.check("hard reload: document and script from the network with Pragma/Cache-Control no-cache", plain(&doc) && plain(&sub), format!("{doc:?} {sub:?}"));
    c.check("hard reload page ran its script", eval(app, "window.__sub") == "1", eval(app, "window.__sub"));

    // 4. Page fetch() cache modes (Fetch "HTTP-network-or-cache fetch").
    let modes: [(&str, &str, &str); 8] = [
        ("default (fresh)", "/fresh.txt", "default"),
        ("default (fresh, again)", "/fresh.txt", "default"),
        ("no-store", "/fresh.txt", "no-store"),
        ("reload", "/fresh.txt", "reload"),
        ("no-cache", "/fresh.txt", "no-cache"),
        ("force-cache (stale entry)", "/stale.txt", "force-cache"),
        ("only-if-cached", "/fresh.txt", "only-if-cached"),
        ("only-if-cached (miss)", "/missing.txt", "only-if-cached"),
    ];
    // Prime the stale entry.
    start(app, "__p", "fetch('/stale.txt').then((r) => r.text())");
    await_eval(app, "__p");
    let want = ["/fresh.txt|||", "", "/fresh.txt||no-cache|no-cache", "/fresh.txt||no-cache|no-cache", "/fresh.txt|\"10\"|max-age=0|", "", "", ""];
    for ((name, path, mode), want) in modes.iter().zip(want) {
        let m = mark();
        start(app, "__r", &format!("fetch('{path}', {{ cache: '{mode}', mode: 'same-origin' }}).then((r) => r.text())"));
        let r = await_eval(app, "__r");
        let got = seen(m, path).join(",");
        let body_ok = if path.contains("missing") { r == "ERR TypeError" } else { r == path[1..path.len() - 4] };
        c.check(&format!("fetch cache '{name}'"), got == want && body_ok, format!("server saw [{got}], body {r}"));
    }

    // 5. stale-while-revalidate: served at once, refreshed in the background.
    start(app, "__s", "fetch('/swr.txt').then((r) => r.text())");
    await_eval(app, "__s");
    let m = mark();
    start(app, "__s", "fetch('/swr.txt').then((r) => r.text())");
    let r = await_eval(app, "__s");
    pump(app, 300);
    let got = seen(m, "/swr.txt");
    c.check("stale-while-revalidate: cached body, one background revalidation", r == "swr" && got.len() == 1 && got[0].contains("max-age=0"), format!("{r} {got:?}"));

    // 6. Vary: the stored variant answers only requests with the same header values.
    let fetch_v = |v: &str| format!("fetch('/vary', {{ headers: {{ 'x-v': '{v}' }} }}).then((r) => r.text())");
    let m = mark();
    for v in ["a", "a", "b"] {
        start(app, "__v", &fetch_v(v));
        await_eval(app, "__v");
    }
    c.check("Vary: same value from cache, other value from the network", seen(m, "/vary").len() == 2, format!("{:?}", seen(m, "/vary")));

    // 7. Back/forward cache.
    app.load(0, format!("{base}/kept"), true);
    settle(app);
    eval(app, "(document.getElementById('t').value = 'typed', window.scrollTo(0, 500), 1)");
    pump(app, 50);
    let state = eval(app, "window.__state");
    let scroll = app.tabs[0].root().map_or(0.0, |r| r.scroll);
    app.load(0, format!("{base}/page"), true);
    settle(app);
    let m = mark();
    let t0 = Instant::now();
    app.go(0, -1);
    let restore_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let restored = app.tabs[0].doc_req.is_none() && app.tabs[0].note.contains("back/forward cache");
    c.check("back: page revived from the bfcache, no request", restored && seen(m, "/kept").is_empty(), format!("{} in {restore_ms:.1} ms", app.tabs[0].note));
    pump(app, 50);
    c.check("back: JS state, typed input and scroll kept", eval(app, "window.__state") == state && eval(app, "document.getElementById('t').value") == "typed" && app.tabs[0].root().is_some_and(|r| (r.scroll - scroll).abs() < 1.0), format!("state {} scroll {scroll}", eval(app, "window.__state")));
    let ev = eval(app, "__ev.join(',')");
    c.check("back: pagehide and pageshow with persisted = true", ev == "pageshow:false,pagehide:true,pageshow:true", &ev);
    let m = mark();
    app.go(0, 1);
    c.check("forward: the page left by back is revived too", app.tabs[0].note.contains("back/forward cache") && seen(m, "/page").is_empty(), app.tabs[0].note.clone());
    settle(app);

    // 8. Ineligible pages load again.
    // (Back/forward then takes the document from the HTTP cache: Fetch "force-cache".)
    for p in ["/unload", "/bc"] {
        app.load(0, format!("{base}{p}"), true);
        settle(app);
        let state = eval(app, "window.__state");
        app.load(0, format!("{base}/page"), true);
        settle(app);
        let m = mark();
        app.go(0, -1);
        settle(app);
        let now = eval(app, "window.__state");
        c.check(&format!("{p}: not kept, a new document from the HTTP cache"), !app.tabs[0].note.contains("back/forward cache") && now != state && now != "undefined" && seen(m, p).is_empty(), format!("{} {state} -> {now} {:?}", app.tabs[0].note, seen(m, p)));
    }

    // 9. Closing the tab drops its kept pages (snapshots deleted).
    let snaps = || std::fs::read_dir(&app.dir).map(|d| d.flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".snap")).count()).unwrap_or(0);
    let before = snaps();
    app.new_tab("about:blank");
    app.close_tab(0);
    pump(app, 50);
    let after = std::fs::read_dir(&app.dir).map(|d| d.flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".snap")).count()).unwrap_or(0);
    c.check("closing the tab deletes its bfcache snapshots", after < before, format!("{before} -> {after}"));

    println!("cache selftest: {} passed, {} failed", c.0, c.1);
    c.1 == 0
}
