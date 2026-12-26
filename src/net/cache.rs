//! HTTP cache (RFC 9111, private cache) with Fetch cache modes, outside every arena: the
//! network threads read and write it; pages only ever see copied response bytes.
//!
//! Two layers: a memory layer for this process (`HOT_MAX` bytes, least recently used out)
//! over a disk folder per profile (`set_cache_dir`), one file per URL: a text head
//! (tab-separated lines, blank line) followed by the decoded body. Files are replaced by
//! rename, so several processes may share the folder; a disk hit touches the file's mtime,
//! which makes the size sweep (`trim`, on a background thread at start-up and after every
//! `TRIM_EVERY` bytes stored) least-recently-used.
//!
//! Stored: 200 responses to GETs (documents too), with every response header except
//! Set-Cookie, the request headers the response's Vary names (one variant per URL: a
//! request with other values is a miss and replaces it), freshness from max-age / Expires /
//! the Last-Modified heuristic, stale-while-revalidate, validators (ETag, Last-Modified).
//! Fetch cache modes arrive in the private request header `MODE_HEADER` (page `fetch()`,
//! reload, hard reload, back/forward) or per tab (`set_tab_mode`: a hard reload's
//! sub-resources); `take_mode` turns them into the request headers Fetch prescribes.
//! ponytail: no index file (the folder is the index; a multi-process index would need a
//! lock); `immutable` needs nothing because reload revalidates only the document (Chromium
//! model, see `Mode`).

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, RwLock};

use super::{unix_now, Response};

static DIR: RwLock<Option<PathBuf>> = RwLock::new(None);

/// Entries larger than this are not stored.
const MAX_ENTRY: usize = 16 << 20;
/// The sweep trims the folder to `TRIM_TO` once it exceeds `MAX_TOTAL`.
const MAX_TOTAL: u64 = 512 << 20;
const TRIM_TO: u64 = 384 << 20;
const TRIM_EVERY: u64 = 64 << 20;
/// Memory layer budget and its largest entry.
const HOT_MAX: usize = 48 << 20;
const HOT_ENTRY: usize = 4 << 20;
/// Heuristic freshness cap for responses with only Last-Modified (RFC 9111 4.2.2).
const HEURISTIC_MAX: u64 = 24 * 3600;

/// Fetch "cache mode" of a request (Fetch 2.2.5 / HTTP-network-or-cache fetch).
/// Navigations: a reload is `NoCache` (the document is revalidated, its sub-resources use
/// the cache normally, as in Chromium), a hard reload is `Reload` for the document and its
/// sub-resources, back/forward is `ForceCache` for the document.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Default,
    NoStore,
    Reload,
    NoCache,
    ForceCache,
    OnlyIfCached,
}

/// Private request header carrying a `Mode` (stripped before the request is sent).
pub const MODE_HEADER: &str = "sarko-cache-mode";

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Default => "default",
            Mode::NoStore => "no-store",
            Mode::Reload => "reload",
            Mode::NoCache => "no-cache",
            Mode::ForceCache => "force-cache",
            Mode::OnlyIfCached => "only-if-cached",
        }
    }

    fn parse(s: &str) -> Mode {
        [Mode::NoStore, Mode::Reload, Mode::NoCache, Mode::ForceCache, Mode::OnlyIfCached].into_iter().find(|m| m.name() == s.trim()).unwrap_or(Mode::Default)
    }

    /// `(MODE_HEADER, name)`, for request header lists.
    pub fn header(self) -> (String, String) {
        (MODE_HEADER.to_string(), self.name().to_string())
    }
}

/// Private entry of a `sent` list (and of a stored entry's `vary`): how the request identified
/// the user.
const CREDENTIALS: &str = "sarko-credentials";

/// The `CREDENTIALS` entry of a request with header list `sent`: "none" if it goes without
/// credentials by its mode, "cookie" if it has some, "any" if there are none to send; then a space
/// and `bound`, the origin whose code set headers of its own (`Cors::bound`).
pub(super) fn credentials(sent: &[(String, String)], allowed: bool, bound: Option<&str>) -> (String, String) {
    let v = if !allowed { "none" } else if header(sent, "cookie").is_some() { "cookie" } else { "any" };
    (CREDENTIALS.into(), bound.map_or_else(|| v.into(), |o| format!("{v} {o}")))
}

