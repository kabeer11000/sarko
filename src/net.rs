//! Fetching on worker threads. Workers never enter an arena, so everything they allocate
//! (TLS state, buffers) stays on the system heap; pages copy what they need on delivery.

#[path = "net_auth.rs"]
mod auth;
pub use auth::{md5_hex, set_credentials, take_challenges, Challenge};

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

pub struct Response {
    pub url: String,
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
}

pub type Done = (u64, u32, Result<Response, String>); // (tab, request, result)

pub struct Fetcher {
    tx: Sender<Done>,
    rx: Receiver<Done>,
    /// Embedder hook (sarko-host): sees every request this Fetcher starts.
    interceptor: Option<Arc<dyn Interceptor>>,
}

/// A request as an `Interceptor` sees it (only requests started through a `Fetcher`).
pub struct RequestInfo {
    pub tab: u64,
    pub req: u32,
    pub url: String,
    pub method: String,
    /// document, script, stylesheet, image, font, xhr, download or other.
    pub kind: &'static str,
    /// The page that asked (its URL, from the referer), None for navigations.
    pub initiator: Option<String>,
    /// Extra request headers; an interceptor may add or replace some.
    pub headers: Vec<(String, String)>,
}

pub enum Verdict {
    Allow,
    Block(String),
    /// Answer without touching the network (custom protocol handlers).
    Respond(Result<Response, String>),
}

/// Response head handed to `Interceptor::is_download`.
pub struct Head {
    pub url: String,
    pub status: u16,
    pub content_type: String,
    pub disposition: Option<String>,
    pub length: Option<u64>,
}

/// Request hook for embedders. Every method runs on the request's worker thread, so it may
/// block (for example to ask the embedder over a pipe).
pub trait Interceptor: Send + Sync {
    /// Before anything is sent. Change `req.url` to redirect, `req.headers` to add headers.
    fn before(&self, req: &mut RequestInfo) -> Verdict;
    /// Document and download requests: true = this response is a download. Its body then
    /// goes to `download` and the engine never gets a response for the request.
    fn is_download(&self, req: &RequestInfo, head: &Head) -> bool;
    fn download(&self, req: &RequestInfo, head: Head, body: &mut dyn std::io::Read);
    /// After a response was produced (not called for downloads).
    fn after(&self, req: &RequestInfo, res: &Result<Response, String>);
}

/// Error text of a request whose body became a download (never delivered to the engine).
const DOWNLOADED: &str = "\u{1}downloaded";

const HOME: &str = include_str!("home.html");

pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) sarko/0.1";

/// Process-wide network settings (one sarko-host = one profile, so these are per profile).
struct Settings {
    agent: Option<ureq::Agent>,
    proxy: Option<String>,
    user_agent: String,
}

static SETTINGS: RwLock<Settings> = RwLock::new(Settings { agent: None, proxy: None, user_agent: String::new() });

fn agent() -> ureq::Agent {
    if let Some(a) = SETTINGS.read().unwrap().agent.clone() {
        return a;
    }
    let mut s = SETTINGS.write().unwrap();
    // ponytail: ring has no post-quantum key exchange (hence the deprecation); switch to
    // aws-lc-rs when its nasm/cmake build is acceptable here.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let ua = if s.user_agent.is_empty() { DEFAULT_USER_AGENT.to_string() } else { s.user_agent.clone() };
    // set_proxy rejected unparsable strings already.
    let proxy = s.proxy.as_deref().and_then(|p| ureq::Proxy::new(p).ok());
    let a: ureq::Agent = ureq::config::Config::builder()
        .http_status_as_error(false)
        .user_agent(ua)
        .proxy(proxy)
        // fetch_inner follows redirects itself, so cookies set on every hop are kept.
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .new_agent();
    s.agent = Some(a.clone());
    a
}

/// Route every later request through `proxy` (`socks5h://127.0.0.1:9050`, `http://host:port`,
/// ...), or directly with None. socks5h resolves host names at the proxy (what Tor needs).
pub fn set_proxy(proxy: Option<&str>) -> Result<(), String> {
    if let Some(p) = proxy {
        ureq::Proxy::new(p).map_err(|e| format!("bad proxy '{p}': {e}"))?;
    }
    let mut s = SETTINGS.write().unwrap();
    s.proxy = proxy.map(String::from);
    s.agent = None;
    Ok(())
}

