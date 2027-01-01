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

/// The Set-Cookie values of a response, read as UTF-8 (`HeaderValue::to_str` drops non-ASCII).
pub(super) fn set_cookie_lines(headers: &reqwest::header::HeaderMap) -> Vec<String> {
    headers.get_all("set-cookie").iter().map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned()).collect()
}

/// Parse a Set-Cookie header value (RFC 6265bis 5.6, 5.7). None if the cookie is to be ignored.
fn parse_cookie(url: &url::Url, line: &str) -> Option<Cookie> {
    // A control character other than tab rejects the whole cookie.
    if line.bytes().any(|b| b.is_ascii_control() && b != b'\t') {
        return None;
    }
    let trim = |s: &str| s.trim_matches([' ', '\t']).to_string();
    let host = url.host_str()?.to_ascii_lowercase();
    let mut parts = line.split(';');
    let first = parts.next()?;
    let (name, value) = first.split_once('=')?;
    let (name, value) = (trim(name), trim(value));
    // ponytail: nameless cookies ("=v", "v") are ignored. Storing them needs a WPT runner that can
    // delete every cookie (test_driver.delete_all_cookies): they outlive its document.cookie one.
    if name.is_empty() || name.len() + value.len() > 4096 {
        return None;
    }
    let default_path = match url.path().rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(i) => url.path()[..i].to_string(),
    };
    let mut c = Cookie { name, value, domain: host.clone(), host_only: true, path: default_path.clone(), secure: false, http_only: false, expires: None, same_site: SameSite::Lax };
    let (mut max_age, mut root_path) = (None, false);
    for attr in parts {
        let (k, v) = attr.split_once('=').unwrap_or((attr, ""));
        let (k, v) = (trim(k).to_ascii_lowercase(), trim(v));
        if v.len() > 1024 {
            continue;
        }
        match k.as_str() {
            "domain" if !v.is_empty() => {
                let d = v.trim_start_matches('.').to_ascii_lowercase();
                if !(host == d || host.ends_with(&format!(".{d}"))) {
                    return None;
                }
                c.domain = d;
                c.host_only = false;
            }
            "path" => {
                root_path = v == "/";
                c.path = if v.starts_with('/') { v } else { default_path.clone() };
            }
            "secure" => c.secure = true,
            "httponly" => c.http_only = true,
            // Digits with an optional leading "-"; anything else is no Max-Age at all.
            "max-age" => {
                let digits = v.strip_prefix('-').unwrap_or(&v);
                if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                    max_age = Some(if v.starts_with('-') { 0 } else { v.parse().unwrap_or(u64::MAX) });
                }
            }
            "expires" => c.expires = parse_http_date(&v).or(c.expires),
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
    // Name prefixes, in any case.
    let prefix = |p: &str| c.name.get(..p.len()).is_some_and(|h| h.eq_ignore_ascii_case(p));
    if (prefix("__secure-") && !c.secure) || (prefix("__host-") && !(c.secure && c.host_only && root_path)) {
        return None;
    }
    if let Some(s) = max_age {
        c.expires = Some(if s == 0 { 0 } else { unix_now().saturating_add(s) });
    }
    Some(c)
}

