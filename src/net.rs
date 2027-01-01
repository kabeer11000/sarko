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
#[path = "net/cors.rs"]
pub mod cors;
#[path = "net/stream.rs"]
mod stream;
#[path = "net/wake.rs"]
mod wake;

pub use cache::{cache_dir, hot_bytes as cache_hot_bytes, set_cache_dir, set_tab_mode as set_tab_cache_mode, stats as cache_stats, Mode as CacheMode, Stats as CacheStats};
pub use stream::{cors_allows, open_stream, socket_cookies, store_socket_cookies};
pub use wake::{has_waker, wake};
pub use cookies::{cookie_generation, cookies, load_cookies, remove_cookies, save_cookies, set_cookie, site_of, Cookie, SameSite};

#[derive(Clone, Default)]
pub struct Response {
    pub url: String,
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
    /// Response header list in arrival order (names lowercase), for fetch()/XHR's
    /// Response.headers and getAllResponseHeaders(). Empty for synthetic responses.
    pub headers: Vec<(String, String)>,
}

/// A header list as "name: value" lines (the fetch head payload and IPC encoding).
pub fn headers_to_lines(h: &[(String, String)]) -> String {
    let mut s = String::new();
    for (k, v) in h {
        s.push_str(k);
        s.push_str(": ");
        s.push_str(v);
        s.push('\n');
    }
    s
}

/// Inverse of `headers_to_lines`.
pub fn headers_from_lines(s: &str) -> Vec<(String, String)> {
    s.lines().filter_map(|l| l.split_once(": ").map(|(k, v)| (k.to_string(), v.to_string()))).collect()
}

pub type Done = (u64, u32, Result<Response, String>); // (tab, request, result)

/// Streamed delivery (`Fetcher::start_streaming`): one `Head`, `Data` chunks as they arrive
/// from the network, then one `End`.
pub enum Part {
    Head { url: String, status: u16, content_type: String, headers: Vec<(String, String)> },
    Data(Vec<u8>),
    End(Result<(), String>),
}

pub type Chunk = (u64, u32, Part); // (tab, request, part)

/// Called for every body chunk read from the network: (final URL, status, content type, bytes).
/// False: stop, nobody wants the rest.
pub type PartSink<'a> = &'a mut dyn FnMut(&str, u16, &str, &[(String, String)], &[u8]) -> bool;
type Sink<'a> = Option<PartSink<'a>>;

pub struct Fetcher {
    tx: Sender<Done>,
    rx: Receiver<Done>,
    parts_tx: Sender<Chunk>,
    parts_rx: Receiver<Chunk>,
    /// Embedder hook (sarko-host): sees every request this Fetcher starts.
    interceptor: Option<Arc<dyn Interceptor>>,
    /// Called on the request's thread after its result was queued (a canvas host's loop
    /// sleeps until then instead of polling).
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Streaming requests to stop (`cancel`), removed by the request's thread.
    cancelled: Arc<std::sync::Mutex<std::collections::HashSet<(u64, u32)>>>,
    /// Sees every request before it starts (service workers): None: taken over, to be
    /// `answer`ed or `pass`ed later.
    router: Option<fn(Routed) -> Option<Routed>>,
}

/// A request before it starts.
#[derive(Clone)]
pub struct Routed {
    pub tab: u64,
    pub req: u32,
    pub url: String,
    pub method: String,
    pub body: Option<Vec<u8>>,
    pub headers: Vec<(String, String)>,
    pub kind: &'static str,
    pub stream: bool,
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
    /// Request body (POST from page fetch()); an interceptor that answers with
    /// `Verdict::Respond` (the content process forwarding to its broker) needs it.
    pub body: Option<Vec<u8>>,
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
    /// `before` for a streaming request: one that answers may give `sink` the body as it comes
    /// (then `Respond` with the whole ends it).
    fn before_streaming(&self, req: &mut RequestInfo, _sink: PartSink) -> Verdict {
        self.before(req)
    }
    /// Document and download requests: true = this response is a download. Its body then
    /// goes to `download` and the engine never gets a response for the request.
    fn is_download(&self, req: &RequestInfo, head: &Head) -> bool;
    fn download(&self, req: &RequestInfo, head: Head, body: &mut dyn std::io::Read);
    /// After a response was produced (not called for downloads).
    fn after(&self, req: &RequestInfo, res: &Result<Response, String>);
}

/// Error text of a request whose body became a download (never delivered to the engine).
pub const DOWNLOADED: &str = "\u{1}downloaded";
/// The pseudo response header carrying the status message (Fetch statusText).
pub const STATUS_TEXT: &str = "sarko-status-text";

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