pub fn proxy() -> Option<String> {
    SETTINGS.read().unwrap().proxy.clone()
}

/// Default User-Agent of every request ("" = the built-in one).
pub fn set_user_agent(ua: &str) {
    let mut s = SETTINGS.write().unwrap();
    s.user_agent = ua.to_string();
    s.agent = None;
}

pub fn user_agent() -> String {
    let s = SETTINGS.read().unwrap();
    if s.user_agent.is_empty() { DEFAULT_USER_AGENT.to_string() } else { s.user_agent.clone() }
}

/// When Some, every fetch appends "status-or-ERR, ms, bytes, content-type, url[, error]" (tab-separated) (corpus tool).
pub static TRACE: Mutex<Option<Vec<String>>> = Mutex::new(None);

pub fn fetch(url: &str) -> Result<Response, String> {
    fetch_from(url, None)
}

/// `fetch` for a sub-resource of the page at `referrer` (sent as Referer: some CDNs, e.g.
/// apple.com's web fonts, answer 404 without it).
pub fn fetch_from(url: &str, referrer: Option<&str>) -> Result<Response, String> {
    let headers: Vec<(String, String)> = referrer.filter(|r| r.starts_with("http")).map(|r| ("referer".into(), r.into())).into_iter().collect();
    fetch_with(url, "GET", None, &headers)
}

/// Any method, optional request body, extra headers (they replace the defaults of the same
/// name: accept, accept-language). For page fetch()/XHR.
pub fn fetch_with(url: &str, method: &str, body: Option<Vec<u8>>, headers: &[(String, String)]) -> Result<Response, String> {
    fetch_hooked(url, method, body, headers, None)
}

type Hook<'a> = Option<(&'a dyn Interceptor, &'a RequestInfo)>;

fn fetch_hooked(url: &str, method: &str, body: Option<Vec<u8>>, headers: &[(String, String)], hook: Hook) -> Result<Response, String> {
    let t0 = std::time::Instant::now();
    let res = fetch_inner(url, method, body, headers, hook);
    if let Some(log) = TRACE.lock().unwrap().as_mut() {
        let ms = t0.elapsed().as_millis();
        let m = if method.eq_ignore_ascii_case("GET") { String::new() } else { format!("{method} ") };
        log.push(match &res {
            Ok(r) => format!("{}\t{ms}\t{}\t{}\t{m}{url}", r.status, r.body.len(), r.content_type),
            Err(e) => format!("ERR\t{ms}\t0\t-\t{m}{url}\t{e}"),
        });
    }
    res
}

