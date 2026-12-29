//! Web platform integration test (src/web): a local HTTP/WebSocket/SSE server, the page
//! tests/web/web.html run in a real tab, then a cross-process revive that checks canvas
//! pixels, localStorage, IndexedDB and the socket closed by hibernation in a fresh process.
//!
//!   cargo test -p blitz-arena --test web --profile fast -- --nocapture

use blitz_arena::arena::{self, Arena};
use blitz_arena::common;
use blitz_arena::engine::*;
use blitz_arena::net;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[global_allocator]
static GLOBAL: arena::Router = arena::Router;

const W: usize = 800;
const H: usize = 600;

fn boot(profile: &Path) -> (App, Arena) {
    string_cache::set_dynamic_set_locator(atom_locator);
    std::fs::create_dir_all(profile).unwrap();
    assert!(foldhash::set_global_seed(profile_seed(profile)), "hash seed already set");
    let files = common::pack::map();
    let statics = prewarm(&files);
    let statics_fp = statics.used();
    let chrome = Arena::create().expect("chrome arena");
    let app = App {
        tabs: Vec::new(),
        active: 0,
        next_tab: 1,
        next_req: 1,
        fetcher: net::Fetcher::new(),
        handlers: HashMap::new(),
        doc_reqs: HashMap::new(),
        script_reqs: HashMap::new(),
        js_fetch_reqs: HashMap::new(),
        js_enabled: true,
        renderer: None,
        files,
        statics_fp,
        chrome: Some(chrome),
        chrome_buf: Vec::new(),
        chrome_dirty: true,
        content_dirty: true,
        anim_frames: Default::default(),
        edit: None,
        w: W,
        h: H,
        hover: None,
        status: String::new(),
        exiting: false,
        shell: Default::default(),
        overrides: Default::default(),
        remote: None,
        insets: Default::default(),
        events: None,
        host_lines: Vec::new(),
        visible: true,
        shown_views: Vec::new(),
        waking: None,
        idle_after: Duration::from_secs(3600),
        dir: profile.to_path_buf(),
    };
    (app, statics)
}

// ------------------------------------------------------------------------------- server

fn head(s: &mut TcpStream) -> Option<(String, Vec<(String, String)>)> {
    let mut buf = Vec::new();
    let mut b = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        if s.read(&mut b).ok()? == 0 {
            return None;
        }
        buf.push(b[0]);
    }
    let text = String::from_utf8_lossy(&buf).to_string();
    let mut lines = text.split("\r\n");
    let path = lines.next()?.split_whitespace().nth(1)?.to_string();
    let headers = lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string())).collect();
    Some((path, headers))
}

fn reply(s: &mut TcpStream, ct: &str, extra: &str, body: &str) {
    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n{body}", body.len());
}

fn ws_echo(mut s: TcpStream, key: &str) {
    let _ = write!(s, "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n", blitz_arena::web::ws_accept_key(key));
    loop {
        let mut h = [0u8; 2];
        if s.read_exact(&mut h).is_err() {
            return;
        }
        let op = h[0] & 0x0f;
        let mut len = (h[1] & 0x7f) as usize;
        if len == 126 {
            let mut l = [0u8; 2];
            let _ = s.read_exact(&mut l);
            len = u16::from_be_bytes(l) as usize;
        } else if len == 127 {
            let mut l = [0u8; 8];
            let _ = s.read_exact(&mut l);
            len = u64::from_be_bytes(l) as usize;
        }
        let mut mask = [0u8; 4];
        let _ = s.read_exact(&mut mask);
        let mut data = vec![0u8; len];
        let _ = s.read_exact(&mut data);
        for (i, b) in data.iter_mut().enumerate() {
            *b ^= mask[i % 4];
        }
        let mut f = vec![0x80 | op];
        if len < 126 {
            f.push(len as u8);
        } else {
            f.push(126);
            f.extend_from_slice(&(len as u16).to_be_bytes());
        }
        f.extend_from_slice(&data);
        let _ = s.write_all(&f);
        if op == 8 {
            return;
        }
    }
}

fn handle(mut s: TcpStream) {
    let Some((path, headers)) = head(&mut s) else { return };
    let header = |k: &str| headers.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or_default();
    match path.as_str() {
        "/web.html" => reply(&mut s, "text/html", "Set-Cookie: srv=1; Path=/\r\nSet-Cookie: secret=1; Path=/; HttpOnly\r\n", include_str!("web.html")),
        "/echo-cookie" => reply(&mut s, "text/plain", "", &header("cookie")),
        "/worker.js" => reply(&mut s, "text/javascript", "", "onmessage = async (e) => { const r = await fetch('/hello.txt'); postMessage(e.data.replace('ing', 'ong') + ':' + await r.text()); };"),
        "/hello.txt" => reply(&mut s, "text/plain", "", "hello-from-server"),
        "/frame.html" => reply(&mut s, "text/html", "", "<p>frame</p>"),
        "/sse" => {
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n");
            let _ = s.write_all(b": comment\n\ndata: one\n\ndata: two\ndata: lines\n\nid: 7\nevent: done\ndata: 3\n\n");
            let _ = s.flush();
            std::thread::sleep(Duration::from_secs(5));
        }
        "/ws" => ws_echo(s, &header("sec-websocket-key")),
        _ => {
            let _ = write!(s, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    }
}

fn serve() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || handle(s));
        }
    });
    port
}