/// Accept-Language sent with every request; navigator.languages lists the same tags.
pub const ACCEPT_LANGUAGE: &str = "en-US,en;q=0.9";
/// The reduced Chromium form, with no product token of its own (as Brave sends): sites and bot
/// checks treat an unknown token as an unsupported client (tasks/youtube.md).
pub const DEFAULT_USER_AGENT: &str = concat!("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/", chromium!(), ".0.0.0 Safari/537.36");

/// Response bodies larger than this fail (pages are not a download manager).
/// Chrome has no cap, and some pages are one very large HTML file (wheeler.build/gnar is over
/// 32 MB); this only stops an endless body from taking all memory.
const MAX_BODY: u64 = 256 << 20;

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
    let mut roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    // wpt-infra: SARKO_EXTRA_CA=<pem file> trusts a test CA (wpt's tools/certs/cacert.pem).
    if let Some(pem) = std::env::var_os("SARKO_EXTRA_CA").and_then(|p| std::fs::read(p).ok()) {
        use rustls::pki_types::{pem::PemObject, CertificateDer};
        for cert in CertificateDer::pem_slice_iter(&pem).flatten() {
            let _ = roots.add(cert);
        }
    }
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
    // wpt-infra: SARKO_HOST_RULES="a.test,b.test=127.0.0.1;c.test=10.0.0.2" resolves those
    // names to that address (URL port kept), like Chromium's --host-resolver-rules.
    for rule in std::env::var("SARKO_HOST_RULES").unwrap_or_default().split(';') {
        let Some((names, ip)) = rule.split_once('=') else { continue };
        let Ok(ip) = ip.trim().parse::<std::net::IpAddr>() else { continue };
        for name in names.split(',').map(str::trim).filter(|n| !n.is_empty()) {
            b = b.resolve(name, std::net::SocketAddr::new(ip, 0));
        }
    }
    let c = b.build().map_err(|e| format!("http client: {e}"))?;
    s.client = Some(c.clone());
    Ok(c)
}

/// A client for the browser's own requests (updates, telemetry): same TLS and proxy as pages,
/// but no cookie jar, no page headers, redirects followed, and `timeout` for the whole
/// request (an update download takes longer than the page client's 30 s).
pub fn plain_client(timeout: Duration) -> Result<reqwest::blocking::Client, String> {
    let proxy = SETTINGS.read().unwrap_or_else(|e| e.into_inner()).proxy.clone();
    let b = reqwest::blocking::Client::builder()
        .tls_backend_preconfigured(tls_config()?)
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(15))
        .user_agent(concat!("sarko/", env!("CARGO_PKG_VERSION")));
    let b = match proxy.as_deref().and_then(|p| reqwest::Proxy::all(p).ok()) {
        Some(p) => b.proxy(p),
        None => b.no_proxy(),
    };
    b.build().map_err(|e| format!("http client: {e}"))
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
    if !s.user_agent.is_empty() {
        return s.user_agent.clone();
    }
    // SARKO_UA: process-wide default (embedders set one per profile/view instead).
    std::env::var("SARKO_UA").ok().filter(|u| !u.is_empty()).unwrap_or_else(|| DEFAULT_USER_AGENT.to_string())
}

/// When Some, every fetch appends "status-or-ERR, ms, bytes, content-type, url[, error]" (tab-separated) (corpus tool).
#[path = "data_url.rs"]
pub mod data_url;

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
    fetch_parts(url, method, body, headers, kind, None)
}

/// `fetch_kind` giving `sink` the body as it comes.
pub fn fetch_parts(url: &str, method: &str, body: Option<Vec<u8>>, headers: &[(String, String)], kind: &str, sink: Option<PartSink>) -> Result<Response, String> {
    fetch_hooked(url, method, body, headers, kind, None, sink)
}

/// `fetch_kind` with `ic` deciding downloads (`is_download` / `download`): the process-mode
/// broker saves a content process's downloads itself. Err(DOWNLOADED) when it became one.
pub fn fetch_or_download(info: &mut RequestInfo, ic: &dyn Interceptor, sink: Option<PartSink>) -> Result<Response, String> {
    let body = info.body.take();
    fetch_hooked(&info.url, &info.method, body, &info.headers, info.kind, Some((ic, &*info)), sink)
}

type Hook<'a> = Option<(&'a dyn Interceptor, &'a RequestInfo)>;