fn fetch_inner(url: &str, method: &str, body: Option<Vec<u8>>, headers: &[(String, String)], hook: Hook) -> Result<Response, String> {
    let ok = |body: Vec<u8>, ct: &str| Ok(Response { url: url.to_string(), status: 200, content_type: ct.into(), body });
    if url == "about:blank" {
        return ok(Vec::new(), "text/html");
    }
    if url == "about:home" || url == "about:sarko" {
        return ok(HOME.as_bytes().to_vec(), "text/html");
    }
    if let Some(path) = url.strip_prefix("file:///").or(url.strip_prefix("file://")) {
        let path = path.replace("%20", " ");
        let ct = if path.ends_with(".css") {
            "text/css"
        } else if path.ends_with(".js") {
            "text/javascript"
        } else if path.ends_with(".txt") {
            "text/plain"
        } else {
            "text/html"
        };
        return std::fs::read(&path).map_err(|e| format!("{path}: {e}")).and_then(|b| ok(b, ct));
    }
    if let Some(rest) = url.strip_prefix("data:") {
        let (ct, body) = data_url(rest).ok_or_else(|| "malformed data: URL".to_string())?;
        return ok(body, &ct);
    }
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(format!("unsupported URL scheme: {url}"));
    }
    // Redirects are followed here (not by ureq) so cookies set on every hop are stored.
    let mut url = url.to_string();
    let mut method = method.to_ascii_uppercase();
    let mut body = body;
    let mut hops = 0;
    // HTTP authentication: preemptive Basic for origins that accepted it, one retry per hop
    // when a 401 names a realm we hold credentials for.
    let mut auth_tried = false;
    let mut base: Vec<(String, String)> = headers.to_vec();
    loop {
        let mut hdrs = base.clone();
        if let Some(a) = auth::preemptive(&url) {
            hdrs.push(("authorization".into(), a));
        }
        let mut resp = send(&url, &method, body.clone(), &hdrs)?;
        let status = resp.status().as_u16();
        let parsed = url::Url::parse(&url).ok();
        if let Some(u) = &parsed {
            let set: Vec<String> = resp.headers().get_all("set-cookie").iter().filter_map(|v| v.to_str().ok().map(String::from)).collect();
            store_cookies(u, &set);
        }
        if status == 401 {
            let challenge = resp.headers().get("www-authenticate").and_then(|v| v.to_str().ok()).map(String::from);
            if let Some(c) = challenge {
                if let Some(a) = (!auth_tried).then(|| auth::answer(&url, &method, &c)).flatten() {
                    auth_tried = true;
                    let mut retry = base.clone();
                    retry.push(("authorization".into(), a));
                    resp = send(&url, &method, body.clone(), &retry)?;
                    let st = resp.status().as_u16();
                    if let Some(u) = &parsed {
                        let set: Vec<String> = resp.headers().get_all("set-cookie").iter().filter_map(|v| v.to_str().ok().map(String::from)).collect();
                        store_cookies(u, &set);
                    }
                    auth::result(&url, &c, st != 401);
                    if st == 401 {
                        auth::challenged(&url, &c);
                    }
                } else {
                    auth::challenged(&url, &c);
                }
            }
        }
        let status = resp.status().as_u16();
        let location = resp.headers().get("location").and_then(|v| v.to_str().ok()).map(String::from);
        if let (true, Some(loc), Some(u)) = ((300..400).contains(&status) && status != 304, location, &parsed) {
            hops += 1;
            if hops > 10 {
                return Err("too many redirects".into());
            }
            url = u.join(&loc).map_err(|e| format!("bad redirect {loc}: {e}"))?.to_string();
            if status == 303 || ((status == 301 || status == 302) && method == "POST") {
                method = "GET".into();
                body = None;
                base.retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
            }
            continue;
        }
        let header = |k: &str| resp.headers().get(k).and_then(|v| v.to_str().ok()).map(String::from);
        let content_type = header("content-type").unwrap_or_else(|| "text/html".into());
        if let Some((ic, req)) = hook.filter(|(_, r)| r.kind == "document" || r.kind == "download") {
            let head = Head { url: url.clone(), status, content_type: content_type.clone(), disposition: header("content-disposition"), length: header("content-length").and_then(|l| l.parse().ok()) };
            if ic.is_download(req, &head) {
                ic.download(req, head, &mut resp.body_mut().as_reader());
                return Err(DOWNLOADED.into());
            }
        }
        let body = resp.body_mut().with_config().limit(32 * 1024 * 1024).read_to_vec().map_err(|e| e.to_string())?;
        return Ok(Response { url, status, content_type, body });
    }
}

