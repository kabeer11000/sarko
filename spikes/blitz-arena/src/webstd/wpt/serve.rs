//! The static file server WPT pages load from (127.0.0.1, ephemeral port, root tests/wpt).
//!
//! Covers what wptserve does for static tests: `x.any.html` / `x.window.html` wrappers around
//! `x.any.js` / `x.window.js` (with their `// META:` script, title and timeout lines), the
//! /resources/WebIDLParser.js alias, `{{host}}`/`{{ports[..][..]}}` substitution in `.sub.`
//! files (every host maps to 127.0.0.1, every port to ours, so cross-origin tests stay
//! same-origin and fail rather than hang). tests/wpt/sarko-testharnessreport.js replaces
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

fn serve(root: &Path, port: u16, mut s: TcpStream) {
    let mut line = String::new();
    let Ok(clone) = s.try_clone() else { return };
    let mut r = BufReader::new(clone);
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
    // wptserve's aliases, plus our report script in place of upstream's.
    let path = match path.as_str() {
        "/resources/WebIDLParser.js" => "/resources/webidl2/lib/webidl2.js".to_string(),
        "/resources/testharnessreport.js" => "/sarko-testharnessreport.js".to_string(),
        "/resources/testdriver-vendor.js" => "/sarko-testdriver-vendor.js".to_string(),
        // Directory URLs serve their index.html (Speedometer's Perf-Dashboard loads public/v3/).
        _ if path.ends_with('/') => format!("{path}index.html"),
        _ => path,
    };
    let body: Option<Vec<u8>> = if path.contains("..") {
        None
    } else if let Some(js) = path.strip_suffix(".any.html").map(|p| format!("{p}.any.js")).or_else(|| path.strip_suffix(".window.html").map(|p| format!("{p}.window.js"))) {
        wrapper(root, &js).map(String::into_bytes)
    } else {
        let b = std::fs::read(root.join(path.trim_start_matches('/'))).ok();
        if path.contains(".sub.") { b.map(|b| substitute(&String::from_utf8_lossy(&b), port).into_bytes()) } else { b }
    };
    let resp = match body {
        Some(b) => {
            let mut v = format!("HTTP/1.1 200 OK\r\ncontent-type: {}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", content_type(&path), b.len()).into_bytes();
            v.extend(b);
            v
        }
        None => b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_vec(),
    };
    let _ = s.write_all(&resp);
    let _ = r.read(&mut [0u8; 1]);
}

#[cfg(test)]
mod tests {
    #[test]
    fn substitute_hosts_and_ports() {
        let s = super::substitute("a {{host}}:{{ports[http][1]}} {{domains[www]}} {{GET[x]}} {{unknown}} {{", 81);
        assert_eq!(s, "a 127.0.0.1:81 127.0.0.1  {{unknown}} {{");
    }
}
