//! `browser --selftest --forms`: logins and multi-page flows against a loopback HTTP server
//! started here (no external network): typed login + POST + 303 + cookie, implicit
//! submission, multipart with a file input, formaction/formmethod, validation, the submit
//! event, form.submit(), history (pushState / popstate / fragments / hashchange), location,
//! target=_blank + opener, fetch / XHR with FormData / URLSearchParams / headers, redirect
//! method rules, Basic and Digest auth, Content-Disposition downloads, meta refresh, a page
//! without JS, and a cross-process revive keeping typed values, chosen files and history.
//! `--forms-live` adds real sites (network required).

use crate::chrome::CHROME_H;
use crate::engine::App;
use crate::input::Mods;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub(crate) struct Checks(pub(crate) u32, pub(crate) u32);
impl Checks {
    pub(crate) fn check(&mut self, name: &str, ok: bool, detail: impl AsRef<str>) {
        let d: String = detail.as_ref().chars().take(300).collect();
        println!("  {} {name} {}", if ok { "PASS" } else { "FAIL" }, d.replace('\n', "\\n"));
        if ok { self.0 += 1 } else { self.1 += 1 }
    }
}

// ---------------------------------------------------------------------------------------
// Loopback server.

const FORM: &str = r##"<!doctype html><html><head><title>forms fixture</title>
<style>input,button,textarea,select{display:block;margin:2px;width:300px;height:22px} #big{height:1500px}</style></head><body>
<form id=login action="/login" method=post>
 <input id=user name=user><input id=pass name=pass type=password><button id=go>Log in</button>
</form>
<form id=multi action="/echo" method=post enctype="multipart/form-data">
 <input id=note name=note value="hello world"><input id=file name=up type=file>
 <select id=color name=color><option value=r>Red</option><option value=g selected>Green</option></select>
 <input type=checkbox name=agree value=yes checked><input type=checkbox name=nope>
 <textarea id=ta name=ta>line1
line2</textarea>
 <button id=send name=action value=send>Send</button>
 <button id=alt name=action value=alt formaction="/echo?alt=1" formmethod=get>Alt</button>
</form>
<form id=valid action="/echo" method=post>
 <input id=email name=email type=email required><input id=num name=num type=number min=1 max=5><button id=vsub>Go</button>
</form>
<form id=prevent action="/echo"><input name=q value=x><button id=psub>P</button></form>
<a id=frag href="#target">frag</a> <a id=blank href="/echo?blank=1" target=_blank>blank</a> <a id=dl href="/file.txt" download>dl</a>
<div id=big></div><h2 id=target>Target</h2>
<script>
for (const el of document.querySelectorAll('[id]')) window[el.id] = el;
window.__ev = [];
window.__clicks = [];
addEventListener('click', (e) => __clicks.push(e.target.localName + '#' + e.target.id + ':' + e.defaultPrevented));
window.__marker = 'same-document';
document.getElementById('login').addEventListener('submit', (e) => __ev.push('submit:' + (e.submitter && e.submitter.id)));
document.getElementById('prevent').addEventListener('submit', (e) => { e.preventDefault(); __ev.push('prevented'); });
document.getElementById('email').addEventListener('invalid', () => __ev.push('invalid:email'));
document.getElementById('file').addEventListener('change', (e) => __ev.push('change:' + e.target.files.length + ':' + e.target.files[0].name));
addEventListener('popstate', (e) => __ev.push('popstate:' + JSON.stringify(e.state)));
addEventListener('hashchange', (e) => __ev.push('hashchange:' + e.newURL.split('#')[1]));
</script></body></html>"##;

const NOJS: &str = r#"<!doctype html><title>no js</title><style>button{display:block;width:200px;height:30px}</style>
<form action="/echo" method=post><input name=a value="1 2"><input name=b value="x&y"><button id=b>Send</button></form>"#;

/// Bytes as ASCII text: printable ASCII and LF as is, everything else as \xNN (so the HTML
/// parser's CRLF and NUL handling cannot hide what was sent).
fn vis(b: &[u8]) -> String {
    b.iter().map(|&c| if c == b'\n' || ((0x20..0x7f).contains(&c) && c != b'\\') { (c as char).to_string() } else { format!("\\x{c:02x}") }).collect()
}

