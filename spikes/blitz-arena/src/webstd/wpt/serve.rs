//! The static file server WPT pages load from (127.0.0.1, ephemeral port, root tests/wpt).
//!
//! Covers what wptserve does for static tests: `x.any.html` / `x.window.html` wrappers around
//! `x.any.js` / `x.window.js` (with their `// META:` script, title and timeout lines), the
//! /resources/WebIDLParser.js alias, `{{host}}`/`{{ports[..][..]}}` substitution in `.sub.`
//! files (every host maps to 127.0.0.1, every port to ours, so cross-origin tests stay
//! same-origin and fail rather than hang), `?pipe=status|header|trickle` and `.headers` files. tests/wpt/sarko-testharnessreport.js replaces
//! upstream's /resources/testharnessreport.js: it writes the results as JSON into the page.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};

/// Starts the server on a background thread and returns its port.
pub fn start(root: PathBuf) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind wpt server");
    let port = listener.local_addr().expect("wpt server address").port();
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            let root = root.clone();
            std::thread::spawn(move || serve(&root, port, s));
        }
    });
    port
}

fn wrapper(root: &Path, js: &str) -> Option<String> {
    let src = std::fs::read_to_string(root.join(js.trim_start_matches('/'))).ok()?;
    let dir = js.rsplit_once('/').map_or("", |(d, _)| d);
    let (mut head, mut scripts) = (String::new(), String::new());
    for line in src.lines().take_while(|l| l.starts_with("//") || l.trim().is_empty()) {
        let Some((key, val)) = line.strip_prefix("// META:").and_then(|m| m.trim().split_once('=')) else { continue };
        let val = val.trim();
        match key.trim() {
            "script" => {
                let url = if val.starts_with('/') { val.to_string() } else { format!("{dir}/{}", val.trim_start_matches("./")) };
                scripts.push_str(&format!("<script src=\"{url}\"></script>\n"));
            }
            "timeout" if val == "long" => head.push_str("<meta name=timeout content=long>\n"),
            "title" => head.push_str(&format!("<title>{}</title>\n", val.replace('<', "&lt;"))),
            _ => {}
        }
    }
    Some(format!(
        "<!doctype html><meta charset=utf-8>\n{head}<script>self.GLOBAL = {{ isWindow: () => true, isWorker: () => false, isShadowRealm: () => false }};</script>\n<script src=\"/resources/testharness.js\"></script>\n<script src=\"/resources/testharnessreport.js\"></script>\n{scripts}<div id=log></div>\n<script src=\"{js}\"></script>\n"
    ))
}

/// wptserve's `.sub.` templating, reduced to what support files use: hosts and ports.
fn substitute(src: &str, port: u16) -> String {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(i) = rest.find("{{") {
        let Some(j) = rest[i..].find("}}") else { break };
        out.push_str(&rest[..i]);
        let key = rest[i + 2..i + j].trim();
        if key == "host" || key.starts_with("domains[") || key.starts_with("hosts[") {
            out.push_str("127.0.0.1");
        } else if key.starts_with("ports[") {
            out.push_str(&port.to_string());
        } else if !key.starts_with("GET[") {
            out.push_str(&rest[i..i + j + 2]);
        }
        rest = &rest[i + j + 2..];
    }
    out.push_str(rest);
    out
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next() {
        // No charset, as wptserve: tests rely on <meta charset> and the windows-1252 fallback.
        Some("html" | "htm") => "text/html",
        Some("xhtml" | "xht") => "application/xhtml+xml",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("json") => "application/json",
        Some("css") => "text/css",
        Some("txt") => "text/plain",
        Some("xml") => "application/xml",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("wasm") => "application/wasm",
        Some("wav") => "audio/wav",
        Some("webm") => "video/webm",
        Some("mp4") => "video/mp4",
        _ => "application/octet-stream",
    }
}

