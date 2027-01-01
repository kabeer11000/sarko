//! sarko-host --selftest, protocol v3 part: send_input with text, offscreen targets
//! (headless, shared memory), policy hooks (one default and one override case per group),
//! content settings, and restore of saved views by a second host process (`restart`).

use super::T;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn file_url(p: &Path) -> String {
    format!("file:///{}", p.display().to_string().replace('\\', "/"))
}

impl T {
    fn input(&mut self, view: &str, ev: Value) {
        self.call("send_input", json!({ "view": view, "event": ev }));
    }
    /// Click the centre of the first element matching `sel` (send_input, device px).
    fn click(&mut self, view: &str, sel: &str) {
        let q = self.call("query_selector", json!({ "view": view, "selector": sel }));
        let e = &q["elements"][0];
        let (x, y) = (e["x"].as_f64().unwrap_or(0.0) + e["width"].as_f64().unwrap_or(0.0) / 2.0, e["y"].as_f64().unwrap_or(0.0) + e["height"].as_f64().unwrap_or(0.0) / 2.0);
        self.input(view, json!({ "type": "mouse_down", "x": x, "y": y }));
        self.input(view, json!({ "type": "mouse_up", "x": x, "y": y }));
    }
    fn new_events(&self, from: usize, kind: &str) -> Vec<Value> {
        self.events[from..].iter().filter(|e| e["event"] == kind).cloned().collect()
    }
}

