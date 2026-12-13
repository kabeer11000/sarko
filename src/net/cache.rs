//! HTTP cache on disk, one folder per profile (`set_cache_dir`), outside every arena: the
//! network threads read and write it; pages only ever see copied response bytes.
//!
//! RFC 9111 subset for a private cache: GET 200 responses of sub-resources, freshness from
//! Cache-Control max-age / Expires / the Last-Modified heuristic, revalidation with
//! If-None-Match / If-Modified-Since (304 refreshes the stored entry). One file per URL:
//! a text head (tab-separated key/value lines, blank line) followed by the decoded body.
//! ponytail: Vary is honoured only by refusing to store `Vary: *` and `Vary: Cookie`;
//! eviction is a size sweep at startup (oldest first). Upgrade path: an index file with
//! LRU order and per-entry Vary keys when a site shows stale variants.

use std::io::Write;
use std::path::PathBuf;
use std::sync::RwLock;

use super::{unix_now, Response};

static DIR: RwLock<Option<PathBuf>> = RwLock::new(None);

/// Lookups served fresh from disk / revalidated with a 304 / sent to the network (stats for
/// bench; process-wide, never read by pages).
pub static STATS: [std::sync::atomic::AtomicU32; 3] = [const { std::sync::atomic::AtomicU32::new(0) }; 3];

pub fn cache_stats() -> [u32; 3] {
    STATS.each_ref().map(|a| a.load(std::sync::atomic::Ordering::Relaxed))
}

pub(super) fn count(i: usize) {
    STATS[i].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Entries larger than this are not stored.
const MAX_ENTRY: usize = 16 << 20;
/// The startup sweep trims the folder to `TRIM_TO` once it exceeds `MAX_TOTAL`.
const MAX_TOTAL: u64 = 512 << 20;
const TRIM_TO: u64 = 384 << 20;
/// Heuristic freshness cap for responses with only Last-Modified (RFC 9111 4.2.2).
const HEURISTIC_MAX: u64 = 24 * 3600;

/// Use `dir` for the cache from now on (None disables caching). Trims an oversized folder.
pub fn set_cache_dir(dir: Option<PathBuf>) {
    if let Some(d) = &dir {
        let _ = std::fs::create_dir_all(d);
        trim(d);
    }
    *DIR.write().unwrap_or_else(|e| e.into_inner()) = dir;
}

pub fn cache_dir() -> Option<PathBuf> {
    DIR.read().unwrap_or_else(|e| e.into_inner()).clone()
}

pub(super) struct Entry {
    pub url: String,
    pub content_type: String,
    pub fresh_until: u64,
    /// stale-while-revalidate: until then a stale entry is served while it is revalidated.
    pub swr_until: u64,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub body: Vec<u8>,
}

impl Entry {
    pub fn fresh(&self) -> bool {
        self.fresh_until > unix_now()
    }

    pub fn stale_ok(&self) -> bool {
        self.swr_until > unix_now()
    }

    pub fn response(self) -> Response {
        Response { url: self.url, status: 200, content_type: self.content_type, body: self.body }
    }
}

/// FNV-1a: stable across processes and builds (file names must not depend on a seed).
fn key(url: &str) -> String {
    let url = url.split('#').next().unwrap_or(url);
    let h = url.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3));
    format!("{h:016x}")
}

fn path(url: &str) -> Option<PathBuf> {
    cache_dir().map(|d| d.join(key(url)))
}