/// How the request that stored `e` identified the user: (cookies, the origin it is bound to).
/// An entry that does not say was stored before this was kept.
fn identity(vary: &[(String, String)]) -> (String, Option<String>) {
    let v = header(vary, CREDENTIALS).unwrap_or_else(|| "cookie".into());
    match v.split_once(' ') {
        Some((c, o)) => (c.into(), Some(o.into())),
        None => (v, None),
    }
}

/// Whether `e` may answer `sent` as far as the user goes. A request without credentials must not
/// read what the server said to the logged-in user (a response with "allow-origin: *" would leak
/// it), nor the other way round. Headers a page set (an API token) may identify the user too: what
/// was answered to those is only for that origin's requests with headers of their own.
fn same_user(e: &Entry, sent: &[(String, String)]) -> bool {
    let (stored, bound) = identity(&e.vary);
    if header(sent, CREDENTIALS).is_none() {
        return bound.is_none();
    }
    let (asks, by) = identity(sent);
    !matches!((stored.as_str(), asks.as_str()), ("cookie", "none") | ("none", "cookie")) && (bound.is_none() || bound == by)
}

/// Remove `MODE_HEADER` from `headers`, adjust the mode for the request's own headers and add
/// the headers Fetch prescribes for it. Conditional headers set by the page make "default"
/// "no-store" (Fetch); a page's Cache-Control / Pragma act as RFC 9111 5.2.1 request
/// directives.
pub(super) fn take_mode(headers: &mut Vec<(String, String)>) -> Mode {
    let mut mode = Mode::Default;
    headers.retain(|(k, v)| {
        let ours = k.eq_ignore_ascii_case(MODE_HEADER);
        if ours {
            mode = Mode::parse(v);
        }
        !ours
    });
    let get = |n: &str| headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.to_ascii_lowercase());
    let (cc, pragma) = (get("cache-control"), get("pragma"));
    if mode == Mode::Default {
        if ["if-modified-since", "if-none-match", "if-unmodified-since", "if-match", "if-range"].iter().any(|n| get(n).is_some()) {
            mode = Mode::NoStore;
        } else if cc.as_deref().is_some_and(|c| c.contains("no-store")) {
            mode = Mode::NoStore;
        } else if cc.as_deref().is_some_and(|c| c.contains("no-cache") || c.contains("max-age=0")) || pragma.as_deref().is_some_and(|p| p.contains("no-cache")) {
            mode = Mode::NoCache;
        }
    }
    match mode {
        Mode::NoCache if cc.is_none() => headers.push(("cache-control".into(), "max-age=0".into())),
        Mode::NoStore | Mode::Reload => {
            if pragma.is_none() {
                headers.push(("pragma".into(), "no-cache".into()));
            }
            if cc.is_none() {
                headers.push(("cache-control".into(), "no-cache".into()));
            }
        }
        _ => {}
    }
    mode
}

/// Cache mode added to every request of a tab that carries none (a hard reload's
/// sub-resources). Set by the engine at each navigation.
static TAB_MODES: Mutex<BTreeMap<u64, Mode>> = Mutex::new(BTreeMap::new());

pub fn set_tab_mode(tab: u64, mode: Mode) {
    crate::arena::outside(|| {
        let mut m = TAB_MODES.lock().unwrap_or_else(|e| e.into_inner());
        if mode == Mode::Default {
            m.remove(&tab);
        } else {
            m.insert(tab, mode);
        }
    });
}

pub(super) fn tab_mode(tab: u64) -> Option<Mode> {
    TAB_MODES.lock().unwrap_or_else(|e| e.into_inner()).get(&tab).copied()
}