pub fn run(t: &mut T, parent: isize, dir: &Path) {
    println!("  -- protocol v3");
    let rect = json!({ "x": 0, "y": 0, "width": 500, "height": 400 });
    let form = dir.join("form.html");
    std::fs::write(
        &form,
        "<!doctype html><title>Form</title><body style='margin:0'>\
         <input id=q style='display:block;width:300px;height:40px'><input id=f type=file style='display:block;height:40px'>\
         <script>window.keys = []; addEventListener('keydown', (e) => keys.push(e.key)); document.title = 'Form js';</script>\
         <style>@media (prefers-color-scheme: dark) { body { background: #000 } }</style></body>",
    )
    .unwrap();
    let form_url = file_url(&form);

    // Text input through send_input (focus by click, typing, editing keys, accelerators).
    let v = t.call("create_view", json!({ "url": form_url, "parent_hwnd": parent, "rect": rect }))["view"].as_str().unwrap_or("").to_string();
    t.wait_loaded(&[&v]);
    t.click(&v, "#q");
    t.input(&v, json!({ "type": "text", "text": "hello" }));
    t.input(&v, json!({ "type": "key_down", "key": "Backspace", "code": "Backspace" }));
    t.input(&v, json!({ "type": "key_up", "key": "Backspace", "code": "Backspace" }));
    t.input(&v, json!({ "type": "text", "text": " w\u{f6}rld \u{1F600}" }));
    let val = t.js(&v, "document.getElementById('q').value");
    let ok = val == "hell w\u{f6}rld \u{1F600}";
    t.check(ok, &format!("send_input text and Backspace edit a focused <input> ({val})"));
    let ok = t.js(&v, "document.activeElement && document.activeElement.id") == "q" && t.js(&v, "keys.includes('Backspace')") == true;
    t.check(ok, "the click focused it; page keydown listeners saw the keys");
    let hwnd = t.host.views.iter().find(|w| w.id == v).map_or(0, |w| w.hwnd);
    t.host.on_input(blitz_arena::embed::win::Input::Event { hwnd, ev: blitz_arena::api::InputEvent { kind: "text".into(), text: "!".into(), ..Default::default() }, vk: 0 });
    let ok = t.js(&v, "document.getElementById('q').value").as_str().is_some_and(|s| s.ends_with('!'));
    t.check(ok, "window (WM_CHAR) text takes the same path");
    t.js(&v, "document.activeElement.blur()");
    let from = t.events.len();
    t.input(&v, json!({ "type": "key_down", "key": "t", "code": "KeyT", "ctrl": true }));
    let ok = t.new_events(from, "unhandled_key").iter().any(|e| e["dom_key"] == "t" && e["ctrl"] == true);
    t.check(ok, "Ctrl+T the page did not take reports unhandled_key with dom_key");

    // Dialogs: default answers, then declarative ones; the event only when subscribed.
    let d0 = t.js(&v, "[confirm('sure?'), prompt('name?')]");
    t.call("set_policy", json!({ "confirm": true, "prompt": "Ada", "subscribe": ["permission_request", "dialog", "will_navigate", "file_chooser"] }));
    let from = t.events.len();
    let d1 = t.js(&v, "[confirm('sure?'), prompt('name?')]");
    t.tick();
    let ok = d0 == json!([false, null]) && d1 == json!([true, "Ada"]) && t.new_events(from, "dialog").iter().any(|e| e["kind"] == "confirm" && e["message"] == "sure?");
    t.check(ok, &format!("dialogs: default {d0}, set_policy {d1}, dialog event"));

    // Navigation: subscribed will_navigate cancels until the client allows; a rule blocks.
    let from = t.events.len();
    t.js(&v, "location.href = 'about:blitz'");
    let wn = t.wait_event("will_navigate", Some(&v), from);
    let id = wn.as_ref().and_then(|e| e["id"].as_u64()).unwrap_or(0);
    let held = t.state(&v)["url"].as_str().is_some_and(|u| u.ends_with("form.html"));
    t.call("navigation_decision", json!({ "id": id, "allow": false }));
    t.tick();
    let ok = wn.is_some_and(|e| e["url"] == "about:blitz") && held && t.state(&v)["url"].as_str().is_some_and(|u| u.ends_with("form.html"));
    t.check(ok, "will_navigate holds a page navigation; navigation_decision allow:false cancels it");
    let from = t.events.len();
    t.js(&v, "location.href = 'about:blitz'");
    let id = t.wait_event("will_navigate", Some(&v), from).and_then(|e| e["id"].as_u64()).unwrap_or(0);
    t.call("navigation_decision", json!({ "id": id, "allow": true }));
    t.wait_loaded(&[&v]);
    let ok = t.state(&v)["url"] == "about:blitz";
    t.check(ok, "navigation_decision allow:true loads it");
    t.call("go_back", json!({ "view": v }));
    t.wait_loaded(&[&v]);
    t.call("set_policy", json!({ "block_navigation": ["about:blitz"] }));
    let from = t.events.len();
    t.js(&v, "location.href = 'about:blitz'");
    t.tick();
    t.tick();
    let ok = t.new_events(from, "will_navigate").is_empty() && t.state(&v)["url"].as_str().is_some_and(|u| u.ends_with("form.html"));
    t.check(ok, "a block_navigation rule cancels without asking");
    t.call("set_policy", json!({ "block_navigation": [] }));
    let ok = t.state(&v)["url"].as_str().is_some_and(|u| u.ends_with("form.html"));
    t.check(ok, "embedder navigate/back are never asked");

    // New windows from page forms go to the embedder (no tab the embedder does not know).
    let tabs = t.host.eng.app().tab_count();
    let from = t.events.len();
    t.js(&v, "const f = document.createElement('form'); f.action = 'about:blitz'; f.target = '_blank'; document.body.append(f); f.submit()");
    let nr = t.wait_event("navigation_requested", Some(&v), from);
    let ok = nr.is_some() && t.host.eng.app().tab_count() == tabs;
    t.check(ok, "form target=_blank: navigation_requested, the engine opens no tab");

    // Permissions: declarative rule (no event), unsubscribed default (deny, no event).
    t.call("set_policy", json!({ "permissions": { "*": { "notifications": true } } }));
    let from = t.events.len();
    t.js(&v, "Notification.requestPermission().then((p) => { window.__p = p })");
    t.tick();
    let ok = t.js(&v, "window.__p") == "granted" && t.new_events(from, "permission_request").is_empty();
    t.check(ok, "permission rule grants without a round trip");
    t.call("set_policy", json!({ "subscribe": ["dialog", "file_chooser"] }));
    let from = t.events.len();
    t.js(&v, "navigator.geolocation.getCurrentPosition(() => { window.__g = 'ok' }, (e) => { window.__g = e.code })");
    t.tick();
    let ok = t.js(&v, "window.__g") == 1 && t.new_events(from, "permission_request").is_empty();
    t.check(ok, "unsubscribed permission request: denied by default, no event");

    // File chooser: subscribed, the embedder picks the files.
    let from = t.events.len();
    t.click(&v, "#f");
    let fc = t.wait_event("file_chooser", Some(&v), from);
    t.call("file_chooser_reply", json!({ "id": fc.as_ref().and_then(|e| e["id"].as_u64()).unwrap_or(0), "paths": [form.to_string_lossy()] }));
    let t0 = Instant::now();
    while t.js(&v, "document.getElementById('f').files.length") != 1 && t0.elapsed() < Duration::from_secs(5) {
        t.tick();
    }
    let ok = fc.is_some() && t.js(&v, "document.getElementById('f').files[0].name") == "form.html";
    t.check(ok, "file_chooser / file_chooser_reply fill <input type=file>");

    // Content settings: scripts off, languages, color scheme, popups.
    let cap = t.capture(&v);
    t.call("set_content_settings", json!({ "view": v, "javascript": false, "languages": ["de-DE", "en"], "color_scheme": "dark", "popups": false }));
    let dark = t.capture(&v);
    t.call("reload", json!({ "view": v }));
    t.wait_loaded(&[&v]);
    let ok = t.state(&v)["title"] == "Form" && t.js(&v, "navigator.languages.join()") == "de-DE,en";
    let lang = t.js(&v, "navigator.language");
    t.check(ok, &format!("javascript:false keeps page scripts from running; languages ({lang})"));
    t.check(dark != cap, "color_scheme dark switches prefers-color-scheme");
    let from = t.events.len();
    t.js(&v, "open('https://example.org/popup')");
    t.tick();
    let ok = t.new_events(from, "navigation_requested").is_empty();
    t.check(ok, "popups:false drops window.open");
    t.call("set_content_settings", json!({ "view": v, "javascript": true, "popups": true, "languages": [], "color_scheme": "light" }));
    t.call("close_view", json!({ "view": v }));

    // Offscreen targets: headless (capture only) and shared-memory frames with damage.
    let h = t.call("create_view", json!({ "url": form_url, "rect": rect }))["view"].as_str().unwrap_or("").to_string();
    t.wait_loaded(&[&h]);
    let ok = !t.capture(&h).is_empty() && t.host.views.iter().any(|w| w.id == h && w.hwnd == 0);
    t.check(ok, "headless view (no parent_hwnd): no window, capture works");
    t.call("close_view", json!({ "view": h }));
    let from = t.events.len();
    let r = t.call("create_view", json!({ "url": form_url, "rect": rect, "target": "shared_memory" }));
    let s = r["view"].as_str().unwrap_or("").to_string();
    let path = r["frames_path"].as_str().unwrap_or("").to_string();
    t.wait_loaded(&[&s]);
    let f1 = t.wait_event("frame_ready", Some(&s), from);
    let read = |e: &Value| -> Vec<u8> {
        let mut f = std::fs::File::open(&path).ok();
        let mut buf = vec![0u8; (e["width"].as_u64().unwrap_or(0) * e["height"].as_u64().unwrap_or(0) * 4) as usize];
        use std::io::Seek;
        let ok = f.as_mut().is_some_and(|f| f.seek(std::io::SeekFrom::Start(e["offset"].as_u64().unwrap_or(0))).is_ok() && f.read_exact(&mut buf).is_ok());
        if ok { buf } else { Vec::new() }
    };
    let px1 = f1.as_ref().map(read).unwrap_or_default();
    let ok = f1.as_ref().is_some_and(|e| e["width"] == 500 && e["height"] == 400) && px1.len() == 500 * 400 * 4 && px1.chunks(4).any(|p| p[0] != 0xff);
    t.check(ok, &format!("shared_memory view: frame_ready, pixels readable from {path}"));
    let from = t.events.len();
    t.click(&s, "#q");
    t.input(&s, json!({ "type": "text", "text": "shm" }));
    let f2 = t.wait_event("frame_ready", Some(&s), from);
    let px2 = f2.as_ref().map(read).unwrap_or_default();
    let dmg = f2.as_ref().map_or(json!(null), |e| e["damage"].clone());
    let ok = f2.as_ref().is_some_and(|e| e["seq"].as_u64() > f1.as_ref().and_then(|f| f["seq"].as_u64()) && e["damage"][3].as_u64().is_some_and(|h| h > 0 && h < 400)) && px2 != px1;
    t.check(ok, &format!("typing produces a new frame with a partial damage band {dmg} ({:.2} ms to store)", f2.as_ref().map_or(0.0, |e| e["copy_ms"].as_f64().unwrap_or(0.0))));
    t.call("close_view", json!({ "view": s }));
    t.check(!Path::new(&path).exists(), "closing the view removes its frames file");
    t.call("set_policy", json!({ "subscribe": ["permission_request"], "permissions": {} }));
}