fn send(url: &str, method: &str, body: Option<Vec<u8>>, headers: &[(String, String)]) -> Result<ureq::http::Response<ureq::Body>, String> {
    // ponytail: default Accept is the navigation one for every destination; callers that
    // know better (Blitz sends per-destination Accept) pass it in `headers`.
    let mut req = ureq::http::Request::builder().method(method).uri(url).body(()).map_err(|e| e.to_string())?;
    let h = req.headers_mut();
    let defaults = [
        ("accept", "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8"),
        ("accept-language", "en-US,en;q=0.9"),
    ];
    let cookie = url::Url::parse(url).ok().and_then(|u| cookie_header(&u));
    let cookie = cookie.as_deref().map(|c| ("cookie", c));
    for (k, v) in defaults.into_iter().chain(cookie).chain(headers.iter().map(|(k, v)| (k.as_str(), v.as_str()))) {
        let name = ureq::http::HeaderName::from_bytes(k.trim().as_bytes()).map_err(|e| format!("header {k}: {e}"))?;
        let value = ureq::http::HeaderValue::from_str(v).map_err(|e| format!("header {k}: {e}"))?;
        h.insert(name, value);
    }
    match body {
        Some(b) => {
            let (parts, ()) = req.into_parts();
            agent().run(ureq::http::Request::from_parts(parts, b))
        }
        None => agent().run(req),
    }
    .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------------------
// Streaming requests and handshakes for long-lived connections (web stream:
// EventSource, WebSocket in blitz-arena/src/web/socket.rs). Same agent, proxy and cookie
// jar as fetches; no interceptor (the embedder sees no request events for these).

/// GET `url` and hand back (final URL, status, content type, body reader) without buffering
/// the body. Redirects are not followed (an error status is returned); cookies are stored.
/// ponytail: the agent's 30 s global timeout also ends streams; callers reconnect.
pub fn open_stream(url: &str, headers: &[(String, String)]) -> Result<(u16, String, Box<dyn std::io::Read + Send>), String> {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(format!("unsupported URL scheme: {url}"));
    }
    let resp = send(url, "GET", None, headers)?;
    if let Ok(u) = url::Url::parse(url) {
        let set: Vec<String> = resp.headers().get_all("set-cookie").iter().filter_map(|v| v.to_str().ok().map(String::from)).collect();
        store_cookies(&u, &set);
    }
    let status = resp.status().as_u16();
    let ct = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    Ok((status, ct, Box::new(resp.into_body().into_reader())))
}

/// The Cookie header value the jar would send to `url` (for hand-made requests).
pub fn cookie_header_for(url: &str) -> Option<String> {
    url::Url::parse(url).ok().and_then(|u| cookie_header(&u))
}

/// Store Set-Cookie header values received from `url` outside a fetch.
pub fn store_set_cookies(url: &str, lines: &[String]) {
    if let Ok(u) = url::Url::parse(url) {
        store_cookies(&u, lines);
    }
}

// ---------------------------------------------------------------------------------------
// Cookies: one jar per process (= per sarko-host profile). RFC 6265 subset: domain/host-only,
// path prefix, Secure, Expires/Max-Age. The host persists the non-session ones.
// ponytail: no SameSite, no public-suffix list, no document.cookie; add with a real login test.

#[derive(Clone, Debug, PartialEq)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    /// Lowercase, without a leading dot.
    pub domain: String,
    pub host_only: bool,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    /// Unix seconds; None = session cookie.
    pub expires: Option<u64>,
}

static JAR: Mutex<Vec<Cookie>> = Mutex::new(Vec::new());

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn domain_match(host: &str, c: &Cookie) -> bool {
    host == c.domain || (!c.host_only && host.ends_with(&c.domain) && host[..host.len() - c.domain.len()].ends_with('.'))
}

fn path_match(path: &str, c: &Cookie) -> bool {
    path == c.path || (path.starts_with(&c.path) && (c.path.ends_with('/') || path[c.path.len()..].starts_with('/')))
}

/// Parse a Set-Cookie header value (None if malformed or for another domain).
fn parse_cookie(url: &url::Url, line: &str) -> Option<Cookie> {
    let host = url.host_str()?.to_ascii_lowercase();
    let mut parts = line.split(';');
    let (name, value) = parts.next()?.split_once('=')?;
    let default_path = match url.path().rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(i) => url.path()[..i].to_string(),
    };
    let mut c = Cookie { name: name.trim().into(), value: value.trim().into(), domain: host.clone(), host_only: true, path: default_path, secure: false, http_only: false, expires: None };
    if c.name.is_empty() {
        return None;
    }
    let mut max_age = None;
    for attr in parts {
        let (k, v) = attr.split_once('=').map_or((attr.trim(), ""), |(k, v)| (k.trim(), v.trim()));
        match k.to_ascii_lowercase().as_str() {
            "domain" if !v.is_empty() => {
                let d = v.trim_start_matches('.').to_ascii_lowercase();
                if !(host == d || host.ends_with(&format!(".{d}"))) {
                    return None;
                }
                c.domain = d;
                c.host_only = false;
            }
            "path" if v.starts_with('/') => c.path = v.to_string(),
            "secure" => c.secure = true,
            "httponly" => c.http_only = true,
            "max-age" => max_age = v.parse::<i64>().ok(),
            "expires" => c.expires = parse_http_date(v),
            _ => {}
        }
    }
    if let Some(s) = max_age {
        c.expires = Some(if s <= 0 { 0 } else { unix_now() + s as u64 });
    }
    Some(c)
}

