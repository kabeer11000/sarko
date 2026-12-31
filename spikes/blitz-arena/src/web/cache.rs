//! Cache API storage (web/cache.js has the interfaces and the matching), ops 370..=379:
//! `<profile>/cachestorage/<storage key>/` holds `index.json` (cache names, ids, sizes), one
//! `<id>.json` entry list per cache and one `<id>-<entry>.body` file per response body.
//!
//! Isolation: the folder comes from the calling realm's storage key, taken natively; script
//! only names caches and numbers inside it. Everything is on disk, outside arenas, so a tab
//! that hibernates keeps nothing but numbers. A content process has no profile:
//! its broker runs the ops (`serve`).
//!
//! The index and entry lists are also kept in memory: every `match` reads them, and on Windows
//! opening a file (virus scan) costs about a millisecond. This process is the only writer.
//!
//! Files are written and removed on one thread (`Queue`): a page that stores its assets while it
//! loads does not wait for the disk. What is queued is read from memory. A crash loses the tail
//! only: the index keeps its place in the queue (ids are on disk before the bodies that use them),
//! lists move behind their bodies, and removals wait until no write is pending, so a list on disk
//! never names a body that is missing.
//!
//! ponytail: a list rewritten per write; quota per origin, no eviction across origins; a full
//! disk is logged, not reported to the page. An index per entry if sites need it.

use super::store;
use crate::arena;
use crate::engine::Root;
use crate::js::{Arg, Ret};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

/// Bytes (entry metadata and bodies) one origin may store.
const QUOTA: u64 = 100 << 20;
const MAX_BODY: usize = 32 << 20;
const MAX_META: usize = 64 << 10;
const MAX_CACHES: usize = 500;
const MAX_ENTRIES: usize = 10_000;
const MAX_NAME: usize = 4096;
const MAX_DOOMED: usize = 16;
const FULL: &str = "QuotaExceededError: the origin's cache storage is full";

/// One writer at a time over all tabs of this process.
static LOCK: Mutex<()> = Mutex::new(());

/// Index and list files as on disk (empty: no such file), on the system heap.
/// ponytail: never trimmed (bodies are not kept); an LRU if a profile's lists grow large.
static FILES: Mutex<BTreeMap<PathBuf, Arc<Vec<u8>>>> = Mutex::new(BTreeMap::new());

fn files() -> std::sync::MutexGuard<'static, BTreeMap<PathBuf, Arc<Vec<u8>>>> {
    FILES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Clear browsing data is about to delete the files: finish writing, then forget them.
pub fn forget() {
    flush();
    files().clear();
}

/// File contents not on disk yet (None: remove the file), oldest first. System heap.
#[derive(Default)]
struct Queue {
    order: VecDeque<PathBuf>,
    data: BTreeMap<PathBuf, Option<Arc<Vec<u8>>>>,
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue { order: VecDeque::new(), data: BTreeMap::new() });
static CHANGED: Condvar = Condvar::new();

fn queue() -> std::sync::MutexGuard<'static, Queue> {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Queue a file's new contents, or its removal. The latest version counts, at its later place,
/// except the index: moved back, a crash could hand out ids whose bodies are already on disk.
fn put(path: PathBuf, bytes: Option<Arc<Vec<u8>>>) {
    static WRITER: OnceLock<bool> = OnceLock::new();
    if !*WRITER.get_or_init(|| std::thread::Builder::new().name("cache storage".into()).spawn(writer).is_ok()) {
        return write_out(&path, bytes); // out of memory for a thread
    }
    queue().add(path, bytes);
    CHANGED.notify_all();
}

impl Queue {
    fn add(&mut self, path: PathBuf, bytes: Option<Arc<Vec<u8>>>) {
        self.data.insert(path.clone(), bytes);
        let queued = self.order.iter().position(|p| *p == path);
        match queued {
            Some(_) if path.ends_with("index.json") => return,
            Some(i) => drop(self.order.remove(i)),
            None => {}
        }
        self.order.push_back(path);
    }

    /// The oldest write; removals only when no write is left.
    fn next(&mut self) -> Option<PathBuf> {
        let i = self.order.iter().position(|p| matches!(self.data.get(p), Some(Some(_)))).unwrap_or(0);
        self.order.remove(i)
    }
}

fn writer() {
    let mut q = queue();
    loop {
        let Some(path) = q.next() else {
            CHANGED.notify_all();
            q = CHANGED.wait(q).unwrap_or_else(|e| e.into_inner());
            continue;
        };
        let bytes = q.data.get(&path).cloned().flatten();
        drop(q);
        write_out(&path, bytes);
        q = queue();
        // Queued again meanwhile: the newer version stays readable until it is written.
        if !q.order.contains(&path) {
            q.data.remove(&path);
        }
    }
}