/// A sarko-host child process spoken to over its stdio.
struct Child {
    proc: std::process::Child,
    id: u64,
    events: Vec<Value>,
}

impl Child {
    fn spawn(dir: &Path) -> Option<Child> {
        let exe = std::env::current_exe().ok()?;
        let proc = Command::new(exe).args(["--data-dir", &dir.display().to_string(), "--idle-secs", "3600"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().ok()?;
        let mut c = Child { proc, id: 0, events: Vec::new() };
        let hello = c.read()?;
        (hello["event"] == "hello").then_some(())?;
        c.call("hello", json!({ "protocol": 3 }))?;
        Some(c)
    }
    fn read(&mut self) -> Option<Value> {
        let out = self.proc.stdout.as_mut()?;
        let mut len = [0u8; 4];
        out.read_exact(&mut len).ok()?;
        let mut buf = vec![0u8; u32::from_le_bytes(len) as usize];
        out.read_exact(&mut buf).ok()?;
        serde_json::from_slice(&buf).ok()
    }
    /// Send a request, collect events until its response; the result if it succeeded.
    fn call(&mut self, method: &str, params: Value) -> Option<Value> {
        self.id += 1;
        let body = serde_json::to_vec(&json!({ "id": self.id, "method": method, "params": params })).ok()?;
        let input = self.proc.stdin.as_mut()?;
        input.write_all(&(body.len() as u32).to_le_bytes()).ok()?;
        input.write_all(&body).ok()?;
        input.flush().ok()?;
        loop {
            let m = self.read()?;
            if m["id"] == json!(self.id) {
                if m["ok"] != true {
                    println!("  child {method}: {}", m["error"]);
                }
                return (m["ok"] == true).then(|| m["result"].clone());
            }
            self.events.push(m);
        }
    }
    fn wait_loaded(&mut self, view: &str) -> bool {
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(20) {
            if self.call("get_state", json!({ "view": view })).is_some_and(|s| s["views"][0]["loading"] == false) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }
    fn js(&mut self, view: &str, code: &str) -> Value {
        self.call("execute_javascript", json!({ "view": view, "code": code })).map_or(Value::Null, |r| r["value"].clone())
    }
    fn exit(mut self) -> bool {
        let ok = self.call("shutdown", json!({})).is_some();
        drop(self.proc.stdin.take());
        ok && self.proc.wait().is_ok_and(|s| s.success())
    }
}

/// Restore after a host restart: host 1 saves a keyed view at exit, host 2 (another process)
/// restores it with its JS state; an unkeyed view is not kept.
pub fn restart(dir: &Path) -> bool {
    println!("  -- restore after host restart (two child hosts, {})", dir.display());
    let _ = std::fs::remove_dir_all(dir);
    let mut fails = 0;
    let mut check = |ok: bool, what: &str| {
        println!("  [{}] {what}", if ok { "ok" } else { "FAIL" });
        fails += !ok as usize;
    };
    let rect = json!({ "x": 0, "y": 0, "width": 400, "height": 300 });
    let Some(mut a) = Child::spawn(dir) else {
        check(false, "spawn host 1");
        return false;
    };
    let v = a.call("create_view", json!({ "url": "about:blitz", "rect": rect, "restore_key": "tab-1", "user_agent": "Restored/1" })).map_or(String::new(), |r| r["view"].as_str().unwrap_or("").to_string());
    let w = a.call("create_view", json!({ "url": "about:blitz", "rect": rect })).map_or(String::new(), |r| r["view"].as_str().unwrap_or("").to_string());
    let loaded = a.wait_loaded(&v) && a.wait_loaded(&w);
    a.js(&v, "window.mark = 42");
    a.call("navigate", json!({ "view": v, "url": "about:blank" }));
    a.wait_loaded(&v);
    a.call("go_back", json!({ "view": v }));
    a.wait_loaded(&v);
    a.js(&v, "window.mark = 43; document.title = 'marked'");
    check(loaded && a.js(&v, "window.mark") == 43, "host 1: keyed view with JS state");
    check(a.exit(), "host 1 exits cleanly");
    let saved = dir.join("view-tab-1.snap");
    check(saved.exists() && dir.join("view-tab-1.json").exists(), "its snapshot and state are kept under the restore key");

    let t0 = Instant::now();
    let Some(mut b) = Child::spawn(dir) else {
        check(false, "spawn host 2");
        return false;
    };
    let list = b.call("get_saved_views", json!({})).unwrap_or_default();
    check(list["views"].as_array().is_some_and(|l| l.len() == 1 && l[0]["key"] == "tab-1" && l[0]["snapshot"] == true), &format!("host 2 lists the saved view {}", list["views"]));
    let r = b.call("create_view", json!({ "url": "about:blank", "rect": rect, "restore_key": "tab-1" })).unwrap_or_default();
    let v2 = r["view"].as_str().unwrap_or("").to_string();
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    let st = b.call("get_state", json!({ "view": v2 })).unwrap_or_default();
    let s = &st["views"][0];
    check(r["restored"] == true && s["url"] == "about:blitz" && s["can_go_forward"] == true && s["title"] == "marked", &format!("create_view restore_key restores url, history and title ({ms:.0} ms from spawn; {} {} {})", s["url"], s["can_go_forward"], s["title"]));
    check(b.js(&v2, "window.mark") == 43, "the page's JS state survived the host restart");
    check(b.js(&v2, "navigator.userAgent") == "Restored/1", "view settings (user agent) restored");
    let from = b.events.len();
    b.js(&v2, "console.log('channel ok')");
    let _ = b.call("get_state", json!({}));
    check(b.events[from..].iter().any(|e| e["event"] == "console_message" && e["message"] == "channel ok"), "the page -> host channel works in the restored page");
    check(b.call("close_view", json!({ "view": v2 })).is_some() && !saved.exists(), "closing it discards the saved view");
    check(b.exit(), "host 2 exits cleanly");
    let _ = std::fs::remove_dir_all(dir);
    fails == 0
}
