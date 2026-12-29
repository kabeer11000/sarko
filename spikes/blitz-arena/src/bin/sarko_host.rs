//! sarko-host: the content-host process an embedder (Panes) spawns. It speaks the embedding
//! protocol (tasks/embed-protocol.md) on stdin/stdout and shows each view in a child window
//! of an HWND the embedder passes in.
//!
//!   sarko-host [--profile NAME] [--data-dir DIR] [--idle-secs N] [--proxy URL] [--gpu]
//!                                                                   protocol on stdio
//!                                                                   (--gpu: GPU raster)
//!       [--remote-debugging-port N]                                 + CDP for the views (src/devtools)
//!   sarko-host --selftest                                           in-process protocol test
//!   sarko-host --selftest-canvas [--data-dir DIR]                   canvas-host API test
//!                                                                   (host_parts/canvas.rs)
//!   sarko-host --test-parent [--hidden]                             a stand-in embedder window:
//!       prints {"hwnd":N} on stdout, lives until stdin closes (used by embed-js/test.mjs)

use blitz_arena::arena;
use blitz_arena::embed::protocol::{read_frame, write_frame};
use blitz_arena::embed::{win, Host};
use serde_json::{json, Value};
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[path = "host_parts/v3.rs"]
mod v3;
#[path = "host_parts/canvas.rs"]
mod canvas;

#[global_allocator]
static GLOBAL: arena::Router = arena::Router;

fn main() {
    blitz_arena::logging::init(None, true); // stderr only (src/logging)
    // SpiderMonkey runs here: page thread on the pinned stack, never return from main
    // (common::on_page_thread, js_sm/hooks).
    std::process::exit(if blitz_arena::common::on_page_thread(run) { 0 } else { 101 })
}

fn run() {
    let args: Vec<String> = std::env::args().collect();
    let has = |f: &str| args.iter().any(|a| a == f);
    let opt = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
    win::dpi_aware();
    blitz_arena::common::report_screen();
    if has("--test-parent") {
        return test_parent(!has("--hidden"));
    }
    let profile = opt("--profile").unwrap_or_else(|| "default".into());
    if profile.is_empty() || !profile.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        log::error!(target: "host", "bad profile name '{profile}' (letters, digits, - and _)");
        std::process::exit(2);
    }
    let dir = opt("--data-dir").map(PathBuf::from).unwrap_or_else(|| {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("share")))
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("sarko-host").join(&profile)
    });
    let idle = Duration::from_secs(opt("--idle-secs").and_then(|v| v.parse().ok()).unwrap_or(60));
    if let Some(p) = opt("--proxy") {
        if let Err(e) = blitz_arena::net::set_proxy(Some(&p)) {
            log::error!(target: "host", "{e}");
            std::process::exit(2);
        }
    }
    if let Some(d) = opt("--selftest-canvas-child") {
        std::process::exit(if canvas::child(PathBuf::from(d)) { 0 } else { 1 });
    }
    if has("--selftest-canvas") {
        let dir = opt("--data-dir").map(PathBuf::from).unwrap_or_else(|| std::env::temp_dir().join(format!("sarko-canvas-selftest-{}", std::process::id())));
        let ok = canvas::selftest(dir.clone());
        let _ = std::fs::remove_dir_all(&dir);
        std::process::exit(if ok { 0 } else { 1 });
    }
    if has("--selftest") {
        let dir = std::env::temp_dir().join(format!("sarko-host-selftest-{}", std::process::id()));
        let ok = selftest(dir.clone());
        let ok = v3::restart(&dir.join("restart")) && ok;
        let _ = std::fs::remove_dir_all(&dir);
        std::process::exit(if ok { 0 } else { 1 });
    }
    serve(dir, profile, idle, has("--gpu"));
}

/// Take over the real stdout for protocol frames and point the process's stdout at stderr,
/// so a stray println! in any dependency cannot corrupt the frame stream.
#[cfg(unix)]
fn protocol_stdout() -> BufWriter<std::fs::File> {
    use std::os::fd::FromRawFd;
    // Safety: duplicates of our own standard descriptors.
    unsafe {
        let out = libc::dup(1);
        libc::dup2(2, 1);
        BufWriter::new(std::fs::File::from_raw_fd(out))
    }
}

#[cfg(windows)]
fn protocol_stdout() -> BufWriter<std::fs::File> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::System::Console::{GetStdHandle, SetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
    unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        SetStdHandle(STD_OUTPUT_HANDLE, GetStdHandle(STD_ERROR_HANDLE));
        BufWriter::new(std::fs::File::from_raw_handle(out as _))
    }
}

/// Read frames on a thread; each one wakes the main thread's message wait. None = EOF.
fn stdin_frames() -> mpsc::Receiver<Option<Vec<u8>>> {
    let (tx, rx) = mpsc::channel();
    let main = win::thread_id();
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        loop {
            let f = read_frame(&mut stdin).unwrap_or_else(|e| {
                log::error!(target: "host", "stdin: {e}");
                None
            });
            let end = f.is_none();
            let _ = tx.send(f);
            win::wake(main);
            if end {
                break;
            }
        }
    });
    rx
}

