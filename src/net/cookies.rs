//! Cookie jar: one per process (= per sarko-host profile). RFC 6265bis subset: domain /
//! host-only, path prefix, Secure, HttpOnly, Expires/Max-Age, SameSite (Lax by default, as in
//! Chromium). The profile persists them across restarts (`save_cookies` / `load_cookies`).
//! ponytail: no public-suffix list (`site_of` approximates registrable domains); add one with
//! a cookie test on a multi-label suffix (github.io, blogspot.com).

use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SameSite {
    Strict,
    Lax,
    /// Sent on cross-site requests too (only accepted together with Secure).
    None,
}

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
    pub same_site: SameSite,
}

/// Who asked for a request, for SameSite: `cross_site` = the initiating page is on another
/// site than the target; `top_nav` = a top-level GET navigation (Lax cookies still go along).
#[derive(Clone, Copy, Default)]
pub struct Context {
    pub cross_site: bool,
    pub top_nav: bool,
}

impl Context {
    fn allows(self, c: &Cookie) -> bool {
        !self.cross_site || c.same_site == SameSite::None || (c.same_site == SameSite::Lax && self.top_nav)
    }
}

/// The registrable domain of `host`, approximately: the last two labels, three when the
/// second-level label is a common generic one under a country code (example.co.uk).
pub fn site_of(host: &str) -> String {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.parse::<std::net::IpAddr>().is_ok() || host.starts_with('[') {
        return host;
    }
    let labels: Vec<&str> = host.split('.').collect();
    let n = labels.len();
    let keep = if n >= 3 && labels[n - 1].len() == 2 && matches!(labels[n - 2], "co" | "com" | "net" | "org" | "gov" | "edu" | "ac" | "or" | "ne" | "go") { 3 } else { 2 };
    labels[n.saturating_sub(keep)..].join(".")
}

static JAR: Mutex<Vec<Cookie>> = Mutex::new(Vec::new());

/// Bumped whenever the jar's contents change: a content process caches document.cookie until
/// it moves (ipc/services.rs, `Msg::CookiesChanged`).
static GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn cookie_generation() -> u64 {
    GEN.load(std::sync::atomic::Ordering::Acquire)
}

fn changed() {
    GEN.fetch_add(1, std::sync::atomic::Ordering::Release);
}

fn jar() -> std::sync::MutexGuard<'static, Vec<Cookie>> {
    JAR.lock().unwrap_or_else(|e| e.into_inner())
}

fn unix_now() -> u64 {
    super::unix_now()
}

fn domain_match(host: &str, c: &Cookie) -> bool {
    host == c.domain || (!c.host_only && host.ends_with(&c.domain) && host[..host.len() - c.domain.len()].ends_with('.'))
}

fn path_match(path: &str, c: &Cookie) -> bool {
    path == c.path || (path.starts_with(&c.path) && (c.path.ends_with('/') || path[c.path.len()..].starts_with('/')))
}

/// Parse a Set-Cookie header value (None if malformed or for another domain).
fn parse_cookie(url: &url::Url, line: &str) -> Option<Cookie> {
    // RFC 6265bis 5.6: a control character other than tab rejects the whole cookie.
    if line.bytes().any(|b| b.is_ascii_control() && b != b'\t') {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    let mut parts = line.split(';');
    let (name, value) = parts.next()?.split_once('=')?;
    let default_path = match url.path().rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(i) => url.path()[..i].to_string(),
    };
    let mut c = Cookie { name: name.trim().into(), value: value.trim().into(), domain: host.clone(), host_only: true, path: default_path, secure: false, http_only: false, expires: None, same_site: SameSite::Lax };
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
            "samesite" => {
                c.same_site = match v.to_ascii_lowercase().as_str() {
                    "strict" => SameSite::Strict,
                    "none" => SameSite::None,
                    _ => SameSite::Lax,
                }
            }
            _ => {}
        }
    }
    // Chromium rejects SameSite=None without Secure; the Secure attribute needs https.
    if (c.same_site == SameSite::None && !c.secure) || (c.secure && url.scheme() != "https") {
        return None;
    }
    if let Some(s) = max_age {
        c.expires = Some(if s <= 0 { 0 } else { unix_now() + s as u64 });
    }
    Some(c)
}