/// "Wed, 21 Oct 2015 07:28:00 GMT" (or the dashed variant) to unix seconds.
fn parse_http_date(s: &str) -> Option<u64> {
    let t: Vec<&str> = s.split([' ', '-', ',']).filter(|p| !p.is_empty()).collect();
    let (d, mon, y, hms) = (t.get(1)?.parse::<u64>().ok()?, t.get(2)?, t.get(3)?.parse::<u64>().ok()?, t.get(4)?);
    let y = if y < 100 { y + if y < 70 { 2000 } else { 1900 } } else { y };
    let m = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"].iter().position(|n| mon.to_ascii_lowercase().starts_with(n))? as u64 + 1;
    let mut hms = hms.split(':').map(|p| p.parse::<u64>().unwrap_or(0));
    let (hh, mm, ss) = (hms.next()?, hms.next().unwrap_or(0), hms.next().unwrap_or(0));
    // days_from_civil (Howard Hinnant).
    let (y2, m2) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let (era, yoe) = (y2 / 400, y2 % 400);
    let doy = (153 * m2 + 2) / 5 + d - 1;
    let days = era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(days.checked_sub(719468)? * 86400 + hh * 3600 + mm * 60 + ss)
}

fn store_cookies(url: &url::Url, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    let now = unix_now();
    let mut jar = JAR.lock().unwrap();
    for c in lines.iter().filter_map(|l| parse_cookie(url, l)) {
        jar.retain(|o| !(o.name == c.name && o.domain == c.domain && o.path == c.path));
        if c.expires.is_none_or(|e| e > now) {
            jar.push(c);
        }
    }
}

fn cookie_header(url: &url::Url) -> Option<String> {
    let host = url.host_str()?.to_ascii_lowercase();
    let secure = url.scheme() == "https";
    let now = unix_now();
    let mut jar = JAR.lock().unwrap();
    jar.retain(|c| c.expires.is_none_or(|e| e > now));
    let mut hits: Vec<&Cookie> = jar.iter().filter(|c| domain_match(&host, c) && path_match(url.path(), c) && (secure || !c.secure)).collect();
    hits.sort_by_key(|c| std::cmp::Reverse(c.path.len()));
    (!hits.is_empty()).then(|| hits.iter().map(|c| format!("{}={}", c.name, c.value)).collect::<Vec<_>>().join("; "))
}

/// The cookies that apply to `url` (every cookie with None).
pub fn cookies(url: Option<&str>) -> Vec<Cookie> {
    let jar = JAR.lock().unwrap();
    match url.and_then(|u| url::Url::parse(u).ok()) {
        Some(u) => {
            let host = u.host_str().unwrap_or("").to_ascii_lowercase();
            jar.iter().filter(|c| domain_match(&host, c) && path_match(u.path(), c)).cloned().collect()
        }
        None => jar.clone(),
    }
}

/// Store a cookie as if `url` had answered with `set_cookie` (a Set-Cookie header value).
pub fn set_cookie(url: &str, set_cookie: &str) -> Result<(), String> {
    let u = url::Url::parse(url).map_err(|e| e.to_string())?;
    parse_cookie(&u, set_cookie).ok_or("malformed cookie or foreign domain")?;
    store_cookies(&u, &[set_cookie.to_string()]);
    Ok(())
}

