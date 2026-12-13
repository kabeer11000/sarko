//! Fetching on worker threads. Workers never enter an arena, so everything they allocate
//! (TLS state, buffers, the HTTP client's runtime thread and connection pool) stays on the
//! system heap; pages copy what they need on delivery.
//!
//! HTTP: reqwest (hyper) with rustls, HTTP/2 over ALPN with pooled connections, gzip /
//! deflate / brotli / zstd decoding. Requests carry the header set and order of a Chromium
//! browser (Fetch Metadata, low-entropy client hints) under a Chromium-compatible
//! User-Agent that names sarko. tasks/networking.md has the measurements behind this.

#[path = "net_auth.rs"]
mod auth;
pub use auth::{md5_hex, set_credentials, take_challenges, Challenge};

use std::io::Read;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

#[path = "net/cache.rs"]
mod cache;
#[path = "net/cookies.rs"]
mod cookies;

pub use cache::{cache_dir, cache_stats, set_cache_dir};
pub use cookies::{cookie_header_for, cookies, load_cookies, remove_cookies, save_cookies, set_cookie, store_set_cookies, Cookie, SameSite};

pub struct Response {
    pub url: String,
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
}

pub type Done = (u64, u32, Result<Response, String>); // (tab, request, result)

/// Streamed delivery (`Fetcher::start_streaming`): one `Head`, `Data` chunks as they arrive
/// from the network, then one `End`.
pub enum Part {
    Head { url: String, status: u16, content_type: String },
    Data(Vec<u8>),
    End(Result<(), String>),
}

pub type Chunk = (u64, u32, Part); // (tab, request, part)

/// Called for every body chunk read from the network: (final URL, status, content type, bytes).
type Sink<'a> = Option<&'a mut dyn FnMut(&str, u16, &str, &[u8])>;

pub struct Fetcher {
    tx: Sender<Done>,
    rx: Receiver<Done>,
    parts_tx: Sender<Chunk>,
    parts_rx: Receiver<Chunk>,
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

/// Chromium major version the User-Agent and client hints claim compatibility with (a
/// macro so `concat!` can use it).
/// ponytail: bump with Chromium stable (sites degrade or block very old versions).
macro_rules! chromium {
    () => {
        "159"
    };
}
const CHROMIUM: &str = chromium!();

pub const DEFAULT_USER_AGENT: &str = concat!("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/", chromium!(), ".0.0.0 Safari/537.36 sarko/0.1");

/// Response bodies larger than this fail (pages are not a download manager).
const MAX_BODY: u64 = 32 << 20;

/// Process-wide network settings (one sarko-host = one profile, so these are per profile).
struct Settings {
    client: Option<reqwest::blocking::Client>,
    proxy: Option<String>,
    user_agent: String,
}

static SETTINGS: RwLock<Settings> = RwLock::new(Settings { client: None, proxy: None, user_agent: String::new() });

#[cfg(test)]
static TEST_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// rustls with the ring provider, cipher suites and groups in Chromium's preference order,
/// ALPN h2 + http/1.1 and brotli certificate compression (the rustls `brotli` feature).
/// rustls already sends status_request and randomises extension order like Chromium; it has
/// no GREASE, ALPS, SCT or post-quantum key share (see tasks/networking.md).
fn tls_config() -> Result<rustls::ClientConfig, String> {
    use rustls::CipherSuite as C;
    let mut provider = rustls::crypto::ring::default_provider();
    let rank = |s: &rustls::SupportedCipherSuite| match s.suite() {
        C::TLS13_AES_128_GCM_SHA256 => 0,
        C::TLS13_AES_256_GCM_SHA384 => 1,
        C::TLS13_CHACHA20_POLY1305_SHA256 => 2,
        C::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256 => 3,
        C::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256 => 4,
        C::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384 => 5,
        C::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384 => 6,
        C::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256 => 7,
        C::TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256 => 8,
        _ => 9,
    };
    provider.cipher_suites.sort_by_key(rank);
    // ring's default puts P-384 first; browsers offer (and key-share) X25519 first.
    use rustls::crypto::ring::kx_group;
    provider.kx_groups = vec![kx_group::X25519, kx_group::SECP256R1, kx_group::SECP384R1];
    let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let mut cfg = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(cfg)
}

fn client() -> Result<reqwest::blocking::Client, String> {
    if let Some(c) = SETTINGS.read().unwrap_or_else(|e| e.into_inner()).client.clone() {
        return Ok(c);
    }
    let mut s = SETTINGS.write().unwrap_or_else(|e| e.into_inner());
    if let Some(c) = s.client.clone() {
        return Ok(c);
    }
    let mut b = reqwest::blocking::Client::builder()
        .tls_backend_preconfigured(tls_config()?)
        // fetch_inner follows redirects itself, so cookies set on every hop are kept.
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(15))
        .pool_idle_timeout(Duration::from_secs(90))
        // Chromium's HTTP/2 flow-control windows: fewer WINDOW_UPDATE round trips on big pages.
        .http2_initial_stream_window_size(6u32 << 20)
        .http2_initial_connection_window_size(15u32 << 20)
        .http2_max_header_list_size(256u32 << 10);
    // set_proxy rejected unparsable strings already.
    b = match s.proxy.as_deref().and_then(|p| reqwest::Proxy::all(p).ok()) {
        Some(p) => b.proxy(p),
        None => b.no_proxy(),
    };
    let c = b.build().map_err(|e| format!("http client: {e}"))?;
    s.client = Some(c.clone());
    Ok(c)
}