fn fetch_hooked(url: &str, method: &str, body: Option<Vec<u8>>, headers: &[(String, String)], kind: &str, hook: Hook, sink: Sink) -> Result<Response, String> {
    let t0 = std::time::Instant::now();
    let res = fetch_inner(url, method, body, headers, kind, hook, sink);
    if let Err(e) = &res && e.starts_with("CORS:") {
        log::warn!(target: "net", "{e}"); // origins only; SARKO_NET_LOG=1 names the URL
    }
    let mut trace = TRACE.lock().unwrap_or_else(|e| e.into_inner());
    let stderr = std::env::var_os("SARKO_NET_LOG").is_some();
    if trace.is_some() || stderr {
        let ms = t0.elapsed().as_millis();
        let m = if method.eq_ignore_ascii_case("GET") { String::new() } else { format!("{method} ") };
        let line = match &res {
            Ok(r) => format!("{}\t{ms}\t{}\t{}\t{m}{url}", r.status, r.body.len(), r.content_type),
            Err(e) => format!("ERR\t{ms}\t0\t-\t{m}{url}\t{e}"),
        };
        if stderr {
            log::info!(target: "net", "{line}");
        }
        if let Some(log) = trace.as_mut() {
            log.push(line);
        }
    }
    res
}

fn referer(headers: &[(String, String)]) -> Option<&str> {
    headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("referer")).map(|(_, v)| v.as_str()).filter(|r| r.starts_with("http"))
}