/// Remove the cookies that apply to `url` (all with None), only those called `name` if
/// given. Returns how many were removed.
pub fn remove_cookies(url: Option<&str>, name: Option<&str>) -> usize {
    let hits = cookies(url);
    let mut jar = JAR.lock().unwrap();
    let before = jar.len();
    jar.retain(|c| !(hits.contains(c) && name.is_none_or(|n| n == c.name)));
    before - jar.len()
}

/// The persistent cookies as text (one per line, tab-separated) for the profile folder.
pub fn save_cookies() -> String {
    let now = unix_now();
    let jar = JAR.lock().unwrap();
    jar.iter()
        .filter(|c| c.expires.is_some_and(|e| e > now))
        .map(|c| format!("{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n", c.domain, c.host_only as u8, c.path, c.secure as u8, c.http_only as u8, c.expires.unwrap_or(0), c.name, c.value))
        .collect()
}

pub fn load_cookies(text: &str) {
    let mut jar = JAR.lock().unwrap();
    for l in text.lines() {
        let f: Vec<&str> = l.splitn(8, '\t').collect();
        if let [domain, host_only, path, secure, http_only, expires, name, value] = f[..] {
            jar.push(Cookie { domain: domain.into(), host_only: host_only == "1", path: path.into(), secure: secure == "1", http_only: http_only == "1", expires: expires.parse().ok(), name: name.into(), value: value.into() });
        }
    }
}

#[test]
fn cookie_jar() {
    let u = url::Url::parse("https://www.example.com/a/b").unwrap();
    store_cookies(&u, &["sid=1; Path=/; Domain=example.com; Max-Age=60".into(), "loc=2".into(), "gone=3; Max-Age=0".into(), "evil=4; Domain=other.com".into()]);
    assert_eq!(cookie_header(&url::Url::parse("https://api.example.com/x").unwrap()).as_deref(), Some("sid=1"));
    assert_eq!(cookie_header(&url::Url::parse("https://www.example.com/a/c").unwrap()).as_deref(), Some("loc=2; sid=1"));
    assert!(cookie_header(&url::Url::parse("https://example.org/").unwrap()).is_none());
    let saved = save_cookies();
    assert!(saved.contains("sid") && !saved.contains("loc"));
    assert_eq!(remove_cookies(Some("https://www.example.com/a/"), Some("loc")), 1);
    assert_eq!(parse_http_date("Wed, 21 Oct 2015 07:28:00 GMT"), Some(1445412480));
    JAR.lock().unwrap().clear();
}

/// Decode the part of a data: URL after "data:" into (content type, bytes) (RFC 2397).
fn data_url(rest: &str) -> Option<(String, Vec<u8>)> {
    let (meta, data) = rest.split_once(',')?;
    let base64 = meta.to_ascii_lowercase().ends_with(";base64");
    let ct = meta.split(';').next().filter(|t| !t.is_empty()).unwrap_or("text/plain");
    let mut raw = Vec::with_capacity(data.len());
    let b = data.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        match (b[i], b.get(i + 1).and_then(|&c| hex(c)), b.get(i + 2).and_then(|&c| hex(c))) {
            (b'%', Some(h), Some(l)) => {
                raw.push((h * 16 + l) as u8);
                i += 3;
            }
            (c, _, _) => {
                raw.push(c);
                i += 1;
            }
        }
    }
    if !base64 {
        return Some((ct.to_string(), raw));
    }
    let mut out = Vec::with_capacity(raw.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for c in raw {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => continue,
            c if c.is_ascii_whitespace() => continue,
            _ => return None,
        };
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some((ct.to_string(), out))
}

#[test]
fn data_urls() {
    assert_eq!(data_url("text/css,a%20b").unwrap(), ("text/css".into(), b"a b".to_vec()));
    assert_eq!(data_url(";base64,aGk=").unwrap(), ("text/plain".into(), b"hi".to_vec()));
    assert_eq!(data_url("font/woff;charset=utf-8;base64,d09G Rg==").unwrap().1, b"wOFF");
    assert!(data_url("image/png;base64,***").is_none());
}

impl Fetcher {
    pub fn new() -> Fetcher {
        let (tx, rx) = channel();
        Fetcher { tx, rx, interceptor: None }
    }