fn v(s: &str) -> String {
    vis(s.as_bytes())
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

pub(crate) struct Req {
    pub(crate) method: String,
    pub(crate) path: String,
    headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

impl Req {
    fn h(&self, k: &str) -> &str {
        self.headers.iter().find(|(n, _)| n == k).map_or("", |(_, v)| v.as_str())
    }
}

pub(crate) fn read_req(s: &mut TcpStream) -> Option<Req> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let head_end = loop {
        let n = s.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.lines();
    let mut first = lines.next()?.split(' ');
    let (method, path) = (first.next()?.to_string(), first.next()?.to_string());
    let headers: Vec<(String, String)> = lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string())).collect();
    let len: usize = headers.iter().find(|(k, _)| k == "content-length").and_then(|(_, v)| v.parse().ok()).unwrap_or(0);
    let mut body = buf[head_end..].to_vec();
    while body.len() < len {
        let n = s.read(&mut tmp).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    Some(Req { method, path, headers, body })
}

fn digest_ok(r: &Req) -> bool {
    let a = r.h("authorization");
    let Some(rest) = a.strip_prefix("Digest ") else { return false };
    let get = |k: &str| {
        rest.split(", ").find_map(|p| p.strip_prefix(&format!("{k}="))).map(|v| v.trim_matches('"').to_string()).unwrap_or_default()
    };
    let md5 = |s: String| crate::net::md5_hex(s.as_bytes());
    let ha1 = md5(format!("{}:sarko-digest:pass", get("username")));
    let ha2 = md5(format!("{}:{}", r.method, get("uri")));
    let want = md5(format!("{ha1}:{}:{}:{}:{}:{ha2}", get("nonce"), get("nc"), get("cnonce"), get("qop")));
    get("nonce") == "n0nce" && get("response") == want
}

/// What a page's first script sees.
const BOOT: &str = "<!doctype html><html class=real><head><title>b</title><script>
const nav = performance.getEntriesByType('navigation');
var seen = [location.href, origin, document.baseURI, isSecureContext,
  document.documentElement.className === 'real' && document.documentElement.ownerDocument === document && document.firstChild === document.doctype && document.childNodes.length === 2, document.visibilityState,
  nav.length, nav[0].name, nav[0].responseStatus].join('|');
</script></head><body>x</body></html>";

fn route(r: &Req) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let html = |s: String| (200u16, vec![("Content-Type".to_string(), "text/html; charset=utf-8".to_string())], s.into_bytes());
    let redirect = |code: u16, to: &str| (code, vec![("Location".to_string(), to.to_string())], Vec::new());
    let path = r.path.split('?').next().unwrap_or("");
    match (r.method.as_str(), path) {
        ("GET", "/form") => html(FORM.to_string()),
        ("GET", "/nojs") => html(NOJS.to_string()),
        ("POST", "/login") => {
            if String::from_utf8_lossy(&r.body) == "user=tom&pass=secret%21" {
                let mut res = redirect(303, "/secure");
                res.1.push(("Set-Cookie".into(), "sid=s3cr3t; Path=/; HttpOnly".into()));
                res
            } else {
                html(format!("<p id=msg>bad login: {}</p>", esc(&String::from_utf8_lossy(&r.body))))
            }
        }
        ("GET", "/secure") if r.h("cookie").contains("sid=s3cr3t") => html("<title>secure</title><h1 id=msg>Welcome tom</h1>".into()),
        ("GET", "/secure") => redirect(302, "/form"),
        (_, "/echo") => {
            let mut raw = format!("{}\n{}\n{}\n{}\n", r.method, r.h("content-type"), r.h("x-test"), r.path).into_bytes();
            raw.extend_from_slice(&r.body);
            html(format!("<title>echo</title><pre id=echo>{}</pre>", esc(&vis(&raw))))
        }
        ("POST", "/r307") => redirect(307, "/echo?from=307"),
        ("POST", "/r302") => redirect(302, "/echo?from=302"),
        ("GET", "/basic") if r.h("authorization") == "Basic dXNlcjpwYXNz" => html("<title>basic</title><p id=msg>basic ok</p>".into()),
        ("GET", "/basic") => (401, vec![("WWW-Authenticate".into(), "Basic realm=\"sarko-basic\"".into())], b"no".to_vec()),
        ("GET", "/digest") if digest_ok(r) => html("<title>digest</title><p id=msg>digest ok</p>".into()),
        ("GET", "/digest") => (401, vec![("WWW-Authenticate".into(), "Digest realm=\"sarko-digest\", nonce=\"n0nce\", qop=\"auth\", opaque=\"op\"".into())], b"no".to_vec()),
        ("GET", "/file.txt") => (200, vec![("Content-Type".into(), "text/plain".into()), ("Content-Disposition".into(), "attachment; filename=\"report.txt\"".into())], b"downloaded bytes".to_vec()),
        // A body larger than one network read (streamed in many chunks).
        ("GET", "/big") => {
            let items: Vec<String> = (0..20000).map(|i| format!("{{\"i\":{i}}}")).collect();
            (200, vec![("Content-Type".into(), "application/json".into())], format!("{{\"items\":[{}]}}", items.join(",")).into_bytes())
        }
        ("GET", "/boot") => html(BOOT.to_string()),
        ("GET", "/boot-away") => redirect(302, &format!("http://{}/boot?away", r.h("host").replace("127.0.0.1", "localhost"))),
        ("GET", "/refresh") => html("<title>refresh</title><meta http-equiv=refresh content=\"0; url=/echo?from=refresh\">".into()),
        _ => (404, Vec::new(), b"not found".to_vec()),
    }
}