pub(super) fn lookup(url: &str) -> Option<Entry> {
    let bytes = std::fs::read(path(url)?).ok()?;
    let split = bytes.windows(2).position(|w| w == b"\n\n")?;
    let head = std::str::from_utf8(&bytes[..split]).ok()?;
    let mut e = Entry { url: String::new(), content_type: String::new(), fresh_until: 0, swr_until: 0, etag: None, last_modified: None, body: bytes[split + 2..].to_vec() };
    for line in head.lines() {
        let (k, v) = line.split_once('\t')?;
        match k {
            "url" => e.url = v.into(),
            "type" => e.content_type = v.into(),
            "fresh" => e.fresh_until = v.parse().ok()?,
            "swr" => e.swr_until = v.parse().ok()?,
            "etag" => e.etag = Some(v.into()),
            "modified" => e.last_modified = Some(v.into()),
            _ => {}
        }
    }
    // A hash collision or a truncated head reads as a miss.
    (e.url == url.split('#').next().unwrap_or(url)).then_some(e)
}

/// Response headers the cache looks at, by lowercase name.
pub(super) trait Headers {
    fn get(&self, name: &str) -> Option<String>;
}

/// Seconds the response may be served without revalidation (0 = revalidate every time),
/// or None if it must not be stored.
fn freshness(h: &dyn Headers, now: u64) -> Option<u64> {
    let cc = h.get("cache-control").unwrap_or_default().to_ascii_lowercase();
    let directive = |name: &str| cc.split(',').map(str::trim).find_map(|d| d.strip_prefix(name)).map(|rest| rest.trim_start_matches('=').trim_matches('"').to_string());
    if directive("no-store").is_some() {
        return None;
    }
    if let Some(vary) = h.get("vary").map(|v| v.to_ascii_lowercase()) {
        if vary.contains('*') || vary.contains("cookie") {
            return None;
        }
    }
    if directive("no-cache").is_some() {
        return Some(0);
    }
    let date = h.get("date").and_then(|d| super::cookies::parse_http_date(&d)).unwrap_or(now);
    let age = h.get("age").and_then(|a| a.trim().parse::<u64>().ok()).unwrap_or(0);
    if let Some(max_age) = directive("max-age").and_then(|v| v.parse::<u64>().ok()) {
        return Some(max_age.saturating_sub(age));
    }
    if let Some(exp) = h.get("expires") {
        // Invalid dates (e.g. "0") mean already expired.
        return Some(super::cookies::parse_http_date(&exp).map_or(0, |e| e.saturating_sub(date)));
    }
    let lm = h.get("last-modified").and_then(|d| super::cookies::parse_http_date(&d));
    Some(lm.map_or(0, |lm| (date.saturating_sub(lm) / 10).min(HEURISTIC_MAX)))
}

/// Store a 200 response to a GET of `url` (silently does nothing when not cacheable).
pub(super) fn store(url: &str, h: &dyn Headers, content_type: &str, body: &[u8]) {
    let Some(p) = path(url) else { return };
    let now = unix_now();
    let Some(fresh_for) = freshness(h, now) else { return };
    let (etag, modified) = (h.get("etag"), h.get("last-modified"));
    if body.len() > MAX_ENTRY || (fresh_for == 0 && etag.is_none() && modified.is_none()) {
        return;
    }
    let cc = h.get("cache-control").unwrap_or_default().to_ascii_lowercase();
    let swr = cc.split(',').find_map(|d| d.trim().strip_prefix("stale-while-revalidate=")).and_then(|v| v.trim_matches('"').parse::<u64>().ok()).unwrap_or(0);
    let mut head = format!("url\t{}\ntype\t{}\nfresh\t{}\nswr\t{}\n", url.split('#').next().unwrap_or(url), content_type, now + fresh_for, now + fresh_for + swr);
    for (k, v) in [("etag", etag), ("modified", modified)] {
        if let Some(v) = v.filter(|v| !v.contains('\n')) {
            head.push_str(&format!("{k}\t{v}\n"));
        }
    }
    head.push('\n');
    // Write a temporary file and rename it: concurrent readers never see half an entry.
    let tmp = p.with_extension(format!("tmp{}", std::process::id()));
    let ok = std::fs::File::create(&tmp).and_then(|mut f| {
        f.write_all(head.as_bytes())?;
        f.write_all(body)
    });
    if ok.is_err() || std::fs::rename(&tmp, &p).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// A 304 answered a revalidation of `e`: update its freshness (and validators) on disk.
pub(super) fn refresh(e: &Entry, h: &dyn Headers) {
    struct Merged<'a>(&'a dyn Headers, &'a Entry);
    impl Headers for Merged<'_> {
        fn get(&self, name: &str) -> Option<String> {
            self.0.get(name).or_else(|| match name {
                "etag" => self.1.etag.clone(),
                "last-modified" => self.1.last_modified.clone(),
                _ => None,
            })
        }
    }
    store(&e.url, &Merged(h, e), &e.content_type, &e.body);
}