/// One connection: HTTP/1.1 requests answered in turn until the client closes it. Keep-alive
/// matters: with `connection: close` every request left a client socket in TIME_WAIT (120 s on
/// Windows), and parallel WPT runs used up the ephemeral ports; requests then failed with
/// WSAEADDRINUSE (os error 10048) and reftests compared error pages (tasks/reftest.md).
fn serve(root: &Path, port: u16, mut s: TcpStream) {
    let python = std::env::var("SARKO_WPT_PY").ok().and_then(|p| p.parse::<u16>().ok());
    let Ok(clone) = s.try_clone() else { return };
    let mut r = BufReader::new(clone);
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).map_or(true, |n| n == 0) {
            return; // the client closed the connection
        }
        // Headers: only the body length and whether the client wants the connection closed.
        let (mut len, mut close) = (0u64, false);
        let mut kept = line.clone(); // the request head as sent on to a .py handler
        loop {
            let mut h = String::new();
            if r.read_line(&mut h).map_or(true, |n| n == 0) || h == "\r\n" {
                break;
            }
            if !h.get(..11).is_some_and(|k| k.eq_ignore_ascii_case("connection:")) {
                kept.push_str(&h);
            }
            let Some((k, v)) = h.split_once(':') else { continue };
            let (k, v) = (k.trim().to_ascii_lowercase(), v.trim().to_ascii_lowercase());
            match k.as_str() {
                "content-length" => len = v.parse().unwrap_or(0),
                "connection" => close |= v.contains("close"),
                // Chunked request bodies are not parsed: answer, then end the connection.
                "transfer-encoding" => close = true,
                _ => {}
            }
        }
        // Read the whole body so the next request starts where it should (and for echoing).
        let mut body = Vec::new();
        if (&mut r).take(len).read_to_end(&mut body).is_err() {
            return;
        }
        // Python handlers run in upstream wptserve (scripts/wpt/pyserve.py) when there is one;
        // the page keeps our origin. Its answer streams through until it closes.
        let target = line.split_whitespace().nth(1).unwrap_or("");
        if let Some(py) = python.filter(|_| target.split(['?', '#']).next().is_some_and(|p| p.ends_with(".py"))) {
            let _ = forward(py, &kept, &body, &mut s);
            break;
        }
        let head = line.split_whitespace().next() == Some("HEAD");
        let resp = response(root, port, &line, head, &body);
        if s.write_all(&resp).is_err() {
            return;
        }
        if close {
            break;
        }
    }
    // End of stream for the client, then let it close first (no reset of a response it has not
    // read yet).
    let _ = s.shutdown(std::net::Shutdown::Write);
    let _ = r.read(&mut [0u8; 1]);
}

/// One request to the handler server on `port`, its answer copied to `client`.
fn forward(port: u16, head: &str, body: &[u8], client: &mut TcpStream) -> std::io::Result<u64> {
    let mut up = TcpStream::connect(("127.0.0.1", port))?;
    up.write_all(format!("{head}connection: close\r\n\r\n").as_bytes())?;
    up.write_all(body)?;
    std::io::copy(&mut up, client)
}

/// wptserve's `?pipe=` (status, header, trickle delays) and `<file>.headers`: the status and
/// the extra headers. A delay sleeps here, on the connection's thread.
fn pipes(root: &Path, path: &str, target: &str) -> (u16, Vec<(String, String)>) {
    let mut status = 200;
    let mut headers = Vec::new();
    if let Ok(text) = std::fs::read_to_string(root.join(format!("{}.headers", path.trim_start_matches('/')))) {
        headers.extend(text.lines().filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_string(), v.trim().to_string())));
    }
    let query = target.split_once('?').map_or("", |(_, q)| q.split('#').next().unwrap_or(""));
    let decode = |s: &str| {
        let mut out = String::new();
        let mut it = s.split('%');
        out.push_str(it.next().unwrap_or(""));
        for part in it {
            match part.get(..2).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                Some(b) => out.push(b as char),
                None => out.push('%'),
            }
            out.push_str(part.get(2..).unwrap_or(part));
        }
        out
    };
    let Some(pipe) = query.split('&').find_map(|kv| kv.strip_prefix("pipe=")) else { return (status, headers) };
    for p in decode(pipe).split('|') {
        let Some((name, args)) = p.split_once('(') else { continue };
        let args = args.trim_end_matches(')');
        match name {
            "status" => status = args.parse().unwrap_or(200),
            "header" => {
                if let Some((k, v)) = args.split_once(',') {
                    headers.push((k.trim().to_string(), v.trim().to_string()));
                }
            }
            "trickle" => {
                let secs: f64 = args.split(':').filter_map(|a| a.strip_prefix('d')).filter_map(|a| a.parse::<f64>().ok()).sum();
                std::thread::sleep(std::time::Duration::from_secs_f64(secs.min(10.0)));
            }
            _ => {}
        }
    }
    (status, headers)
}

