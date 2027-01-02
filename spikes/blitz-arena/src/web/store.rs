//! Profile storage outside arenas: localStorage and IndexedDB databases per origin (one JSON
//! file per origin and area under <profile>/webstorage/), plus cookie jar persistence for
//! the browser (sarko-host persists its own jar; loading merges, so both can coexist).
//!
//! Everything here is process-global and on the system heap (`arena::outside`): page code
//! only ever receives copies.

use super::page_url;
use crate::arena;
use crate::engine::Root;
use crate::js::{Arg, Ret};
use crate::net;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// localStorage quota per origin, as in Chromium (bytes of keys + values, UTF-16 ignored).
pub const LS_QUOTA: usize = 5 << 20;
const FLUSH_EVERY: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct Area {
    pub map: BTreeMap<String, String>,
    pub bytes: usize,
    dirty: bool,
}

impl Area {
    pub fn new(map: BTreeMap<String, String>) -> Area {
        let bytes = map.iter().map(|(k, v)| k.len() + v.len()).sum();
        Area { map, bytes, dirty: false }
    }
}

/// How long a write lock lasts without a sign of its holder (`idbRev`, every transaction step).
/// A closed tab or a terminated worker never unlocks. Losing it is safe: the holder checks
/// before it saves, and aborts.
const LEASE: Duration = Duration::from_secs(3);
/// How long a waiting realm keeps its turn between two tries (idb.js retries every few ms).
const TURN: Duration = Duration::from_millis(100);

/// One IndexedDB database as the realms of all tabs share it. Each realm (page, frame, worker)
/// holds a copy of the database; `rev` tells it when its copy is stale, and the write lock lets
/// one realm at a time change it. `token`s are random per realm.
struct Db {
    /// Changes with every save. Starts at the clock (microseconds): a copy revived from another
    /// process's life never matches by accident.
    rev: u64,
    holder: Option<(String, Instant)>,
    waiter: Option<(String, Instant)>,
}

impl Db {
    fn new() -> Db {
        Db { rev: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_micros() as u64), holder: None, waiter: None }
    }

    /// Take the write lock for `token` (again, if it holds it). A realm that waited goes first,
    /// also before further transactions of the holder.
    fn lock(&mut self, token: &str, now: Instant) -> bool {
        self.holder.take_if(|(_, seen)| now - *seen > LEASE);
        self.waiter.take_if(|(t, seen)| t == token || now - *seen > TURN);
        if self.waiter.is_some() {
            return false;
        }
        if self.holder.as_ref().is_some_and(|(t, _)| t != token) {
            self.waiter = Some((token.to_string(), now));
            return false;
        }
        self.holder = Some((token.to_string(), now));
        true
    }

    /// The lock is still `token`'s; its lease starts again.
    fn holds(&mut self, token: &str, now: Instant) -> bool {
        match &mut self.holder {
            Some((t, seen)) if t == token => {
                *seen = now;
                true
            }
            _ => false,
        }
    }
}

/// Worker `id`'s locks go on under its new host (worker::document_gone).
pub(super) fn rehost(p: *mut Root, id: u32, host: usize) {
    super::state(p).locks.iter_mut().filter(|l| l.worker == id).for_each(|l| l.host = host);
}

/// A write lock one of a tab's realms holds (WebState.locks, in the tab arena).
pub(super) struct Held {
    name: String,
    token: String,
    /// The realm, as in web::Owner.
    pub host: usize,
    pub worker: u32,
    /// Wall-clock ms of the last sign of life; the lease ends LEASE later, as in `Db`.
    seen: f64,
}

impl Held {
    pub fn live(&self) -> bool {
        crate::jsdom::now_ms() - self.seen < LEASE.as_millis() as f64
    }
}