/// Delete the oldest entries (by modification time) when the folder is over budget.
fn trim(dir: &std::path::Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            m.is_file().then(|| (m.modified().unwrap_or(std::time::UNIX_EPOCH), m.len(), e.path()))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= MAX_TOTAL {
        return;
    }
    files.sort();
    for (_, len, p) in files {
        if total <= TRIM_TO {
            break;
        }
        if std::fs::remove_file(&p).is_ok() {
            total -= len;
        }
    }
}

#[cfg(test)]
impl Headers for Vec<(&str, &str)> {
    fn get(&self, name: &str) -> Option<String> {
        self.iter().find(|(k, _)| *k == name).map(|(_, v)| v.to_string())
    }
}

#[test]
fn cache_policy() {
    let now = 1_700_000_000;
    let f = |h: Vec<(&str, &str)>| freshness(&h, now);
    assert_eq!(f(vec![("cache-control", "public, max-age=600"), ("age", "100")]), Some(500));
    assert_eq!(f(vec![("cache-control", "no-store, max-age=600")]), None);
    assert_eq!(f(vec![("cache-control", "no-cache")]), Some(0));
    assert_eq!(f(vec![("vary", "Cookie"), ("cache-control", "max-age=60")]), None);
    assert_eq!(f(vec![("date", "Wed, 21 Oct 2015 07:28:00 GMT"), ("expires", "Wed, 21 Oct 2015 08:28:00 GMT")]), Some(3600));
    assert_eq!(f(vec![("expires", "0")]), Some(0));
    assert_eq!(f(vec![("date", "Wed, 21 Oct 2015 07:28:00 GMT"), ("last-modified", "Wed, 11 Oct 2015 07:28:00 GMT")]), Some(86400));

    let _serial = super::TEST_LOCK.lock();
    let dir = std::env::temp_dir().join(format!("sarko-cache-test-{}", std::process::id()));
    set_cache_dir(Some(dir.clone()));
    let url = "https://example.com/app.js";
    store(url, &vec![("cache-control", "max-age=60"), ("etag", "\"v1\"")], "text/javascript", b"let a = 1;\n\nlet b;");
    let e = lookup(url).expect("stored");
    assert!(e.fresh() && e.etag.as_deref() == Some("\"v1\"") && e.body == b"let a = 1;\n\nlet b;" && e.content_type == "text/javascript");
    store(url, &vec![("cache-control", "no-cache"), ("etag", "\"v2\"")], "text/javascript", b"x");
    let e = lookup(url).expect("validator only");
    assert!(!e.fresh());
    refresh(&e, &vec![("cache-control", "max-age=60")]);
    let e = lookup(url).expect("refreshed");
    assert!(e.fresh() && e.etag.as_deref() == Some("\"v2\"") && e.body == b"x");
    store(url, &vec![("cache-control", "max-age=0, stale-while-revalidate=60"), ("etag", "\"v3\"")], "text/javascript", b"y");
    let e = lookup(url).expect("swr");
    assert!(!e.fresh() && e.stale_ok());
    store("https://example.com/nothing", &vec![], "text/plain", b"x");
    assert!(lookup("https://example.com/nothing").is_none());
    set_cache_dir(None);
    let _ = std::fs::remove_dir_all(dir);
}