/// A cookie date (RFC 6265bis 5.1.1) in unix seconds: the time, day, month and year are whichever
/// tokens look like them, so HTTP's three formats and `Date.toString()` all read.
pub fn parse_http_date(s: &str) -> Option<u64> {
    // The number a token starts with, if it has `min..=max` digits.
    fn num(t: &str, min: usize, max: usize) -> Option<u64> {
        let n = t.bytes().take_while(u8::is_ascii_digit).count();
        if (min..=max).contains(&n) { t[..n].parse().ok() } else { None }
    }
    let whole = |t: &str| num(t, 1, 2).filter(|_| t.len() <= 2);
    let (mut time, mut day, mut month, mut year) = (None, None, None, None);
    for t in s.split(|c| matches!(c, '\t' | ' '..='/' | ';'..='@' | '['..='`' | '{'..='~')).filter(|t| !t.is_empty()) {
        if time.is_none() {
            let mut p = t.split(':');
            if let (Some(h), Some(m), Some(sec)) = (p.next().and_then(whole), p.next().and_then(whole), p.next().and_then(|t| num(t, 1, 2))) {
                time = Some((h, m, sec));
                continue;
            }
        }
        if day.is_none() && num(t, 1, 2).is_some() {
            day = num(t, 1, 2);
            continue;
        }
        if month.is_none() {
            let name = t.get(..3).map(str::to_ascii_lowercase);
            month = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"].iter().position(|n| name.as_deref() == Some(*n)).map(|i| i as u64 + 1);
            if month.is_some() {
                continue;
            }
        }
        if year.is_none() {
            year = num(t, 2, 4);
        }
    }
    let ((hh, mm, ss), d, m, y) = (time?, day?, month?, year?);
    let y = match y {
        70..=99 => y + 1900,
        0..=69 => y + 2000,
        _ => y,
    };
    if !(1..=31).contains(&d) || y < 1601 || hh > 23 || mm > 59 || ss > 59 {
        return None;
    }
    // days_from_civil (Howard Hinnant).
    let (y2, m2) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let (era, yoe) = (y2 / 400, y2 % 400);
    let doy = (153 * m2 + 2) / 5 + d - 1;
    let days = era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy;
    // A date before 1970 is a past one: 0.
    Some(days.checked_sub(719468).map_or(0, |d| d * 86400 + hh * 3600 + mm * 60 + ss))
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
        // "Leave Secure cookies alone": an insecure origin may not replace or shadow one.
        let within = |a: &str, b: &str| a == b || a.ends_with(&format!(".{b}"));
        if url.scheme() != "https" && jar.iter().any(|o| o.secure && o.name == c.name && (within(&o.domain, &c.domain) || within(&c.domain, &o.domain)) && path_match(&c.path, o)) {
            continue;
        }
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

#[test]
fn cookie_rejection() {
    let u = url::Url::parse("https://www.example.com/a/b").unwrap();
    let insecure = url::Url::parse("http://www.example.com/").unwrap();
    let ok = |l: &str| parse_cookie(&u, l);
    // Control characters (tab is allowed), empty pairs, sizes.
    for c in (0u8..32).chain([127]).filter(|&c| c != 9) {
        assert!(ok(&format!("a={}b", c as char)).is_none() && ok(&format!("a{}b=1", c as char)).is_none(), "{c}");
    }
    assert!(ok("=").is_none() && ok("; bar").is_none() && ok("bare").is_none() && ok("=v").is_none());
    let long = "x".repeat(4095);
    assert!(ok(&format!("a={long}")).is_some() && ok(&format!("ab={long}")).is_none() && ok(&format!("{long}xx")).is_none());
    assert_eq!(ok(&format!("a=1; path=/{}", "p".repeat(1024))).unwrap().path, "/a");
    assert_eq!(ok("a=1; path=/x; path=").unwrap().path, "/a");
    // Prefixes.
    assert!(ok("__Secure-a=1").is_none() && ok("__sEcUrE-a=1; Secure").is_some());
    assert!(ok("__Host-a=1; Secure").is_none() && ok("__Host-a=1; Secure; Path=/; Domain=example.com").is_none() && ok("__host-a=1; Secure; Path=/").is_some());
    assert!(parse_cookie(&insecure, "__Secure-a=1; Secure").is_none());
    // Max-Age: digits only; it wins over Expires and never overflows.
    assert_eq!(ok("a=1; Max-Age=+0").unwrap().expires, None);
    assert_eq!(ok("a=1; Max-Age=10s").unwrap().expires, None);
    assert_eq!(ok("a=1; Max-Age=-5").unwrap().expires, Some(0));
    assert_eq!(ok("a=1; Max-Age=99999999999999999999").unwrap().expires, Some(u64::MAX));
    // Dates, in any token order.
    for d in ["Thu, 10 Apr 1980 16:33:12 GMT", "Thursday, 10-Apr-80 16:33:12 GMT", "Thu Apr 10 16:33:12 1980", "Thu Apr 10 1980 16:33:12 GMT-0700 (Pacific Daylight Time)"] {
        assert_eq!(parse_http_date(d), Some(324232392), "{d}");
    }
    assert_eq!(parse_http_date("1 Jan 1601 00:00:00"), Some(0));
    for d in ["", "0", "32 Jan 2038 00:00:00", "1 Jan 2038 24:00:00", "1 Jan 2038", "1 Jan 1600 00:00:00"] {
        assert_eq!(parse_http_date(d), None, "{d:?}");
    }
    assert_eq!(ok("a=1; Expires=Thu, 10 Apr 1980 16:33:12 GMT; Expires=junk").unwrap().expires, Some(324232392));
    // An insecure origin leaves a Secure cookie alone.
    let _serial = super::TEST_LOCK.lock();
    jar().clear();
    store(&u, &["s=1; Secure; Path=/".into()], Context::default());
    store(&insecure, &["s=2; Path=/".into(), "s=; Max-Age=0; Path=/".into()], Context::default());
    assert_eq!(header(&u, Context::default()).as_deref(), Some("s=1"));
    jar().clear();
}