    /// Install (or remove) the embedder's request hook.
    pub fn set_interceptor(&mut self, i: Option<Arc<dyn Interceptor>>) {
        self.interceptor = i;
    }

    /// A navigation (resource type "document").
    pub fn start(&self, tab: u64, req: u32, url: String) {
        self.start_kind(tab, req, url, "document")
    }

    pub fn start_from(&self, tab: u64, req: u32, url: String, referrer: Option<String>) {
        let headers = referrer.filter(|r| r.starts_with("http")).map(|r| ("referer".to_string(), r)).into_iter().collect();
        self.start_with(tab, req, url, "GET".into(), None, headers)
    }

    /// A GET of a known resource type ("script", "download", ...).
    pub fn start_kind(&self, tab: u64, req: u32, url: String, kind: &'static str) {
        self.start_kind_with(tab, req, url, "GET".into(), None, Vec::new(), kind)
    }

    /// Any method, optional body, extra headers (replacing defaults of the same name). A page
    /// sub-resource: its type is guessed from Accept and the URL.
    pub fn start_with(&self, tab: u64, req: u32, url: String, method: String, body: Option<Vec<u8>>, headers: Vec<(String, String)>) {
        let kind = guess_kind(&url, &headers);
        self.start_kind_with(tab, req, url, method, body, headers, kind)
    }

    /// `start_with` for a known resource type (page fetch(): "xhr").
    pub fn start_kind_with(&self, tab: u64, req: u32, url: String, method: String, body: Option<Vec<u8>>, headers: Vec<(String, String)>, kind: &'static str) {
        let tx = self.tx.clone();
        let ic = self.interceptor.clone();
        // ponytail: one thread per request; a bounded pool if pages issue hundreds.
        std::thread::spawn(move || {
            let Some(ic) = ic else {
                let _ = tx.send((tab, req, fetch_with(&url, &method, body, &headers)));
                return;
            };
            let initiator = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("referer")).map(|(_, v)| v.clone());
            let mut info = RequestInfo { tab, req, url, method, kind, initiator, headers };
            let res = match ic.before(&mut info) {
                Verdict::Allow => fetch_hooked(&info.url, &info.method, body, &info.headers, Some((&*ic, &info))),
                Verdict::Block(why) => Err(why),
                Verdict::Respond(r) => r.map(|mut r| {
                    if r.url.is_empty() {
                        r.url = info.url.clone();
                    }
                    r
                }),
            };
            if matches!(&res, Err(e) if e == DOWNLOADED) {
                return;
            }
            // Responses not streamed from HTTP (file:, data:, custom protocols) can be downloads too.
            if let (Ok(r), "document" | "download") = (&res, info.kind) {
                let head = Head { url: if r.url.is_empty() { info.url.clone() } else { r.url.clone() }, status: r.status, content_type: r.content_type.clone(), disposition: None, length: Some(r.body.len() as u64) };
                if !info.url.starts_with("http") && ic.is_download(&info, &head) {
                    ic.download(&info, head, &mut r.body.as_slice());
                    return;
                }
            }
            ic.after(&info, &res);
            let _ = tx.send((tab, req, res));
        });
    }

    pub fn poll(&self) -> Vec<Done> {
        self.rx.try_iter().collect()
    }
}

/// Resource type of a page sub-resource, from Blitz's Accept header and the URL's extension.
fn guess_kind(url: &str, headers: &[(String, String)]) -> &'static str {
    let accept = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("accept")).map_or("", |(_, v)| v.as_str());
    let path = url.split(['?', '#']).next().unwrap_or("").to_ascii_lowercase();
    let ext = path.rsplit_once('.').map_or("", |(_, e)| e);
    if accept.starts_with("text/css") || ext == "css" {
        "stylesheet"
    } else if accept.starts_with("image/") || matches!(ext, "png" | "jpg" | "jpeg" | "gif" | "webp" | "avif" | "svg" | "ico" | "bmp") {
        "image"
    } else if matches!(ext, "woff" | "woff2" | "ttf" | "otf" | "eot") {
        "font"
    } else if ext == "js" || ext == "mjs" {
        "script"
    } else {
        "other"
    }
}