/// Use `dir` for the cache from now on (None disables caching). An oversized folder is
/// trimmed on a background thread.
pub fn set_cache_dir(dir: Option<PathBuf>) {
    crate::arena::outside(|| {
        if let Some(d) = &dir {
            let _ = std::fs::create_dir_all(d);
            let d = d.clone();
            std::thread::spawn(move || trim(&d));
        }
        *DIR.write().unwrap_or_else(|e| e.into_inner()) = dir;
        HOT.lock().unwrap_or_else(|e| e.into_inner()).clear();
    });
}

pub fn cache_dir() -> Option<PathBuf> {
    DIR.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Process-wide counters (bench and diagnostics): responses served from the cache without a
/// request, revalidations answered 304, and requests that went to the network.
#[derive(Clone, Copy, Default, Debug)]
pub struct Stats {
    pub hits: u64,
    pub revalidated: u64,
    pub network: u64,
}

static HITS: AtomicU64 = AtomicU64::new(0);
static REVALIDATED: AtomicU64 = AtomicU64::new(0);
pub(super) static NETWORK: AtomicU64 = AtomicU64::new(0);
static STORED: AtomicU64 = AtomicU64::new(0);

pub fn stats() -> Stats {
    Stats { hits: HITS.load(Relaxed), revalidated: REVALIDATED.load(Relaxed), network: NETWORK.load(Relaxed) }
}

pub(super) struct Entry {
    pub url: String,
    pub content_type: String,
    /// Response headers as received (lowercase names), without Set-Cookie.
    pub headers: Vec<(String, String)>,
    pub fresh_until: u64,
    /// End of the stale-while-revalidate window (`fresh_until` when there is none).
    pub swr_until: u64,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    /// Request headers named by Vary and the values the stored response was selected with.
    pub vary: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Entry {
    pub fn fresh(&self) -> bool {
        self.fresh_until > unix_now()
    }

    pub fn response(&self) -> Response {
        Response { url: self.url.clone(), status: 200, content_type: self.content_type.clone(), body: self.body.clone(), headers: self.headers.clone() }
    }

    fn size(&self) -> usize {
        self.body.len() + self.headers.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>() + 256
    }

    fn encode(&self) -> Vec<u8> {
        let mut head = format!("v\t2\nurl\t{}\ntype\t{}\nfresh\t{}\nswr\t{}\n", self.url, self.content_type, self.fresh_until, self.swr_until);
        for (k, v) in [("etag", &self.etag), ("modified", &self.last_modified)] {
            if let Some(v) = v {
                head += &format!("{k}\t{v}\n");
            }
        }
        for (k, v) in &self.headers {
            head += &format!("h\t{k}\t{v}\n");
        }
        for (k, v) in &self.vary {
            head += &format!("vary\t{k}\t{v}\n");
        }
        head.push('\n');
        let mut out = head.into_bytes();
        out.extend_from_slice(&self.body);
        out
    }

    fn decode(bytes: &[u8]) -> Option<Entry> {
        let split = bytes.windows(2).position(|w| w == b"\n\n")?;
        let head = std::str::from_utf8(&bytes[..split]).ok()?;
        let mut e = Entry { url: String::new(), content_type: String::new(), headers: Vec::new(), fresh_until: 0, swr_until: 0, etag: None, last_modified: None, vary: Vec::new(), body: bytes[split + 2..].to_vec() };
        let mut version = false;
        for line in head.lines() {
            let (k, v) = line.split_once('\t')?;
            match k {
                "v" => version = v == "2",
                "url" => e.url = v.into(),
                "type" => e.content_type = v.into(),
                "fresh" => e.fresh_until = v.parse().ok()?,
                "swr" => e.swr_until = v.parse().ok()?,
                "etag" => e.etag = Some(v.into()),
                "modified" => e.last_modified = Some(v.into()),
                "h" | "vary" => {
                    let (n, val) = v.split_once('\t').unwrap_or((v, ""));
                    let list = if k == "h" { &mut e.headers } else { &mut e.vary };
                    list.push((n.into(), val.into()));
                }
                _ => {}
            }
        }
        version.then_some(e)
    }
}

/// Request header lists (as sent) and response header maps, by lowercase name.
pub(super) trait Headers {
    fn get(&self, name: &str) -> Option<String>;
}

impl Headers for Vec<(String, String)> {
    fn get(&self, name: &str) -> Option<String> {
        header(self, name)
    }
}

/// All values of `name` in a header list, comma-joined.
fn header(list: &[(String, String)], name: &str) -> Option<String> {
    let v: Vec<&str> = list.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str()).collect();
    (!v.is_empty()).then(|| v.join(", "))
}

fn strip_fragment(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

/// FNV-1a: stable across processes and builds (file names must not depend on a seed).
fn key(url: &str) -> String {
    let h = strip_fragment(url).bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3));
    format!("{h:016x}")
}