/// Route every later request through `proxy` (`socks5h://127.0.0.1:9050`, `http://host:port`,
/// ...), or directly with None. socks5h resolves host names at the proxy (what Tor needs).
pub fn set_proxy(proxy: Option<&str>) -> Result<(), String> {
    if let Some(p) = proxy {
        // reqwest accepts any URL here and fails later at connect time; reject early.
        let scheme = p.split_once("://").map_or("", |(s, _)| s);
        if !matches!(scheme, "http" | "https" | "socks5" | "socks5h") {
            return Err(format!("bad proxy '{p}': scheme must be http, https, socks5 or socks5h"));
        }
        reqwest::Proxy::all(p).map_err(|e| format!("bad proxy '{p}': {e}"))?;
    }
    let mut s = SETTINGS.write().unwrap_or_else(|e| e.into_inner());
    s.proxy = proxy.map(String::from);
    s.client = None;
    Ok(())
}

pub fn proxy() -> Option<String> {
    SETTINGS.read().unwrap_or_else(|e| e.into_inner()).proxy.clone()
}

/// Default User-Agent of every request ("" = the built-in one).
pub fn set_user_agent(ua: &str) {
    SETTINGS.write().unwrap_or_else(|e| e.into_inner()).user_agent = ua.to_string();
}

pub fn user_agent() -> String {
    let s = SETTINGS.read().unwrap_or_else(|e| e.into_inner());
    if s.user_agent.is_empty() { DEFAULT_USER_AGENT.to_string() } else { s.user_agent.clone() }
}

