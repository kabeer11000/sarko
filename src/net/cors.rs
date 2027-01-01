//! CORS (https://fetch.spec.whatwg.org/#http-cors-protocol) for the requests a page's code
//! makes: fetch(), XMLHttpRequest, sendBeacon, module scripts and importScripts.
//!
//! The engine describes the calling realm with a `Client` when the call is made and
//! `request_headers` puts it into the request as the private header `CLIENT_HEADER`, so it
//! crosses the sandbox broker's pipe with the request. `fetch_inner` takes it out (`Cors::take`)
//! and follows "main fetch" with it on every hop: what may be asked (`admit`), with which
//! credentials and Origin, a preflight, whether the answer may be read (`allows`), and what of
//! it the page sees (`Exposed`). The page's own headers can never carry it, and a request of kind
//! "xhr" without one is refused. Browser requests (navigations, images, style sheets) have none.

use super::{cookies, referer, send, Request};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use url::Url;

/// Private request header carrying a `Client` (never sent).
const CLIENT_HEADER: &str = "sarko-client";
/// Private response header: the Fetch response type and " redirected" (webstd/fetch.js
/// parseHead takes it out again).
const TYPE_HEADER: &str = "sarko-response";

/// Who asks, and how: the settings object and request fields of Fetch that CORS looks at.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Client {
    /// The realm's origin, serialized: "null" if opaque, "file://" for a local page.
    pub origin: String,
    /// The realm's document is in a frame below another site's (its cookies are third-party).
    pub embedded: bool,
    pub mode: Mode,
    pub credentials: Credentials,
    pub redirect: Redirect,
    /// Fetch "use-CORS-preflight flag" (XHR upload listeners, a stream as the body).
    pub preflight: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Mode {
    #[default]
    Cors,
    NoCors,
    SameOrigin,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Credentials {
    Omit,
    #[default]
    SameOrigin,
    Include,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Redirect {
    #[default]
    Follow,
    Error,
    Manual,
}

impl Client {
    /// The request fields as webstd/fetch.js names them: "<mode> <credentials> <redirect>
    /// <1 = preflight>". Anything unknown is the default, which is the strict one.
    pub fn asking(mut self, how: &str) -> Client {
        let mut w = how.split(' ');
        self.mode = match w.next() {
            Some("no-cors") => Mode::NoCors,
            Some("same-origin") => Mode::SameOrigin,
            _ => Mode::Cors,
        };
        self.credentials = match w.next() {
            Some("omit") => Credentials::Omit,
            Some("include") => Credentials::Include,
            _ => Credentials::SameOrigin,
        };
        self.redirect = match w.next() {
            Some("error") => Redirect::Error,
            Some("manual") => Redirect::Manual,
            _ => Redirect::Follow,
        };
        self.preflight = w.next() == Some("1");
        self
    }

    fn encode(&self, unsafe_names: &[String]) -> String {
        let mode = match self.mode {
            Mode::Cors => "cors",
            Mode::NoCors => "no-cors",
            Mode::SameOrigin => "same-origin",
        };
        let credentials = match self.credentials {
            Credentials::Omit => "omit",
            Credentials::SameOrigin => "same-origin",
            Credentials::Include => "include",
        };
        let redirect = match self.redirect {
            Redirect::Follow => "follow",
            Redirect::Error => "error",
            Redirect::Manual => "manual",
        };
        format!("{}|{}|{mode} {credentials} {redirect} {}|{}", self.origin, self.embedded as u8, self.preflight as u8, unsafe_names.join(","))
    }

    fn decode(s: &str) -> Option<(Client, Vec<String>)> {
        let f: Vec<&str> = s.splitn(4, '|').collect(); // a header name may have a '|' in it
        let [origin, embedded, how, names] = f[..] else { return None };
        let c = Client { origin: origin.into(), embedded: embedded == "1", ..Default::default() }.asking(how);
        Some((c, names.split(',').filter(|n| !n.is_empty()).map(String::from).collect()))
    }
}

/// Fetch "forbidden request-header" (lowercase name): only the browser sets these.
fn forbidden(name: &str) -> bool {
    matches!(
        name,
        "accept-charset" | "accept-encoding" | "access-control-request-headers" | "access-control-request-method" | "connection" | "content-length" | "cookie" | "cookie2" | "date" | "dnt" | "expect" | "host" | "keep-alive" | "origin" | "referer" | "set-cookie" | "te" | "trailer" | "transfer-encoding" | "upgrade" | "via"
    ) || name.starts_with("proxy-")
        || name.starts_with("sec-")
        || (name.starts_with("sarko-") && name != super::cache::MODE_HEADER)
}

/// A list of tokens ("extract header list values"); None if one of them is not a token.
fn tokens(v: &str) -> Option<Vec<String>> {
    let items: Vec<String> = v.split(',').map(|s| s.trim_matches([' ', '\t'])).filter(|s| !s.is_empty()).map(String::from).collect();
    let token = |s: &String| s.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
    items.iter().all(token).then_some(items)
}

/// Fetch "CORS-safelisted request-header" (lowercase name).
fn safelisted(name: &str, value: &str) -> bool {
    let unsafe_byte = |c: char| (c < ' ' && c != '\t') || "\"():<>?@[\\]{}\u{7f}".contains(c);
    value.chars().count() <= 128
        && match name {
            "accept" => !value.contains(unsafe_byte),
            "accept-language" | "content-language" => value.chars().all(|c| c.is_ascii_alphanumeric() || " *,-.;=".contains(c)),
            "content-type" => {
                let essence = value.split(';').next().unwrap_or("").trim_matches([' ', '\t']).to_ascii_lowercase();
                !value.contains(unsafe_byte) && matches!(essence.as_str(), "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain")
            }
            "range" => value.strip_prefix("bytes=").and_then(|r| r.split_once('-')).is_some_and(|(a, b)| {
                let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
                !a.is_empty() && digits(a) && digits(b) && (b.is_empty() || a.parse::<u64>().ok() <= b.parse().ok())
            }),
            _ => false,
        }
}

/// Fetch "CORS-unsafe request-header names", sorted.
fn unsafe_names(headers: &[(String, String)]) -> Vec<String> {
    let ours = headers.iter().filter(|(k, _)| k != super::cache::MODE_HEADER);
    let (safe, mut bad): (Vec<_>, Vec<_>) = ours.partition(|(k, v)| safelisted(k, v));
    if safe.iter().map(|(_, v)| v.chars().count()).sum::<usize>() > 1024 {
        bad.extend(safe);
    }
    let mut names: Vec<String> = bad.into_iter().map(|(k, _)| k.clone()).collect();
    names.sort();
    names.dedup();
    names
}

/// The header list of a request made by page code: `client`, the referer and the headers the
/// page set, without those it may not set.
pub fn request_headers(client: &Client, referer: &str, set: Vec<(String, String)>) -> Vec<(String, String)> {
    let mut set: Vec<(String, String)> = set.into_iter().map(|(k, v)| (k.to_ascii_lowercase(), v)).filter(|(k, _)| !forbidden(k)).collect();
    if client.mode == Mode::NoCors {
        // "request-no-cors" guard: what a form could send (and no Range).
        set.retain(|(k, v)| k == super::cache::MODE_HEADER || (k != "range" && safelisted(k, v)));
    }
    // Before an embedder's request hook adds its own: those need no preflight.
    let mut out = vec![(CLIENT_HEADER.to_string(), client.encode(&unsafe_names(&set)))];
    if referer.starts_with("http") {
        out.push(("referer".into(), referer.into()));
    }
    out.extend(set);
    out
}

/// Whether a response's headers (as `Response` carries them) say that it is another origin's,
/// not readable by the page that asked for it.
pub fn is_opaque(headers: &[(String, String)]) -> bool {
    headers.iter().any(|(k, v)| k == TYPE_HEADER && v == "opaque")
}

/// The mode and credentials mode of a request's headers; markup's are "no-cors".
pub fn mode_of(headers: &[(String, String)]) -> (&'static str, &'static str) {
    let mut h = headers.to_vec();
    let Some(c) = Cors::take(&mut h) else { return ("no-cors", "include") };
    let mode = match c.client.mode {
        Mode::Cors => "cors",
        Mode::NoCors => "no-cors",
        Mode::SameOrigin => "same-origin",
    };
    let credentials = match c.client.credentials {
        Credentials::Omit => "omit",
        Credentials::SameOrigin => "same-origin",
        Credentials::Include => "include",
    };
    (mode, credentials)
}

/// A header only sarko sees, in requests or responses (devtools leaves them out).
pub fn private(name: &str) -> bool {
    name.starts_with("sarko-")
}

/// Fetch "response tainting".
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Tainting {
    Basic,
    Cors,
    Opaque,
}

/// CORS state of one request across its redirects.
#[derive(Clone)]
pub(super) struct Cors {
    client: Client,
    unsafe_names: Vec<String>,
    pub tainting: Tainting,
    /// Fetch "redirect-tainted origin": the origin serializes as "null" from now on.
    tainted: bool,
    /// The farthest hop so far: 0 same-origin, 1 same-site, 2 cross-site (Sec-Fetch-Site).
    far: u8,
    redirected: bool,
}

impl Cors {
    /// Take the client out of `headers`; None: not a request of page code.
    pub fn take(headers: &mut Vec<(String, String)>) -> Option<Cors> {
        let i = headers.iter().position(|(k, _)| k == CLIENT_HEADER)?;
        let v = headers.remove(i).1;
        // Unreadable: the opaque client, which may read nothing that is not public.
        let (client, unsafe_names) = Client::decode(&v).unwrap_or((Client { origin: "null".into(), ..Default::default() }, Vec::new()));
        Some(Cors { client, unsafe_names, tainting: Tainting::Basic, tainted: false, far: 0, redirected: false })
    }

    /// The client as a request's initiator (an opaque one is same-origin and same-site with nothing).
    pub fn initiator(&self) -> Url {
        super::stream::initiator(&self.client.origin)
    }

    fn same(&self, url: &Url) -> bool {
        self.client.origin == url.origin().ascii_serialization() && url.origin().is_tuple()
    }

    /// May it read the local file system: only a local page may.
    pub fn local(&self) -> bool {
        self.client.origin == "file://"
    }

    pub fn embedded(&self) -> bool {
        self.client.embedded
    }

    /// "Serializing a request origin".
    fn origin(&self) -> &str {
        if self.tainted || self.local() { "null" } else { &self.client.origin }
    }

    /// The Origin header of a `method` request to `url` ("append a request `Origin` header").
    pub fn origin_header(&self, url: &Url, method: &str) -> Option<String> {
        if self.tainting == Tainting::Cors {
            return Some(self.origin().into());
        }
        if matches!(method, "GET" | "HEAD") {
            return None;
        }
        // Referrer policy strict-origin-when-cross-origin, the one in effect.
        let downgrade = self.client.mode != Mode::Cors && self.client.origin.starts_with("https:") && url.scheme() != "https";
        Some(if downgrade { "null" } else { self.origin() }.into())
    }

    /// Fetch "includeCredentials": cookies and HTTP authentication, sent and stored.
    pub fn credentials(&self) -> bool {
        match self.client.credentials {
            Credentials::Include => true,
            Credentials::SameOrigin => self.tainting == Tainting::Basic,
            Credentials::Omit => false,
        }
    }

    /// The client's origin if the request has headers of its own that may identify the user.
    pub fn bound(&self) -> Option<&str> {
        (!self.unsafe_names.is_empty()).then_some(self.client.origin.as_str())
    }

    /// Sec-Fetch-Mode.
    pub fn mode(&self) -> &'static str {
        match self.client.mode {
            Mode::Cors => "cors",
            Mode::NoCors => "no-cors",
            Mode::SameOrigin => "same-origin",
        }
    }

    /// Sec-Fetch-Site, given how far this hop is.
    pub fn site(&self, here: u8) -> &'static str {
        ["same-origin", "same-site", "cross-site"][self.far.max(here).min(2) as usize]
    }

    /// Fetch "main fetch" up to the request itself: may `method` go to `url` (http or
    /// https)? Ok(true): only after a preflight.
    pub fn admit(&mut self, url: &Url, method: &str) -> Result<bool, String> {
        let mut preflight = false;
        if self.client.mode == Mode::NoCors && !matches!(method, "GET" | "HEAD" | "POST") {
            return Err(format!("{method} in no-cors mode"));
        }
        if self.tainting == Tainting::Basic && self.same(url) {
        } else if self.client.mode == Mode::SameOrigin {
            return Err("cross-origin in same-origin mode".into());
        } else if self.client.mode == Mode::NoCors {
            if self.client.redirect != Redirect::Follow {
                return Err("cross-origin in no-cors mode follows redirects".into());
            }
            self.tainting = Tainting::Opaque;
        } else {
            self.tainting = Tainting::Cors;
            preflight = self.client.preflight || !matches!(method, "GET" | "HEAD" | "POST") || !self.unsafe_names.is_empty();
        }
        Ok(preflight)
    }

    /// CORS check (Fetch 4.9) of a response to the request as it stands.
    fn check(&self, h: &dyn super::cache::Headers) -> bool {
        let include = self.client.credentials == Credentials::Include;
        super::cors_allows(self.origin(), include, h.get("access-control-allow-origin").as_deref(), h.get("access-control-allow-credentials").as_deref())
    }

    /// Whether the page may see this hop's response (a redirect too).
    pub fn allows(&self, h: &dyn super::cache::Headers) -> bool {
        self.tainting != Tainting::Cors || self.check(h)
    }

    /// The error of a refused response, for the log: origins only (a URL can hold tokens).
    pub fn refused(&self, url: &Url, why: &str) -> String {
        format!("CORS: {} may not read {}: {why}", self.origin(), url.origin().ascii_serialization())
    }

    /// Fetch "HTTP-redirect fetch": the request at `from` was answered with a redirect to `to`.
    /// Ok(false): the page asked for redirects not to be followed.
    pub fn redirect(&mut self, from: &Url, to: &Url, here: u8) -> Result<bool, String> {
        match self.client.redirect {
            Redirect::Error => return Err("redirected (redirect mode \"error\")".into()),
            Redirect::Manual => return Ok(false),
            Redirect::Follow => {}
        }
        if !matches!(to.scheme(), "http" | "https") {
            return Err("redirected to a URL that is not http(s)".into());
        }
        let userinfo = !to.username().is_empty() || to.password().is_some();
        if userinfo && (self.tainting == Tainting::Cors || (self.client.mode == Mode::Cors && !self.same(to))) {
            return Err(self.refused(to, "redirected to a URL with credentials"));
        }
        if from.origin() != to.origin() {
            self.tainted |= !self.same(from);
            self.unsafe_names.retain(|n| n != "authorization");
        }
        self.far = self.far.max(here);
        self.redirected = true;
        Ok(true)
    }

    /// The request lost its body on a redirect, and these headers with it.
    pub fn dropped(&mut self, names: &[&str]) {
        self.unsafe_names.retain(|n| !names.contains(&n.as_str()));
    }

    /// The response headers page code gets: Set-Cookie never, a cross-origin answer's only as far
    /// as it says, with the response type in front.
    pub fn exposed(&self, headers: &[(String, String)]) -> Vec<(String, String)> {
        let ty = match self.tainting {
            Tainting::Basic => "basic",
            Tainting::Cors => "cors",
            Tainting::Opaque => "opaque",
        };
        let list = headers.iter().filter(|(k, _)| k == "access-control-expose-headers").map(|(_, v)| tokens(v)).collect::<Option<Vec<_>>>().unwrap_or_default().concat();
        let list: Vec<String> = list.iter().map(|n| n.to_ascii_lowercase()).collect();
        let all = self.client.credentials != Credentials::Include && list.iter().any(|n| n == "*");
        let shown = |k: &str| match self.tainting {
            _ if k == super::STATUS_TEXT => self.tainting != Tainting::Opaque,
            _ if matches!(k, "set-cookie" | "set-cookie2") || k.starts_with("sarko-") => false,
            Tainting::Basic => true,
            Tainting::Cors => all || matches!(k, "cache-control" | "content-language" | "content-length" | "content-type" | "expires" | "last-modified" | "pragma") || list.iter().any(|n| n == k),
            Tainting::Opaque => false,
        };
        let mut out = vec![self.marker(ty)];
        out.extend(headers.iter().filter(|(k, _)| shown(k)).cloned());
        out
    }

    fn marker(&self, ty: &str) -> (String, String) {
        (TYPE_HEADER.into(), format!("{ty}{}", if self.redirected && ty != "opaque" { " redirected" } else { "" }))
    }

    /// The opaque-redirect filtered response of a request to `url`.
    pub fn opaque_redirect(&self, url: String) -> super::Response {
        super::Response { url, status: 0, content_type: String::new(), body: Vec::new(), headers: vec![(TYPE_HEADER.into(), "opaqueredirect".into())] }
    }

    /// Fetch "CORS-preflight fetch" for `req` (this state's own request), or its cached answer.
    pub fn preflight(&self, req: &Request) -> Result<(), String> {
        let mut key = req.url.clone();
        key.set_fragment(None);
        let include = self.client.credentials == Credentials::Include;
        let wild = |n: &str| n != "authorization"; // Fetch "CORS non-wildcard request-header name"
        let simple = matches!(req.method, "GET" | "HEAD" | "POST");
        {
            let cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            let hit = |ask: &dyn Fn(&What) -> bool| cache.iter().any(|e| e.until > Instant::now() && e.include == include && e.origin == self.origin() && e.url == key.as_str() && ask(&e.what));
            let method = hit(&|w| matches!(w, What::Method(m) if m == req.method || m == "*"));
            if (method || (simple && !self.client.preflight)) && self.unsafe_names.iter().all(|n| hit(&|w| matches!(w, What::Header(h) if h == n || (h == "*" && wild(n))))) {
                return Ok(());
            }
        }
        let mut headers: Vec<(String, String)> = vec![("access-control-request-method".into(), req.method.into())];
        if !self.unsafe_names.is_empty() {
            headers.push(("access-control-request-headers".into(), self.unsafe_names.join(",")));
        }
        headers.extend(referer(req.headers).map(|r| ("referer".into(), r.into())));
        let bare = Cors { client: Client { credentials: Credentials::Omit, ..self.client.clone() }, ..self.clone() };
        let mut resp = send(&Request { method: "OPTIONS", headers: &headers, cors: Some(&bare), ..*req }, None, None)?;
        // Read (a little of) a body so that the connection can be used again.
        let _ = std::io::copy(&mut std::io::Read::take(&mut resp, 64 << 10), &mut std::io::sink());
        if !self.check(resp.headers()) {
            return Err(self.refused(req.url, "the preflight has no matching access-control-allow-origin"));
        }
        if !resp.status().is_success() {
            return Err(self.refused(req.url, &format!("the preflight was answered with HTTP {}", resp.status().as_u16())));
        }
        let list = |name: &str| -> Result<Vec<String>, String> {
            let v = super::cache::Headers::get(resp.headers(), name).unwrap_or_default();
            tokens(&v).ok_or_else(|| self.refused(req.url, &format!("the preflight has a malformed {name}")))
        };
        let mut methods = list("access-control-allow-methods")?;
        let names: Vec<String> = list("access-control-allow-headers")?.iter().map(|n| n.to_ascii_lowercase()).collect();
        if methods.is_empty() && self.client.preflight {
            methods.push(req.method.into());
        }
        let star = |l: &[String]| !include && l.iter().any(|m| m == "*");
        if !simple && !star(&methods) && !methods.iter().any(|m| m == req.method) {
            return Err(self.refused(req.url, &format!("method {} is not in access-control-allow-methods", req.method)));
        }
        if let Some(n) = self.unsafe_names.iter().find(|n| !(names.contains(n) || (star(&names) && wild(n)))) {
            return Err(self.refused(req.url, &format!("header {n} is not in access-control-allow-headers")));
        }
        // Chromium's cap, two hours; without the header five seconds (Fetch).
        let age = super::cache::Headers::get(resp.headers(), "access-control-max-age").and_then(|v| v.trim().parse::<i64>().ok()).unwrap_or(5).clamp(0, 7200) as u64;
        if age > 0 {
            let until = Instant::now() + Duration::from_secs(age);
            let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            let new = methods.into_iter().map(What::Method).chain(names.into_iter().map(What::Header)).filter(|w| !include || !matches!(w, What::Method(s) | What::Header(s) if s == "*"));
            let new: Vec<Allowed> = new.map(|what| Allowed { origin: self.origin().into(), url: key.as_str().into(), include, what, until }).collect();
            cache.retain(|e| e.until > Instant::now() && !new.iter().any(|n| n.origin == e.origin && n.url == e.url && n.include == e.include && n.what == e.what));
            // ponytail: a linear list; the oldest go first when a site preflights thousands of URLs.
            let over = (cache.len() + new.len()).saturating_sub(CACHE_MAX).min(cache.len());
            cache.drain(..over);
            cache.extend(new);
        }
        Ok(())
    }
}

/// The CORS-preflight cache of this process.
struct Allowed {
    origin: String,
    url: String,
    /// The preflighted request's credentials mode was "include".
    include: bool,
    what: What,
    until: Instant,
}

#[derive(PartialEq)]
enum What {
    Method(String),
    Header(String),
}

const CACHE_MAX: usize = 2000;
static CACHE: Mutex<Vec<Allowed>> = Mutex::new(Vec::new());

/// 0 same-origin, 1 same-site, 2 cross-site (`Cors::site`).
pub(super) fn distance(from: &Url, to: &Url) -> u8 {
    let site = |u: &Url| cookies::site_of(u.host_str().unwrap_or(""));
    if from.origin() == to.origin() {
        0
    } else if from.scheme() == to.scheme() && site(from) == site(to) {
        1
    } else {
        2
    }
}

#[cfg(test)]
#[path = "cors_tests.rs"]
mod tests;