fn path(url: &str) -> Option<PathBuf> {
    cache_dir().map(|d| d.join(key(url)))
}

// ------------------------------------------------------------------------ memory layer

struct Hot {
    map: BTreeMap<String, (Arc<Entry>, u64)>,
    bytes: usize,
    tick: u64,
}

static HOT: Mutex<Hot> = Mutex::new(Hot { map: BTreeMap::new(), bytes: 0, tick: 0 });

/// Bytes held by the memory layer (diagnostics).
pub fn hot_bytes() -> usize {
    HOT.lock().map_or(0, |h| h.bytes)
}

impl Hot {
    fn get(&mut self, url: &str) -> Option<Arc<Entry>> {
        self.tick += 1;
        let tick = self.tick;
        self.map.get_mut(url).map(|(e, t)| {
            *t = tick;
            e.clone()
        })
    }

    /// Called under `arena::outside` (the map and its entries live on the system heap).
    fn put(&mut self, e: Arc<Entry>) {
        self.remove(&e.url);
        if e.size() > HOT_ENTRY {
            return;
        }
        self.tick += 1;
        self.bytes += e.size();
        self.map.insert(e.url.clone(), (e, self.tick));
        while self.bytes > HOT_MAX {
            // ponytail: O(n) scan for the oldest; a few thousand entries at most.
            let Some(old) = self.map.iter().min_by_key(|(_, (_, t))| *t).map(|(k, _)| k.clone()) else { break };
            self.remove(&old);
        }
    }

    fn remove(&mut self, url: &str) {
        if let Some((e, _)) = self.map.remove(url) {
            self.bytes -= e.size();
        }
    }

    fn clear(&mut self) {
        self.map.clear();
        self.bytes = 0;
    }
}

fn hot() -> std::sync::MutexGuard<'static, Hot> {
    HOT.lock().unwrap_or_else(|e| e.into_inner())
}

/// The stored response for `url` (memory layer, then disk), whatever its freshness or Vary.
fn lookup(url: &str) -> Option<Arc<Entry>> {
    let url = strip_fragment(url);
    if let Some(e) = hot().get(url) {
        return Some(e);
    }
    let p = path(url)?;
    crate::arena::outside(|| {
        let e = Entry::decode(&std::fs::read(&p).ok()?)?;
        // A hash collision reads as a miss.
        if e.url != url {
            return None;
        }
        // Least-recently-used order for `trim`.
        let _ = std::fs::File::options().write(true).open(&p).and_then(|f| f.set_modified(std::time::SystemTime::now()));
        let e = Arc::new(e);
        hot().put(e.clone());
        Some(e)
    })
}

fn write(e: Arc<Entry>) {
    let Some(p) = path(&e.url) else { return };
    let bytes = e.encode();
    crate::arena::outside(|| hot().put(e));
    // A temporary file renamed into place: concurrent readers never see half an entry.
    let tmp = p.with_extension(format!("tmp{}", std::process::id()));
    let ok = std::fs::File::create(&tmp).and_then(|mut f| f.write_all(&bytes));
    if ok.is_err() || std::fs::rename(&tmp, &p).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    let n = bytes.len() as u64;
    let before = STORED.fetch_add(n, Relaxed);
    if (before + n) / TRIM_EVERY != before / TRIM_EVERY {
        if let Some(d) = cache_dir() {
            crate::arena::outside(|| std::thread::spawn(move || trim(&d)));
        }
    }
}