struct Profile {
    dir: PathBuf,
    /// (origin, "ls" | "idb") -> area
    areas: HashMap<(String, &'static str), Area>,
    /// (origin, database name) -> its revision and write lock.
    dbs: HashMap<(String, String), Db>,
    /// The jar as last handed to a write; None: that write failed, write again.
    cookies: Option<String>,
    flushed: Instant,
    /// The background write in flight; returns what it could not write.
    writer: Option<std::thread::JoinHandle<Vec<Key>>>,
}

/// An area's (origin, kind); None: the cookie jar.
type Key = Option<(String, &'static str)>;

/// A file to replace, or to remove (text None).
struct Job {
    key: Key,
    path: PathBuf,
    text: Option<String>,
}

fn write_files(jobs: Vec<Job>) -> Vec<Key> {
    let write = |j: &Job| match &j.text {
        None => std::fs::remove_file(&j.path).or(Ok(())),
        Some(t) => {
            // Write-then-rename so a crash never leaves a truncated file (or loses every login).
            let tmp = j.path.with_extension("tmp");
            j.path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| std::fs::write(&tmp, t)).and_then(|_| std::fs::rename(&tmp, &j.path))
        }
    };
    jobs.into_iter().filter_map(|j| write(&j).is_err().then_some(j.key)).collect()
}

static PROFILE: Mutex<Option<Profile>> = Mutex::new(None);

fn file_name(origin: &str, area: &str) -> String {
    let safe: String = origin.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' }).collect();
    format!("{safe}.{area}.json")
}

impl Profile {
    fn area(&mut self, origin: &str, kind: &'static str) -> &mut Area {
        let dir = self.dir.join("webstorage");
        self.areas.entry((origin.to_string(), kind)).or_insert_with(|| Area::new(std::fs::read_to_string(dir.join(file_name(origin, kind))).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()))
    }

    fn new(dir: PathBuf, cookies: String) -> Profile {
        Profile { dir, areas: HashMap::new(), dbs: HashMap::new(), cookies: Some(cookies), flushed: Instant::now(), writer: None }
    }

    /// Write what changed. `wait`: it is on disk on return (exit, and whoever reads or deletes
    /// the files next). Else a writer thread does the disk work, which takes seconds on a busy
    /// hard disk; one at a time, so writes to a file stay in order.
    fn flush(&mut self, wait: bool) {
        if !wait && self.writer.as_ref().is_some_and(|w| !w.is_finished()) {
            return; // stays dirty: the next frame comes round again
        }
        self.finish();
        let dir = self.dir.join("webstorage");
        let mut jobs = Vec::new();
        for ((origin, kind), a) in self.areas.iter_mut().filter(|(_, a)| a.dirty) {
            let text = if a.map.is_empty() {
                None
            } else {
                let Ok(t) = serde_json::to_string(&a.map) else { continue };
                Some(t)
            };
            a.dirty = false;
            jobs.push(Job { key: Some((origin.clone(), *kind)), path: dir.join(file_name(origin, kind)), text });
        }
        let jar = net::save_cookies();
        if self.cookies.as_ref() != Some(&jar) {
            self.cookies = Some(jar.clone());
            jobs.push(Job { key: None, path: self.dir.join("cookies.txt"), text: Some(jar) });
        }
        self.flushed = Instant::now();
        if wait {
            let failed = write_files(jobs);
            self.retry(failed);
        } else if !jobs.is_empty() {
            let keys: Vec<Key> = jobs.iter().map(|j| j.key.clone()).collect();
            match std::thread::Builder::new().name("profile-write".into()).spawn(move || write_files(jobs)) {
                Ok(w) => self.writer = Some(w),
                Err(_) => self.retry(keys),
            }
        }
    }

    /// Wait for the write in flight.
    fn finish(&mut self) {
        if let Some(w) = self.writer.take() {
            let failed = w.join().unwrap_or_else(|_| self.areas.keys().cloned().map(Some).chain([None]).collect());
            self.retry(failed);
        }
    }