static MAIN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn serve(dir: PathBuf, profile: String, idle: Duration, gpu: bool) {
    let mut out = protocol_stdout();
    let mut host = match Host::new(dir, profile, idle, gpu) {
        Ok(h) => h,
        Err(e) => {
            log::error!(target: "host", "{e}");
            std::process::exit(2);
        }
    };
    send(&mut out, &host.hello());
    let rx = stdin_frames();
    // CDP for the views (src/devtools): its server threads wake this thread's message wait.
    MAIN.store(win::thread_id(), std::sync::atomic::Ordering::Relaxed);
    let mut devtools = blitz_arena::devtools::port_arg().and_then(|port| {
        blitz_arena::devtools::Devtools::start(&mut host.eng.app, port, false, true, || win::wake(MAIN.load(std::sync::atomic::Ordering::Relaxed))).map_err(|e| log::error!(target: "host", "{e}")).ok()
    });
    loop {
        win::pump();
        if let Some(d) = devtools.as_mut() {
            d.pump(&mut host.eng.app);
        }
        while let Ok(frame) = rx.try_recv() {
            let Some(frame) = frame else {
                host.quit = true;
                break;
            };
            let resp = host.handle(&frame);
            // Events a request caused are written before its response.
            for e in host.take_events() {
                send(&mut out, &e);
            }
            for r in resp.into_iter().chain(host.take_responses()) {
                send(&mut out, &r);
            }
        }
        if host.quit {
            break;
        }
        host.tick();
        for e in host.take_events() {
            send(&mut out, &e);
        }
        for r in host.take_responses() {
            send(&mut out, &r);
        }
        win::wait(if host.busy() { 15 } else { 250 });
    }
    host.shutdown();
    for r in host.take_responses() {
        send(&mut out, &r);
    }
    let _ = out.flush();
    std::process::exit(0);
}

fn send(out: &mut BufWriter<std::fs::File>, msg: &impl serde::Serialize) {
    if write_frame(out, msg).is_err() {
        std::process::exit(0); // embedder gone
    }
}

fn test_parent(show: bool) {
    let hwnd = win::create_test_parent(1240, 760, show);
    println!("{{\"hwnd\":{hwnd}}}");
    let _ = std::io::stdout().flush();
    let rx = {
        let (tx, rx) = mpsc::channel::<()>();
        let main = win::thread_id();
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
            let _ = tx.send(());
            win::wake(main);
        });
        rx
    };
    while win::pump() && rx.try_recv().is_err() {
        win::wait(200);
    }
}

// ---------------------------------------------------------------------------------------
// --selftest: the whole protocol in-process, against a hidden stand-in parent window.

pub(crate) struct T {
    host: Host,
    id: u64,
    events: Vec<Value>,
    /// Responses that arrived after their request returned (awaited promises).
    late: Vec<Value>,
    failures: usize,
}