/// Drop the stored response for `url` (RFC 9111 4.4: a successful unsafe request).
pub(super) fn invalidate(url: &str) {
    let url = strip_fragment(url);
    crate::arena::outside(|| hot().remove(url));
    if let Some(p) = path(url) {
        let _ = std::fs::remove_file(p);
    }
}

// ------------------------------------------------------------------------ policy

/// (seconds fresh, seconds of stale-while-revalidate after that), or None if the response
/// must not be stored.
fn freshness(h: &dyn Headers, now: u64) -> Option<(u64, u64)> {
    let cc = h.get("cache-control").unwrap_or_default().to_ascii_lowercase();
    let directive = |name: &str| cc.split(',').map(str::trim).find_map(|d| d.strip_prefix(name).filter(|r| r.is_empty() || r.starts_with('='))).map(|rest| rest.trim_start_matches('=').trim_matches('"').to_string());
    if directive("no-store").is_some() || h.get("vary").is_some_and(|v| v.contains('*')) {
        return None;
    }
    let no_stale = directive("no-cache").is_some() || directive("must-revalidate").is_some();
    let swr = if no_stale { 0 } else { directive("stale-while-revalidate").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) };
    if directive("no-cache").is_some() {
        return Some((0, 0));
    }
    let date = h.get("date").and_then(|d| super::cookies::parse_http_date(&d)).unwrap_or(now);
    let age = h.get("age").and_then(|a| a.trim().parse::<u64>().ok()).unwrap_or(0);
    if let Some(max_age) = directive("max-age").and_then(|v| v.parse::<u64>().ok()) {
        return Some((max_age.saturating_sub(age), swr));
    }
    if let Some(exp) = h.get("expires") {
        // Invalid dates (e.g. "0") mean already expired.
        return Some((super::cookies::parse_http_date(&exp).map_or(0, |e| e.saturating_sub(date)), swr));
    }
    let lm = h.get("last-modified").and_then(|d| super::cookies::parse_http_date(&d));
    Some((lm.map_or(0, |lm| (date.saturating_sub(lm) / 10).min(HEURISTIC_MAX)), swr))
}

/// What the cache does for a request before the network is asked.
pub(super) enum Before {
    /// Served from the cache.
    Hit(Response),
    /// Ask the network with this entry's validators; a 304 is answered from it.
    Validate(Arc<Entry>),
    /// Ask the network.
    Miss,
    /// only-if-cached and nothing stored.
    Fail(String),
}

/// Cache lookup for a GET of `url` sent with header list `sent` (as `send` builds it, for
/// Vary). `caller` / `kind`: the original request, re-sent for stale-while-revalidate; None after
/// a redirect, which may have cost it headers: a stale entry is then revalidated first.
pub(super) fn before(url: &str, sent: &[(String, String)], mode: Mode, caller: Option<&[(String, String)]>, kind: &str) -> Before {
    if matches!(mode, Mode::NoStore | Mode::Reload) {
        return Before::Miss;
    }
    let stored = lookup(url).filter(|e| same_user(e, sent) && e.vary.iter().filter(|(n, _)| n != CREDENTIALS).all(|(n, v)| header(sent, n).unwrap_or_default() == *v));
    let Some(e) = stored else {
        return if mode == Mode::OnlyIfCached { Before::Fail("only-if-cached: not in the cache".into()) } else { Before::Miss };
    };
    let now = unix_now();
    let hit = match mode {
        Mode::ForceCache | Mode::OnlyIfCached => true,
        Mode::Default if e.fresh_until > now => true,
        Mode::Default if e.swr_until > now && let Some(caller) = caller => {
            revalidate_in_background(url, caller, kind);
            true
        }
        _ => false,
    };
    if hit {
        HITS.fetch_add(1, Relaxed);
        return Before::Hit(e.response());
    }
    if e.etag.is_some() || e.last_modified.is_some() { Before::Validate(e) } else { Before::Miss }
}

/// URLs with a stale-while-revalidate request in flight.
static REVALIDATING: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