/// "Wed, 21 Oct 2015 07:28:00 GMT" (or the dashed variant) to unix seconds.
pub fn parse_http_date(s: &str) -> Option<u64> {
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

/// Store Set-Cookie values from a response to `url` requested in context `cx`. Cross-site
/// sub-resources may only set SameSite=None cookies (as in Chromium).
pub(super) fn store(url: &url::Url, lines: &[String], cx: Context) {
    if lines.is_empty() {
        return;
    }
    let now = unix_now();
    let mut jar = jar();
    for c in lines.iter().filter_map(|l| parse_cookie(url, l)).filter(|c| cx.allows(c)) {
        jar.retain(|o| !(o.name == c.name && o.domain == c.domain && o.path == c.path));
        if c.expires.is_none_or(|e| e > now) {
            jar.push(c);
        }
    }
    changed();
}

/// The Cookie header value for a request to `url` in context `cx`.
pub(super) fn header(url: &url::Url, cx: Context) -> Option<String> {
    let host = url.host_str()?.to_ascii_lowercase();
    let secure = url.scheme() == "https";
    let now = unix_now();
    let mut jar = jar();
    let before = jar.len();
    jar.retain(|c| c.expires.is_none_or(|e| e > now));
    if jar.len() != before {
        changed();
    }
    let mut hits: Vec<&Cookie> = jar.iter().filter(|c| domain_match(&host, c) && path_match(url.path(), c) && (secure || !c.secure) && cx.allows(c)).collect();
    hits.sort_by_key(|c| std::cmp::Reverse(c.path.len()));
    (!hits.is_empty()).then(|| hits.iter().map(|c| format!("{}={}", c.name, c.value)).collect::<Vec<_>>().join("; "))
}

/// The cookies that apply to `url` (every cookie with None).
pub fn cookies(url: Option<&str>) -> Vec<Cookie> {
    let jar = jar();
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
    store(&u, &[set_cookie.to_string()], Context::default());
    Ok(())
}

/// Remove the cookies that apply to `url` (all with None), only those called `name` if
/// given. Returns how many were removed.
pub fn remove_cookies(url: Option<&str>, name: Option<&str>) -> usize {
    let hits = cookies(url);
    let mut jar = jar();
    let before = jar.len();
    jar.retain(|c| !(hits.contains(c) && name.is_none_or(|n| n == c.name)));
    changed();
    before - jar.len()
}

fn same_site_code(s: SameSite) -> &'static str {
    match s {
        SameSite::Strict => "strict",
        SameSite::Lax => "lax",
        SameSite::None => "none",
    }
}

/// The unexpired cookies as text for the profile folder: one per line, tab-separated
/// domain, host-only, path, secure, http-only, expires (empty = session), same-site, name,
/// value. Session cookies are kept too: sarko restores the session on start, as Chromium does
/// with "continue where you left off", and most sites keep their login in one.
pub fn save_cookies() -> String {
    let now = unix_now();
    let jar = jar();
    jar.iter()
        .filter(|c| c.expires.is_none_or(|e| e > now))
        .map(|c| format!("{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n", c.domain, c.host_only as u8, c.path, c.secure as u8, c.http_only as u8, c.expires.map(|e| e.to_string()).unwrap_or_default(), same_site_code(c.same_site), c.name, c.value))
        .collect()
}

/// Add cookies saved by `save_cookies` (also reads the older 8-column format without
/// same-site; cookie values never contain tabs, so the column count tells them apart).
pub fn load_cookies(text: &str) {
    changed();
    let mut jar = jar();
    for l in text.lines() {
        let f: Vec<&str> = l.split('\t').collect();
        let (base, same_site, name, value) = match f[..] {
            [d, h, p, s, ho, e, ss, n, v] => ([d, h, p, s, ho, e], ss, n, v),
            [d, h, p, s, ho, e, n, v] => ([d, h, p, s, ho, e], "lax", n, v),
            _ => continue,
        };
        let [domain, host_only, path, secure, http_only, expires] = base;
        let same_site = match same_site {
            "strict" => SameSite::Strict,
            "none" => SameSite::None,
            _ => SameSite::Lax,
        };
        jar.push(Cookie { domain: domain.into(), host_only: host_only == "1", path: path.into(), secure: secure == "1", http_only: http_only == "1", expires: expires.parse().ok(), same_site, name: name.into(), value: value.into() });
    }
}