fn fetch_inner(url: &str, method: &str, body: Option<Vec<u8>>, headers: &[(String, String)], kind: &str, hook: Hook, mut sink: Sink) -> Result<Response, String> {
    let mut base: Vec<(String, String)> = headers.to_vec();
    // Page code's requests (cors.rs). Fail closed: one that does not say whose it is gets nothing.
    let mut cors = cors::Cors::take(&mut base);
    if kind == "xhr" && cors.is_none() {
        return Err("a page request without its client".into());
    }
    let ok = |body: Vec<u8>, ct: &str| Ok(Response { url: url.to_string(), status: 200, content_type: ct.into(), body, headers: vec![("content-type".to_string(), ct.to_string())] });
    if url == "about:blank" {
        return ok(Vec::new(), "text/html");
    }
    // Debugging site scripts: SARKO_NET_OVERRIDE="<url substring>=<file>[;...]" answers matching
    // GETs from a local file (like a devtools local override), e.g. an instrumented player.js.
    if let Some(spec) = std::env::var_os("SARKO_NET_OVERRIDE") {
        for rule in spec.to_string_lossy().split(';') {
            if let Some((pat, file)) = rule.split_once('=')
                && !pat.is_empty()
                && url.contains(pat)
                && method.eq_ignore_ascii_case("GET")
            {
                let ct = if file.ends_with(".css") { "text/css" } else if file.ends_with(".js") { "text/javascript" } else { "text/html" };
                return std::fs::read(file).map_err(|e| format!("{file}: {e}")).and_then(|b| ok(b, ct));
            }
        }
    }
    if cors.as_ref().is_some_and(|c| !(url.starts_with("http:") || url.starts_with("https:") || url.starts_with("data:") || (c.local() && url.starts_with("file:")))) {
        return Err("page code may not fetch this scheme".into());
    }
    if url == "about:home" || url == "about:sarko" {
        return ok(HOME.as_bytes().to_vec(), "text/html");
    }
    // file:///C:/x is C:/x on Windows; file:///home/x is /home/x elsewhere.
    let file_path = if cfg!(windows) { url.strip_prefix("file:///").or(url.strip_prefix("file://")) } else { url.strip_prefix("file://") };
    if let Some(path) = file_path {
        // The query and fragment are not part of the file's path (an iframe's src may carry a
        // fragment, which a document's URL keeps).
        let path = path.split(['?', '#']).next().unwrap_or_default().replace("%20", " ");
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
        let (ct, body) = data_url::process(rest).ok_or_else(|| "malformed data: URL".to_string())?;
        return ok(body, &ct);
    }
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(format!("unsupported URL scheme: {url}"));
    }
    let initiator = match &cors {
        Some(c) => Some(c.initiator()),
        None => referer(headers).and_then(|r| url::Url::parse(r).ok()),
    };
    // Redirects are followed here (not by reqwest) so cookies set on every hop are stored.
    let mut url = url.to_string();
    // Page code's methods are normalized already (webstd/fetch.js) and case-sensitive.
    let mut method = if cors.is_some() { method.to_string() } else { method.to_ascii_uppercase() };
    let mut body = body;
    let mut hops = 0;
    // HTTP authentication: preemptive Basic for origins that accepted it, one retry per hop
    // when a 401 names a realm we hold credentials for.
    let mut auth_tried = false;
    let mut mode = cache::take_mode(&mut base);
    if mode == cache::Mode::OnlyIfCached && cors.as_ref().is_some_and(|c| c.mode() != "same-origin") {
        return Err("only-if-cached outside same-origin mode".into()); // Fetch; webstd/fetch.js throws first
    }
    loop {
        let parsed = url::Url::parse(&url).map_err(|e| format!("bad URL {url}: {e}"))?;
        let preflight = match &mut cors {
            Some(c) => c.admit(&parsed, &method)?,
            None => false,
        };
        let credentials = cors.as_ref().is_none_or(|c| c.credentials());
        let mut hdrs = base.clone();
        if let Some(a) = auth::preemptive(&url).filter(|_| credentials) {
            hdrs.push(("authorization".into(), a));
        }
        let req = Request { url: &parsed, method: &method, kind, initiator: initiator.as_ref(), headers: &hdrs, cors: cors.as_ref() };
        if let Some(c) = cors.as_ref().filter(|_| preflight) {
            c.preflight(&req)?;
        }
        // GETs go through the HTTP cache (cache.rs), selected by the header list as sent.
        let bound = cors.as_ref().and_then(|c| c.bound());
        // An opaque origin is no one's name: what its own headers got is not kept.
        let mut sent = (req.cacheable() && bound != Some("null")).then(|| {
            let mut l = req.header_list(None);
            l.push(cache::credentials(&l, credentials, bound));
            l
        });
        let cached = match sent.as_ref().map(|l| cache::before(&url, l, mode, (hops == 0).then_some(headers), kind)) {
            Some(cache::Before::Hit(r)) => match readable(cors.as_ref(), kind, r) {
                Ok(r) => return Ok(r),
                Err(_) if mode != cache::Mode::OnlyIfCached => {
                    // Stored for another origin by a server that forgot `Vary: Origin`: ask it.
                    mode = cache::Mode::Reload;
                    continue;
                }
                Err(e) => return Err(e),
            },
            Some(cache::Before::Fail(e)) => return Err(e),
            Some(cache::Before::Validate(e)) => Some(e),
            _ => None,
        };
        let mut resp = send(&req, body.clone(), cached.as_deref())?;
        let status = resp.status().as_u16();
        let set = cookies::set_cookie_lines(resp.headers());
        if kind != "suggest" && credentials {
            cookies::store(&parsed, &set, req.cookie_context());
        }
        if let (304, Some(e), Some(sent)) = (status, &cached, &sent) {
            match readable(cors.as_ref(), kind, cache::revalidated(e, resp.headers(), sent)) {
                Err(_) if mode != cache::Mode::Reload => {
                    mode = cache::Mode::Reload;
                    continue;
                }
                r => return r,
            }
        }
        if let Some(c) = cors.as_ref().filter(|c| !c.allows(resp.headers())) {
            return Err(c.refused(&parsed, "no matching access-control-allow-origin / -credentials"));
        }
        // Fetch: another origin's 401 is the page's to handle, not an authentication prompt.
        if status == 401 && credentials && cors.as_ref().is_none_or(|c| c.tainting != cors::Tainting::Cors) {
            let challenge = resp.headers().get("www-authenticate").and_then(|v| v.to_str().ok()).map(String::from);
            if let Some(c) = challenge {
                if let Some(a) = (!auth_tried).then(|| auth::answer(&url, &method, &c)).flatten() {
                    auth_tried = true;
                    sent = None; // `sent` does not say it is authenticated: not stored
                    let mut retry = base.clone();
                    retry.push(("authorization".into(), a));
                    let again = Request { headers: &retry, ..req };
                    resp = send(&again, body.clone(), None)?;
                    let st = resp.status().as_u16();
                    let set = cookies::set_cookie_lines(resp.headers());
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
            if hops > 20 {
                return Err("too many redirects".into()); // Fetch's limit
            }
            let mut to = parsed.join(&loc).map_err(|e| format!("bad redirect {loc}: {e}"))?;
            if to.fragment().is_none() {
                to.set_fragment(parsed.fragment());
            }
            if let Some(c) = &mut cors {
                let here = initiator.as_ref().map_or(0, |i| cors::distance(i, &parsed));
                if !c.redirect(&parsed, &to, here)? {
                    return Ok(c.opaque_redirect(url));
                }
                if parsed.origin() != to.origin() {
                    base.retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
                }
            }
            url = to.to_string();
            if (status == 303 && method != "HEAD" && method != "GET") || ((status == 301 || status == 302) && method == "POST") {
                method = "GET".into();
                body = None;
                let of_body = ["content-type", "content-encoding", "content-language", "content-location"];
                base.retain(|(k, _)| !of_body.iter().any(|n| k.eq_ignore_ascii_case(n)));
                if let Some(c) = &mut cors {
                    c.dropped(&of_body);
                }
            }
            continue;
        }
        let header = |k: &str| resp.headers().get(k).and_then(|v| v.to_str().ok()).map(String::from);
        // Fetch exposes the header list as received (latin-1 bytes; names lowercase in reqwest).
        let mut resp_headers: Vec<(String, String)> = resp.headers().iter().map(|(k, v)| (k.as_str().to_string(), v.as_bytes().iter().map(|&b| b as char).collect())).collect();
        // Fetch "status message": HTTP/1's reason phrase, as the pages' statusText (HTTP/2 has
        // none). It travels (and is cached) with the headers under a name only sarko sees.
        resp_headers.retain(|(k, _)| k != STATUS_TEXT);
        if resp.version() < reqwest::Version::HTTP_2 {
            let phrase = resp.extensions().get::<hyper::ext::ReasonPhrase>().map(|r| r.as_bytes().iter().map(|&b| b as char).collect());
            let text = phrase.or_else(|| resp.status().canonical_reason().map(String::from));
            resp_headers.extend(text.map(|t| (STATUS_TEXT.to_string(), t)));
        }
        let content_type = header("content-type").unwrap_or_else(|| "text/html".into());
        if let Some((ic, info)) = hook.filter(|(_, r)| r.kind == "document" || r.kind == "download") {
            let head = Head { url: url.clone(), status, content_type: content_type.clone(), disposition: header("content-disposition"), length: header("content-length").and_then(|l| l.parse().ok()) };
            if ic.is_download(info, &head) {
                ic.download(info, head, &mut resp);
                return Err(DOWNLOADED.into());
            }
        }
        // What page code sees of it. An opaque answer has its head at once and no body; the bytes
        // are still read, for the cache.
        let hidden = cors.as_ref().is_some_and(|c| kind == "xhr" && c.tainting == cors::Tainting::Opaque);
        let shown = cors.as_ref().map(|c| c.exposed(&resp_headers));
        if hidden && let (Some(s), Some(h)) = (sink.as_mut(), &shown) {
            s("", 0, "", h, &[]);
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
                let h = shown.as_ref().unwrap_or(&resp_headers);
                let go = if hidden { s("", 0, "", h, &[]) } else { s(&url, status, &content_type, h, &chunk[..n]) };
                if !go {
                    // Dropping `resp` with an unread body closes the connection.
                    return Err("aborted".into());
                }
            }
        }
        match &sent {
            Some(sent) if status == 200 => cache::after(&url, sent, mode, resp.headers(), &content_type, &resp_headers, &bytes),
            None if !matches!(method.as_str(), "GET" | "HEAD") && status < 400 => cache::invalidate(&url),
            _ => {}
        }
        if hidden {
            return Ok(Response { url: String::new(), status: 0, content_type: String::new(), body: Vec::new(), headers: shown.unwrap_or_default() });
        }
        return Ok(Response { url, status, content_type, body: bytes, headers: shown.unwrap_or(resp_headers) });
    }
}

