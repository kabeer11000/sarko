//! sarko-host: the content-host process an embedder (Panes) spawns. It speaks the embedding
//! protocol (tasks/embed-protocol.md) on stdin/stdout and shows each view in a child window
//! of an HWND the embedder passes in.
//!
//!   sarko-host [--profile NAME] [--data-dir DIR] [--idle-secs N]   protocol on stdio
//!   sarko-host --selftest                                           in-process protocol test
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

#[global_allocator]
static GLOBAL: arena::Router = arena::Router;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let has = |f: &str| args.iter().any(|a| a == f);
    let opt = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
    win::dpi_aware();
    if has("--test-parent") {
        return test_parent(!has("--hidden"));
    }
    let profile = opt("--profile").unwrap_or_else(|| "default".into());
    if profile.is_empty() || !profile.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        eprintln!("sarko-host: bad profile name '{profile}' (letters, digits, - and _)");
        std::process::exit(2);
    }
    let dir = opt("--data-dir").map(PathBuf::from).unwrap_or_else(|| {
        let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        base.join("sarko-host").join(&profile)
    });
    let idle = Duration::from_secs(opt("--idle-secs").and_then(|v| v.parse().ok()).unwrap_or(60));
    if has("--selftest") {
        let dir = std::env::temp_dir().join(format!("sarko-host-selftest-{}", std::process::id()));
        let ok = selftest(dir.clone());
        let _ = std::fs::remove_dir_all(&dir);
        std::process::exit(if ok { 0 } else { 1 });
    }
    serve(dir, profile, idle);
}

/// Take over the real stdout for protocol frames and point the process's stdout at stderr,
/// so a stray println! in any dependency cannot corrupt the frame stream.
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
                eprintln!("sarko-host: stdin: {e}");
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

fn serve(dir: PathBuf, profile: String, idle: Duration) {
    let mut out = protocol_stdout();
    let mut host = match Host::new(dir, profile, idle) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("sarko-host: {e}");
            std::process::exit(2);
        }
    };
    send(&mut out, &host.hello());
    let rx = stdin_frames();
    loop {
        win::pump();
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
            send(&mut out, &resp);
        }
        if host.quit {
            break;
        }
        host.tick();
        for e in host.take_events() {
            send(&mut out, &e);
        }
        win::wait(if host.busy() { 15 } else { 250 });
    }
    host.shutdown();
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

struct T {
    host: Host,
    id: u64,
    events: Vec<Value>,
    failures: usize,
}

impl T {
    fn raw(&mut self, mut req: Value) -> Value {
        self.id += 1;
        req["id"] = json!(self.id);
        let resp = self.host.handle(&serde_json::to_vec(&req).unwrap());
        self.drain();
        let resp = serde_json::to_value(&resp).unwrap();
        assert_eq!(resp["id"], json!(self.id));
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
    let host = match Host::new(dir.clone(), "default".into(), Duration::from_secs(3600)) {
        Ok(h) => h,
        Err(e) => {
            println!("  [FAIL] Host::new: {e}");
            return false;
        }
    };
    let mut t = T { host, id: 0, events: Vec::new(), failures: 0 };
    let hello = serde_json::to_value(t.host.hello()).unwrap();
    t.check(hello["event"] == "hello" && hello["protocol"] == 1, "hello event announces protocol 1");

    let r = t.raw(json!({ "method": "get_state" }));
    t.check(r["ok"] == false, "requests before the handshake are refused");
    let r = t.raw(json!({ "method": "hello", "params": { "protocol": 99 } }));
    t.check(r["ok"] == false, "unsupported protocol version is refused");
    t.call("hello", json!({ "protocol": 1 }));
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

    // Input path (synthetic, never through the OS): a click on the target=_blank link.
    let hwnd_b = t.host.views.iter().find(|v| v.id == b).map_or(0, |v| v.hwnd);
    t.host.on_input(win::Input::Move { hwnd: hwnd_b, x: 50, y: 50 });
    t.host.on_input(win::Input::Down { hwnd: hwnd_b, x: 50, y: 50, button: 0, ctrl: false, shift: false });
    t.drain();
    t.check(t.event("link_hover", &b).is_some_and(|e| e["url"] == "https://example.com/"), "hover over a link reports link_hover");
    t.check(t.event("navigation_requested", &b).is_some_and(|e| e["disposition"] == "foreground_tab"), "target=_blank click reports navigation_requested");
    t.host.on_input(win::Input::Wheel { hwnd: hwnd_b, delta: -240 });
    t.tick();
    let ok = t.capture(&b) != cap_b;
    t.check(ok, "wheel scrolled view b");

    // History.
    t.call("navigate", json!({ "view": b, "url": "about:blitz" }));
    t.wait_loaded(&[&b]);
    let s = t.state(&b);
    t.check(s["url"] == "about:blitz" && s["can_go_back"] == true, "navigate pushes history");
    t.call("go_back", json!({ "view": b }));
    t.wait_loaded(&[&b]);
    let s = t.state(&b);
    t.check(s["title"] == "Selftest page" && s["can_go_forward"] == true, "go_back returns to the first page");

    // Geometry.
    t.call("set_rect", json!({ "view": a, "rect": { "x": 0, "y": 0, "width": 400, "height": 300 } }));
    let r = t.call("capture_view", json!({ "view": a }));
    t.check(r["width"] == 400 && r["height"] == 300, "set_rect resizes the capture");
    t.call("set_rect", json!({ "view": a, "rect": { "x": 0, "y": 0, "width": 400, "height": 300 }, "scale": 2.0 }));
    let r = t.call("capture_view", json!({ "view": a }));
    let ok = r["width"] == 400 && t.capture(&a) != cap_a;
    t.check(ok, "scale changes the rendering");

    t.call("close_view", json!({ "view": a }));
    let r = t.raw(json!({ "method": "get_state", "params": { "view": a } }));
    t.check(r["ok"] == false, "closed view is gone");
    t.call("close_view", json!({ "view": b }));
    t.call("shutdown", json!({}));
    t.check(t.host.quit, "shutdown sets quit");
    println!("selftest: {} failure(s)", t.failures);
    t.failures == 0
}