/// Resolve `url`'s host in the background so the request that follows finds it in the OS
/// resolver cache (`<link rel=dns-prefetch|preconnect>`, origins found while the HTML
/// streams in, the address bar). Never with a proxy: socks5h must not leak lookups.
/// ponytail: DNS only; a real preconnect (TCP + TLS into the client's pool) needs a connect
/// API reqwest/hyper-util do not expose.
pub fn dns_prefetch(url: &str) {
    static SEEN: Mutex<Vec<(String, std::time::Instant)>> = Mutex::new(Vec::new());
    let Some((host, port)) = url::Url::parse(url).ok().and_then(|u| Some((u.host_str()?.to_string(), u.port_or_known_default()?))) else { return };
    if proxy().is_some() || host.parse::<std::net::IpAddr>().is_ok() {
        return;
    }
    {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        seen.retain(|(_, t)| t.elapsed() < Duration::from_secs(60));
        if seen.iter().any(|(h, _)| *h == host) {
            return;
        }
        seen.push((host.clone(), std::time::Instant::now()));
    }
    std::thread::spawn(move || {
        let _ = std::net::ToSocketAddrs::to_socket_addrs(&(host.as_str(), port));
    });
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
/// name: accept, accept-language). For page fetch()/XHR. Without a referer the request is a
/// navigation, with one its resource type is guessed from Accept and the URL.
pub fn fetch_with(url: &str, method: &str, body: Option<Vec<u8>>, headers: &[(String, String)]) -> Result<Response, String> {
    let kind = if referer(headers).is_some() { guess_kind(url, headers) } else { "document" };
    fetch_hooked(url, method, body, headers, kind, None, None)
}

/// `fetch_with` for a known resource type (the sandbox broker forwards the content
/// process's type).
pub fn fetch_kind(url: &str, method: &str, body: Option<Vec<u8>>, headers: &[(String, String)], kind: &str) -> Result<Response, String> {
    fetch_hooked(url, method, body, headers, kind, None, None)
}

thread_local! {
    /// Set on a stale-while-revalidate background thread: its lookup must revalidate.
    static REVALIDATING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

type Hook<'a> = Option<(&'a dyn Interceptor, &'a RequestInfo)>;

fn fetch_hooked(url: &str, method: &str, body: Option<Vec<u8>>, headers: &[(String, String)], kind: &str, hook: Hook, sink: Sink) -> Result<Response, String> {
    let t0 = std::time::Instant::now();
    let res = fetch_inner(url, method, body, headers, kind, hook, sink);
    if let Some(log) = TRACE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        let ms = t0.elapsed().as_millis();
        let m = if method.eq_ignore_ascii_case("GET") { String::new() } else { format!("{method} ") };
        log.push(match &res {
            Ok(r) => format!("{}\t{ms}\t{}\t{}\t{m}{url}", r.status, r.body.len(), r.content_type),
            Err(e) => format!("ERR\t{ms}\t0\t-\t{m}{url}\t{e}"),
        });
    }
    res
}

fn referer(headers: &[(String, String)]) -> Option<&str> {
    headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("referer")).map(|(_, v)| v.as_str()).filter(|r| r.starts_with("http"))
}