    fn retry(&mut self, failed: Vec<Key>) {
        for key in failed {
            match key {
                Some(k) => {
                    if let Some(a) = self.areas.get_mut(&k) {
                        a.dirty = true;
                    }
                }
                None => self.cookies = None,
            }
        }
    }
}

/// Load the jar from cookies.txt, skipping cookies already present (sarko-host loads the
/// same file itself before any tab runs).
fn load_cookies(dir: &Path) -> String {
    let Ok(text) = std::fs::read_to_string(dir.join("cookies.txt")) else { return String::new() };
    let have = net::cookies(None);
    let fresh: String = text
        .lines()
        .filter(|l| {
            // 9 columns (8 in the older format without same-site); the name is second to last.
            let f: Vec<&str> = l.split('\t').collect();
            matches!(f.len(), 8 | 9) && !have.iter().any(|c| c.domain == f[0] && c.path == f[2] && c.name == f[f.len() - 2])
        })
        .map(|l| format!("{l}\n"))
        .collect();
    net::load_cookies(&fresh);
    net::save_cookies()
}

pub fn frame(dir: &Path) {
    // A content process has no profile and no cache folder of its own (its broker has both).
    if is_remote() {
        return;
    }
    arena::outside(|| {
        let Ok(mut g) = PROFILE.lock() else { return };
        match g.as_mut() {
            None => {
                let cookies = load_cookies(dir);
                // The HTTP cache lives beside the cookies (network threads use it, never pages).
                net::set_cache_dir(Some(dir.join("http-cache")));
                *g = Some(Profile::new(dir.to_path_buf(), cookies));
            }
            Some(p) if p.flushed.elapsed() >= FLUSH_EVERY => p.flush(false),
            _ => {}
        }
    });
}

/// Write pending storage and cookies; on disk on return.
pub fn flush() {
    flush_wait(true);
}

/// `flush` without waiting for the disk (what `frame` does every FLUSH_EVERY).
pub fn flush_later() {
    flush_wait(false);
}

fn flush_wait(wait: bool) {
    arena::outside(|| {
        if let Ok(mut g) = PROFILE.lock() {
            if let Some(p) = g.as_mut() {
                p.flush(wait);
            }
        }
    });
}

/// The storage origin of a page ("https://host[:port]"; file pages share "file").
pub fn origin_of(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(u) if u.scheme() == "file" => "file".into(),
        Ok(u) => u.origin().ascii_serialization(),
        Err(_) => "null".into(),
    }
}

fn with_profile<R>(f: impl FnOnce(&mut Profile) -> R) -> R {
    arena::outside(|| {
        let mut g = PROFILE.lock().unwrap_or_else(|e| e.into_inner());
        // Engines without a frame() call (unit tests) get a profile in the data folder.
        f(g.get_or_insert_with(|| Profile::new(crate::engine::data_dir(), String::new())))
    })
}

/// Where the profile's files are (web/cache.rs).
pub(super) fn profile_dir() -> PathBuf {
    with_profile(|p| p.dir.clone())
}

fn with_area<R>(origin: &str, kind: &'static str, f: impl FnOnce(&mut Area) -> R) -> R {
    with_profile(|p| f(p.area(origin, kind)))
}

fn with_db<R>(origin: &str, name: &str, f: impl FnOnce(&mut Db) -> R) -> R {
    with_profile(|p| f(p.dbs.entry((origin.to_string(), name.to_string())).or_insert_with(Db::new)))
}

pub fn set(a: &mut Area, k: &str, v: Option<&str>, quota: usize) -> bool {
    let old = a.map.get(k).map_or(0, |o| k.len() + o.len());
    let new = v.map_or(0, |v| k.len() + v.len());
    if a.bytes - old + new > quota && new > old {
        return false;
    }
    a.bytes = a.bytes - old + new;
    match v {
        Some(v) => a.map.insert(k.to_string(), v.to_string()),
        None => a.map.remove(k),
    };
    a.dirty = true;
    true
}

/// document.cookie: the non-HttpOnly cookies for the page, "a=1; b=2".
fn cookie_get(url: &str) -> String {
    let Ok(u) = url::Url::parse(url) else { return String::new() };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let mut list = net::cookies(Some(url));
    list.retain(|c| !c.http_only && (!c.secure || u.scheme() == "https") && c.expires.is_none_or(|e| e > now));
    list.sort_by_key(|c| std::cmp::Reverse(c.path.len()));
    list.iter().map(|c| format!("{}={}", c.name, c.value)).collect::<Vec<_>>().join("; ")
}