#[test]
fn cookie_jar() {
    let _serial = super::TEST_LOCK.lock();
    let u = url::Url::parse("https://www.example.com/a/b").unwrap();
    let same = Context::default();
    store(&u, &["sid=1; Path=/; Domain=example.com; Max-Age=60".into(), "loc=2".into(), "gone=3; Max-Age=0".into(), "evil=4; Domain=other.com".into()], same);
    assert_eq!(header(&url::Url::parse("https://api.example.com/x").unwrap(), same).as_deref(), Some("sid=1"));
    assert_eq!(header(&url::Url::parse("https://www.example.com/a/c").unwrap(), same).as_deref(), Some("loc=2; sid=1"));
    assert!(header(&url::Url::parse("https://example.org/").unwrap(), same).is_none());
    let saved = save_cookies();
    assert!(saved.contains("sid") && saved.contains("\tloc\t2") && !saved.contains("gone"));
    assert_eq!(remove_cookies(Some("https://www.example.com/a/"), Some("loc")), 1);
    assert_eq!(parse_http_date("Wed, 21 Oct 2015 07:28:00 GMT"), Some(1445412480));
    assert!(parse_cookie(&u, "a\u{1}=1").is_none() && parse_cookie(&u, "a\t=\u{7f}").is_none() && parse_cookie(&u, "a\tb=1").is_some());
    // The URL Standard's file rules (vendor/url): the host stays next to a drive letter, and
    // leading empty path segments stay.
    let base = url::Url::parse("file://host/dir/file").unwrap();
    for (input, want) in [("C|/", "file://host/C:/"), ("/C:/x", "file://host/C:/x"), ("/y", "file://host/y"), ("file:////one/two", "file:////one/two"), ("//localhost//pig", "file:////pig")] {
        assert_eq!(base.join(input).unwrap().as_str(), want, "{input}");
    }
    let mut set = url::Url::parse("file:///a").unwrap();
    set.set_path("/b");
    assert_eq!(set.as_str(), "file:///b");
    jar().clear();
    // Round trip, and the older 8-column format.
    load_cookies(&saved);
    load_cookies("example.net\t1\t/\t0\t0\t4000000000\told\tv");
    assert_eq!(header(&url::Url::parse("https://example.net/").unwrap(), same).as_deref(), Some("old=v"));
    assert_eq!(header(&url::Url::parse("https://api.example.com/").unwrap(), same).as_deref(), Some("sid=1"));
    jar().clear();
}

#[test]
fn same_site() {
    let _serial = super::TEST_LOCK.lock();
    let u = url::Url::parse("https://shop.example.com/").unwrap();
    let lines = ["lax=1".to_string(), "strict=2; SameSite=Strict".into(), "none=3; SameSite=None; Secure".into(), "bad=4; SameSite=None".into()];
    store(&u, &lines, Context::default());
    let get = |cx| header(&u, cx).unwrap_or_default();
    assert_eq!(get(Context::default()), "lax=1; strict=2; none=3");
    assert_eq!(get(Context { cross_site: true, top_nav: true }), "lax=1; none=3");
    assert_eq!(get(Context { cross_site: true, top_nav: false }), "none=3");
    // A cross-site sub-resource cannot set Lax/Strict cookies.
    store(&u, &["x=5".into(), "y=6; SameSite=None; Secure".into()], Context { cross_site: true, top_nav: false });
    assert!(!get(Context::default()).contains("x=5") && get(Context::default()).contains("y=6"));
    assert!(save_cookies().contains("\tnone\tnone\t3") && save_cookies().contains("\ty\t6"));
    assert_eq!(site_of("www.bbc.co.uk"), "bbc.co.uk");
    assert_eq!(site_of("a.b.example.com"), "example.com");
    assert_eq!(site_of("127.0.0.1"), "127.0.0.1");
    jar().clear();
}