fn serve(l: TcpListener) {
    for s in l.incoming() {
        let Ok(mut s) = s else { continue };
        std::thread::spawn(move || {
            let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
            let Some(r) = read_req(&mut s) else { return };
            let (code, headers, body) = route(&r);
            let mut out = format!("HTTP/1.1 {code} X\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
            for (k, v) in headers {
                out += &format!("{k}: {v}\r\n");
            }
            out += "\r\n";
            let _ = s.write_all(out.as_bytes());
            let _ = s.write_all(&body);
        });
    }
}

// ---------------------------------------------------------------------------------------
// Driving the engine.

pub(crate) fn pump(app: &mut App, ms: u64) {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(ms) {
        app.pump_network();
        app.tick_js();
        // Close requests are the host's to answer (the browser queues them).
        for e in app.take_tab_events() {
            if let crate::api::TabEvent::CloseRequested { tab } = e {
                if let Some(i) = app.tab_index(tab) {
                    app.close_tab(i);
                }
            }
        }
        app.tick_input();
        // What the browser shell does with document navigations (links, GET forms).
        if let Some((i, u)) = app.take_navigation() {
            app.load(i, u, true);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn idle(app: &App) -> bool {
    app.tabs.iter().all(|t| t.doc_req.is_none() && t.pending == 0 && !t.root().is_some_and(|r| r.js.busy()))
}

/// Pump until `cond` holds (or `secs` pass).
pub(crate) fn until(app: &mut App, secs: u64, cond: impl Fn(&mut App) -> bool) -> bool {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(secs) {
        pump(app, 15);
        if idle(app) && cond(app) {
            return true;
        }
    }
    false
}

/// Run JS in the active tab and return `String(expr)` (through document.title).
pub(crate) fn eval(app: &mut App, expr: &str) -> String {
    let i = app.active;
    let tab = &app.tabs[i];
    let (Some(a), Some(r)) = (tab.arena(), tab.root()) else { return "<no tab>".into() };
    if !r.js.has_ctx() {
        return "<no js>".into();
    }
    let ctx = r.js.ctx as *mut crate::js::Context;
    let code = format!("try {{ document.title = 'R:' + String({expr}); }} catch (e) {{ document.title = 'R:ERR ' + e; }}");
    a.enter(|| crate::js::eval(ctx, &code, "forms-selftest"));
    // The raw title text (App::refresh_title collapses whitespace).
    let doc = &app.tabs[i].root().unwrap().doc;
    let t = doc.query_selector("title").ok().flatten().and_then(|n| doc.get_node(n)).map(|n| n.text_content()).unwrap_or_default();
    t.strip_prefix("R:").unwrap_or(&t).to_string()
}

fn text(app: &App, id: &str) -> String {
    let Some(r) = app.tabs[app.active].root() else { return String::new() };
    r.doc.get_element_by_id(id).and_then(|n| r.doc.get_node(n)).map(|n| n.text_content()).unwrap_or_default()
}

fn url(app: &App) -> String {
    app.tabs[app.active].url().to_string()
}

/// Window coordinates of an element's centre.
fn at(app: &App, id: &str) -> Option<(f32, f32)> {
    let r = app.tabs[app.active].root()?;
    // An id, or a CSS selector when it starts with '='.
    let n = match id.strip_prefix('=') {
        Some(sel) => r.doc.query_selector(sel).ok().flatten()?,
        None => r.doc.get_element_by_id(id)?,
    };
    let rect = r.doc.get_client_bounding_rect(n)?;
    Some(((rect.x + rect.width / 2.0) as f32, (rect.y + rect.height / 2.0) as f32))
}

fn click(app: &mut App, id: &str) -> bool {
    let mut buf = vec![0u32; app.w * app.h];
    app.render_content(&mut buf); // layout current
    let Some((x, y)) = at(app, id) else { return false };
    app.pointer_down(x, y, 0, Mods::default());
    app.pointer_up(x, y, 0, Mods::default());
    true
}

fn open(app: &mut App, u: &str) -> bool {
    let i = app.active;
    app.load(i, u.to_string(), true);
    until(app, 15, |a| a.tabs[a.active].root().is_some() && a.tabs[a.active].doc_req.is_none())
}

fn echo(app: &App) -> String {
    text(app, "echo")
}

fn back(app: &mut App) {
    let i = app.active;
    if app.tabs[i].hist > 0 {
        app.tabs[i].hist -= 1;
        let u = app.tabs[i].url().to_string();
        app.load(i, u, false);
    }
}

fn scratch() -> PathBuf {
    let d = std::env::temp_dir().join(format!("sarko-forms-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&d);
    d
}

const FILE_BYTES: &[u8] = b"file-bytes\x00\x01\xffend";

pub fn run(app: &mut App, child: bool) -> bool {
    if std::env::args().any(|a| a == "--forms-live") {
        return live(app);
    }
    let mut c = Checks(0, 0);
    super::set_auth_responder(Some(|ch| match ch.realm.as_str() {
        "sarko-basic" => Some(("user".into(), "pass".into())),
        "sarko-digest" => Some(("user".into(), "pass".into())),
        _ => None,
    }));
    if child {
        return run_child(app, &mut c);
    }
    let l = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let base = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
    std::thread::spawn(move || serve(l));
    let dir = scratch();
    let file = dir.join("a.txt");
    let _ = std::fs::write(&file, FILE_BYTES);
    super::set_test_files(Some(vec![file.clone()]));
    let downloads = dir.join("downloads");
    let _ = std::fs::remove_dir_all(&downloads);
    app.fetcher.set_interceptor(Some(super::download_interceptor(Some(downloads.clone()))));
    let _ = std::fs::remove_file(app.dir.join("session.txt"));

    println!("forms selftest against {base}");
    app.new_tab(&format!("{base}/form"));
    let loaded = until(app, 15, |a| a.tabs[0].root().is_some_and(|r| r.js.has_ctx()));
    c.check("fixture loads with JS", loaded, url(app));
    // fetch()/XHR bodies arrive in many chunks; text()/json()/responseText see all of them.
    eval(app, "(window.__big = 'pending', fetch('/big').then((r) => r.json()).then((j) => { window.__big = j.items.length; }, (e) => { window.__big = 'ERR ' + e; }), window.__bigx = 'pending', (() => { const x = new XMLHttpRequest(); x.open('GET', '/big'); x.onload = () => { try { window.__bigx = JSON.parse(x.responseText).items.length; } catch (e) { window.__bigx = 'ERR ' + e; } }; x.send(); })(), 1)");
    pump(app, 3000);
    let big = eval(app, "window.__big + '/' + window.__bigx");
    c.check("large streamed bodies complete (fetch json, XHR)", big == "20000/20000", &big);

    // 1. Typed login, implicit submission (Enter clicks the default button), POST, 303, cookie.
    click(app, "user");
    app.text_input("tom");
    click(app, "pass");
    app.text_input("secret!");
    c.check("typed values readable from JS", eval(app, "user.value + '/' + pass.value") == "tom/secret!", eval(app, "user.value + '/' + pass.value"));
    let (ms, _) = app.sleep(0).map_err(|e| println!("  sleep: {e}")).unwrap_or((0.0, 0));
    let woke = app.wake(0).is_ok();
    c.check("typed values survive hibernate + revive", woke && eval(app, "user.value + '/' + pass.value") == "tom/secret!", format!("{ms:.1} ms"));
    click(app, "pass");
    app.key_down("Enter", "Enter", Mods::default());
    c.check("Enter fires submit with the default button as submitter", eval(app, "__ev.join(',')") == "submit:go", eval(app, "__ev.join(',')"));
    let ok = until(app, 15, |a| url(a).ends_with("/secure"));
    c.check("POST login -> 303 -> GET with cookie", ok && text(app, "msg") == "Welcome tom", format!("{} {}", url(app), text(app, "msg")));
    c.check("session cookie stored", crate::net::cookies(Some(&base)).iter().any(|k| k.name == "sid"), "");
    let t = &app.tabs[0];
    c.check("history after POST-redirect-GET", t.history.len() == 2 && t.hist == 1, format!("{:?}", t.history));

    // 2. File input + multipart POST with submitter, select, checkboxes, textarea.
    open(app, &format!("{base}/form"));
    click(app, "file");
    until(app, 5, |a| eval(a, "__ev.join(',')").contains("change"));
    c.check("file dialog -> change event, FileList", eval(app, "__ev.join(',')") == "change:1:a.txt", eval(app, "__ev.join(',') + ' clicks ' + __clicks.join(',')"));
    eval(app, "(() => { const r = new FileReader(); r.onload = () => { window.__fr = Array.from(new Uint8Array(r.result)).join(','); }; r.readAsArrayBuffer(file.files[0]); return 1; })()");
    pump(app, 50);
    let want: String = FILE_BYTES.iter().map(|b| b.to_string()).collect::<Vec<_>>().join(",");
    c.check("FileReader reads the chosen file's bytes", eval(app, "window.__fr") == want, eval(app, "window.__fr"));
    c.check("FormData(form) sees fields and the File", eval(app, "(() => { const f = new FormData(multi); return [f.get('note'), f.get('color'), f.get('agree'), f.has('nope'), f.get('up').name, f.get('up').size].join('|'); })()") == format!("hello world|g|yes|false|a.txt|{}", FILE_BYTES.len()), eval(app, "(() => { const f = new FormData(multi); return [f.get('note'), f.get('color'), f.get('agree'), f.has('nope'), f.get('up').name].join('|'); })()"));
    eval(app, "color.value = 'r'");
    click(app, "send");
    until(app, 15, |a| url(a).contains("/echo"));
    let e = echo(app);
    let file_part = [b"name=\"up\"; filename=\"a.txt\"\r\nContent-Type: text/plain\r\n\r\n" as &[u8], FILE_BYTES, b"\r\n"].concat();
    let ok = e.starts_with("POST\nmultipart/form-data; boundary=")
        && e.contains(&v("name=\"note\"\r\n\r\nhello world\r\n"))
        && e.contains(&vis(&file_part))
        && e.contains(&v("name=\"color\"\r\n\r\nr\r\n"))
        && e.contains(&v("name=\"agree\"\r\n\r\nyes"))
        && !e.contains("nope")
        && e.contains(&v("line1\r\nline2"))
        && e.contains(&v("name=\"action\"\r\n\r\nsend"));
    c.check("multipart POST: fields, file bytes, select, checkbox, textarea, submitter", ok, &e);

    // 3. formaction + formmethod=get on the submitter.
    open(app, &format!("{base}/form"));
    click(app, "alt");
    until(app, 15, |a| url(a).contains("/echo"));
    let e = echo(app);
    c.check("formaction/formmethod GET with submitter value", e.starts_with("GET\n") && e.contains("/echo?note=hello+world&up=&color=g&agree=yes&ta=line1%0D%0Aline2&action=alt"), &e);

    // 4. Validation, then requestSubmit.
    open(app, &format!("{base}/form"));
    click(app, "vsub");
    pump(app, 100);
    c.check("required field blocks submission, fires invalid", url(app).ends_with("/form") && eval(app, "__ev.join(',')") == "invalid:email", format!("{} {}", url(app), eval(app, "__ev.join(',')")));
    let vv = eval(app, "(() => { email.value = 'bad'; const a = email.validity.typeMismatch; email.value = 'a@b.co'; num.value = '9'; const b = num.validity.rangeOverflow && !valid.checkValidity(); num.value = '3'; return [a, b, valid.checkValidity(), email.validationMessage === ''].join(); })()");
    c.check("type=email / number range / checkValidity", vv == "true,true,true,true", &vv);
    eval(app, "valid.requestSubmit()");
    until(app, 15, |a| url(a).contains("/echo"));
    let e = echo(app);
    c.check("requestSubmit after fixing the fields", e == "POST\napplication/x-www-form-urlencoded\n\n/echo\nemail=a%40b.co&num=3", &e);

    // 5. submit event preventDefault; form.submit() bypasses it.
    open(app, &format!("{base}/form"));
    click(app, "psub");
    pump(app, 100);
    c.check("preventDefault in submit cancels navigation", url(app).ends_with("/form") && eval(app, "__ev.join(',')") == "prevented", eval(app, "__ev.join(',')"));
    eval(app, "prevent.submit()");
    until(app, 15, |a| url(a).contains("/echo"));
    c.check("form.submit() skips the submit event", echo(app).starts_with("GET\n") && url(app).ends_with("/echo?q=x"), url(app));

    // 6. History: pushState / replaceState / back / popstate, same document.
    open(app, &format!("{base}/form"));
    let len0 = app.tabs[0].history.len();
    eval(app, "history.pushState({a: 1}, '', '?p=1'), history.pushState({a: 2}, '', '?p=2')");
    pump(app, 30);
    c.check("pushState changes URL and tab history", url(app).ends_with("/form?p=2") && app.tabs[0].history.len() == len0 + 2 && eval(app, "history.length") == (len0 + 2).to_string(), format!("{} {:?}", url(app), app.tabs[0].history));
    back(app);
    pump(app, 30);
    c.check("back to a pushState entry: popstate with its state, no reload", eval(app, "__ev.join(',') + '|' + location.search + '|' + window.__marker") == "popstate:{\"a\":1}|?p=1|same-document", eval(app, "__ev.join(',') + '|' + location.search + '|' + window.__marker"));
    eval(app, "history.replaceState({r: 1}, '', '?r=1')");
    pump(app, 30);
    c.check("replaceState rewrites the current entry", app.tabs[0].url().ends_with("/form?r=1") && eval(app, "JSON.stringify(history.state)") == "{\"r\":1}", url(app));
    eval(app, "history.back()");
    pump(app, 50);
    c.check("history.back() from JS", eval(app, "location.pathname + location.search + '|' + JSON.stringify(history.state)") == "/form|null", eval(app, "location.pathname + location.search + '|' + JSON.stringify(history.state)"));

    // 7. Fragment link: scroll, entry, popstate then hashchange; back restores.
    open(app, &format!("{base}/form"));
    let n0 = app.tabs[0].history.len();
    click(app, "frag");
    pump(app, 50);
    let scroll = app.tabs[0].root().map_or(0.0, |r| r.scroll);
    c.check("fragment link: scrolls, new entry, popstate + hashchange", scroll > 500.0 && url(app).ends_with("#target") && app.tabs[0].history.len() == n0 + 1 && eval(app, "__ev.join(',')") == "popstate:null,hashchange:target", format!("scroll {scroll} {} {}", url(app), eval(app, "__ev.join(',')")));
    back(app);
    pump(app, 50);
    c.check("back from fragment: popstate + hashchange, same document", url(app).ends_with("/form") && eval(app, "__ev.join(',')").starts_with("popstate:null,hashchange:target,popstate:null") && eval(app, "window.__marker") == "same-document", eval(app, "__ev.join(',')"));

    // 8. location.replace keeps the history length; location.hash setter.
    let h = app.tabs[0].hist;
    eval(app, "location.hash = 'x1'");
    pump(app, 30);
    c.check("location.hash setter", url(app).ends_with("#x1") && app.tabs[0].hist == h + 1, url(app));
    let n = app.tabs[0].history.len();
    eval(app, "location.replace('/echo?replaced=1')");
    until(app, 15, |a| url(a).contains("/echo"));
    c.check("location.replace does not add an entry", url(app).ends_with("/echo?replaced=1") && app.tabs[0].history.len() == n, format!("{:?}", app.tabs[0].history));

    // 9. target=_blank opens a tab with window.opener.
    open(app, &format!("{base}/form"));
    click(app, "blank");
    pump(app, 30);
    let opened = app.tabs.len() == 2 && app.active == 1;
    until(app, 15, |a| a.tabs.len() == 2 && a.tabs[1].root().is_some() && a.tabs[1].doc_req.is_none());
    c.check("target=_blank opens a new tab", opened && app.tabs.get(1).is_some_and(|t| t.url().ends_with("/echo?blank=1")), format!("{} tabs", app.tabs.len()));
    if app.tabs.len() == 2 {
        app.close_tab(1);
        app.activate(0);
    }
    c.check("window.open returns a handle", eval(app, "typeof window.open('/echo?w=1')") == "object", "");
    pump(app, 30);
    let opener = app.tabs.len() == 2;
    if opener {
        until(app, 15, |a| a.tabs[1].root().is_some() && a.tabs[1].doc_req.is_none());
        // The echo page has no scripts: give it a context to ask.
        let (a, r) = (app.tabs[1].arena().unwrap(), app.tabs[1].root().unwrap());
        let p = r as *mut crate::engine::Root;
        a.enter(|| crate::jsdom::ensure_ctx(p));
        c.check("window.opener in the opened tab", eval(app, "!!window.opener") == "true", eval(app, "!!window.opener"));
        eval(app, "window.close()");
        pump(app, 30);
        c.check("window.close() closes a tab a page opened", app.tabs.len() == 1 && app.active == 0, format!("{} tabs", app.tabs.len()));
        eval(app, "window.close()");
        pump(app, 30);
        c.check("window.close() leaves the user's own tab", app.tabs.len() == 1 && url(app).starts_with(&base), url(app));
    } else {
        c.check("window.opener in the opened tab", false, "no tab opened");
    }

    // 10. fetch / XHR bodies and headers; redirect method rules.
    open(app, &format!("{base}/form"));
    eval(app, r#"(() => {
        const fd = new FormData(); fd.append('k', 'v'); fd.append('f', new Blob(['blob data'], { type: 'text/plain' }), 'b.txt');
        fetch('/echo', { method: 'POST', body: fd }).then((r) => r.text()).then((t) => { window.__f1 = t; });
        fetch('/echo', { method: 'POST', body: new URLSearchParams({ a: '1 2', b: 'x&y' }) }).then((r) => r.text()).then((t) => { window.__f2 = t; });
        fetch('/echo', { method: 'POST', headers: { 'Content-Type': 'application/json', 'X-Test': 'yes' }, body: JSON.stringify({ j: 1 }) }).then((r) => r.text()).then((t) => { window.__f3 = t; });
        const x = new XMLHttpRequest(); x.open('POST', '/echo'); x.setRequestHeader('X-Test', 'xhr'); x.onload = () => { window.__x = x.responseText; }; x.send(new FormData(login));
        fetch('/r307', { method: 'POST', body: 'keep=1' }).then((r) => r.text()).then((t) => { window.__r7 = t; });
        fetch('/r302', { method: 'POST', body: 'drop=1' }).then((r) => r.text()).then((t) => { window.__r2 = t; });
        fetch('/echo', { method: 'POST', body: new Uint8Array([0, 200, 255]) }).then((r) => r.text()).then((t) => { window.__f4 = t; });
        return 1; })()"#);
    until(app, 15, |a| eval(a, "[__f1, __f2, __f3, __x, __r7, __r2, __f4].every((v) => typeof v === 'string')") == "true");
    let f1 = eval(app, "__f1");
    c.check("fetch FormData body (multipart, Blob part)", f1.contains("multipart/form-data; boundary=") && f1.contains(&v("name=\"k\"\r\n\r\nv")) && f1.contains(&v("filename=\"b.txt\"\r\nContent-Type: text/plain\r\n\r\nblob data")), &f1);
    let f2 = eval(app, "__f2");
    c.check("fetch URLSearchParams body", f2.contains("application/x-www-form-urlencoded;charset=UTF-8") && f2.contains("a=1+2&amp;b=x%26y"), &f2);
    let f3 = eval(app, "__f3");
    c.check("fetch headers (content-type, custom)", f3.contains("POST\napplication/json\nyes\n/echo\n{\"j\":1}"), &f3);
    let x = eval(app, "__x");
    c.check("XHR FormData body + setRequestHeader", x.contains("multipart/form-data") && x.contains("\nxhr\n") && x.contains("name=\"user\""), &x);
    let r7 = eval(app, "__r7");
    c.check("307 keeps POST and body", r7.contains("POST\ntext/plain;charset=UTF-8\n\n/echo?from=307\nkeep=1"), &r7);
    let r2 = eval(app, "__r2");
    c.check("302 after POST becomes GET without body", r2.contains("GET\n\n\n/echo?from=302\n<"), &r2);
    let f4 = eval(app, "__f4");
    c.check("binary body bytes", f4.contains("\n\\x00\\xc8\\xff<"), &f4);

    // 11. HTTP auth (responder answers the challenge, tab reloads).
    open(app, &format!("{base}/basic"));
    until(app, 10, |a| text(a, "msg") == "basic ok");
    c.check("HTTP Basic auth", text(app, "msg") == "basic ok", text(app, "msg"));
    open(app, &format!("{base}/digest"));
    until(app, 10, |a| text(a, "msg") == "digest ok");
    c.check("HTTP Digest auth", text(app, "msg") == "digest ok", text(app, "msg"));

    // 12. Downloads: Content-Disposition navigation and <a download> keep the page.
    open(app, &format!("{base}/form"));
    let before = app.tabs[0].history.clone();
    let i = app.active;
    app.load(i, format!("{base}/file.txt"), true);
    let saved = downloads.join("report.txt");
    until(app, 10, |a| a.tabs[0].doc_req.is_none() && saved.exists());
    c.check("Content-Disposition download saved, page and history kept", std::fs::read(&saved).ok().as_deref() == Some(b"downloaded bytes") && app.tabs[0].history == before && url(app).ends_with("/form"), format!("{} {:?}", saved.display(), app.tabs[0].history));
    click(app, "dl");
    let second = downloads.join("report (1).txt");
    until(app, 10, |_| second.exists());
    c.check("<a download> saves without navigating", second.exists() && url(app).ends_with("/form"), second.display().to_string());

    // Scripts set up during the wait for the document (preboot.rs) see that document only, also
    // when a redirect led to another origin.
    for (path, at) in [("/boot", format!("{base}/boot")), ("/boot-away", format!("{}/boot?away", base.replace("127.0.0.1", "localhost")))] {
        app.load(i, format!("{base}{path}"), true);
        let early = app.tabs[i].load.prepared.is_some();
        until(app, 10, |a| url(a) == at);
        let got = eval(app, "seen");
        let origin = at.split("/boot").next().unwrap_or_default();
        let want = format!("{at}|{origin}|{at}|true|true|visible|1|{at}|200");
        c.check(&format!("{path}: scripts set up early see only their document"), early && got == want, format!("early {early}; {got} (want {want})"));
    }

    // 13. Meta refresh.
    open(app, &format!("{base}/refresh"));
    until(app, 10, |a| url(a).contains("from=refresh"));
    c.check("meta refresh", url(app).ends_with("/echo?from=refresh"), url(app));

    // 14. A page without JS: Blitz submits, the engine POSTs.
    open(app, &format!("{base}/nojs"));
    let has_js = app.tabs[0].root().is_some_and(|r| r.js.has_ctx());
    click(app, "b");
    until(app, 10, |a| url(a).contains("/echo"));
    let e = echo(app);
    c.check("form POST on a page without JS", !has_js && e == "POST\napplication/x-www-form-urlencoded\n\n/echo\na=1+2&b=x%26y", &e);

    // 15. Cross-process: typed value, chosen file, pushState entry + state survive.
    open(app, &format!("{base}/form"));
    click(app, "note");
    app.text_input(" again");
    click(app, "file");
    until(app, 5, |a| eval(a, "__ev.join(',')").contains("change"));
    eval(app, "history.pushState({s: 'kept'}, '', '?state=1')");
    // Text control selection lives in the editors (and a collapsed backward caret in FormsState).
    let sel = eval(app, "(note.setSelectionRange(2, 7, 'backward'), ta.setSelectionRange(3, 3, 'backward'), [note.selectionStart, note.selectionEnd, note.selectionDirection, ta.selectionStart, ta.selectionDirection].join())");
    c.check("text control selection set", sel == "2,7,backward,3,backward", &sel);
    pump(app, 30);
    let hist = app.tabs[0].history.clone();
    // Written right before the exit, with a background write still running: the exit waits for
    // it, and the later values must win.
    eval(app, "(localStorage.setItem('late', 'old'), localStorage.setItem('big', 'x'.repeat(4 << 20)), 1)");
    crate::web::store::flush_later();
    eval(app, "(localStorage.setItem('late', 'kept'), document.cookie = 'late=kept; max-age=600', 1)");
    app.save_session();
    let out = std::process::Command::new(crate::common::child_exe())
        .args(["--selftest-child", "--forms"])
        .env("FORMS_BASE", &base)
        .env("FORMS_HIST", hist.len().to_string())
        .output();
    match out {
        Ok(out) => {
            print!("{}", String::from_utf8_lossy(&out.stdout));
            if !out.status.success() {
                println!("--- child stderr ---\n{}", String::from_utf8_lossy(&out.stderr).lines().take(20).collect::<Vec<_>>().join("\n"));
            }
            c.check("cross-process revive (child)", out.status.success(), format!("exit {:?}", out.status.code()));
        }
        Err(e) => c.check("cross-process revive (child)", false, e.to_string()),
    }
    let _ = std::fs::remove_dir_all(&dir);
    println!("forms selftest: {} passed, {} failed", c.0, c.1);
    c.1 == 0
}

fn run_child(app: &mut App, c: &mut Checks) -> bool {
    println!("child: restoring session in a new process");
    if !app.restore_session() {
        c.check("session restored", false, "");
        return false;
    }
    let base = std::env::var("FORMS_BASE").unwrap_or_default();
    let n: usize = std::env::var("FORMS_HIST").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    app.active = 0;
    app.ensure_live();
    let t = &app.tabs[0];
    c.check("child: history entries restored", t.history.len() == n && t.url().ends_with("/form?state=1") && t.root().is_some(), format!("{:?} {}", t.history, t.note));
    c.check("child: typed value survived", eval(app, "note.value") == "hello world again", eval(app, "note.value"));
    let sel = eval(app, "[note.selectionStart, note.selectionEnd, note.selectionDirection, ta.selectionStart, ta.selectionDirection].join()");
    c.check("child: text control selection survived", sel == "2,7,backward,3,backward", &sel);
    c.check("child: history.state survived", eval(app, "history.state && history.state.s") == "kept", eval(app, "JSON.stringify(history.state)"));
    eval(app, "(() => { const r = new FileReader(); r.onload = () => { window.__fr = r.result; }; r.readAsBinaryString(file.files[0]); return 1; })()");
    pump(app, 50);
    let late = eval(app, "[localStorage.getItem('late'), (localStorage.getItem('big') || '').length, document.cookie.includes('late=kept')].join()");
    c.check("child: storage and cookies written just before exit are there", late == format!("kept,{},true", 4 << 20), &late);
    let want: String = FILE_BYTES.iter().map(|b| b.to_string()).collect::<Vec<_>>().join(",");
    let got = eval(app, "file.files[0].name + '|' + Array.from(window.__fr).map((ch) => ch.charCodeAt(0)).join(',')");
    c.check("child: chosen file and its bytes survived", got == format!("a.txt|{want}"), &got);
    back(app);
    pump(app, 50);
    c.check("child: back to the original entry is same-document", eval(app, "location.search + '|' + window.__marker + '|' + JSON.stringify(history.state)") == "|same-document|null", eval(app, "location.search + '|' + window.__marker"));
    click(app, "send");
    until(app, 15, |a| url(a).contains("/echo"));
    let e = echo(app);
    c.check("child: multipart submit after revive", e.contains("hello world again") && e.contains("filename=\"a.txt\"") && e.contains(&vis(FILE_BYTES)), &e);
    let _ = base;
    println!("child: {} passed, {} failed", c.0, c.1);
    c.1 == 0
}

/// Real sites (network). Reports; a site being down is not a sarko failure, so this prints
/// what worked rather than gating.
fn live(app: &mut App) -> bool {
    let mut c = Checks(0, 0);
    let _ = std::fs::remove_file(app.dir.join("session.txt"));
    // the-internet.herokuapp.com: classic POST login with a 303 and a session cookie.
    app.new_tab("https://the-internet.herokuapp.com/login");
    until(app, 30, |a| a.tabs[0].root().is_some());
    let filled = eval(app, "(document.getElementById('username').value = 'tomsmith', document.getElementById('password').value = 'SuperSecretPassword!', 'ok')") == "ok";
    let typed = filled || {
        click(app, "username");
        app.text_input("tomsmith");
        click(app, "password");
        app.text_input("SuperSecretPassword!");
        true
    };
    let sub = app.tabs[0].root().and_then(|r| r.doc.query_selector("button[type=submit]").ok().flatten());
    if let (true, Some(_)) = (typed, sub) {
        eval(app, "document.querySelector('button[type=submit]').click()");
    }
    until(app, 30, |a| url(a).contains("/secure"));
    let flash = text(app, "flash");
    c.check("the-internet.herokuapp.com/login -> /secure", url(app).ends_with("/secure") && flash.contains("You logged into a secure area"), format!("{} {}", url(app), flash.trim()));

    // httpbin.org/forms/post: no JS; Blitz path submits a POST; the echo is JSON.
    open(app, "https://httpbin.org/forms/post");
    let ok = app.tabs[app.active].root().is_some_and(|r| r.doc.query_selector("form").ok().flatten().is_some());
    if ok {
        click(app, "=input[name=custname]");
        app.text_input("sarko");
    }
    let btn = app.tabs[app.active].root().and_then(|r| r.doc.query_selector("button").ok().flatten());
    if let Some(b) = btn {
        let mut buf = vec![0u32; app.w * app.h];
        app.render_content(&mut buf);
        let rect = app.tabs[app.active].root().and_then(|r| r.doc.get_client_bounding_rect(b));
        if let Some(rc) = rect {
            if rc.y + rc.height > (app.h - CHROME_H) as f64 {
                app.scroll_by(rc.y);
                app.render_content(&mut buf);
            }
        }
        let rect = app.tabs[app.active].root().and_then(|r| r.doc.get_client_bounding_rect(b));
        if let Some(rc) = rect {
            let (x, y) = ((rc.x + rc.width / 2.0) as f32, (rc.y + rc.height / 2.0) as f32);
            app.pointer_down(x, y, 0, Mods::default());
            app.pointer_up(x, y, 0, Mods::default());
        }
    }
    until(app, 30, |a| url(a).ends_with("/post"));
    let body = app.tabs[app.active].root().and_then(|r| r.doc.query_selector("body").ok().flatten().and_then(|b| r.doc.get_node(b)).map(|n| n.text_content())).unwrap_or_default();
    c.check("httpbin.org/forms/post (no JS) -> POST /post echo", url(app).ends_with("/post") && body.contains("\"custname\": \"sarko\""), format!("{} [{}] {}", url(app), app.tabs[app.active].title, body.chars().take(300).collect::<String>()));

    // practicetestautomation.com: JS-free form POST? (their login is a JS check + redirect).
    open(app, "https://practicetestautomation.com/practice-test-login/");
    let has = app.tabs[app.active].root().is_some_and(|r| r.doc.get_element_by_id("username").is_some());
    if has {
        click(app, "username");
        app.text_input("student");
        click(app, "password");
        app.text_input("Password123");
        eval(app, "document.getElementById('submit').click()");
    }
    until(app, 30, |a| url(a).contains("logged-in-successfully"));
    c.check("practicetestautomation.com login", url(app).contains("logged-in-successfully"), url(app));

    // GitHub's login page: render only (never log in to real accounts).
    open(app, "https://github.com/login");
    let r = app.tabs[app.active].root();
    let fields = r.is_some_and(|r| r.doc.get_element_by_id("login_field").is_some() && r.doc.get_element_by_id("password").is_some());
    c.check("github.com/login renders the form", fields, url(app));
    println!("forms live: {} passed, {} failed", c.0, c.1);
    true
}