fn write_out(path: &Path, bytes: Option<Arc<Vec<u8>>>) {
    let done = match &bytes {
        Some(b) => store_file(path, b),
        None => std::fs::remove_file(path),
    };
    if let Err(e) = done.or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) }) {
        log::error!(target: "storage", "cache storage: {}: {e}", path.display());
    }
}

/// Write-then-rename: a crash never leaves a truncated file.
fn store_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// Wait until everything queued is on disk (exit, clear browsing data).
pub fn flush() {
    let mut q = queue();
    while !q.data.is_empty() {
        q = CHANGED.wait(q).unwrap_or_else(|e| e.into_inner());
    }
}

/// A file as it is after everything queued.
fn load(path: &Path) -> std::io::Result<Vec<u8>> {
    let queued = queue().data.get(path).cloned();
    match queued {
        Some(Some(b)) => Ok(b.to_vec()),
        Some(None) => Err(std::io::ErrorKind::NotFound.into()),
        None => std::fs::read(path),
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Index {
    /// The full storage key: the folder name only hashes it.
    key: String,
    next: u64,
    caches: Vec<Named>,
    /// Deleted caches an existing Cache object may still read; counted, and the first to go.
    #[serde(default)]
    doomed: Vec<Named>,
}

#[derive(Serialize, Deserialize)]
struct Named {
    name: String,
    id: u64,
    bytes: u64,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    id: u64,
    /// Request and response as cache.js wrote them (JSON).
    meta: String,
    size: u64,
}

/// A folder name for a storage key: readable, and unique by a hash of the whole key.
fn folder(key: &str) -> String {
    let safe: String = key.chars().take(48).map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' }).collect();
    let hash = key.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    format!("{safe}-{hash:016x}")
}

fn read<T: serde::de::DeserializeOwned + Default>(path: &Path) -> T {
    let cached = files().get(path).cloned();
    let bytes = cached.unwrap_or_else(|| match load(path) {
        Ok(b) => files().entry(path.to_path_buf()).or_insert(Arc::new(b)).clone(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => files().entry(path.to_path_buf()).or_default().clone(),
        Err(_) => Arc::default(), // passing trouble: read again next time
    });
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn write<T: Serialize>(path: &Path, v: &T) -> Result<(), String> {
    let bytes = Arc::new(serde_json::to_vec(v).map_err(|e| format!("UnknownError: cache storage: {e}"))?);
    files().insert(path.to_path_buf(), bytes.clone());
    put(path.to_path_buf(), Some(bytes));
    Ok(())
}

struct Origin {
    dir: PathBuf,
    index: Index,
}

impl Origin {
    fn open(root: &Path, key: &str) -> Result<Origin, String> {
        let dir = root.join("cachestorage").join(folder(key));
        let mut index: Index = read(&dir.join("index.json"));
        if index.key.is_empty() {
            index.key = key.to_string();
        } else if index.key != key {
            return Err("SecurityError: cache storage belongs to another origin".into());
        }
        Ok(Origin { dir, index })
    }

    fn save(&self) -> Result<(), String> {
        write(&self.dir.join("index.json"), &self.index)
    }

    fn list_path(&self, id: u64) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    fn body_path(&self, id: u64, entry: u64) -> PathBuf {
        self.dir.join(format!("{id}-{entry}.body"))
    }

    fn entries(&self, id: u64) -> Vec<Entry> {
        read(&self.list_path(id))
    }

    fn find(&self, name: &str) -> Option<u64> {
        self.index.caches.iter().find(|c| c.name == name).map(|c| c.id)
    }

    fn create(&mut self, name: &str) -> Result<u64, String> {
        if let Some(id) = self.find(name) {
            return Ok(id);
        }
        if self.index.caches.len() >= MAX_CACHES || name.len() > MAX_NAME {
            return Err(FULL.into());
        }
        self.index.next += 1;
        let id = self.index.next;
        self.index.caches.push(Named { name: name.to_string(), id, bytes: 0 });
        self.save()?;
        Ok(id)
    }

    fn delete(&mut self, name: &str) -> Result<bool, String> {
        let Some(i) = self.index.caches.iter().position(|c| c.name == name) else { return Ok(false) };
        let gone = self.index.caches.remove(i);
        self.index.doomed.push(gone);
        if self.index.doomed.len() > MAX_DOOMED {
            let old = self.index.doomed.remove(0);
            self.remove_files(old.id);
        }
        self.save()?;
        Ok(true)
    }

    fn remove_files(&self, id: u64) {
        for e in self.entries(id) {
            put(self.body_path(id, e.id), None);
        }
        put(self.list_path(id), None);
        files().remove(&self.list_path(id));
    }

    /// Remove entries `gone` and add `new` (metadata, body), all or nothing.
    fn change(&mut self, id: u64, gone: &[u64], new: &[(&str, &[u8])]) -> Result<usize, String> {
        // A deleted cache still works through its Cache objects, until it is purged.
        if !self.index.caches.iter().chain(&self.index.doomed).any(|c| c.id == id) {
            return Ok(0);
        }
        let (mut kept, removed): (Vec<Entry>, Vec<Entry>) = self.entries(id).into_iter().partition(|e| !gone.contains(&e.id));
        if new.is_empty() && removed.is_empty() {
            return Ok(0);
        }
        let first = self.index.next + 1;
        for (meta, body) in new {
            if meta.len() > MAX_META || body.len() > MAX_BODY {
                return Err(FULL.into());
            }
            self.index.next += 1;
            kept.push(Entry { id: self.index.next, meta: meta.to_string(), size: (meta.len() + body.len()) as u64 });
        }
        let bytes: u64 = kept.iter().map(|e| e.size).sum();
        let others = |x: &Index| x.caches.iter().chain(&x.doomed).filter(|c| c.id != id).map(|c| c.bytes).sum::<u64>();
        while !new.is_empty() && others(&self.index) + bytes > QUOTA {
            let Some(old) = self.index.doomed.iter().position(|c| c.id != id) else { return Err(FULL.into()) };
            let old = self.index.doomed.remove(old);
            self.remove_files(old.id);
        }
        if kept.len() > MAX_ENTRIES {
            return Err(FULL.into());
        }
        if let Some(c) = self.index.caches.iter_mut().chain(&mut self.index.doomed).find(|c| c.id == id) {
            c.bytes = bytes;
        }
        self.save()?;
        for (k, (_, body)) in new.iter().enumerate() {
            put(self.body_path(id, first + k as u64), Some(Arc::new(body.to_vec())));
        }
        write(&self.list_path(id), &kept)?;
        for e in &removed {
            put(self.body_path(id, e.id), None);
        }
        Ok(removed.len())
    }
}

/// The storage key of the calling realm; None: its origin is opaque or not secure.
fn key(p: *mut Root) -> Option<String> {
    if super::worker::opaque(p) {
        return None;
    }
    let key = crate::frames::storage_key(p, None);
    (!key.starts_with("opaque:")).then_some(key)
}

/// An answer as it crosses processes: None is null; numbers in decimal, booleans 0 or 1.
pub type Answer = Result<Option<Vec<u8>>, String>;

/// Content process: ops go to the broker as (op, storage key, arguments, bodies). Set once at its
/// start, outside any arena; the closure only holds the pipe.
pub type Remote = Box<dyn Fn(i32, &str, Vec<String>, &[u8]) -> Answer + Send + Sync>;
static REMOTE: OnceLock<Remote> = OnceLock::new();

pub fn set_remote(r: Remote) {
    let _ = REMOTE.set(r);
}

pub(super) fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let here = !store::is_remote() || REMOTE.get().is_some();
    if op == 370 {
        return Ret::Bool(here);
    }
    let Some(key) = key(p).filter(|_| here) else { return Ret::Throw("SecurityError: cache storage is not available here".into()) };
    let done = arena::outside(|| {
        let args = a.iter().take(4).map(|v| if let Arg::Num(n) = v { n.to_string() } else { v.str().to_string() }).collect();
        let bodies = a.get(4).map_or(&[][..], |b| b.bytes());
        match REMOTE.get() {
            Some(r) => r(op, &key, args, bodies),
            None => serve(op, &key, &args, bodies),
        }
    });
    let text = |v: Vec<u8>| String::from_utf8(v).unwrap_or_default();
    match (op, done) {
        (_, Err(e)) => Ret::Throw(e),
        (_, Ok(None)) => Ret::Null,
        (376, Ok(Some(v))) => Ret::Bytes(v),
        (373 | 375, Ok(Some(v))) => Ret::Str(text(v)),
        (374, Ok(Some(v))) => Ret::Bool(v == b"1"),
        (_, Ok(Some(v))) => Ret::Num(text(v).parse().unwrap_or(0.0)),
    }
}

/// One op for storage key `key`. The broker runs this for its content processes; what they send is
/// not trusted, and names no file: keys are hashed, caches and entries are numbers.
pub fn serve(op: i32, key: &str, args: &[String], bodies: &[u8]) -> Answer {
    let arg = |i: usize| args.get(i).map_or("", |s| s.as_str());
    let num = |i: usize| arg(i).parse::<u64>().unwrap_or(0);
    let _one = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut o = Origin::open(&store::profile_dir(), key)?;
    let text = match op {
        371 => o.create(arg(0))?.to_string(),
        372 => match o.find(arg(0)) {
            Some(id) => id.to_string(),
            None => return Ok(None),
        },
        // The names are JSON strings already (cache.js), so lone surrogates survive.
        373 => format!("[{}]", o.index.caches.iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join(",")),
        374 => (o.delete(arg(0))? as u8).to_string(),
        375 => {
            let list: Vec<(u64, String)> = o.entries(num(0)).into_iter().map(|e| (e.id, e.meta)).collect();
            serde_json::to_string(&list).unwrap_or_else(|_| "[]".into())
        }
        376 => return Ok(load(&o.body_path(num(0), num(1))).ok()),
        // (cache, ids to remove, metadata list, body lengths, bodies one after another)
        377 => {
            let gone: Vec<u64> = serde_json::from_str(arg(1)).unwrap_or_default();
            let metas: Vec<String> = serde_json::from_str(arg(2)).unwrap_or_default();
            let lengths: Vec<usize> = serde_json::from_str(arg(3)).unwrap_or_default();
            let mut rest = bodies;
            let mut new = Vec::with_capacity(metas.len());
            for (m, len) in metas.iter().zip(&lengths) {
                let (body, after) = rest.split_at_checked(*len).ok_or("TypeError: bad cache write")?;
                rest = after;
                new.push((m.as_str(), body));
            }
            o.change(num(0), &gone, &new)?.to_string()
        }
        _ => return Err(format!("unknown cache op {op}")),
    };
    Ok(Some(text.into_bytes()))
}
#[test]
fn queue_order_survives_a_crash() {
    let mut q = Queue::default();
    let data = || Some(Arc::new(vec![1]));
    for (p, b) in [("index.json", data()), ("1-1.body", data()), ("1.json", data()), ("1-0.body", None)] {
        q.add(p.into(), b);
    }
    for p in ["index.json", "1-2.body", "1.json"] {
        q.add(p.into(), data());
    }
    let order: Vec<PathBuf> = std::iter::from_fn(|| q.next()).collect();
    assert_eq!(order, ["index.json", "1-1.body", "1-2.body", "1.json", "1-0.body"].map(PathBuf::from));
}

#[test]
fn isolation_quota_and_delete() {
    let root = std::env::temp_dir().join(format!("sarko-cache-test-{}", std::process::id()));
    let mut a = Origin::open(&root, "https://a.test").unwrap();
    let id = a.create("\"v1\"").unwrap();
    a.change(id, &[], &[("{}", b"body")]).unwrap();
    let e = a.entries(id)[0].id;
    assert_eq!(load(&a.body_path(id, e)).unwrap(), b"body"); // written or still queued
    flush();
    // What memory holds is what the disk holds.
    assert_eq!(files()[&a.list_path(id)].as_slice(), std::fs::read(a.list_path(id)).unwrap());
    assert_eq!(std::fs::read(a.body_path(id, e)).unwrap(), b"body");
    // Another key never sees it, not even one that would share a readable folder name.
    for other in ["https://b.test", "https://a_test", "https://a.test^https://b.test"] {
        assert!(Origin::open(&root, other).unwrap().find("\"v1\"").is_none());
        assert_ne!(folder(other), folder("https://a.test"));
    }
    // Over the caps nothing changes.
    let big = vec![0u8; MAX_BODY + 1];
    assert!(a.change(id, &[e], &[("{}", &big)]).is_err());
    let part = vec![0u8; MAX_BODY];
    assert!(a.change(id, &[], &[("{}", &part), ("{}", &part), ("{}", &part), ("{}", &part)]).is_err());
    assert_eq!(a.entries(id).len(), 1);
    assert!(a.delete("\"v1\"").unwrap() && a.find("\"v1\"").is_none() && a.body_path(id, e).exists());
    a.change(id, &[], &[("{}", b"x")]).unwrap();
    assert_eq!(a.entries(id).len(), 2);
    flush();
    // Deleted caches go when too many pile up.
    for n in 0..MAX_DOOMED {
        a.create(&n.to_string()).unwrap();
        a.delete(&n.to_string()).unwrap();
    }
    flush();
    assert!(!a.body_path(id, e).exists() && a.index.doomed.len() == MAX_DOOMED);
    let _ = std::fs::remove_dir_all(&root);
}