fn cookie_set(url: &str, line: &str) {
    // Scripts cannot create or overwrite HttpOnly cookies.
    if line.split(';').skip(1).any(|a| a.trim().eq_ignore_ascii_case("httponly")) {
        return;
    }
    let name = line.split(';').next().and_then(|nv| nv.split_once('=')).map(|(n, _)| n.trim().to_string());
    if let Some(n) = name {
        if net::cookies(Some(url)).iter().any(|c| c.http_only && c.name == n) {
            return;
        }
    }
    let _ = net::set_cookie(url, line);
}

/// Process mode (tasks/process2.md): the content process has no profile; every storage op goes
/// to its broker, which runs `serve` against the one profile all tabs share. Arguments: op,
/// page URL, two string arguments, whether the caller waits for the answer. Set once at
/// content-process start, outside any arena; the closure only holds the broker pipe.
pub type Remote = Box<dyn Fn(i32, &str, &str, &str, bool) -> Result<Option<String>, String> + Send + Sync>;
static REMOTE: std::sync::OnceLock<Remote> = std::sync::OnceLock::new();

pub fn set_remote(r: Remote) {
    let _ = REMOTE.set(r);
}

pub fn is_remote() -> bool {
    REMOTE.get().is_some()
}

/// Ops whose result the page needs; the others (remove, clear, cookie and IndexedDB writes)
/// go to the broker without waiting: one pipe handled in order, so a later read sees them.
pub fn replies(op: i32) -> bool {
    matches!(op, 300 | 301 | 304 | 305 | 307 | 309 | 311 | 312)
}

/// Bytes the origin of `url` stores (localStorage and IndexedDB keys and values), for
/// StorageManager.estimate() (webstd/device.rs).
/// ponytail: this process's areas only; in multi-process mode the broker holds them.
pub fn usage(url: &str) -> u64 {
    let origin = origin_of(url);
    (with_area(&origin, "ls", |m| m.bytes) + with_area(&origin, "idb", |m| m.bytes)) as u64
}

/// The whole localStorage area of `url`'s origin as JSON: a content process caches it and
/// reads locally (ipc/services.rs), so getItem costs no round trip.
pub fn ls_snapshot(url: &str) -> String {
    with_area(&origin_of(url), "ls", |m| serde_json::to_string(&m.map).unwrap_or_default())
}

/// One storage op for the page at `url`: Ok(None) = null / undefined, Err = the exception.
/// The broker runs this for its content processes; `url` then comes from an untrusted process
/// (no site isolation yet: such a process can already fetch with any site's cookies).
pub fn serve(op: i32, url: &str, a: &str, b: &str) -> Result<Option<String>, String> {
    let origin = origin_of(url);
    let http = url.starts_with("http");
    Ok(match op {
        300 => with_area(&origin, "ls", |m| m.map.get(a).cloned()),
        301 if !with_area(&origin, "ls", |m| set(m, a, Some(b), LS_QUOTA)) => return Err("QuotaExceededError: localStorage is full".into()),
        301 => None,
        302 => {
            with_area(&origin, "ls", |m| set(m, a, None, usize::MAX));
            None
        }
        303 => {
            with_area(&origin, "ls", |m| {
                if !m.map.is_empty() {
                    m.map.clear();
                    m.bytes = 0;
                    m.dirty = true;
                }
            });
            None
        }
        304 => Some(with_area(&origin, "ls", |m| m.map.keys().cloned().collect::<Vec<_>>().join("\u{1}"))),
        305 => Some(if http { arena::outside(|| cookie_get(url)) } else { String::new() }),
        306 => {
            if http {
                arena::outside(|| cookie_set(url, a));
            }
            None
        }
        307 => with_area(&origin, "idb", |m| m.map.get(a).cloned()),
        308 => {
            let v = (!b.is_empty()).then_some(b);
            with_area(&origin, "idb", |m| set(m, a, v, usize::MAX));
            with_db(&origin, a, |d| d.rev += 1); // idb.js counts along: the lock is its realm's
            None
        }
        // Write lock of database `a` for realm token `b`: its revision, or null (ask again).
        311 => with_db(&origin, a, |d| d.lock(b, Instant::now()).then(|| d.rev.to_string())),
        // Revision of database `a`; with a token, null once that realm lost the lock.
        312 => with_db(&origin, a, |d| (b.is_empty() || d.holds(b, Instant::now())).then(|| d.rev.to_string())),
        313 => {
            with_db(&origin, a, |d| d.holder.take_if(|(t, _)| t == b));
            None
        }
        309 => Some(with_area(&origin, "idb", |m| m.map.keys().cloned().collect::<Vec<_>>().join("\u{1}"))),
        _ => return Err(format!("unknown storage op {op}")),
    })
}