fn revalidate_in_background(url: &str, caller: &[(String, String)], kind: &str) {
    crate::arena::outside(|| {
        if !REVALIDATING.lock().unwrap_or_else(|e| e.into_inner()).insert(url.to_string()) {
            return;
        }
        let (url, kind) = (url.to_string(), kind.to_string());
        let mut headers = caller.to_vec();
        headers.push(Mode::NoCache.header());
        std::thread::spawn(move || {
            let _ = super::fetch_kind(&url, "GET", None, &headers, &kind);
            REVALIDATING.lock().unwrap_or_else(|e| e.into_inner()).remove(&url);
        });
    });
}

/// A 304 answered the revalidation of `e`: refresh its headers and freshness, and serve it.
pub(super) fn revalidated(e: &Entry, h: &dyn Headers, sent: &[(String, String)]) -> Response {
    REVALIDATED.fetch_add(1, Relaxed);
    // RFC 9111 4.3.4: the 304's headers replace the stored ones of the same name.
    let mut headers = e.headers.clone();
    for (k, v) in headers.iter_mut() {
        if let Some(n) = h.get(k).filter(|_| !matches!(k.as_str(), "content-length" | "content-encoding" | "content-type")) {
            *v = n;
        }
    }
    struct Merged<'a>(&'a dyn Headers, &'a [(String, String)]);
    impl Headers for Merged<'_> {
        fn get(&self, name: &str) -> Option<String> {
            self.0.get(name).or_else(|| header(self.1, name))
        }
    }
    // The body is still the one the stored request got: a 304 to a request without the user's
    // cookies (or the page's headers) does not make it anyone's.
    let mut sent = sent.to_vec();
    let (stored, bound) = identity(&e.vary);
    if stored == "cookie" || bound.is_some() {
        sent.retain(|(k, _)| k != CREDENTIALS);
        sent.push((CREDENTIALS.into(), bound.map_or_else(|| stored.clone(), |o| format!("{stored} {o}"))));
    }
    store(&e.url, &sent, &Merged(h, &e.headers), &e.content_type, &headers, &e.body);
    e.response()
}

/// After a 200 to a cacheable GET: store it unless the mode or the response forbids it.
pub(super) fn after(url: &str, sent: &[(String, String)], mode: Mode, h: &dyn Headers, content_type: &str, headers: &[(String, String)], body: &[u8]) {
    if mode != Mode::NoStore {
        store(url, sent, h, content_type, headers, body);
    }
}

fn store(url: &str, sent: &[(String, String)], h: &dyn Headers, content_type: &str, headers: &[(String, String)], body: &[u8]) {
    if cache_dir().is_none() {
        return;
    }
    let now = unix_now();
    let Some((fresh_for, swr)) = freshness(h, now) else { return };
    let (etag, last_modified) = (h.get("etag").filter(|v| !v.contains('\n')), h.get("last-modified").filter(|v| !v.contains('\n')));
    if body.len() > MAX_ENTRY || (fresh_for == 0 && swr == 0 && etag.is_none() && last_modified.is_none()) {
        return;
    }
    let vary_names = h.get("vary").unwrap_or_default();
    let vary = vary_names.split(',').map(|n| n.trim().to_ascii_lowercase()).filter(|n| !n.is_empty() && n != CREDENTIALS).chain([CREDENTIALS.to_string()]).map(|n| {
        let v = header(sent, &n).unwrap_or_default();
        (n, v)
    });
    let e = crate::arena::outside(|| {
        let clean = |s: &str| !s.contains(['\n', '\r']);
        Arc::new(Entry {
            url: strip_fragment(url).to_string(),
            content_type: content_type.to_string(),
            headers: headers.iter().filter(|(k, v)| !k.eq_ignore_ascii_case("set-cookie") && clean(v)).map(|(k, v)| (k.to_ascii_lowercase(), v.clone())).collect(),
            fresh_until: now + fresh_for,
            swr_until: now + fresh_for + swr,
            etag,
            last_modified,
            vary: vary.filter(|(_, v)| clean(v)).collect(),
            body: body.to_vec(),
        })
    });
    write(e);
}

/// Delete the least recently used entries (by modification time, which hits refresh) when
/// the folder is over budget.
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
#[path = "cache_tests.rs"]
mod tests;