impl T {
    /// Send a request; returns its id and the response if it was answered at once.
    fn send(&mut self, mut req: Value) -> (u64, Option<Value>) {
        self.id += 1;
        req["id"] = json!(self.id);
        let resp = self.host.handle(&serde_json::to_vec(&req).unwrap());
        self.drain();
        (self.id, resp.map(|r| serde_json::to_value(&r).unwrap()))
    }
    /// Tick until the (deferred) response to `id` arrives.
    fn response(&mut self, id: u64) -> Value {
        let t0 = Instant::now();
        loop {
            if let Some(k) = self.late.iter().position(|r| r["id"] == json!(id)) {
                return self.late.remove(k);
            }
            if t0.elapsed() > Duration::from_secs(20) {
                return json!({ "id": id, "ok": false, "error": "no response within 20 s" });
            }
            self.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    fn raw(&mut self, req: Value) -> Value {
        let (id, resp) = self.send(req);
        let resp = resp.unwrap_or_else(|| self.response(id));
        assert_eq!(resp["id"], json!(id));
        resp
    }
    fn call(&mut self, method: &str, params: Value) -> Value {
        let r = self.raw(json!({ "method": method, "params": params }));
        if r["ok"] != json!(true) {
            self.check(false, &format!("{method} failed: {}", r["error"]));
        }
        r["result"].clone()
    }
    fn drain(&mut self) {
        for e in self.host.take_events() {
            self.events.push(serde_json::to_value(&e).unwrap());
        }
        for r in self.host.take_responses() {
            self.late.push(serde_json::to_value(&r).unwrap());
        }
    }
    /// Tick until an event of `kind` (for `view`, if given) arrives that was not seen before
    /// index `from`; returns it.
    fn wait_event(&mut self, kind: &str, view: Option<&str>, from: usize) -> Option<Value> {
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(20) {
            if let Some(e) = self.events[from.min(self.events.len())..].iter().find(|e| e["event"] == kind && view.is_none_or(|v| e["view"] == v)) {
                return Some(e.clone());
            }
            self.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
        None
    }
    /// execute_javascript, returning the value (or the error as {"error": ...}).
    fn js(&mut self, view: &str, code: &str) -> Value {
        let r = self.raw(json!({ "method": "execute_javascript", "params": { "view": view, "code": code } }));
        if r["ok"] == true { r["result"]["value"].clone() } else { json!({ "error": r["error"] }) }
    }
    fn tick(&mut self) {
        win::pump();
        self.host.tick();
        self.drain();
    }
    fn check(&mut self, ok: bool, what: &str) {
        println!("  [{}] {what}", if ok { "ok" } else { "FAIL" });
        if !ok {
            self.failures += 1;
        }
    }
    fn state(&mut self, view: &str) -> Value {
        self.call("get_state", json!({ "view": view }))["views"][0].clone()
    }
    fn wait_loaded(&mut self, views: &[&str]) {
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(20) {
            self.tick();
            if views.iter().all(|v| self.host.views.iter().any(|w| w.id == *v) && self.host.state(self.host.views.iter().position(|w| w.id == *v).unwrap()).is_some_and(|s| !s.loading)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.check(false, "pages loaded within 20 s");
    }
    fn capture(&mut self, view: &str) -> String {
        self.call("capture_view", json!({ "view": view }))["png_base64"].as_str().unwrap_or("").to_string()
    }
    fn event(&self, kind: &str, view: &str) -> Option<Value> {
        self.events.iter().rev().find(|e| e["event"] == kind && e["view"] == view).cloned()
    }
}

fn selftest(dir: PathBuf) -> bool {
    println!("sarko-host selftest (data dir {})", dir.display());
    let page = dir.join("page.html");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        &page,
        "<!doctype html><title>Selftest page</title><body style='margin:0;font-family:sans-serif'>\
         <a href='https://example.com/' target='_blank' style='display:block;height:120px;background:#2457c5;color:white'>new window link</a>\
         <h1>Hibernation</h1><p>Every tab is one arena.</p><div style='height:3000px;background:linear-gradient(#fff,#c33)'></div></body>",
    )
    .unwrap();
    let page_url = format!("file:///{}", page.display().to_string().replace('\\', "/"));
    let parent = win::create_test_parent(1240, 760, false);
    let host = match Host::new(dir.clone(), "default".into(), Duration::from_secs(3600), false) {
        Ok(h) => h,
        Err(e) => {
            println!("  [FAIL] Host::new: {e}");
            return false;
        }
    };
    let mut t = T { host, id: 0, events: Vec::new(), late: Vec::new(), failures: 0 };
    let hello = serde_json::to_value(t.host.hello()).unwrap();
    t.check(hello["event"] == "hello" && hello["protocol"] == 3 && hello["features"].as_array().is_some_and(|f| !f.is_empty()), "hello event announces protocol 3 and its features");

    let r = t.raw(json!({ "method": "get_state" }));
    t.check(r["ok"] == false, "requests before the handshake are refused");
    let r = t.raw(json!({ "method": "hello", "params": { "protocol": 99 } }));
    t.check(r["ok"] == false, "unsupported protocol version is refused");
    let r = t.raw(json!({ "method": "hello", "params": { "protocol": 2 } }));
    t.check(r["ok"] == true && r["result"]["protocol"] == 2, "hello negotiates protocol 2");
    let r = t.raw(json!({ "method": "fly" }));
    t.check(r["ok"] == false && r["id"] == json!(t.id), "unknown method gets an error response with its id");
    let r = t.raw(json!({ "method": "create_view", "params": { "url": "about:blank", "parent_hwnd": 1, "rect": { "x": 0, "y": 0, "width": 9, "height": 9 } } }));
    t.check(r["ok"] == false, "create_view with an invalid parent_hwnd fails");

    let rect_a = json!({ "x": 0, "y": 0, "width": 600, "height": 700 });
    let rect_b = json!({ "x": 610, "y": 0, "width": 600, "height": 700 });
    let a = t.call("create_view", json!({ "url": "about:blitz", "parent_hwnd": parent, "rect": rect_a }))["view"].as_str().unwrap_or("").to_string();
    let b = t.call("create_view", json!({ "url": page_url, "parent_hwnd": parent, "rect": rect_b }))["view"].as_str().unwrap_or("").to_string();
    let t0 = Instant::now();
    t.wait_loaded(&[&a, &b]);
    println!("  two views loaded in {:.0} ms", t0.elapsed().as_secs_f64() * 1000.0);
    let sa = t.state(&a);
    let sb = t.state(&b);
    t.check(sa["title"] == "New tab" && sb["title"] == "Selftest page", &format!("titles: {} / {}", sa["title"], sb["title"]));
    t.check(t.event("view_state", &b).is_some(), "view_state events were emitted");
    let cap_a = t.capture(&a);
    let cap_b = t.capture(&b);
    t.check(!cap_a.is_empty() && !cap_b.is_empty() && cap_a != cap_b, &format!("captures: {} and {} base64 bytes", cap_a.len(), cap_b.len()));
    let file = dir.join("a.png");
    let r = t.call("capture_view", json!({ "view": a, "path": file.to_string_lossy() }));
    t.check(std::fs::metadata(&file).is_ok_and(|m| m.len() > 100), &format!("capture to file ({:.0} ms render)", r["render_ms"].as_f64().unwrap_or(-1.0)));

    // Explicit hibernate / revive.
    let r = t.call("hibernate_view", json!({ "view": a }));
    println!("  hibernated view a: {:.2} MB in {:.1} ms", r["bytes"].as_f64().unwrap_or(0.0) / 1048576.0, r["ms"].as_f64().unwrap_or(-1.0));
    let ok = t.state(&a)["hibernated"] == true && t.event("hibernated", &a).is_some();
    t.check(ok, "state and event report hibernation");
    let r = t.call("revive_view", json!({ "view": a }));
    println!("  revived view a in {:.3} ms", r["ms"].as_f64().unwrap_or(-1.0));
    let ok = t.capture(&a) == cap_a;
    t.check(ok, "view a pixels identical after revive");
    let r = t.raw(json!({ "method": "revive_view", "params": { "view": a } }));
    t.check(r["ok"] == false, "revive of a live view is an error");

    // Idle policy + automatic revive on show.
    t.call("set_visible", json!({ "view": b, "visible": false }));
    t.host.idle_after = Duration::ZERO;
    t.tick();
    t.host.idle_after = Duration::from_secs(3600);
    let ev = t.event("hibernated", &b);
    t.check(ev.as_ref().is_some_and(|e| e["reason"] == "idle"), "hidden idle view hibernated by the host policy");
    t.call("set_visible", json!({ "view": b, "visible": true }));
    let ev = t.event("revived", &b);
    let ok = ev.is_some() && t.state(&b)["hibernated"] == false;
    t.check(ok, &format!("showing it revived it ({:.3} ms)", ev.map_or(-1.0, |e| e["ms"].as_f64().unwrap_or(-1.0))));
    let ok = t.capture(&b) == cap_b;
    t.check(ok, "view b pixels identical after policy hibernate + revive");

    // Input path (synthetic, never through the OS): the window path for the hover, then
    // send_input for a click on the target=_blank link and a wheel.
    let hwnd_b = t.host.views.iter().find(|v| v.id == b).map_or(0, |v| v.hwnd);
    let ev = |kind: &str, x: f32, y: f32| blitz_arena::api::InputEvent { kind: kind.into(), x, y, ..Default::default() };
    t.host.on_input(win::Input::Event { hwnd: hwnd_b, ev: ev("mouse_move", 50.0, 50.0), vk: 0 });
    t.drain();
    t.check(t.event("link_hover", &b).is_some_and(|e| e["url"] == "https://example.com/"), "hover over a link reports link_hover (window input)");
    t.check(t.event("cursor_changed", &b).is_some_and(|e| e["cursor"] == "pointer"), "the pointer cursor over a link reports cursor_changed");
    t.call("send_input", json!({ "view": b, "event": { "type": "mouse_down", "x": 50, "y": 50 } }));
    t.call("send_input", json!({ "view": b, "event": { "type": "mouse_up", "x": 50, "y": 50 } }));
    t.check(t.event("navigation_requested", &b).is_some_and(|e| e["disposition"] == "foreground_tab"), "target=_blank click (send_input) reports navigation_requested");
    let ok = t.state(&b)["url"].as_str().is_some_and(|u| u.ends_with("page.html"));
    t.check(ok, "the view stays on its page");
    t.call("send_input", json!({ "view": b, "event": { "type": "wheel", "x": 50, "y": 300, "dy": 200 } }));
    t.tick();
    let ok = t.capture(&b) != cap_b;
    t.check(ok, "wheel scrolled view b");

    // History.
    t.js(&b, "window.kept = 7");
    t.call("navigate", json!({ "view": b, "url": "about:blitz" }));
    t.wait_loaded(&[&b]);
    let s = t.state(&b);
    t.check(s["url"] == "about:blitz" && s["can_go_back"] == true, "navigate pushes history");
    t.call("go_back", json!({ "view": b }));
    t.wait_loaded(&[&b]);
    let s = t.state(&b);
    t.check(s["title"] == "Selftest page" && s["can_go_forward"] == true, "go_back returns to the first page");
    let kept = t.js(&b, "window.kept");
    t.check(kept == json!(7), "go_back restores the kept page (JS state), and the page channel reaches it");
    // The kept page also comes back scrolled as it was left; the checks below start at the top.
    t.js(&b, "scrollTo(0, 0)");
    t.tick();

    // Geometry.
    t.call("set_rect", json!({ "view": a, "rect": { "x": 0, "y": 0, "width": 400, "height": 300 } }));
    let r = t.call("capture_view", json!({ "view": a }));
    t.check(r["width"] == 400 && r["height"] == 300, "set_rect resizes the capture");
    t.call("set_rect", json!({ "view": a, "rect": { "x": 0, "y": 0, "width": 400, "height": 300 }, "scale": 2.0 }));
    let r = t.call("capture_view", json!({ "view": a }));
    let ok = r["width"] == 400 && t.capture(&a) != cap_a;
    t.check(ok, "scale changes the rendering");

    selftest_v2(&mut t, parent, &dir, &b, &page_url);
    v3::run(&mut t, parent, &dir);

    t.call("close_view", json!({ "view": a }));
    let r = t.raw(json!({ "method": "get_state", "params": { "view": a } }));
    t.check(r["ok"] == false, "closed view is gone");
    t.call("close_view", json!({ "view": b }));
    t.call("shutdown", json!({}));
    t.check(t.host.quit, "shutdown sets quit");
    println!("selftest: {} failure(s)", t.failures);
    t.failures == 0
}

/// Answer every new protocol_request for the selftest's app:// site.
fn serve_app(t: &mut T, answered: &mut std::collections::HashSet<u64>) {
    let reqs: Vec<Value> = t.events.iter().filter(|e| e["event"] == "protocol_request" && !answered.contains(&e["id"].as_u64().unwrap_or(0))).cloned().collect();
    for e in reqs {
        let id = e["id"].as_u64().unwrap_or(0);
        answered.insert(id);
        let url = e["url"].as_str().unwrap_or("");
        let (status, mime, body) = match url.rsplit('/').next().unwrap_or("") {
            "index.html" => (200, "text/html", "<!doctype html><title>App page</title><link rel=stylesheet href=style.css><link rel=icon href=/i.png>\
                <meta name=theme-color content='#123456'><body><h1>App</h1><script>sarko.ipc.send('app', location.href)</script></body>"),
            "style.css" => (200, "text/css", "body { background: #123456; color: white }"),
            "file.zip" => (200, "application/zip", "PK-fake-zip"),
            _ => (404, "text/plain", "not found"),
        };
        t.call("protocol_response", json!({ "id": id, "status": status, "mime": mime, "body": body }));
    }
}

/// `t.check(..)` where the arguments use `t` too (t is a &mut here, so no two-phase borrow).
macro_rules! chk {
    ($t:ident, $ok:expr, $msg:expr) => {{
        let ok = $ok;
        let msg = $msg;
        $t.check(ok, msg)
    }};
}

/// Protocol v2: page control, preload + IPC, network control, lifecycle.
fn selftest_v2(t: &mut T, parent: isize, dir: &std::path::Path, b: &str, page_url: &str) {
    println!("  -- protocol v2");
    let rect = json!({ "x": 0, "y": 0, "width": 500, "height": 400 });

    // Page control on view b (the selftest page).
    chk!(t, t.js(b, "1 + 2") == json!(3), "execute_javascript returns the completion value");
    chk!(t, t.js(b, "document.title") == json!("Selftest page"), "execute_javascript reads the DOM");
    chk!(t, t.js(b, "({ a: [1, 'x'], b: null })") == json!({ "a": [1, "x"], "b": null }), "execute_javascript returns JSON objects");
    let e = t.js(b, "throw new Error('boom')");
    chk!(t, e["error"].as_str().is_some_and(|s| s.contains("boom")), &format!("execute_javascript reports exceptions ({})", e["error"]));
    let (id, now) = t.send(json!({ "method": "execute_javascript", "params": { "view": b, "code": "new Promise((r) => setTimeout(() => r(42), 30))" } }));
    let r = t.response(id);
    chk!(t, now.is_none() && r["result"]["value"] == 42, "execute_javascript awaits promises (deferred response)");

    let from = t.events.len();
    t.js(b, "console.log('hello console', 7); console.warn('careful'); console.error('bad')");
    t.tick();
    let msgs: Vec<(String, String)> = t.events[from..].iter().filter(|e| e["event"] == "console_message" && e["view"] == b).map(|e| (e["level"].as_str().unwrap_or("").into(), e["message"].as_str().unwrap_or("").into())).collect();
    chk!(t, msgs.contains(&("log".into(), "hello console 7".into())) && msgs.contains(&("warn".into(), "careful".into())) && msgs.contains(&("error".into(), "bad".into())), &format!("console_message events {msgs:?}"));

    let cap0 = t.capture(b);
    let key = t.call("insert_css", json!({ "view": b, "css": "body { background: #00ff00 !important }" }))["key"].as_str().unwrap_or("").to_string();
    let cap1 = t.capture(b);
    let removed = t.call("remove_css", json!({ "view": b, "key": key }))["removed"] == true;
    let cap2 = t.capture(b);
    chk!(t, cap1 != cap0 && removed, "insert_css changes the page, remove_css removes it");
    chk!(t, cap2 == cap0, "page pixels identical after remove_css");

    t.call("set_zoom", json!({ "view": b, "factor": 2.0 }));
    let zoomed = t.capture(b);
    let z = t.call("get_zoom", json!({ "view": b }))["factor"].clone();
    t.call("set_zoom", json!({ "view": b, "factor": 1.0 }));
    chk!(t, zoomed != cap0 && z == 2.0 && t.state(b)["zoom"] == 1.0, "set_zoom / get_zoom");

    let text = t.call("get_text", json!({ "view": b }))["text"].as_str().unwrap_or("").to_string();
    let html = t.call("get_html", json!({ "view": b }))["html"].as_str().unwrap_or("").to_string();
    chk!(t, text.contains("Every tab is one arena") && html.contains("Hibernation</h1>"), "get_text / get_html");
    let q = t.call("query_selector", json!({ "view": b, "selector": "h1" }));
    let h1 = &q["elements"][0];
    chk!(t, h1["tag"] == "h1" && h1["height"].as_f64().unwrap_or(0.0) > 0.0 && h1["y"].as_f64().unwrap_or(0.0) >= 120.0, &format!("query_selector h1: {h1}"));
    let q = t.call("query_selector", json!({ "view": b, "selector": "a, h1, p", "all": true }));
    chk!(t, q["elements"].as_array().map_or(0, |v| v.len()) == 3, "query_selector all");
    let r = t.raw(json!({ "method": "query_selector", "params": { "view": b, "selector": "##" } }));
    chk!(t, r["ok"] == false, "query_selector rejects an invalid selector");

    let f = t.call("find_in_page", json!({ "view": b, "text": "ARENA" }));
    let marks = t.call("query_selector", json!({ "view": b, "selector": "mark", "all": true }))["elements"].as_array().map_or(0, |v| v.len());
    chk!(t, f["matches"] == 1 && f["active_match_ordinal"] == 1 && marks == 1, &format!("find_in_page: {f}"));
    let f = t.call("find_in_page", json!({ "view": b, "text": "e" }));
    let f2 = t.call("find_in_page", json!({ "view": b, "text": "e" }));
    chk!(t, f["matches"].as_u64().unwrap_or(0) > 3 && f2["active_match_ordinal"] == 2, "find_in_page steps to the next match");
    t.call("stop_find_in_page", json!({ "view": b }));
    let text2 = t.call("get_text", json!({ "view": b }))["text"].as_str().unwrap_or("").to_string();
    let marks = t.call("query_selector", json!({ "view": b, "selector": "mark", "all": true }))["elements"].as_array().map_or(9, |v| v.len());
    chk!(t, text2 == text && marks == 0, "stop_find_in_page restores the text");

    let r = t.call("scroll_to", json!({ "view": b, "y": 500 }));
    let r2 = t.call("scroll_to", json!({ "view": b, "selector": "h1" }));
    chk!(t, r["scroll_y"] == 500.0 && r2["scroll_y"].as_f64().is_some_and(|y| y > 100.0 && y < 200.0), &format!("scroll_to y / selector ({} / {})", r["scroll_y"], r2["scroll_y"]));
    t.call("scroll_to", json!({ "view": b, "y": 0 }));

    let before = t.call("check_before_unload", json!({ "view": b }))["prevented"] == false;
    t.js(b, "addEventListener('beforeunload', (e) => e.preventDefault())");
    let after = t.call("check_before_unload", json!({ "view": b }))["prevented"] == true;
    chk!(t, before && after, "check_before_unload");

    let from = t.events.len();
    t.js(b, "open('https://example.org/x', '_blank')");
    let ev = t.wait_event("navigation_requested", Some(b), from);
    chk!(t, ev.is_some_and(|e| e["url"] == "https://example.org/x" && e["disposition"] == "foreground_tab"), "window.open reports navigation_requested");

    let from = t.events.len();
    t.js(b, "Notification.requestPermission().then((p) => { window.__perm = p })");
    let ev = t.wait_event("permission_request", Some(b), from);
    chk!(t, ev.as_ref().is_some_and(|e| e["permission"] == "notifications" && e["origin"] == "null"), &format!("permission_request event {:?}", ev.as_ref().map(|e| e.to_string())));
    t.call("permission_decision", json!({ "view": b, "id": ev.map_or(0, |e| e["id"].as_u64().unwrap_or(0)), "granted": true }));
    let p = t.js(b, "window.__perm");
    let from = t.events.len();
    t.js(b, "new Notification('Hi', { body: 'there' })");
    let n = t.wait_event("notification", Some(b), from);
    chk!(t, p == "granted" && n.is_some_and(|e| e["title"] == "Hi" && e["body"] == "there"), "permission_decision grants; notification event");

    let m = t.call("get_memory", json!({}));
    let vb = m["views"].as_array().and_then(|v| v.iter().find(|x| x["view"] == b).cloned()).unwrap_or_default();
    chk!(t, vb["arena_bytes"].as_u64().unwrap_or(0) > 0 && vb["js_heap_bytes"].as_u64().unwrap_or(0) > 0 && m["process"]["working_set_bytes"].as_u64().unwrap_or(0) > 0, &format!("get_memory: {vb}"));

    let from = t.events.len();
    t.js(b, "const t0 = Date.now(); while (Date.now() - t0 < 1100) {}");
    chk!(t, t.wait_event("unresponsive", Some(b), from).is_some(), "a 1.1 s script reports unresponsive");

    // Preload + IPC on a local page.
    let ipc_page = dir.join("ipc.html");
    std::fs::write(&ipc_page, "<!doctype html><title>IPC page</title><body><h1>IPC</h1>\
        <script>sarko.ipc.send('ready', 1, 'two'); throw new Error('page boom');</script></body>").unwrap();
    let ipc_url = format!("file:///{}", ipc_page.display().to_string().replace('\\', "/"));
    let preload = "const { ipcRenderer, contextBridge } = require('electron');\n\
        contextBridge.exposeInMainWorld('api', { ping: (x) => ipcRenderer.invoke('ping', x) });\n\
        ipcRenderer.on('hello', (e, a) => { document.title = 'got ' + a; });\n\
        window.preloadRan = true;";
    let from = t.events.len();
    let c = t.call("create_view", json!({ "url": ipc_url, "parent_hwnd": parent, "rect": rect, "preload": preload }))["view"].as_str().unwrap_or("").to_string();
    t.wait_loaded(&[&c]);
    let ready = t.wait_event("ipc_message", Some(&c), from);
    chk!(t, ready.is_some_and(|e| e["channel"] == "ready" && e["args"] == json!([1, "two"]) && e.get("invoke_id").is_none()), "page sarko.ipc.send reaches the embedder (ipc_message)");
    chk!(t, t.events[from..].iter().any(|e| e["event"] == "page_error" && e["view"] == c && e["message"].as_str().unwrap_or("").contains("page boom")), "uncaught page exception reports page_error");
    chk!(t, t.js(&c, "preloadRan") == true, "preload ran before page scripts");
    let from = t.events.len();
    let (id, _) = t.send(json!({ "method": "execute_javascript", "params": { "view": c, "code": "api.ping(5)" } }));
    let inv = t.wait_event("ipc_message", Some(&c), from);
    let invoke_id = inv.as_ref().and_then(|e| e["invoke_id"].as_u64()).unwrap_or(0);
    chk!(t, inv.is_some_and(|e| e["channel"] == "ping" && e["args"] == json!([5])) && invoke_id > 0, "ipcRenderer.invoke reaches the embedder with an invoke_id");
    t.call("ipc_reply", json!({ "view": c, "invoke_id": invoke_id, "value": { "pong": 10 } }));
    chk!(t, t.response(id)["result"]["value"] == json!({ "pong": 10 }), "ipc_reply resolves the page's invoke");
    let from = t.events.len();
    let (id, _) = t.send(json!({ "method": "execute_javascript", "params": { "view": c, "code": "api.ping(1)" } }));
    let invoke_id = t.wait_event("ipc_message", Some(&c), from).and_then(|e| e["invoke_id"].as_u64()).unwrap_or(0);
    t.call("ipc_reply", json!({ "view": c, "invoke_id": invoke_id, "ok": false, "error": "nope" }));
    chk!(t, t.response(id)["error"].as_str().is_some_and(|e| e.contains("nope")), "ipc_reply with ok:false rejects the invoke");
    t.call("ipc_send", json!({ "view": c, "channel": "hello", "args": ["world"] }));
    chk!(t, t.js(&c, "document.title") == "got world", "ipc_send reaches sarko.ipc.on listeners");

    // A remote (untrusted) page gets neither the preload nor the bridge.
    let from = t.events.len();
    let d = t.call("create_view", json!({ "url": "https://sarko-selftest.invalid/", "parent_hwnd": parent, "rect": rect, "preload": preload }))["view"].as_str().unwrap_or("").to_string();
    t.wait_loaded(&[&d]);
    chk!(t, t.events[from..].iter().any(|e| e["event"] == "load_failed" && e["view"] == d), "failed navigation reports load_failed");
    chk!(t, t.js(&d, "typeof sarko + ' ' + typeof api") == "undefined undefined", "remote page: no preload, no sarko.ipc");

    // Custom protocol: the embedder serves app:// (counts as a local origin).
    t.call("register_protocol", json!({ "scheme": "app" }));
    let mut answered = std::collections::HashSet::new();
    let from = t.events.len();
    let e = t.call("create_view", json!({ "url": "app://test/index.html", "parent_hwnd": parent, "rect": rect }))["view"].as_str().unwrap_or("").to_string();
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(20) {
        t.tick();
        serve_app(t, &mut answered);
        let s = t.state(&e);
        if s["loading"] == false && s["title"] == "App page" {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let s = t.state(&e);
    chk!(t, s["title"] == "App page" && answered.len() >= 2, &format!("protocol handler serves app:// ({} requests)", answered.len()));
    chk!(t, s["favicon"] == "app://test/i.png" && s["theme_color"] == "#123456", &format!("view_state favicon / theme_color ({} / {})", s["favicon"], s["theme_color"]));
    chk!(t, t.events[from..].iter().any(|ev| ev["event"] == "ipc_message" && ev["view"] == e && ev["channel"] == "app"), "custom-scheme page may use sarko.ipc");
    // A navigation to something that cannot be displayed becomes a download; the page stays.
    let from = t.events.len();
    t.call("navigate", json!({ "view": e, "url": "app://test/file.zip" }));
    let mut started = None;
    let t0 = Instant::now();
    while started.is_none() && t0.elapsed() < Duration::from_secs(20) {
        t.tick();
        serve_app(t, &mut answered);
        started = t.events[from..].iter().find(|ev| ev["event"] == "download_started").cloned();
    }
    let zip = dir.join("saved.zip");
    let did = started.as_ref().and_then(|s| s["id"].as_u64()).unwrap_or(0);
    t.call("download_decision", json!({ "id": did, "path": zip.to_string_lossy() }));
    let done = t.wait_event("download_done", None, from);
    let s = t.state(&e);
    chk!(t, started.is_some_and(|s| s["filename"] == "file.zip" && s["mime"] == "application/zip" && s["view"] == e), "non-displayable navigation reports download_started");
    chk!(t, done.is_some_and(|d| d["state"] == "completed") && std::fs::read(&zip).is_ok_and(|b| b == b"PK-fake-zip"), "download_decision saves the file (download_done completed)");
    chk!(t, s["url"] == "app://test/index.html" && s["loading"] == false && s["title"] == "App page", &format!("the view keeps its page after a download ({})", s["url"]));

    // download_url, then a cancelled one.
    let data = dir.join("data.bin");
    std::fs::write(&data, vec![7u8; 100_000]).unwrap();
    let data_url = format!("file:///{}", data.display().to_string().replace('\\', "/"));
    let from = t.events.len();
    t.call("download_url", json!({ "view": b, "url": data_url }));
    let st = t.wait_event("download_started", None, from);
    let saved = dir.join("data-copy.bin");
    t.call("download_decision", json!({ "id": st.as_ref().map_or(0, |s| s["id"].as_u64().unwrap_or(0)), "path": saved.to_string_lossy() }));
    let done = t.wait_event("download_done", None, from);
    chk!(t, st.is_some_and(|s| s["filename"] == "data.bin") && done.is_some_and(|d| d["state"] == "completed") && std::fs::metadata(&saved).is_ok_and(|m| m.len() == 100_000), "download_url downloads");
    let from = t.events.len();
    t.call("download_url", json!({ "url": data_url }));
    let st = t.wait_event("download_started", None, from);
    t.call("download_decision", json!({ "id": st.map_or(0, |s| s["id"].as_u64().unwrap_or(0)), "path": null }));
    chk!(t, t.wait_event("download_done", None, from).is_some_and(|d| d["state"] == "cancelled"), "download_decision with null path cancels");

    // Request filter: host-side block list, then interception round trips.
    let r = t.call("set_request_filter", json!({ "rules": ["||blocked.invalid^", "! comment", "example.org##.ad"] }));
    let from = t.events.len();
    t.call("navigate", json!({ "view": d, "url": "https://ads.blocked.invalid/x" }));
    let lf = t.wait_event("load_failed", Some(&d), from);
    chk!(t, r["rules"] == 1 && lf.is_some_and(|e| e["error"].as_str().unwrap_or("").contains("BLOCKED_BY_CLIENT")), "block rule fails the request without a round trip");
    t.call("set_request_filter", json!({ "intercept": true, "intercept_types": ["document"] }));
    let from = t.events.len();
    t.call("navigate", json!({ "view": d, "url": "https://intercept.invalid/a" }));
    let rq = t.wait_event("request", Some(&d), from);
    chk!(t, rq.as_ref().is_some_and(|e| e["resource_type"] == "document" && e["url"] == "https://intercept.invalid/a"), "intercepted request event");
    t.call("request_decision", json!({ "id": rq.map_or(0, |e| e["id"].as_u64().unwrap_or(0)), "action": "block" }));
    chk!(t, t.wait_event("load_failed", Some(&d), from).is_some(), "request_decision block");
    let from = t.events.len();
    t.call("navigate", json!({ "view": d, "url": "https://redirect.invalid/" }));
    let rq = t.wait_event("request", Some(&d), from);
    t.call("request_decision", json!({ "id": rq.map_or(0, |e| e["id"].as_u64().unwrap_or(0)), "action": "redirect", "url": page_url }));
    t.wait_loaded(&[&d]);
    chk!(t, t.state(&d)["title"] == "Selftest page", "request_decision redirect");
    t.call("set_request_filter", json!({}));

    // Profile network settings.
    t.call("set_cookie", json!({ "url": "https://example.com/", "cookie": "sid=abc; Max-Age=600" }));
    let ck = t.call("get_cookies", json!({ "url": "https://example.com/a" }));
    let sub = t.call("get_cookies", json!({ "url": "https://www.example.com/" }))["cookies"].as_array().map_or(9, |v| v.len());
    chk!(t, sub == 0 && ck["cookies"].as_array().is_some_and(|v| v.len() == 1 && v[0]["name"] == "sid" && v[0]["value"] == "abc"), "set_cookie / get_cookies (host-only)");
    let rm = t.call("remove_cookies", json!({}));
    chk!(t, rm["removed"] == 1 && t.call("get_cookies", json!({}))["cookies"].as_array().is_some_and(|v| v.is_empty()), "remove_cookies");
    let p = t.call("set_proxy", json!({ "proxy": "socks5h://127.0.0.1:9050" }));
    let bad = t.raw(json!({ "method": "set_proxy", "params": { "proxy": "ftp://nope:1" } }));
    t.call("set_proxy", json!({ "proxy": null }));
    chk!(t, p["proxy"] == "socks5h://127.0.0.1:9050" && bad["ok"] == false, "set_proxy accepts socks5h, rejects others");
    t.call("set_user_agent", json!({ "view": d, "user_agent": "SarkoTest/1.0" }));
    t.call("set_extra_headers", json!({ "headers": { "x-sarko": "1" } }));
    t.call("reload", json!({ "view": d }));
    t.wait_loaded(&[&d]);
    chk!(t, t.js(&d, "navigator.userAgent") == "SarkoTest/1.0", "set_user_agent (navigator.userAgent after reload)");
    t.call("set_extra_headers", json!({ "headers": {} }));

    // Hibernation policy; IPC to a hibernated page is delivered when it revives.
    t.call("set_hibernation", json!({ "view": c, "policy": "never" }));
    t.call("set_visible", json!({ "view": c, "visible": false }));
    t.host.idle_after = Duration::ZERO;
    t.tick();
    let pinned = t.state(&c)["hibernated"] == false && t.state(&c)["hibernation"] == "never";
    t.call("set_hibernation", json!({ "view": c, "policy": "auto" }));
    t.tick();
    t.host.idle_after = Duration::from_secs(3600);
    chk!(t, pinned && t.state(&c)["hibernated"] == true, "set_hibernation never pins a view; auto lets the policy hibernate it");
    t.call("ipc_send", json!({ "view": c, "channel": "hello", "args": ["later"] }));
    t.call("set_visible", json!({ "view": c, "visible": true }));
    chk!(t, t.js(&c, "document.title") == "got later", "ipc_send to a hibernated view is delivered on revive");

    for v in [c, d, e] {
        t.call("close_view", json!({ "view": v }));
    }
}