/// Unlock what realms that ended (`gone`) still held.
pub(super) fn release(p: *mut Root, gone: impl Fn(&Held) -> bool) {
    let held = std::mem::take(&mut super::state(p).locks);
    let (dead, kept): (Vec<Held>, Vec<Held>) = held.into_iter().partition(|l| gone(l));
    super::state(p).locks = kept;
    for l in dead {
        let _ = call(313, &page_url(l.host as *mut Root), &l.name, &l.token);
    }
}

fn call(op: i32, url: &str, a: &str, b: &str) -> Result<Option<String>, String> {
    match REMOTE.get() {
        Some(r) => arena::outside(|| r(op, url, a, b, replies(op))),
        None => serve(op, url, a, b),
    }
}

pub(super) fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    if super::worker::opaque(p) {
        return Ret::Throw("SecurityError: storage is not available to a data: worker".into()); // idb.js throws first
    }
    let url = page_url(p);
    let (a0, a1) = (arg(0).str(), arg(1).str());
    let res = call(op, &url, a0, a1);
    // What this tab holds: `web::writing`, `release`.
    if (311..=313).contains(&op) {
        let held = &mut super::state(p).locks;
        match (op, &res) {
            (311 | 312, Ok(Some(_))) if !a1.is_empty() => {
                let seen = crate::jsdom::now_ms();
                match held.iter_mut().find(|l| l.name == a0 && l.token == a1) {
                    Some(l) => l.seen = seen,
                    None => held.push(Held { name: a0.to_string(), token: a1.to_string(), host: p as usize, worker: super::worker::calling(p), seen }),
                }
            }
            (312, Ok(None)) | (313, _) => held.retain(|l| !(l.name == a0 && l.token == a1)),
            _ => {}
        }
    }
    match res {
        Ok(Some(s)) => Ret::Str(s),
        Ok(None) if matches!(op, 300 | 307 | 311 | 312) => Ret::Null,
        Ok(None) => Ret::Undef,
        Err(e) => Ret::Throw(e),
    }
}

#[test]
fn idb_write_lock() {
    let mut d = Db::new();
    let t = Instant::now();
    assert!(d.lock("a", t) && d.lock("a", t));
    assert!(!d.lock("b", t)); // b waits: a's next transaction must let it go first
    assert!(!d.lock("a", t) && d.holds("a", t));
    d.holder = None;
    assert!(!d.lock("a", t) && d.lock("b", t));
    // A holder that vanished loses the lock after the lease, and notices.
    let later = t + LEASE + Duration::from_millis(1);
    assert!(d.lock("a", later) && !d.holds("b", later));
    // A waiter that vanished does not keep its turn.
    assert!(!d.lock("b", later) && d.lock("a", later + TURN * 2));
}

#[test]
fn quota_and_names() {
    let mut a = Area::default();
    assert!(set(&mut a, "k", Some("v"), 4));
    assert!(!set(&mut a, "k2", Some("vvv"), 4));
    assert!(set(&mut a, "k", None, 4));
    assert_eq!(a.bytes, 0);
    assert_eq!(file_name("https://a.b:8080", "ls"), "https___a.b_8080.ls.json");
    assert_eq!(origin_of("https://x.org/p?q"), "https://x.org");
}