// ------------------------------------------------------------------------------- test

fn title(app: &App) -> String {
    app.tabs[0].root().and_then(|r| r.doc.query_selector("title").ok().flatten().map(|n| r.doc.get_node(n).unwrap().text_content())).unwrap_or_default()
}

fn pump_until(app: &mut App, secs: u64, done: impl Fn(&str) -> bool) -> String {
    let t0 = Instant::now();
    let mut buf = vec![0u32; W * H];
    while t0.elapsed() < Duration::from_secs(secs) {
        app.pump_network();
        app.tick_js();
        app.content_dirty = true;
        app.render_content(&mut buf);
        let t = title(app);
        if done(&t) {
            return t;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    title(app)
}

fn content_hash(app: &mut App) -> (u64, Vec<u32>) {
    use std::hash::{Hash, Hasher};
    let mut buf = vec![0u32; W * H];
    app.content_dirty = true;
    app.render_content(&mut buf);
    let px = buf[CHROME_H * W..].to_vec();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    px.hash(&mut h);
    (h.finish(), px)
}

fn eval(app: &App, code: &str) {
    let tab = &app.tabs[0];
    let (a, r) = (tab.arena().unwrap(), tab.root().unwrap());
    let ctx = r.js.ctx as *mut blitz_arena::js::Context;
    a.enter(|| blitz_arena::js::eval(ctx, code, "test-eval"));
}

fn parent(profile: PathBuf) {
    let port = serve();
    let (mut app, _statics) = boot(&profile);
    let _ = std::fs::remove_file(profile.join("session.txt"));
    app.new_tab(&format!("http://127.0.0.1:{port}/web.html"));
    let t = pump_until(&mut app, 40, |t| t.starts_with("WEB DONE"));
    let results = app.tabs[0].root().map(|r| r.doc.get_element_by_id("results").and_then(|n| r.doc.get_node(n)).map(|n| n.text_content()).unwrap_or_default()).unwrap_or_default();
    println!("{t}\n{results}");
    let (h, px) = content_hash(&mut app);
    // Canvas at (0, 0) in the content area: red at (5, 5).
    println!("canvas pixel (5,5) on screen: {:06x}", px[5 * W + 5]);
    assert!(t.starts_with("WEB DONE"), "page did not finish: {t}");
    let (n, m) = t["WEB DONE ".len()..].split_once('/').unwrap();
    assert_eq!(n, m, "failures:\n{results}");
    assert_eq!(px[5 * W + 5], 0xff0000, "canvas not composited");
    app.save_session();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["web_platform", "--exact", "--nocapture"])
        .env("WEB_CHILD", profile.display().to_string())
        .env("EXPECT", h.to_string())
        .output()
        .unwrap();
    let so = String::from_utf8_lossy(&out.stdout);
    println!("--- child ---\n{so}");
    if !out.status.success() {
        println!("--- child stderr ---\n{}", String::from_utf8_lossy(&out.stderr));
    }
    assert!(so.contains("CHILD OK"), "cross-process revive check failed");
}

fn child(profile: PathBuf) {
    let (mut app, _statics) = boot(&profile);
    assert!(app.restore_session(), "no session");
    app.ensure_live();
    println!("revive: {}", app.tabs[0].note);
    let (h, _) = content_hash(&mut app);
    let want: u64 = std::env::var("EXPECT").unwrap().parse().unwrap();
    println!("pixels identical to parent: {}", h == want);
    // One loop iteration first, as in the browser: binds the profile store to app.dir.
    app.tick_js();
    eval(
        &app,
        r#"(async () => {
          const ctx = document.getElementById('c').getContext('2d');
          const px = Array.from(ctx.getImageData(5, 5, 1, 1).data).join(',');
          const ls = localStorage.getItem('persist');
          const ws = window.__ws ? window.__ws.readyState : -1;
          const db = await new Promise((res) => { const r = indexedDB.open('keyval-store'); r.onsuccess = () => res(r.result); r.onerror = () => res(null); });
          const v = await new Promise((res) => { const r = db.transaction('keyval').objectStore('keyval').get('k'); r.onsuccess = () => res(r.result); r.onerror = () => res(null); });
          document.title = 'CHILD ' + [px, ls, ws, v && v.deep[1].x].join(' ');
        })();"#,
    );
    let t = pump_until(&mut app, 10, |t| t.starts_with("CHILD"));
    println!("{t}");
    let ok = h == want && t == "CHILD 255,0,0,255 kept-42 3 2";
    println!("{}", if ok { "CHILD OK" } else { "CHILD FAILED" });
    std::mem::forget(app);
}

#[test]
fn web_platform() {
    // Deep JS recursion and layouts want the browser's 32 MiB main-thread stack.
    let run = || match std::env::var("WEB_CHILD") {
        Ok(p) => child(PathBuf::from(p)),
        Err(_) => {
            let profile = std::env::temp_dir().join(format!("sarko-web-test-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&profile);
            parent(profile)
        }
    };
    let h = std::thread::Builder::new().stack_size(32 << 20).spawn(run).unwrap();
    if let Err(e) = h.join() {
        std::panic::resume_unwind(e);
    }
}