/// A response from the cache as the client may see it; Err: it may not.
fn readable(cors: Option<&cors::Cors>, kind: &str, mut r: Response) -> Result<Response, String> {
    let Some(c) = cors else { return Ok(r) };
    if !c.allows(&r.headers) {
        return Err("CORS: stored without a matching access-control-allow-origin".into());
    }
    r.headers = c.exposed(&r.headers);
    if kind == "xhr" && c.tainting == cors::Tainting::Opaque {
        r = Response { url: String::new(), status: 0, content_type: String::new(), body: Vec::new(), headers: r.headers };
    }
    Ok(r)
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
    /// Requests of page code: the CORS state of this hop.
    cors: Option<&'a cors::Cors>,
}

impl Request<'_> {
    fn navigation(&self) -> bool {
        matches!(self.kind, "document" | "download")
    }

    /// Through the HTTP cache: GETs except downloads, credentials and ranges (the cache mode
    /// and Cache-Control / Pragma request headers are cache.rs's business).
    fn cacheable(&self) -> bool {
        // wpt-infra: SARKO_NO_DISK_CACHE=1 keeps test runs off the disk cache.
        std::env::var_os("SARKO_NO_DISK_CACHE").is_none() && self.method == "GET" && !matches!(self.kind, "download" | "suggest") && !self.headers.iter().any(|(k, _)| ["authorization", "range"].iter().any(|n| k.eq_ignore_ascii_case(n)))
    }

    fn same_origin(&self) -> bool {
        self.initiator.is_some_and(|i| i.origin() == self.url.origin())
    }

    fn same_site(&self) -> bool {
        self.initiator.is_none_or(|i| i.scheme() == self.url.scheme() && cookies::site_of(i.host_str().unwrap_or("")) == cookies::site_of(self.url.host_str().unwrap_or("")))
    }

    fn cookie_context(&self) -> cookies::Context {
        cookies::Context { cross_site: !self.same_site() || self.cors.is_some_and(|c| c.embedded()), top_nav: self.navigation() && self.method == "GET" }
    }

    /// Fetch Metadata (sec-fetch-*), Accept and Origin as Chromium sends them for this type.
    fn defaults(&self) -> Vec<(&'static str, String)> {
        let (dest, mode, accept) = match self.kind {
            "document" | "download" => ("document", "navigate", "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8"),
            "stylesheet" => ("style", "no-cors", "text/css,*/*;q=0.1"),
            "image" => ("image", "no-cors", "image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8"),
            "script" => ("script", "no-cors", "*/*"),
            "font" => ("font", "cors", "*/*"),
            "xhr" | "xhr-anonymous" => ("empty", "cors", "*/*"),
            _ => ("empty", "no-cors", "*/*"),
        };
        let mode = self.cors.map_or(mode, |c| c.mode());
        let site = match self.initiator {
            None => "none",
            Some(i) if let Some(c) = self.cors => c.site(cors::distance(i, self.url)),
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
        if let Some(c) = self.cors {
            h.extend(c.origin_header(self.url, self.method).map(|o| ("origin", o)));
        } else if let Some(i) = self.initiator.filter(|_| cross_origin_cors || !matches!(self.method, "GET" | "HEAD")) {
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
        h.push(("accept-language", ACCEPT_LANGUAGE.into()));
        // RFC 9218 Extensible Priorities: urgency (0 highest, 3 the default) and incremental
        // delivery per resource type, so servers can schedule responses; other types omit it
        // (the default priority). Render-blocking styles and fonts first, then scripts and
        // fetches, then images.
        let priority = match self.kind {
            "document" | "download" => Some("u=0, i"),
            "stylesheet" | "font" => Some("u=0"),
            "script" => Some("u=1"),
            "xhr" | "xhr-anonymous" => Some("u=1, i"),
            "image" => Some("u=2, i"),
            _ => None,
        };
        if let Some(p) = priority {
            h.push(("priority", p.into()));
        }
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
        // A sandboxed document has an opaque origin and still a URL to refer to.
        let page = self.cors.and_then(|_| referer(self.headers)).and_then(|r| url::Url::parse(r).ok());
        if let Some(i) = page.as_ref().or(self.initiator).filter(|i| i.origin() != self.url.origin()) {
            let downgrade = i.scheme() == "https" && self.url.scheme() != "https";
            list.retain(|(k, _)| k != "referer" || !downgrade);
            if let Some(r) = list.iter_mut().find(|(k, _)| k == "referer") {
                r.1 = format!("{}/", i.origin().ascii_serialization());
            }
        }
        // "suggest": the browser's search suggestions carry no cookies (only the typed text);
        // "xhr-anonymous": a request without credentials (stream.rs).
        let bare = matches!(self.kind, "suggest" | "xhr-anonymous") || self.cors.is_some_and(|c| !c.credentials());
        if let Some(c) = cookies::header(self.url, self.cookie_context()).filter(|_| !bare) {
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
        list
    }
}

fn send(req: &Request, body: Option<Vec<u8>>, validators: Option<&cache::Entry>) -> Result<reqwest::blocking::Response, String> {
    let method = reqwest::Method::from_bytes(req.method.as_bytes()).map_err(|e| e.to_string())?;
    let mut map = reqwest::header::HeaderMap::new();
    for (k, v) in req.header_list(validators) {
        let name = reqwest::header::HeaderName::from_bytes(k.as_bytes()).map_err(|e| format!("header {k}: {e}"))?;
        // A cookie goes back as the bytes it came in, UTF-8 included (from_str takes ASCII only).
        let value = if k == "cookie" { reqwest::header::HeaderValue::from_bytes(v.as_bytes()) } else { reqwest::header::HeaderValue::from_str(&v) };
        map.insert(name, value.map_err(|e| format!("header {k}: {e}"))?);
    }
    cache::NETWORK.fetch_add(1, std::sync::atomic::Ordering::Relaxed); // bench counters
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

#[test]
fn request_headers() {
    let _serial = TEST_LOCK.lock();
    let page = url::Url::parse("https://www.example.com/a").unwrap();
    let names = |r: &Request| r.header_list(None).into_iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>();
    let target = url::Url::parse("https://www.example.com/").unwrap();
    let nav = Request { url: &target, method: "GET", kind: "document", initiator: None, headers: &[], cors: None };
    let h = names(&nav);
    let keys: Vec<&str> = h.iter().map(|s| s.split('=').next().unwrap()).collect();
    assert_eq!(keys, ["sec-ch-ua", "sec-ch-ua-mobile", "sec-ch-ua-platform", "upgrade-insecure-requests", "user-agent", "accept", "sec-fetch-site", "sec-fetch-mode", "sec-fetch-user", "sec-fetch-dest", "accept-encoding", "accept-language", "priority"]);
    assert!(h.contains(&"sec-fetch-site=none".to_string()));
    let cdn = url::Url::parse("https://cdn.other.net/f.woff2").unwrap();
    let extra = [("Referer".to_string(), page.to_string()), ("accept".to_string(), "font/woff2".to_string())];
    let font = Request { url: &cdn, method: "GET", kind: "font", initiator: Some(&page), headers: &extra, cors: None };
    let h = names(&font);
    assert!(h.contains(&"sec-fetch-site=cross-site".to_string()) && h.contains(&"sec-fetch-mode=cors".to_string()));
    assert!(h.contains(&"origin=https://www.example.com".to_string()) && h.contains(&"accept=font/woff2".to_string()));
    assert!(!h.iter().any(|s| s.starts_with("upgrade-insecure-requests")));
    assert!(h.contains(&"referer=https://www.example.com/".to_string()), "cross-origin referer is the origin: {h:?}");
    let same = [("referer".to_string(), page.to_string())];
    let r = Request { url: &target, method: "GET", kind: "document", initiator: Some(&page), headers: &same, cors: None };
    let h = names(&r);
    assert!(h.contains(&"referer=https://www.example.com/a".to_string()) && h.contains(&"sec-fetch-site=same-origin".to_string()));
    assert!(!h.iter().any(|s| s.starts_with("sec-fetch-user")));
    let img = url::Url::parse("https://img.example.com/x.png").unwrap();
    let r = Request { url: &img, method: "GET", kind: "image", initiator: Some(&page), headers: &[], cors: None };
    assert!(names(&r).contains(&"sec-fetch-site=same-site".to_string()) && r.cacheable());
    let plain = url::Url::parse("http://www.example.com/").unwrap();
    let r = Request { url: &plain, method: "GET", kind: "document", initiator: None, headers: &[], cors: None };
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
    f.start_kind(1, 1, url.clone(), "other");
    let t0 = std::time::Instant::now();
    let done = loop {
        if let Some(d) = f.poll().pop() {
            break d;
        }
        assert!(t0.elapsed() < Duration::from_secs(10), "no response");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(done.2.expect("fetch").body, all);

    f.start_streaming(1, 2, url, "GET".into(), None, Vec::new(), "other");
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

/// An aborted streaming request closes its connection instead of downloading to the end.
#[test]
fn cancel_stops_the_download() {
    use std::io::Write;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}/endless", listener.local_addr().unwrap().port());
    let (closed_tx, closed_rx) = channel::<()>();
    std::thread::spawn(move || {
        let mut c = listener.accept().unwrap().0;
        let _ = std::io::Read::read(&mut c, &mut [0u8; 4096]);
        c.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\nconnection: close\r\n\r\n").unwrap();
        // No length: the body goes on until the client hangs up.
        while c.write_all(&[b'x'; 1024]).is_ok() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = closed_tx.send(());
    });
    let f = Fetcher::new();
    f.start_streaming(1, 1, url, "GET".into(), None, Vec::new(), "other");
    let t0 = std::time::Instant::now();
    while !f.poll_parts().iter().any(|(_, _, p)| matches!(p, Part::Data(_))) {
        assert!(t0.elapsed() < Duration::from_secs(10), "no data");
        std::thread::sleep(Duration::from_millis(5));
    }
    f.cancel(1, 1);
    closed_rx.recv_timeout(Duration::from_secs(10)).expect("connection still open after cancel");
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
        Fetcher { tx, rx, parts_tx, parts_rx, interceptor: None, waker: None, cancelled: Default::default(), router: None }
    }

    /// Give up on a `start_streaming` request the page aborted: the download stops at its
    /// next chunk. ponytail: a read that is blocked (a silent long poll) lasts until the
    /// client's timeout; an async client could interrupt it.
    pub fn cancel(&self, tab: u64, req: u32) {
        self.cancelled.lock().unwrap_or_else(|e| e.into_inner()).insert((tab, req));
    }

    /// Install (or remove) the embedder's request hook.
    pub fn set_interceptor(&mut self, i: Option<Arc<dyn Interceptor>>) {
        self.interceptor = i;
    }

    /// The installed request hook (devtools wraps it to report Network events).
    pub fn interceptor(&self) -> Option<Arc<dyn Interceptor>> {
        self.interceptor.clone()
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
        let mut r = Routed { tab, req, url, method, body, headers, kind, stream };
        if let Some(route) = self.router {
            match route(r) {
                Some(back) => r = back,
                None => return,
            }
        }
        self.pass(r)
    }

    pub fn set_router(&mut self, r: fn(Routed) -> Option<Routed>) {
        self.router = Some(r);
    }

    /// Answer a request the router took.
    pub fn answer(&self, r: &Routed, res: Result<Response, String>) {
        let (parts, id) = (self.parts_tx.clone(), (r.tab, r.req));
        if self.cancelled.lock().unwrap_or_else(|e| e.into_inner()).remove(&id) {
            return;
        }
        let mut send_part = |url: &str, status: u16, ct: &str, hs: &[(String, String)], data: &[u8]| {
            let _ = parts.send((id.0, id.1, Part::Head { url: url.into(), status, content_type: ct.into(), headers: hs.to_vec() }));
            if !data.is_empty() {
                let _ = parts.send((id.0, id.1, Part::Data(data.to_vec())));
            }
            true
        };
        finish(r.stream, &self.tx, &self.parts_tx, id, res, &mut send_part, false);
        if let Some(w) = &self.waker {
            w();
        }
    }

    /// Start a request, past the router.
    pub fn pass(&self, r: Routed) {
        let Routed { tab, req, url, method, body, mut headers, kind, stream } = r;
        // A hard reload's sub-resources bypass the cache too (cache.rs `set_tab_mode`); page
        // fetch()/XHR ("xhr") use their own cache mode.
        if let Some(m) = cache::tab_mode(tab).filter(|_| kind != "xhr" && !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(cache::MODE_HEADER))) {
            headers.push(m.header());
        }
        let (tx, parts) = (self.tx.clone(), self.parts_tx.clone());
        let ic = self.interceptor.clone();
        let wake = self.waker.clone();
        let cancelled = self.cancelled.clone();
        // ponytail: one thread per request (they share the client's connection pool); a
        // bounded pool if pages issue hundreds.
        std::thread::spawn(move || {
            let headed = std::cell::Cell::new(false);
            let mut send_part = |url: &str, status: u16, ct: &str, hs: &[(String, String)], data: &[u8]| {
                if cancelled.lock().unwrap_or_else(|e| e.into_inner()).remove(&(tab, req)) {
                    return false;
                }
                if !headed.replace(true) {
                    let _ = parts.send((tab, req, Part::Head { url: url.into(), status, content_type: ct.into(), headers: hs.to_vec() }));
                }
                if !data.is_empty() {
                    let _ = parts.send((tab, req, Part::Data(data.to_vec())));
                }
                // Each part, not only the end: an idle UI thread would otherwise read the
                // whole body in one pump (stream.rs would never see a prefix).
                if let Some(w) = &wake {
                    w();
                }
                true
            };
            let Some(ic) = ic else {
                let res = fetch_hooked(&url, &method, body, &headers, kind, None, if stream { Some(&mut send_part) } else { None });
                finish(stream, &tx, &parts, (tab, req), res, &mut send_part, headed.get());
                if let Some(w) = &wake {
                    w();
                }
                return;
            };
            let initiator = referer(&headers).map(String::from);
            let mut info = RequestInfo { tab, req, url, method, kind, initiator, headers, body };
            let verdict = if stream { ic.before_streaming(&mut info, &mut send_part) } else { ic.before(&mut info) };
            let res = match verdict {
                Verdict::Allow => {
                    let body = info.body.take();
                    fetch_hooked(&info.url, &info.method, body, &info.headers, kind, Some((&*ic, &info)), if stream { Some(&mut send_part) } else { None })
                }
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
            if let Some(w) = &wake {
                w();
            }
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
fn finish(stream: bool, tx: &Sender<Done>, parts: &Sender<Chunk>, (tab, req): (u64, u32), res: Result<Response, String>, send_part: &mut dyn FnMut(&str, u16, &str, &[(String, String)], &[u8]) -> bool, headed: bool) {
    if !stream {
        let _ = tx.send((tab, req, res));
        return;
    }
    let end = res.map(|r| {
        if !headed {
            send_part(&r.url, r.status, &r.content_type, &r.headers, &r.body);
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