/// echo-content-escaped.py: the request body, backslashes doubled and every byte outside
/// printable ASCII, CR and LF written as `\xNN`.
fn escape(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len());
    for &b in body {
        match b {
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\r' | b'\n' | b' '..=b'~' => out.push(b),
            _ => out.extend_from_slice(format!("\\x{b:02x}").as_bytes()),
        }
    }
    out
}

/// The response bytes to one request line (`GET /path HTTP/1.1`); no body for HEAD.
fn response(root: &Path, port: u16, line: &str, head: bool, request_body: &[u8]) -> Vec<u8> {
    let path = line.split_whitespace().nth(1).unwrap_or("/").split(['?', '#']).next().unwrap_or("/").to_string();
    // wptserve's aliases, plus our report script in place of upstream's.
    let path = match path.as_str() {
        "/resources/WebIDLParser.js" => "/resources/webidl2/lib/webidl2.js".to_string(),
        "/resources/testharnessreport.js" => "/sarko-testharnessreport.js".to_string(),
        "/resources/testdriver-vendor.js" => "/sarko-testdriver-vendor.js".to_string(),
        // Directory URLs serve their index.html (Speedometer's Perf-Dashboard loads public/v3/).
        _ if path.ends_with('/') => format!("{path}index.html"),
        _ => path,
    };
    let target = line.split_whitespace().nth(1).unwrap_or("");
    // dom/nodes/encoding.py: an empty document in the encoding its `label` names.
    let label = target.split_once("/dom/nodes/encoding.py?label=").map(|(_, label)| label);
    let body: Option<Vec<u8>> = if path.contains("..") {
        None
    } else if path == "/FileAPI/file/resources/echo-content-escaped.py" {
        Some(escape(request_body))
    } else if let Some(label) = label {
        Some(format!("<!DOCTYPE html><meta charset=\"{label}\">").into_bytes())
    } else if let Some(js) = path.strip_suffix(".any.html").map(|p| format!("{p}.any.js")).or_else(|| path.strip_suffix(".window.html").map(|p| format!("{p}.window.js"))) {
        wrapper(root, &js).map(String::into_bytes)
    } else {
        let b = std::fs::read(root.join(path.trim_start_matches('/'))).ok();
        if path.contains(".sub.") { b.map(|b| substitute(&String::from_utf8_lossy(&b), port).into_bytes()) } else { b }
    };
    match body {
        Some(b) => {
            let (status, mut headers) = pipes(root, &path, target);
            headers.extend(label.map(|_| ("content-type".to_string(), "text/html".to_string())));
            if path.ends_with(".py") && label.is_none() {
                headers.push(("content-type".to_string(), "text/plain".to_string()));
            }
            let mut v = format!("HTTP/1.1 {status} {}\r\n", if status == 200 { "OK" } else { "X" });
            if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
                v.push_str(&format!("content-type: {}\r\n", content_type(&path)));
            }
            for (k, val) in headers {
                v.push_str(&format!("{k}: {val}\r\n"));
            }
            let mut v = format!("{v}content-length: {}\r\n\r\n", b.len()).into_bytes();
            if !head {
                v.extend(b);
            }
            v
        }
        None => b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n".to_vec(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn substitute_hosts_and_ports() {
        let s = super::substitute("a {{host}}:{{ports[http][1]}} {{domains[www]}} {{GET[x]}} {{unknown}} {{", 81);
        assert_eq!(s, "a 127.0.0.1:81 127.0.0.1  {{unknown}} {{");
    }

    /// Several requests (with a body, HEAD, 404) answered on one connection.
    #[test]
    fn keep_alive() {
        use std::io::{Read, Write};
        let root = std::env::temp_dir().join(format!("sarko-serve-test-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), "hello").unwrap();
        let port = super::start(root.clone());
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(b"POST /a.txt HTTP/1.1\r\ncontent-length: 3\r\n\r\nxyzHEAD /a.txt HTTP/1.1\r\n\r\nGET /no HTTP/1.1\r\n\r\nGET /a.txt HTTP/1.1\r\nconnection: close\r\n\r\n").unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap(); // ends: the server closes after `connection: close`
        let ok = "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 5\r\n\r\n";
        assert_eq!(out, format!("{ok}hello{ok}HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n{ok}hello"));
        let _ = std::fs::remove_dir_all(root);
    }
}
