//! Requests and cookies of long-lived connections (EventSource and WebSocket in
//! blitz-arena/src/web/socket.rs). Same client, proxy and cookie jar as fetches; no interceptor
//! (the embedder sees no request events for these).

use super::{cookies, send, Request};
use url::Url;

/// The document or worker behind `origin` as a request's initiator. An opaque origin ("null")
/// gives a URL that is same-origin and same-site with nothing.
pub(super) fn initiator(origin: &str) -> Url {
    Url::parse(origin).unwrap_or_else(|_| Url::parse("null:").expect("a constant URL"))
}

/// CORS check (Fetch 4.9): may `origin` read a cross-origin response with these headers?
pub fn cors_allows(origin: &str, credentials: bool, allow_origin: Option<&str>, allow_credentials: Option<&str>) -> bool {
    match allow_origin.map(str::trim) {
        Some("*") => !credentials,
        Some(o) => o == origin && (!credentials || allow_credentials.map(str::trim) == Some("true")),
        None => false,
    }
}

/// GET `url` for a realm of `origin` and hand back (status, content type, body reader) without
/// buffering the body. Cross-origin it is a CORS request: cookies only with `credentials`, and
/// status 0 when the server does not let `origin` read the answer.
/// Redirects are not followed (an error status is returned); cookies are stored.
/// ponytail: the client's 30 s timeout also ends streams; callers reconnect.
pub fn open_stream(url: &str, headers: &[(String, String)], origin: &str, credentials: bool) -> Result<(u16, String, Box<dyn std::io::Read + Send>), String> {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(format!("unsupported URL scheme: {url}"));
    }
    let parsed = Url::parse(url).map_err(|e| e.to_string())?;
    let from = initiator(origin);
    let same = from.origin() == parsed.origin();
    let with_cookies = same || credentials;
    let req = Request { url: &parsed, method: "GET", kind: if with_cookies { "xhr" } else { "xhr-anonymous" }, initiator: Some(&from), headers, cors: None };
    let resp = send(&req, None, None)?;
    let header = |n: &str| resp.headers().get(n).and_then(|v| v.to_str().ok());
    if with_cookies {
        let set: Vec<String> = resp.headers().get_all("set-cookie").iter().filter_map(|v| v.to_str().ok().map(String::from)).collect();
        cookies::store(&parsed, &set, req.cookie_context());
    }
    if !same && !cors_allows(origin, credentials, header("access-control-allow-origin"), header("access-control-allow-credentials")) {
        return Ok((0, String::new(), Box::new(std::io::empty())));
    }
    let status = resp.status().as_u16();
    let ct = header("content-type").unwrap_or("").to_string();
    Ok((status, ct, Box::new(resp)))
}

fn socket_context(url: &Url, origin: &str) -> cookies::Context {
    let from = initiator(origin);
    Request { url, method: "GET", kind: "xhr", initiator: Some(&from), headers: &[], cors: None }.cookie_context()
}

/// The Cookie header of a WebSocket handshake to `url` (its http(s) form) from `origin`: from
/// another site only SameSite=None cookies go along.
pub fn socket_cookies(url: &str, origin: &str) -> Option<String> {
    let u = Url::parse(url).ok()?;
    cookies::header(&u, socket_context(&u, origin))
}

/// Store the Set-Cookie values of a handshake's answer, under the same rule.
pub fn store_socket_cookies(url: &str, origin: &str, lines: &[String]) {
    if let Ok(u) = Url::parse(url) {
        cookies::store(&u, lines, socket_context(&u, origin));
    }
}

#[test]
fn a_stream_is_a_cors_request() {
    use std::io::{BufRead, BufReader, Read, Write};
    let _serial = super::TEST_LOCK.lock();
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}/e", l.local_addr().unwrap().port());
    // Answers with the request's Origin and Cookie as the body, and the CORS headers in its path.
    std::thread::spawn(move || {
        for mut s in l.incoming().flatten() {
            let lines: Vec<String> = BufReader::new(s.try_clone().unwrap()).lines().map_while(Result::ok).take_while(|l| !l.is_empty()).collect();
            let get = |n: &str| lines.iter().find_map(|l| l.to_ascii_lowercase().strip_prefix(n).map(|v| v.trim().to_string())).unwrap_or_default();
            let cors = match lines[0].split(' ').nth(1).unwrap_or("") {
                "/e?star" => "access-control-allow-origin: *\r\n",
                "/e?ok" => "access-control-allow-origin: http://evil.test\r\naccess-control-allow-credentials: true\r\n",
                _ => "",
            };
            let body = format!("{}|{}", get("origin:"), get("cookie:"));
            let _ = write!(s, "HTTP/1.1 200 OK\r\n{cors}content-type: text/event-stream\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}", body.len());
        }
    });
    super::set_cookie(&url, "lax=1").unwrap();
    let ask = |q: &str, origin: &str, credentials| {
        let (status, _, mut body) = open_stream(&format!("{url}{q}"), &[], origin, credentials).unwrap();
        let mut b = String::new();
        body.read_to_string(&mut b).unwrap();
        (status, b)
    };
    let own = url.trim_end_matches("/e");
    assert_eq!(ask("", own, false), (200, "|lax=1".into()));
    for origin in ["http://evil.test", "null"] {
        assert_eq!(ask("", origin, true), (0, String::new()));
        assert_eq!(ask("?star", origin, true), (0, String::new()), "* never goes with credentials");
        assert_eq!(ask("?star", origin, false), (200, format!("{origin}|")));
    }
    // With credentials, but the cookie is not SameSite=None and this is another site.
    assert_eq!(ask("?ok", "http://evil.test", true), (200, "http://evil.test|".into()));
    assert_eq!(socket_cookies(&url, own).as_deref(), Some("lax=1"));
    assert_eq!(socket_cookies(&url, "http://evil.test"), None);
    assert_eq!(socket_cookies(&url, "null"), None);
    super::remove_cookies(Some(&url), Some("lax"));
}
