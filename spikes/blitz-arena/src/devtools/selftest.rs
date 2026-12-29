//! `browser --selftest --cdp`: drives headless browser children over raw WebSocket CDP.
//! Process 1: discovery, navigate + lifecycle + Network events, Runtime (evaluate, errors,
//! promises, console, handles), DOM, CSS, Input (click, text), screenshot, Emulation, a
//! second target hibernated and revived on demand, Browser.close (session saved).
//! Process 2 (--restore): idle CPU with no client, the hibernated target revives on attach in
//! a new process and its page state and RemoteObject handles from process 1 still work.

use super::server;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Client {
    s: TcpStream,
    next: u64,
    events: Vec<Value>,
}

impl Client {
    fn connect(port: u16, path: &str) -> Result<Client, String> {
        let mut s = TcpStream::connect(("127.0.0.1", port)).map_err(|e| e.to_string())?;
        s.set_read_timeout(Some(Duration::from_secs(60))).map_err(|e| e.to_string())?;
        let key = "c2Fya28tY2RwLXRlc3Qtay==";
        write!(s, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n").map_err(|e| e.to_string())?;
        let mut head = Vec::new();
        let mut b = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            s.read_exact(&mut b).map_err(|e| format!("handshake: {e}"))?;
            head.push(b[0]);
        }
        let head = String::from_utf8_lossy(&head);
        if !head.starts_with("HTTP/1.1 101") || !head.contains(&server::accept_key(key)) {
            return Err(format!("bad handshake: {head}"));
        }
        Ok(Client { s, next: 1, events: Vec::new() })
    }

    fn read(&mut self) -> Result<Value, String> {
        let (_, op, p) = server::read_frame(&mut self.s).ok_or("connection closed")?;
        if op != 1 {
            return Err(format!("frame op {op}"));
        }
        serde_json::from_slice(&p).map_err(|e| e.to_string())
    }

    fn call(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next;
        self.next += 1;
        let mut m = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            m["sessionId"] = json!(s);
        }
        let text = m.to_string();
        let mask = [0x12, 0x34, 0x56, 0x78];
        let mut f = server::frame_head(1, text.len(), Some(mask));
        f.extend(text.bytes().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.s.write_all(&f).map_err(|e| e.to_string())?;
        loop {
            let v = self.read()?;
            if v["id"].as_u64() == Some(id) {
                if let Some(e) = v.get("error") {
                    return Err(e["message"].as_str().unwrap_or("error").to_string());
                }
                return Ok(v["result"].clone());
            }
            self.events.push(v);
        }
    }

    /// The first event `method` (already received or arriving within `secs`) matching `f`.
    fn event(&mut self, method: &str, secs: u64, f: impl Fn(&Value) -> bool) -> Option<Value> {
        let t0 = Instant::now();
        let mut seen = 0;
        loop {
            if let Some(k) = self.events[seen..].iter().position(|e| e["method"] == method && f(&e["params"])) {
                return Some(self.events.remove(seen + k)["params"].clone());
            }
            seen = self.events.len();
            if t0.elapsed() > Duration::from_secs(secs) {
                return None;
            }
            let _ = self.s.set_read_timeout(Some(Duration::from_millis(500)));
            if let Ok(v) = self.read() {
                self.events.push(v);
            }
            let _ = self.s.set_read_timeout(Some(Duration::from_secs(60)));
        }
    }

    fn eval(&mut self, session: &str, expr: &str) -> Value {
        match self.call(Some(session), "Runtime.evaluate", json!({ "expression": expr, "returnByValue": true, "awaitPromise": true })) {
            Ok(r) if r["exceptionDetails"].is_object() => json!(format!("exception: {}", r["exceptionDetails"]["exception"]["description"])),
            Ok(r) => r["result"]["value"].clone(),
            Err(e) => json!(format!("error: {e}")),
        }
    }
}

fn http_get(port: u16, path: &str) -> Result<Value, String> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).map_err(|e| e.to_string())?;
    write!(s, "GET {path} HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n").map_err(|e| e.to_string())?;
    let mut r = BufReader::new(s);
    let mut line = String::new();
    loop {
        line.clear();
        if r.read_line(&mut line).map_err(|e| e.to_string())? == 0 || line == "\r\n" {
            break;
        }
    }
    let mut body = String::new();
    r.read_to_string(&mut body).map_err(|e| e.to_string())?;
    serde_json::from_str(&body).map_err(|e| format!("{path}: {e}"))
}