fn fetch_inner(url: &str, method: &str, body: Option<Vec<u8>>, headers: &[(String, String)], kind: &str, hook: Hook, mut sink: Sink) -> Result<Response, String> {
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
    let initiator = referer(headers).and_then(|r| url::Url::parse(r).ok());
    // Redirects are followed here (not by reqwest) so cookies set on every hop are stored.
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
        let parsed = url::Url::parse(&url).map_err(|e| format!("bad URL {url}: {e}"))?;
        let req = Request { url: &parsed, method: &method, kind, initiator: initiator.as_ref(), headers: &hdrs };
        // Sub-resource GETs go through the HTTP cache (documents always hit the network).
        let mut cached = req.cacheable().then(|| cache::lookup(&url)).flatten();
        let revalidating = REVALIDATING.with(|r| r.get());
        if let Some(e) = cached.take_if(|e| e.fresh() || (e.stale_ok() && !revalidating)) {
            if !e.fresh() {
                // stale-while-revalidate: answer now, refresh the entry in the background.
                let (u, h, k) = (url.clone(), headers.to_vec(), kind.to_string());
                std::thread::spawn(move || {
                    REVALIDATING.with(|r| r.set(true));
                    let _ = fetch_inner(&u, "GET", None, &h, &k, None, None);
                });
            }
            cache::count(0);
            return Ok(e.response());
        }
        if req.cacheable() {
            cache::count(2);
        }
        let mut resp = send(&req, body.clone(), cached.as_ref())?;
        let status = resp.status().as_u16();
        let set: Vec<String> = resp.headers().get_all("set-cookie").iter().filter_map(|v| v.to_str().ok().map(String::from)).collect();
        cookies::store(&parsed, &set, req.cookie_context());
        if let (304, Some(e)) = (status, cached) {
            cache::refresh(&e, resp.headers());
            cache::count(1);
            return Ok(e.response());
        }
        if status == 401 {
            let challenge = resp.headers().get("www-authenticate").and_then(|v| v.to_str().ok()).map(String::from);
            if let Some(c) = challenge {
                if let Some(a) = (!auth_tried).then(|| auth::answer(&url, &method, &c)).flatten() {
                    auth_tried = true;
                    let mut retry = base.clone();
                    retry.push(("authorization".into(), a));
                    let again = Request { headers: &retry, ..req };
                    resp = send(&again, body.clone(), None)?;
                    let st = resp.status().as_u16();
                    let set: Vec<String> = resp.headers().get_all("set-cookie").iter().filter_map(|v| v.to_str().ok().map(String::from)).collect();
                    cookies::store(&parsed, &set, again.cookie_context());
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
        if let (true, Some(loc)) = ((300..400).contains(&status) && status != 304, location) {
            hops += 1;
            if hops > 10 {
                return Err("too many redirects".into());
            }
            url = parsed.join(&loc).map_err(|e| format!("bad redirect {loc}: {e}"))?.to_string();
            if status == 303 || ((status == 301 || status == 302) && method == "POST") {
                method = "GET".into();
                body = None;
                base.retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
            }
            continue;
        }
        let header = |k: &str| resp.headers().get(k).and_then(|v| v.to_str().ok()).map(String::from);
        let content_type = header("content-type").unwrap_or_else(|| "text/html".into());
        if let Some((ic, info)) = hook.filter(|(_, r)| r.kind == "document" || r.kind == "download") {
            let head = Head { url: url.clone(), status, content_type: content_type.clone(), disposition: header("content-disposition"), length: header("content-length").and_then(|l| l.parse().ok()) };
            if ic.is_download(info, &head) {
                ic.download(info, head, &mut resp);
                return Err(DOWNLOADED.into());
            }
        }
        let mut bytes = Vec::new();
        let mut chunk = vec![0u8; 64 << 10];
        loop {
            let n = resp.read(&mut chunk).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            if (bytes.len() + n) as u64 > MAX_BODY {
                return Err(format!("response body over {} MB", MAX_BODY >> 20));
            }
            bytes.extend_from_slice(&chunk[..n]);
            if let Some(s) = sink.as_mut() {
                s(&url, status, &content_type, &chunk[..n]);
            }
        }
        if status == 200 && req.cacheable() && !req.has("cache-control", "no-store") {
            cache::store(&url, resp.headers(), &content_type, &bytes);
        }
        return Ok(Response { url, status, content_type, body: bytes });
    }
}

impl cache::Headers for reqwest::header::HeaderMap {
    fn get(&self, name: &str) -> Option<String> {
        let v: Vec<&str> = self.get_all(name).iter().filter_map(|v| v.to_str().ok()).collect();
        (!v.is_empty()).then(|| v.join(", "))
    }
}

/// One HTTP request as `send` builds it.
struct Request<'a> {
    url: &'a url::Url,
    method: &'a str,
    /// Resource type (`RequestInfo::kind`).
    kind: &'a str,
    /// The page that asked (from the referer); None for navigations typed or opened by the user.
    initiator: Option<&'a url::Url>,
    /// Caller headers: they replace the defaults of the same name.
    headers: &'a [(String, String)],
}

impl Request<'_> {
    fn navigation(&self) -> bool {
        matches!(self.kind, "document" | "download")
    }

    fn has(&self, name: &str, needle: &str) -> bool {
        self.headers.iter().any(|(k, v)| k.eq_ignore_ascii_case(name) && v.to_ascii_lowercase().contains(needle))
    }

    fn cacheable(&self) -> bool {
        self.method == "GET" && !self.navigation() && !self.headers.iter().any(|(k, _)| ["authorization", "cache-control", "pragma", "range"].iter().any(|n| k.eq_ignore_ascii_case(n)))
    }

    fn same_origin(&self) -> bool {
        self.initiator.is_some_and(|i| i.origin() == self.url.origin())
    }

    fn same_site(&self) -> bool {
        self.initiator.is_none_or(|i| i.scheme() == self.url.scheme() && cookies::site_of(i.host_str().unwrap_or("")) == cookies::site_of(self.url.host_str().unwrap_or("")))
    }

    fn cookie_context(&self) -> cookies::Context {
        cookies::Context { cross_site: !self.same_site(), top_nav: self.navigation() && self.method == "GET" }
    }

    /// Fetch Metadata (sec-fetch-*), Accept and Origin as Chromium sends them for this type.
    fn defaults(&self) -> Vec<(&'static str, String)> {
        let (dest, mode, accept) = match self.kind {
            "document" | "download" => ("document", "navigate", "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8"),
            "stylesheet" => ("style", "no-cors", "text/css,*/*;q=0.1"),
            "image" => ("image", "no-cors", "image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8"),
            "script" => ("script", "no-cors", "*/*"),
            "font" => ("font", "cors", "*/*"),
            "xhr" => ("empty", "cors", "*/*"),
            _ => ("empty", "no-cors", "*/*"),
        };
        let site = match self.initiator {
            None => "none",
            Some(_) if self.same_origin() => "same-origin",
            Some(_) if self.same_site() => "same-site",
            Some(_) => "cross-site",
        };
        let ua = user_agent();
        let mut h: Vec<(&'static str, String)> = Vec::new();
        // Low-entropy client hints: secure origins only, and only under a Chromium UA.
        if self.url.scheme() == "https" && ua.contains("Chrome/") {
            h.push(("sec-ch-ua", format!("\"Chromium\";v=\"{CHROMIUM}\", \"Not_A Brand\";v=\"24\"")));
            h.push(("sec-ch-ua-mobile", "?0".into()));
            h.push(("sec-ch-ua-platform", "\"Windows\"".into()));
        }
        if self.navigation() {
            h.push(("upgrade-insecure-requests", "1".into()));
        }
        h.push(("user-agent", ua));
        h.push(("accept", accept.into()));
        let cross_origin_cors = mode == "cors" && !self.same_origin();
        if let Some(i) = self.initiator.filter(|_| cross_origin_cors || !matches!(self.method, "GET" | "HEAD")) {
            h.push(("origin", i.origin().ascii_serialization()));
        }
        h.push(("sec-fetch-site", site.into()));
        h.push(("sec-fetch-mode", mode.into()));
        // User-activated navigations only; page-script navigations carry an initiator.
        // ponytail: link clicks have an initiator too and lose ?1.
        if self.navigation() && self.initiator.is_none() {
            h.push(("sec-fetch-user", "?1".into()));
        }
        h.push(("sec-fetch-dest", dest.into()));
        h.push(("accept-encoding", "gzip, deflate, br, zstd".into()));
        h.push(("accept-language", "en-US,en;q=0.9".into()));
        h
    }

    /// The full header list in Chromium's order: defaults, then caller headers (replacing a
    /// default of the same name in place), cookies, cache validators.
    fn header_list(&self, validators: Option<&cache::Entry>) -> Vec<(String, String)> {
        let mut list: Vec<(String, String)> = self.defaults().into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        for (k, v) in self.headers {
            let k = k.trim().to_ascii_lowercase();
            match list.iter_mut().find(|(n, _)| *n == k) {
                Some(slot) => slot.1 = v.clone(),
                None => list.push((k, v.clone())),
            }
        }
        // Referrer policy strict-origin-when-cross-origin (the browser default): the full URL
        // same-origin, only the origin cross-origin, nothing on an https -> http downgrade.
        // ponytail: pages' own Referrer-Policy (header, meta, attribute) is not applied.
        if let Some(i) = self.initiator.filter(|_| !self.same_origin()) {
            let downgrade = i.scheme() == "https" && self.url.scheme() != "https";
            list.retain(|(k, _)| k != "referer" || !downgrade);
            if let Some(r) = list.iter_mut().find(|(k, _)| k == "referer") {
                r.1 = format!("{}/", i.origin().ascii_serialization());
            }
        }
        if let Some(c) = cookies::header(self.url, self.cookie_context()) {
            list.push(("cookie".into(), c));
        }
        if let Some(e) = validators {
            if let Some(t) = &e.etag {
                list.push(("if-none-match".into(), t.clone()));
            }
            if let Some(m) = &e.last_modified {
                list.push(("if-modified-since".into(), m.clone()));
            }
        }
        // RFC 9218 urgency (lower = sooner; "i" = incremental), as Chromium sends it: servers
        // multiplexing one HTTP/2 connection send render-blocking bytes first. Callers may set it.
        if !list.iter().any(|(k, _)| k == "priority") {
            let p = match self.kind {
                "document" | "download" => "u=0, i",
                "stylesheet" | "font" => "u=0",
                "script" => "u=1",
                "xhr" => "u=1, i",
                "image" => "u=2, i",
                _ => "u=4, i",
            };
            list.push(("priority".into(), p.into()));
        }
        list
    }
}

fn send(req: &Request, body: Option<Vec<u8>>, validators: Option<&cache::Entry>) -> Result<reqwest::blocking::Response, String> {
    let method = reqwest::Method::from_bytes(req.method.as_bytes()).map_err(|e| e.to_string())?;
    let mut map = reqwest::header::HeaderMap::new();
    for (k, v) in req.header_list(validators) {
        let name = reqwest::header::HeaderName::from_bytes(k.as_bytes()).map_err(|e| format!("header {k}: {e}"))?;
        let value = reqwest::header::HeaderValue::from_str(&v).map_err(|e| format!("header {k}: {e}"))?;
        map.insert(name, value);
    }
    let mut rb = client()?.request(method, req.url.as_str()).headers(map);
    if let Some(b) = body {
        rb = rb.body(b);
    }
    rb.send().map_err(|e| {
        // reqwest's Display hides the cause ("error sending request"); show the chain.
        let mut s = e.to_string();
        let mut src = std::error::Error::source(&e);
        while let Some(c) = src {
            s.push_str(&format!(": {c}"));
            src = c.source();
        }
        s
    })
}

// ---------------------------------------------------------------------------------------
// Streaming requests and handshakes for long-lived connections (web stream:
// EventSource, WebSocket in blitz-arena/src/web/socket.rs). Same client, proxy and cookie
// jar as fetches; no interceptor (the embedder sees no request events for these).

/// GET `url` and hand back (status, content type, body reader) without buffering the body.
/// Redirects are not followed (an error status is returned); cookies are stored.
/// ponytail: the client's 30 s timeout also ends streams; callers reconnect.
pub fn open_stream(url: &str, headers: &[(String, String)]) -> Result<(u16, String, Box<dyn std::io::Read + Send>), String> {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(format!("unsupported URL scheme: {url}"));
    }
    let parsed = url::Url::parse(url).map_err(|e| e.to_string())?;
    let initiator = referer(headers).and_then(|r| url::Url::parse(r).ok());
    let req = Request { url: &parsed, method: "GET", kind: "xhr", initiator: initiator.as_ref(), headers };
    let resp = send(&req, None, None)?;
    let set: Vec<String> = resp.headers().get_all("set-cookie").iter().filter_map(|v| v.to_str().ok().map(String::from)).collect();
    cookies::store(&parsed, &set, req.cookie_context());
    let status = resp.status().as_u16();
    let ct = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    Ok((status, ct, Box::new(resp)))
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

#[test]
fn request_headers() {
    let _serial = TEST_LOCK.lock();
    let page = url::Url::parse("https://www.example.com/a").unwrap();
    let names = |r: &Request| r.header_list(None).into_iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>();
    let target = url::Url::parse("https://www.example.com/").unwrap();
    let nav = Request { url: &target, method: "GET", kind: "document", initiator: None, headers: &[] };
    let h = names(&nav);
    let keys: Vec<&str> = h.iter().map(|s| s.split('=').next().unwrap()).collect();
    assert_eq!(keys, ["sec-ch-ua", "sec-ch-ua-mobile", "sec-ch-ua-platform", "upgrade-insecure-requests", "user-agent", "accept", "sec-fetch-site", "sec-fetch-mode", "sec-fetch-user", "sec-fetch-dest", "accept-encoding", "accept-language", "priority"]);
    assert!(h.contains(&"sec-fetch-site=none".to_string()));
    let cdn = url::Url::parse("https://cdn.other.net/f.woff2").unwrap();
    let extra = [("Referer".to_string(), page.to_string()), ("accept".to_string(), "font/woff2".to_string())];
    let font = Request { url: &cdn, method: "GET", kind: "font", initiator: Some(&page), headers: &extra };
    let h = names(&font);
    assert!(h.contains(&"sec-fetch-site=cross-site".to_string()) && h.contains(&"sec-fetch-mode=cors".to_string()));
    assert!(h.contains(&"origin=https://www.example.com".to_string()) && h.contains(&"accept=font/woff2".to_string()));
    assert!(!h.iter().any(|s| s.starts_with("upgrade-insecure-requests")));
    assert!(h.contains(&"referer=https://www.example.com/".to_string()), "cross-origin referer is the origin: {h:?}");
    let same = [("referer".to_string(), page.to_string())];
    let r = Request { url: &target, method: "GET", kind: "document", initiator: Some(&page), headers: &same };
    let h = names(&r);
    assert!(h.contains(&"referer=https://www.example.com/a".to_string()) && h.contains(&"sec-fetch-site=same-origin".to_string()));
    assert!(!h.iter().any(|s| s.starts_with("sec-fetch-user")));
    let img = url::Url::parse("https://img.example.com/x.png").unwrap();
    let r = Request { url: &img, method: "GET", kind: "image", initiator: Some(&page), headers: &[] };
    assert!(names(&r).contains(&"sec-fetch-site=same-site".to_string()) && r.cacheable());
    let plain = url::Url::parse("http://www.example.com/").unwrap();
    let r = Request { url: &plain, method: "GET", kind: "document", initiator: None, headers: &[] };
    assert!(!names(&r).iter().any(|s| s.starts_with("sec-ch-ua")));
}

/// Binary bodies arrive byte-exact, and a streaming request delivers chunks while the
/// server is still sending (a local server holds the second half back until the first was seen).
#[test]
fn streaming_and_binary_bodies() {
    use std::io::Write;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (release_tx, release_rx) = channel::<()>();
    let first: Vec<u8> = (0..=255u8).collect(); // not UTF-8
    let second = vec![0xffu8, 0, 0xfe];
    let (f2, s2) = (first.clone(), second.clone());
    std::thread::spawn(move || {
        for (i, conn) in listener.incoming().take(2).enumerate() {
            let mut c = conn.unwrap();
            let mut buf = [0u8; 4096];
            let _ = std::io::Read::read(&mut c, &mut buf);
            let head = format!("HTTP/1.1 200 OK\r\ncontent-type: application/octet-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", f2.len() + s2.len());
            c.write_all(head.as_bytes()).unwrap();
            c.write_all(&f2).unwrap();
            c.flush().unwrap();
            if i == 1 {
                // Streaming case: wait until the client has seen the first chunk.
                let _ = release_rx.recv_timeout(Duration::from_secs(10));
            }
            c.write_all(&s2).unwrap();
        }
    });
    let url = format!("http://127.0.0.1:{port}/bin");
    let all: Vec<u8> = first.iter().chain(&second).copied().collect();
    let f = Fetcher::new();
    f.start_kind(1, 1, url.clone(), "xhr");
    let t0 = std::time::Instant::now();
    let done = loop {
        if let Some(d) = f.poll().pop() {
            break d;
        }
        assert!(t0.elapsed() < Duration::from_secs(10), "no response");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(done.2.expect("fetch").body, all);

    f.start_streaming(1, 2, url, "GET".into(), None, Vec::new(), "xhr");
    let (mut got, mut head, mut chunks_before_release) = (Vec::new(), false, 0);
    loop {
        for (_, req, part) in f.poll_parts() {
            assert_eq!(req, 2);
            match part {
                Part::Head { status, content_type, .. } => {
                    assert!(status == 200 && content_type == "application/octet-stream" && !head);
                    head = true;
                }
                Part::Data(d) => {
                    got.extend_from_slice(&d);
                    if got.len() == first.len() {
                        chunks_before_release += 1;
                        let _ = release_tx.send(());
                    }
                }
                Part::End(r) => {
                    r.expect("stream end");
                    assert!(head && chunks_before_release == 1);
                    assert_eq!(got, all);
                    return;
                }
            }
        }
        assert!(t0.elapsed() < Duration::from_secs(20), "stream stalled at {} bytes", got.len());
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Fetches the sites in SARKO_NET_PROBE (space-separated) and prints status, size, HTTP
/// version and title: `SARKO_NET_PROBE="https://..." cargo test -p sarko net_probe -- --ignored --nocapture`.
#[test]
#[ignore]
fn net_probe() {
    let sites = std::env::var("SARKO_NET_PROBE").unwrap_or_else(|_| "https://tls.peet.ws/api/all".into());
    for u in sites.split_whitespace() {
        let t0 = std::time::Instant::now();
        match fetch(u) {
            Ok(r) => {
                let text = String::from_utf8_lossy(&r.body);
                let title = text.split("<title>").nth(1).and_then(|t| t.split('<').next()).unwrap_or("").chars().take(60).collect::<String>();
                println!("{} {} {}ms {} bytes {title:?}", r.status, u, t0.elapsed().as_millis(), r.body.len());
                if let Ok(path) = std::env::var("SARKO_NET_PROBE_OUT") {
                    let _ = std::fs::write(&path, &r.body);
                }
            }
            Err(e) => println!("ERR {u} {e}"),
        }
    }
}

impl Fetcher {
    pub fn new() -> Fetcher {
        let (tx, rx) = channel();
        let (parts_tx, parts_rx) = channel();
        Fetcher { tx, rx, parts_tx, parts_rx, interceptor: None }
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
        self.spawn(tab, req, url, method, body, headers, kind, false)
    }

    /// `start_kind_with` whose result arrives through `poll_parts` while it is read (page
    /// fetch() bodies as ReadableStreams, media segments) instead of through `poll`.
    pub fn start_streaming(&self, tab: u64, req: u32, url: String, method: String, body: Option<Vec<u8>>, headers: Vec<(String, String)>, kind: &'static str) {
        self.spawn(tab, req, url, method, body, headers, kind, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn(&self, tab: u64, req: u32, url: String, method: String, body: Option<Vec<u8>>, headers: Vec<(String, String)>, kind: &'static str, stream: bool) {
        let (tx, parts) = (self.tx.clone(), self.parts_tx.clone());
        let ic = self.interceptor.clone();
        // ponytail: one thread per request (they share the client's connection pool); a
        // bounded pool if pages issue hundreds.
        std::thread::spawn(move || {
            let headed = std::cell::Cell::new(false);
            let mut send_part = |url: &str, status: u16, ct: &str, data: &[u8]| {
                if !headed.replace(true) {
                    let _ = parts.send((tab, req, Part::Head { url: url.into(), status, content_type: ct.into() }));
                }
                if !data.is_empty() {
                    let _ = parts.send((tab, req, Part::Data(data.to_vec())));
                }
            };
            let Some(ic) = ic else {
                let res = fetch_hooked(&url, &method, body, &headers, kind, None, if stream { Some(&mut send_part) } else { None });
                finish(stream, &tx, &parts, (tab, req), res, &mut send_part, headed.get());
                return;
            };
            let initiator = referer(&headers).map(String::from);
            let mut info = RequestInfo { tab, req, url, method, kind, initiator, headers };
            let res = match ic.before(&mut info) {
                Verdict::Allow => fetch_hooked(&info.url, &info.method, body, &info.headers, kind, Some((&*ic, &info)), if stream { Some(&mut send_part) } else { None }),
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
            finish(stream, &tx, &parts, (tab, req), res, &mut send_part, headed.get());
        });
    }

    pub fn poll(&self) -> Vec<Done> {
        self.rx.try_iter().collect()
    }

    /// Parts of streaming requests (`start_streaming`) that arrived since the last call.
    pub fn poll_parts(&self) -> Vec<Chunk> {
        self.parts_rx.try_iter().collect()
    }
}

/// Deliver a finished request: whole through `poll`, or (streaming) the parts not sent yet
/// and `End`. Responses not read from the network (file:, data:, cache hits, interceptor
/// answers) stream as one chunk.
fn finish(stream: bool, tx: &Sender<Done>, parts: &Sender<Chunk>, (tab, req): (u64, u32), res: Result<Response, String>, send_part: &mut dyn FnMut(&str, u16, &str, &[u8]), headed: bool) {
    if !stream {
        let _ = tx.send((tab, req, res));
        return;
    }
    let end = res.map(|r| {
        if !headed {
            send_part(&r.url, r.status, &r.content_type, &r.body);
        }
    });
    let _ = parts.send((tab, req, Part::End(end)));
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
