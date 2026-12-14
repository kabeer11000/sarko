//! `browser --selftest --wpt [filter]`: run the curated web-platform-tests in
//! tests/wpt/MANIFEST.txt headless and print pass counts per file and in total.
//!
//! A local HTTP server (127.0.0.1, ephemeral port) serves tests/wpt so the tests' root-relative
//! paths (/resources/testharness.js) resolve. `x.any.js` / `x.window.js` files are wrapped in
//! the HTML page WPT's own server would generate (`x.any.html`), including their
//! `// META: script=` dependencies. Our /resources/testharnessreport.js puts the results into
//! the page (#__wpt) and the title ("WPT DONE pass/total").
//! SARKO_WPT_OUT=<file> writes every subtest result line there.

use crate::engine::App;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const REPORT: &str = r#"setup({ output: false });
add_completion_callback(function (tests, status) {
  var pass = 0, lines = [];
  for (var i = 0; i < tests.length; i++) {
    var t = tests[i];
    if (t.status === 0) pass++;
    lines.push((t.status === 0 ? 'PASS ' : ['PASS ', 'FAIL ', 'TIMEOUT ', 'NOTRUN ', 'PRECONDITION_FAILED '][t.status] || 'FAIL ') + t.name + (t.status && t.message ? ' :: ' + String(t.message).replace(/\s+/g, ' ').slice(0, 300) : ''));
  }
  if (status.status) lines.push('HARNESS ' + ['OK', 'ERROR', 'TIMEOUT', 'PRECONDITION_FAILED'][status.status] + ' :: ' + String(status.message).slice(0, 300));
  var pre = document.createElement('pre');
  pre.id = '__wpt';
  pre.textContent = lines.join('\n');
  (document.body || document.documentElement).appendChild(pre);
  document.title = 'WPT DONE ' + pass + '/' + tests.length;
});
"#;

fn wrapper(root: &Path, js: &str) -> Option<String> {
    let src = std::fs::read_to_string(root.join(js.trim_start_matches('/'))).ok()?;
    let dir = js.rsplit_once('/').map_or("", |(d, _)| d);
    let mut scripts = String::new();
    for line in src.lines().take_while(|l| l.starts_with("//") || l.trim().is_empty()) {
        if let Some(s) = line.strip_prefix("// META: script=") {
            let s = s.trim();
            let url = if s.starts_with('/') { s.to_string() } else { format!("{dir}/{}", s.trim_start_matches("./")) };
            scripts.push_str(&format!("<script src=\"{url}\"></script>\n"));
        }
    }
    Some(format!(
        "<!doctype html><meta charset=utf-8><title>{js}</title>\n<script>self.GLOBAL = {{ isWindow: () => true, isWorker: () => false, isShadowRealm: () => false }};</script>\n<script src=\"/resources/testharness.js\"></script>\n<script src=\"/resources/testharnessreport.js\"></script>\n{scripts}<div id=log></div>\n<script src=\"{js}\"></script>\n"
    ))
}

fn serve(root: PathBuf, mut s: TcpStream) {
    let mut line = String::new();
    let mut r = BufReader::new(s.try_clone().expect("socket clone"));
    if r.read_line(&mut line).is_err() {
        return;
    }
    // Drain the request headers.
    loop {
        let mut h = String::new();
        if r.read_line(&mut h).map_or(true, |n| n == 0) || h == "\r\n" {
            break;
        }
    }
    let path = line.split_whitespace().nth(1).unwrap_or("/").split(['?', '#']).next().unwrap_or("/").to_string();
    let (body, ty): (Option<Vec<u8>>, &str) = if path == "/resources/testharnessreport.js" {
        (Some(REPORT.as_bytes().to_vec()), "text/javascript")
    } else if let Some(js) = path.strip_suffix(".any.html").map(|p| format!("{p}.any.js")).or_else(|| path.strip_suffix(".window.html").map(|p| format!("{p}.window.js"))) {
        (wrapper(&root, &js).map(String::into_bytes), "text/html; charset=utf-8")
    } else {
        let file = root.join(path.trim_start_matches('/'));
        let ty = match file.extension().and_then(|e| e.to_str()) {
            Some("html" | "htm") => "text/html; charset=utf-8",
            Some("js") => "text/javascript; charset=utf-8",
            Some("json") => "application/json",
            Some("css") => "text/css",
            _ => "application/octet-stream",
        };
        (std::fs::read(&file).ok().filter(|_| !path.contains("..")), ty)
    };
    let resp = match body {
        Some(b) => {
            let mut v = format!("HTTP/1.1 200 OK\r\ncontent-type: {ty}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", b.len()).into_bytes();
            v.extend(b);
            v
        }
        None => b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_vec(),
    };
    let _ = s.write_all(&resp);
    let _ = r.read(&mut [0u8; 1]);
}

/// Runs the manifest (or the entries containing `filter`). Returns (passed, total).
pub fn run(app: &mut App, filter: Option<&str>) -> (usize, usize) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("wpt");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind wpt server");
    let port = listener.local_addr().expect("wpt server address").port();
    let serve_root = root.clone();
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            let root = serve_root.clone();
            std::thread::spawn(move || serve(root, s));
        }
    });
    let manifest = std::fs::read_to_string(root.join("MANIFEST.txt")).unwrap_or_default();
    let tests: Vec<&str> = manifest.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).filter(|l| filter.is_none_or(|f| l.contains(f))).collect();
    let (mut pass, mut total) = (0, 0);
    let mut log = String::new();
    for t in tests {
        let page = t.replace(".any.js", ".any.html").replace(".window.js", ".window.html");
        let url = format!("http://127.0.0.1:{port}/{page}");
        app.new_tab(&url);
        let i = app.tabs.len() - 1;
        app.active = i;
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(15) && !app.tabs[i].title.starts_with("WPT DONE") {
            app.pump_network();
            app.tick_js();
            app.refresh_title(i);
            std::thread::sleep(Duration::from_millis(1));
        }
        let results = app.tabs[i]
            .root()
            .and_then(|r| r.doc.get_element_by_id("__wpt").and_then(|n| r.doc.get_node(n)).map(|n| n.text_content()))
            .unwrap_or_default();
        let (p, n) = match app.tabs[i].title.strip_prefix("WPT DONE ").and_then(|s| s.split_once('/')) {
            Some((a, b)) => (a.trim().parse().unwrap_or(0), b.trim().parse().unwrap_or(0)),
            None => (0, 1),
        };
        let harness = results.lines().find(|l| l.starts_with("HARNESS")).map_or(String::new(), |l| format!("  {l}"));
        let note = if app.tabs[i].title.starts_with("WPT DONE") { harness } else { "  (no result: timeout or harness failed to load)".into() };
        println!("{p:>4}/{n:<4} {t}{note}");
        log.push_str(&format!("== {t}: {p}/{n}\n{results}\n"));
        pass += p;
        total += n;
        app.close_tab(i);
    }
    println!("WPT TOTAL {pass}/{total}");
    if let Some(out) = std::env::var_os("SARKO_WPT_OUT") {
        let _ = std::fs::write(out, log);
    }
    (pass, total)
}