/// Start a headless child on a free port; its port comes from DevToolsActivePort.
fn spawn(dir: &Path, restore: bool) -> Result<(Child, u16), String> {
    let file = dir.join("DevToolsActivePort");
    let _ = std::fs::remove_file(&file);
    let mut c = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
    c.args(["--headless", "--remote-debugging-port=0"]).env("SARKO_DATA", dir).stdout(Stdio::null()).stderr(Stdio::null());
    if restore {
        c.arg("--restore");
    }
    let mut child = c.spawn().map_err(|e| e.to_string())?;
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(60) {
        if let Some(port) = std::fs::read_to_string(&file).ok().and_then(|s| s.lines().next()?.trim().parse().ok()) {
            return Ok((child, port));
        }
        if let Ok(Some(st)) = child.try_wait() {
            return Err(format!("child exited early: {st}"));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    Err("no DevToolsActivePort after 60 s".into())
}

fn wait_exit(child: &mut Child) -> bool {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(30) {
        if let Ok(Some(st)) = child.try_wait() {
            return st.success();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    false
}

/// CPU time (user + kernel, ms) the child used so far.
#[cfg(windows)]
fn cpu_ms(child: &Child) -> f64 {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::FILETIME;
    let z = || FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut a, mut b, mut k, mut u) = (z(), z(), z(), z());
    // SAFETY: the handle belongs to a live Child; the out pointers are valid locals.
    unsafe { windows_sys::Win32::System::Threading::GetProcessTimes(child.as_raw_handle() as _, &mut a, &mut b, &mut k, &mut u) };
    let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 1e4;
    t(k) + t(u)
}
#[cfg(not(windows))]
fn cpu_ms(_: &Child) -> f64 {
    0.0
}

struct Checks(u32, u32);

impl Checks {
    fn check(&mut self, name: &str, ok: bool, detail: impl std::fmt::Display) {
        if ok {
            self.0 += 1;
            println!("  PASS {name}");
        } else {
            self.1 += 1;
            println!("  FAIL {name}: {detail}");
        }
    }
}

fn png_size(b64: &str) -> Option<(u32, u32)> {
    use base64::Engine;
    let png = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    (png.len() > 24 && png.starts_with(b"\x89PNG")).then(|| (u32::from_be_bytes(png[16..20].try_into().unwrap()), u32::from_be_bytes(png[20..24].try_into().unwrap())))
}

pub fn run() -> bool {
    let dir: PathBuf = crate::engine::data_dir().join("cdp-selftest");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    let fixture = format!("file:///{}", crate::tests_dir().join("cdp.html").display().to_string().replace('\\', "/"));
    let mut c = Checks(0, 0);
    guard(&mut c);
    let r1 = process_one(&dir, &fixture, &mut c);
    if let Err(e) = r1 {
        c.check("process 1", false, e);
    } else if let Err(e) = process_two(&dir, &mut c) {
        c.check("process 2", false, e);
    }
    println!("cdp selftest: {} passed, {} failed", c.0, c.1);
    let _ = std::fs::remove_dir_all(&dir);
    c.1 == 0 && c.0 > 0
}

/// The status line of a raw request.
fn status(port: u16, head: &str) -> String {
    let mut line = String::new();
    if let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)) {
        let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
        if write!(s, "{head}\r\n\r\n").is_ok() {
            let _ = BufReader::new(s).read_line(&mut line);
        }
    }
    line.trim_end().to_string()
}

/// The server F12 starts (not `open`): only its token gets anything, from this origin only.
fn guard(c: &mut Checks) {
    let Ok(guard) = server::Guard::new(false) else { return c.check("on-demand server", false, "no token") };
    let t = guard.token.clone();
    let (tx, _rx) = std::sync::mpsc::channel();
    let Ok(port) = server::listen(0, std::sync::Arc::new(guard), tx, || {}) else { return c.check("on-demand server", false, "cannot listen") };
    let ws = "Upgrade: websocket\r\nSec-WebSocket-Key: c2Fya28tY2RwLXRlc3Qtay==";
    let get = |path: &str, host: &str, more: &str| status(port, &format!("GET {path} HTTP/1.1\r\nHost: {host}{more}"));
    let me = format!("127.0.0.1:{port}");
    let file = format!("/devtools/{t}/LICENSE.txt");
    let page = format!("/devtools/{t}/page/0");
    c.check("token path serves the front end's licence", get(&file, &me, "").contains("200"), get(&file, &me, ""));
    let refused = [
        ("discovery", get("/json/list", &me, "")),
        ("token-less socket", get("/devtools/page/00000000000000000000000000000001", &me, &format!("\r\n{ws}"))),
        ("wrong token", get("/devtools/0123456789abcdef0123456789abcdef/LICENSE.txt", &me, "")),
        ("foreign Host", get(&file, "evil.example", "")),
        ("other port in Host", get(&file, "127.0.0.1:1", "")),
        ("foreign Origin", get(&page, &me, &format!("\r\nOrigin: http://evil.example\r\n{ws}"))),
        ("null Origin", get(&file, &me, "\r\nOrigin: null")),
    ];
    for (what, line) in refused {
        c.check(&format!("on-demand server refuses {what}"), line.contains("403"), line);
    }
    let own = get(&page, &me, &format!("\r\nOrigin: http://{me}\r\n{ws}"));
    c.check("token socket from its own origin", own.contains("101"), own);
}

/// The embedded front end in a sarko tab, inspecting `target`: it must show the page's DOM.
fn front_end(b: &mut Client, port: u16, entry: &Value, c: &mut Checks) -> Result<(), String> {
    if !super::frontend::AVAILABLE {
        println!("  SKIP front end (built without scripts/fetch-devtools.sh)");
        return Ok(());
    }
    let url = format!("http://127.0.0.1:{port}{}", entry["devtoolsFrontendUrl"].as_str().unwrap_or(""));
    let t = b.call(None, "Target.createTarget", json!({ "url": url }))?["targetId"].clone();
    let s = b.call(None, "Target.attachToTarget", json!({ "targetId": t, "flatten": true }))?["sessionId"].as_str().unwrap_or("").to_string();
    // Text of the front end, through its shadow trees.
    let text = "(() => { let out = ''; const walk = (n) => { if (n.nodeType === 3) out += n.nodeValue; if (n.localName === 'style' || n.localName === 'script') return; if (n.shadowRoot) walk(n.shadowRoot); for (const k of n.childNodes) walk(k); }; walk(document.body); return out; })()";
    let t0 = Instant::now();
    let mut seen = Value::Null;
    while t0.elapsed() < Duration::from_secs(60) {
        seen = b.eval(&s, text);
        if seen.as_str().is_some_and(|x| x.contains("CDP fixture") && x.contains("element.style")) {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let has = |w: &str| seen.as_str().is_some_and(|x| x.contains(w));
    c.check("DevTools front end: tabs, DOM tree and styles", ["Elements", "Console", "Sources", "Network", "CDP fixture", "element.style"].iter().all(|w| has(w)), format!("{:.600}", seen.to_string()));
    let shot = b.call(Some(&s), "Page.captureScreenshot", json!({}))?["data"].as_str().map(String::from).unwrap_or_default();
    use base64::Engine;
    let out = crate::engine::data_dir().join("devtools-selftest.png");
    let saved = base64::engine::general_purpose::STANDARD.decode(&shot).ok().is_some_and(|p| std::fs::write(&out, p).is_ok());
    c.check("DevTools screenshot", saved && png_size(&shot).is_some(), "no image");
    println!("  DevTools screenshot: {}", out.display());
    b.call(None, "Target.closeTarget", json!({ "targetId": t }))?;
    Ok(())
}

fn init_fixture() -> String {
    format!("file:///{}", crate::tests_dir().join("cdp-init.html").display().to_string().replace('\\', "/"))
}

/// Navigate (reload for "") and wait for the load event.
fn navigate(b: &mut Client, s: &str, url: &str) -> Result<(), String> {
    b.events.clear();
    match url {
        "" => b.call(Some(s), "Page.reload", json!({}))?,
        _ => b.call(Some(s), "Page.navigate", json!({ "url": url }))?,
    };
    b.event("Page.loadEventFired", 30, |_| true).map(drop).ok_or_else(|| format!("no load event: {url}"))
}

/// The context id of a Runtime.bindingCalled with `payload`.
fn called(b: &mut Client, payload: &str, secs: u64) -> Option<Value> {
    b.event("Runtime.bindingCalled", secs, |p| p["name"] == "report" && p["payload"] == payload).map(|p| p["executionContextId"].clone())
}

/// The value of `expr` once it has one (frames start after the load event).
fn wait_for(b: &mut Client, s: &str, expr: &str) -> Value {
    let t0 = Instant::now();
    loop {
        let v = b.eval(s, expr);
        if !(v.is_null() || v.as_str().is_some_and(|x| x.starts_with("exception"))) || t0.elapsed() > Duration::from_secs(10) {
            return v;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Page.addScriptToEvaluateOnNewDocument and Runtime.addBinding.
fn injection(b: &mut Client, s: &str, c: &mut Checks) -> Result<(), String> {
    let add = |b: &mut Client, source: &str| b.call(Some(s), "Page.addScriptToEvaluateOnNewDocument", json!({ "source": source })).map(|r| r["identifier"].clone());
    let first = add(b, "window.init = (window.init || 0) + 1")?;
    let second = add(b, "window.init += 10")?;
    c.check("addScriptToEvaluateOnNewDocument identifiers", first.is_string() && second.is_string() && first != second, format!("{first} {second}"));
    b.call(Some(s), "Runtime.addBinding", json!({ "name": "report" }))?;
    let v = b.eval(s, "typeof report + '/' + typeof window.init");
    c.check("addBinding reaches the current document, the script waits", v == "function/undefined", &v);
    b.eval(s, "report('now'); 1");
    c.check("Runtime.bindingCalled", called(b, "now", 3).is_some(), "missing");
    let v = b.eval(s, "report(1)");
    c.check("binding takes exactly one string", v.as_str().is_some_and(|x| x.contains("exactly one string")), &v);

    for (what, url) in [("navigation", init_fixture()), ("reload", String::new())] {
        navigate(b, s, &url)?;
        let ctx = b.event("Runtime.executionContextCreated", 2, |p| p["context"]["auxData"]["isDefault"] == true).map(|p| p["context"]["id"].clone());
        let v = b.eval(s, "JSON.stringify(window.seen)");
        c.check(&format!("init scripts run in order before page scripts ({what})"), v == r#"[11,"function"]"#, &v);
        let from = called(b, "page", 3);
        c.check(&format!("binding called by a page script, in its context ({what})"), from.is_some() && from == ctx, format!("{from:?} {ctx:?}"));
        let v = wait_for(b, s, "frames[0].seen");
        c.check(&format!("init scripts in a frame ({what})"), v == 11, &v);
        c.check(&format!("binding called from a frame ({what})"), called(b, "frame", 3).is_some(), "missing");
    }
    navigate(b, s, "data:text/html,<p>no scripts</p>")?;
    let v = b.eval(s, "window.init");
    c.check("init scripts in a document with no scripts", v == 11, &v);
    let v = b.eval(s, "typeof __sarko_cdp_n");
    c.check("page cannot reach the native channel", v == "undefined", &v);

    b.call(Some(s), "Page.removeScriptToEvaluateOnNewDocument", json!({ "identifier": second }))?;
    navigate(b, s, &init_fixture())?;
    let v = b.eval(s, "window.seen[0]");
    c.check("removeScriptToEvaluateOnNewDocument", v == 1, &v);
    let r = b.call(Some(s), "Page.removeScriptToEvaluateOnNewDocument", json!({ "identifier": second }));
    c.check("removing an unknown script is an error", r.is_err(), format!("{r:?}"));
    wait_for(b, s, "frames[0].seen"); // its binding call belongs to this load
    b.call(Some(s), "Runtime.removeBinding", json!({ "name": "report" }))?;
    b.events.clear();
    b.eval(s, "report('gone'); 1");
    c.check("removeBinding stops the events", called(b, "gone", 1).is_none(), "still sent");
    b.call(Some(s), "Page.removeScriptToEvaluateOnNewDocument", json!({ "identifier": first }))?;
    navigate(b, s, &init_fixture())?;
    let v = b.eval(s, "JSON.stringify(window.seen)");
    c.check("nothing is injected once removed", v == r#"[0,"undefined"]"#, &v);
    Ok(())
}

/// Second target id and the objectId of its <h1>, for process 2.
fn process_one(dir: &Path, fixture: &str, c: &mut Checks) -> Result<(), String> {
    let (mut child, port) = spawn(dir, false)?;
    println!("process 1: headless child on port {port}");
    let res = (|| {
        let ver = http_get(port, "/json/version")?;
        let ws = ver["webSocketDebuggerUrl"].as_str().unwrap_or("").to_string();
        c.check("/json/version", ws.starts_with(&format!("ws://127.0.0.1:{port}/devtools/browser/")), &ver);
        let list = http_get(port, "/json/list")?;
        c.check("/json/list", list.as_array().is_some_and(|l| l.len() == 1 && l[0]["type"] == "page"), &list);
        let proto = http_get(port, "/json/protocol")?;
        c.check("/json/protocol", proto["domains"].as_array().is_some_and(|d| d.len() > 5), "no domains");
        let mut b = Client::connect(port, &ws[ws.find("/devtools").unwrap_or(0)..])?;
        let v = b.call(None, "Browser.getVersion", json!({}))?;
        c.check("Browser.getVersion", v["product"].as_str().is_some_and(|p| p.contains("sarko")), &v);
        let tid = list[0]["id"].as_str().unwrap_or("").to_string();
        let s = b.call(None, "Target.attachToTarget", json!({ "targetId": tid, "flatten": true }))?["sessionId"].as_str().unwrap_or("").to_string();
        c.check("Target.attachToTarget", !s.is_empty(), "no sessionId");
        let s = s.as_str();
        for m in ["Page.enable", "Network.enable", "Runtime.enable"] {
            b.call(Some(s), m, json!({}))?;
        }
        b.call(Some(s), "Page.setLifecycleEventsEnabled", json!({ "enabled": true }))?;
        let nav = b.call(Some(s), "Page.navigate", json!({ "url": fixture }))?;
        c.check("Page.navigate", nav["loaderId"].is_string(), &nav);
        let loaded = b.event("Page.loadEventFired", 30, |_| true);
        c.check("Page.loadEventFired", loaded.is_some(), "timed out");
        c.check("Page.frameNavigated", b.event("Page.frameNavigated", 1, |p| p["frame"]["url"].as_str().is_some_and(|u| u.ends_with("cdp.html"))).is_some(), "missing");
        c.check("Page.lifecycleEvent load", b.event("Page.lifecycleEvent", 1, |p| p["name"] == "load").is_some(), "missing");
        c.check("Runtime.executionContextCreated", b.event("Runtime.executionContextCreated", 1, |p| p["context"]["auxData"]["isDefault"] == true).is_some(), "missing");
        let req = b.event("Network.requestWillBeSent", 1, |p| p["request"]["url"].as_str().is_some_and(|u| u.ends_with("cdp.html")));
        c.check("Network.requestWillBeSent", req.is_some(), "no document request event");
        c.check("Network.responseReceived", b.event("Network.responseReceived", 1, |_| true).is_some(), "missing");
        c.check("Runtime.consoleAPICalled (page script)", b.event("Runtime.consoleAPICalled", 2, |p| p["args"][0]["value"] == "fixture-ready").is_some(), "missing");

        let title = b.eval(s, "document.title");
        c.check("Runtime.evaluate", title == "CDP fixture", &title);
        let r = b.call(Some(s), "Runtime.evaluate", json!({ "expression": "1 +" }))?;
        c.check("Runtime.evaluate syntax error -> exceptionDetails", r["exceptionDetails"].is_object(), &r);
        let r = b.call(Some(s), "Runtime.evaluate", json!({ "expression": "(() => { throw new TypeError('boom') })()" }))?;
        c.check("Runtime.evaluate throw -> exceptionDetails", r["exceptionDetails"]["exception"]["description"].as_str().is_some_and(|d| d.contains("boom")), &r);
        let v = b.eval(s, "new Promise(r => setTimeout(() => r(6 * 7), 10))");
        c.check("Runtime.evaluate awaitPromise (timer)", v == 42, &v);
        b.eval(s, "console.warn('hello', 'cdp')");
        c.check("Runtime.consoleAPICalled", b.event("Runtime.consoleAPICalled", 2, |p| p["type"] == "warning" && p["args"][0]["value"] == "hello cdp").is_some(), "missing");
        b.eval(s, "const e = document.createElement('script'); e.textContent = \"throw new Error('late-boom')\"; document.body.appendChild(e); 1");
        c.check("Runtime.exceptionThrown", b.event("Runtime.exceptionThrown", 3, |p| p["exceptionDetails"]["text"].as_str().is_some_and(|t| t.contains("late-boom"))).is_some(), "missing");
        let body = b.call(Some(s), "Runtime.evaluate", json!({ "expression": "document.body" }))?;
        let oid = body["result"]["objectId"].as_str().unwrap_or("").to_string();
        c.check("RemoteObject handle (node)", body["result"]["subtype"] == "node" && !oid.is_empty(), &body);
        let r = b.call(Some(s), "Runtime.callFunctionOn", json!({ "functionDeclaration": "function (a) { return this.tagName + a; }", "objectId": oid, "arguments": [{ "value": "!" }], "returnByValue": true }))?;
        c.check("Runtime.callFunctionOn", r["result"]["value"] == "BODY!", &r);
        let o = b.call(Some(s), "Runtime.evaluate", json!({ "expression": "({a: 1, b: 'x'})" }))?["result"]["objectId"].clone();
        let r = b.call(Some(s), "Runtime.getProperties", json!({ "objectId": o, "ownProperties": true }))?;
        c.check("Runtime.getProperties", r["result"].as_array().is_some_and(|p| p.len() == 2 && p[0]["name"] == "a"), &r);

        let doc = b.call(Some(s), "DOM.getDocument", json!({ "depth": 1 }))?;
        let root = doc["root"]["nodeId"].as_u64().unwrap_or(0);
        c.check("DOM.getDocument", root > 0 && doc["root"]["nodeType"] == 9, &doc);
        let btn = b.call(Some(s), "DOM.querySelector", json!({ "nodeId": root, "selector": "#btn" }))?["nodeId"].as_u64().unwrap_or(0);
        c.check("DOM.querySelector", btn > 0, "no node");
        let all = b.call(Some(s), "DOM.querySelectorAll", json!({ "nodeId": root, "selector": "button, input" }))?;
        c.check("DOM.querySelectorAll", all["nodeIds"].as_array().is_some_and(|a| a.len() == 2), &all);
        let d = b.call(Some(s), "DOM.describeNode", json!({ "nodeId": btn }))?;
        c.check("DOM.describeNode", d["node"]["localName"] == "button", &d);
        let html = b.call(Some(s), "DOM.getOuterHTML", json!({ "nodeId": btn }))?;
        c.check("DOM.getOuterHTML", html["outerHTML"].as_str().is_some_and(|h| h.contains("Click me")), &html);
        b.call(Some(s), "DOM.setAttributeValue", json!({ "nodeId": btn, "name": "data-x", "value": "1" }))?;
        let v = b.eval(s, "document.getElementById('btn').getAttribute('data-x')");
        c.check("DOM.setAttributeValue", v == "1", &v);
        let cs = b.call(Some(s), "CSS.getComputedStyleForNode", json!({ "nodeId": btn }))?;
        let display = cs["computedStyle"].as_array().and_then(|l| l.iter().find(|p| p["name"] == "display")).map(|p| p["value"].clone());
        c.check("CSS.getComputedStyleForNode", display == Some(json!("block")), &cs);

        let bm = b.call(Some(s), "DOM.getBoxModel", json!({ "nodeId": btn }))?;
        let q: Vec<f64> = bm["model"]["content"].as_array().map(|a| a.iter().filter_map(Value::as_f64).collect()).unwrap_or_default();
        c.check("DOM.getBoxModel", q.len() == 8 && (q[0] - 40.0).abs() < 1.0, &bm);
        let (x, y) = if q.len() == 8 { ((q[0] + q[4]) / 2.0, (q[1] + q[5]) / 2.0) } else { (120.0, 85.0) };
        for t in ["mouseMoved", "mousePressed", "mouseReleased"] {
            b.call(Some(s), "Input.dispatchMouseEvent", json!({ "type": t, "x": x, "y": y, "button": "left", "clickCount": 1 }))?;
        }
        let v = b.eval(s, "window.clicks");
        c.check("Input.dispatchMouseEvent click", v == 1, &v);
        b.eval(s, "document.getElementById('inp').focus()");
        b.call(Some(s), "Input.insertText", json!({ "text": "ab" }))?;
        b.call(Some(s), "Input.dispatchKeyEvent", json!({ "type": "keyDown", "key": "c", "code": "KeyC", "text": "c" }))?;
        b.call(Some(s), "Input.dispatchKeyEvent", json!({ "type": "keyUp", "key": "c", "code": "KeyC" }))?;
        let v = b.eval(s, "document.getElementById('inp').value");
        c.check("Input.insertText + dispatchKeyEvent", v == "abc", &v);

        let shot = b.call(Some(s), "Page.captureScreenshot", json!({ "format": "png" }))?;
        let size = shot["data"].as_str().and_then(png_size);
        c.check("Page.captureScreenshot", size == Some((1280, 720)), format!("{size:?}"));
        b.call(Some(s), "Emulation.setDeviceMetricsOverride", json!({ "width": 400, "height": 300, "deviceScaleFactor": 1, "mobile": false }))?;
        let size = b.call(Some(s), "Page.captureScreenshot", json!({}))?["data"].as_str().and_then(png_size);
        let iw = b.eval(s, "innerWidth");
        c.check("Emulation.setDeviceMetricsOverride", size == Some((400, 300)) && iw == 400, format!("{size:?} innerWidth {iw}"));
        b.call(Some(s), "Emulation.clearDeviceMetricsOverride", json!({}))?;

        // What the front end's panels ask for.
        let body = b.call(Some(s), "Network.getResponseBody", json!({ "requestId": nav["loaderId"] }))?;
        c.check("Network.getResponseBody", body["body"].as_str().is_some_and(|x| x.contains("CDP fixture")), &body);
        let rules = b.call(Some(s), "CSS.getMatchedStylesForNode", json!({ "nodeId": btn }))?;
        c.check("CSS.getMatchedStylesForNode", rules["matchedCSSRules"].as_array().is_some_and(|r| r.iter().any(|m| m["rule"]["selectorList"]["text"] == "#btn")), &rules);
        b.call(Some(s), "DOM.requestChildNodes", json!({ "nodeId": btn }))?;
        c.check("DOM.requestChildNodes -> setChildNodes", b.event("DOM.setChildNodes", 2, |p| p["parentId"] == btn).is_some(), "missing");
        b.eval(s, "document.getElementById('btn').setAttribute('data-y', '2')");
        c.check("DOM mutation events", b.event("DOM.attributeModified", 3, |p| p["name"] == "data-y" && p["value"] == "2").is_some(), "missing");

        // A changed child list arrives as removals and insertions, never the whole list again.
        b.eval(s, "const x = document.createElement('i'); x.id = 'added'; document.getElementById('btn').appendChild(x); 1");
        let added = b.event("DOM.childNodeInserted", 3, |p| p["parentNodeId"] == btn && p["node"]["localName"] == "i");
        c.check("DOM.childNodeInserted", added.is_some(), "missing");
        b.eval(s, "document.getElementById('added').remove(); 1");
        c.check("DOM.childNodeRemoved", b.event("DOM.childNodeRemoved", 3, |p| p["parentNodeId"] == btn).is_some(), "missing");
        b.call(Some(s), "Debugger.enable", json!({}))?;
        let script = b.event("Debugger.scriptParsed", 2, |_| true);
        let src = match &script {
            Some(p) => b.call(Some(s), "Debugger.getScriptSource", json!({ "scriptId": p["scriptId"] }))?,
            None => Value::Null,
        };
        c.check("Debugger.scriptParsed + getScriptSource", src["scriptSource"].as_str().is_some_and(|x| x.contains("fixture-ready")), &src);
        let content = b.call(Some(s), "Page.getResourceContent", json!({ "frameId": tid, "url": fixture }))?;
        c.check("Page.getResourceContent", content["content"].as_str().is_some_and(|x| x.contains("CDP fixture")), &content);

        front_end(&mut b, port, &list[0], c)?;
        injection(&mut b, s, c)?;

        // A second target, hibernated: still listed, revived by the next command.
        b.call(None, "Target.setDiscoverTargets", json!({ "discover": true }))?;
        let t2 = b.call(None, "Target.createTarget", json!({ "url": fixture, "background": true }))?["targetId"].as_str().unwrap_or("").to_string();
        c.check("Target.createTarget + targetCreated", b.event("Target.targetCreated", 2, |p| p["targetInfo"]["targetId"] == t2.as_str()).is_some(), "missing event");
        let s2 = b.call(None, "Target.attachToTarget", json!({ "targetId": t2, "flatten": true }))?["sessionId"].as_str().unwrap_or("").to_string();
        let t0 = Instant::now();
        while b.eval(&s2, "document.readyState === 'complete' && window.clicks === 0") != true && t0.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(100));
        }
        b.eval(&s2, "window.mark = 'kept'; document.getElementById('head').textContent = 'changed'; 1");
        let h1 = b.call(Some(&s2), "Runtime.evaluate", json!({ "expression": "document.getElementById('head')" }))?["result"]["objectId"].as_str().unwrap_or("").to_string();
        std::fs::write(dir.join("handle.txt"), format!("{t2}\n{h1}")).map_err(|e| e.to_string())?;
        let h = b.call(None, "Sarko.hibernate", json!({ "targetId": t2 }));
        c.check("Sarko.hibernate", h.as_ref().is_ok_and(|h| h["bytes"].as_u64().is_some_and(|b| b > 0)), format!("{h:?}"));
        let st = b.call(None, "Sarko.getTargetState", json!({ "targetId": t2 }))?;
        c.check("hibernated target stays listed", st["state"] == "hibernated" && http_get(port, "/json/list")?.as_array().is_some_and(|l| l.len() == 2), &st);
        let v = b.eval(&s2, "window.mark + '/' + document.getElementById('head').textContent");
        c.check("same-process revive on command", v == "kept/changed", &v);
        b.call(None, "Sarko.hibernate", json!({ "targetId": t2 }))?;
        let _ = b.call(None, "Browser.close", json!({}));
        Ok(())
    })();
    let ok = wait_exit(&mut child);
    c.check("Browser.close: process 1 exits, session saved", ok && dir.join("session.txt").exists(), "child did not exit cleanly");
    res
}

fn process_two(dir: &Path, c: &mut Checks) -> Result<(), String> {
    let saved = std::fs::read_to_string(dir.join("handle.txt")).map_err(|e| e.to_string())?;
    let h1 = saved.lines().nth(1).unwrap_or("").to_string();
    let (mut child, port) = spawn(dir, true)?;
    println!("process 2: headless child on port {port} (session restored)");
    let res = (|| {
        // Server on, no client: the process must not spin.
        std::thread::sleep(Duration::from_secs(3));
        let cpu0 = cpu_ms(&child);
        std::thread::sleep(Duration::from_secs(3));
        let idle = cpu_ms(&child) - cpu0;
        println!("  idle CPU with the server on and no client: {idle:.1} ms over 3 s");
        c.check("idle CPU (no client) < 30 ms / 3 s", idle < 30.0, format!("{idle:.1} ms"));
        let list = http_get(port, "/json/list")?;
        let ids: Vec<String> = list.as_array().map(|l| l.iter().filter_map(|t| t["id"].as_str().map(String::from)).collect()).unwrap_or_default();
        c.check("restored targets listed", ids.len() == 2, &list);
        let t2 = ids.get(1).cloned().unwrap_or_default();
        let ver = http_get(port, "/json/version")?;
        let ws = ver["webSocketDebuggerUrl"].as_str().unwrap_or("").to_string();
        let mut b = Client::connect(port, &ws[ws.find("/devtools").unwrap_or(0)..])?;
        let st = b.call(None, "Sarko.getTargetState", json!({ "targetId": t2 }))?;
        c.check("target still hibernated in process 2", st["state"] == "hibernated", &st);
        let s2 = b.call(None, "Target.attachToTarget", json!({ "targetId": t2, "flatten": true }))?["sessionId"].as_str().unwrap_or("").to_string();
        let st = b.call(None, "Sarko.getTargetState", json!({ "targetId": t2 }))?;
        c.check("attach revives it (cross-process)", st["state"] == "live", &st);
        let v = b.eval(&s2, "window.mark + '/' + document.getElementById('head').textContent");
        c.check("page state after cross-process revive", v == "kept/changed", &v);
        let r = b.call(Some(&s2), "Runtime.callFunctionOn", json!({ "functionDeclaration": "function () { return this.id; }", "objectId": h1, "returnByValue": true }))?;
        c.check("RemoteObject handle from process 1", r["result"]["value"] == "head", &r);
        // The per-target socket works too.
        let mut p = Client::connect(port, &format!("/devtools/page/{t2}"))?;
        let v = p.eval("", "6 * 7");
        c.check("/devtools/page/<id> socket", v == 42, &v);
        let _ = p.call(Some(""), "Target.setAutoAttach", json!({ "autoAttach": true, "flatten": true, "waitForDebuggerOnStart": false }));
        let none = p.event("Target.attachedToTarget", 1, |_| true).is_none();
        c.check("page socket auto-attach adds no tabs", none, "a tab was attached as a child target");
        drop(p);
        // What process 1 registered ended with it; the revived document takes new ones.
        let s2 = s2.as_str();
        b.call(Some(s2), "Runtime.addBinding", json!({ "name": "report" }))?;
        b.eval(s2, "report('revived'); 1");
        c.check("binding on a page revived in another process", called(&mut b, "revived", 3).is_some(), "missing");
        b.call(Some(s2), "Page.enable", json!({}))?;
        b.call(Some(s2), "Page.addScriptToEvaluateOnNewDocument", json!({ "source": "window.init = 1" }))?;
        navigate(&mut b, s2, &init_fixture())?;
        let v = b.eval(s2, "JSON.stringify(window.seen)");
        c.check("init script after cross-process revive", v == r#"[1,"function"]"#, &v);
        let _ = b.call(None, "Browser.close", json!({}));
        Ok(())
    })();
    let ok = wait_exit(&mut child);
    c.check("process 2 exits", ok, "child did not exit cleanly");
    res
}
