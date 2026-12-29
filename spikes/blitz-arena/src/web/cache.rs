//! Cache API storage (web/cache.js has the interfaces and the matching), ops 370..=379:
//! `<profile>/cachestorage/<storage key>/` holds `index.json` (cache names, ids, sizes), one
//! `<id>.json` entry list per cache and one `<id>-<entry>.body` file per response body.
//!
//! Isolation: the folder comes from the calling realm's storage key, taken natively; script
//! only names caches and numbers inside it. Everything is on disk, outside arenas, so a tab
//! that hibernates keeps nothing but numbers. Content processes (SARKO_PROCESS=1) have no
//! profile and no `caches`.
//!
//! The index and entry lists are also kept in memory: every `match` reads them, and on Windows
//! opening a file (virus scan) costs about a millisecond. This process is the only writer.
//!
//! ponytail: synchronous file I/O on the tab's thread and a list rewritten per write; quota per
//! origin, no eviction across origins. A thread and an index per entry if sites need it.

use super::store;
use crate::arena;
use crate::engine::Root;
use crate::js::{Arg, Ret};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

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

/// The files may have changed behind our back (clear browsing data).
pub fn forget() {
    files().clear();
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
    let bytes = cached.unwrap_or_else(|| match std::fs::read(path) {
        Ok(b) => files().entry(path.to_path_buf()).or_insert(Arc::new(b)).clone(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => files().entry(path.to_path_buf()).or_default().clone(),
        Err(_) => Arc::default(), // passing trouble: read again next time
    });
    serde_json::from_slice(&bytes).unwrap_or_default()
}

/// Write-then-rename: a crash never leaves a truncated file.
fn write<T: Serialize>(path: &Path, v: &T) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    files().remove(path);
    let bytes = serde_json::to_vec(v).map_err(std::io::Error::other);
    let done = bytes.and_then(|b| {
        std::fs::write(&tmp, &b)?;
        std::fs::rename(&tmp, path)?;
        files().insert(path.to_path_buf(), Arc::new(b));
        Ok(())
    });
    done.map_err(|e| format!("UnknownError: cache storage: {}", e.kind()))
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
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("UnknownError: cache storage: {}", e.kind()))?;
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
            let _ = std::fs::remove_file(self.body_path(id, e.id));
        }
        let _ = std::fs::remove_file(self.list_path(id));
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
            std::fs::write(self.body_path(id, first + k as u64), body).map_err(|e| format!("UnknownError: cache storage: {}", e.kind()))?;
        }
        write(&self.list_path(id), &kept)?;
        for e in &removed {
            let _ = std::fs::remove_file(self.body_path(id, e.id));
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

pub(super) fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    if op == 370 {
        return Ret::Bool(!store::is_remote());
    }
    let Some(key) = key(p).filter(|_| !store::is_remote()) else { return Ret::Throw("SecurityError: cache storage is not available here".into()) };
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    let root = store::profile_dir();
    let out = arena::outside(|| -> Result<Ret, String> {
        let _one = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut o = Origin::open(&root, &key)?;
        Ok(match op {
            371 => Ret::Num(o.create(arg(0).str())? as f64),
            372 => o.find(arg(0).str()).map_or(Ret::Null, |id| Ret::Num(id as f64)),
            // The names are JSON strings already (cache.js), so lone surrogates survive.
            373 => Ret::Str(format!("[{}]", o.index.caches.iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join(","))),
            374 => Ret::Bool(o.delete(arg(0).str())?),
            375 => {
                let list: Vec<(u64, String)> = o.entries(arg(0).num() as u64).into_iter().map(|e| (e.id, e.meta)).collect();
                Ret::Str(serde_json::to_string(&list).unwrap_or_else(|_| "[]".into()))
            }
            376 => std::fs::read(o.body_path(arg(0).num() as u64, arg(1).num() as u64)).map_or(Ret::Null, Ret::Bytes),
            // (cache, ids to remove, metadata list, body lengths, bodies one after another)
            377 => {
                let gone: Vec<u64> = serde_json::from_str(arg(1).str()).unwrap_or_default();
                let metas: Vec<String> = serde_json::from_str(arg(2).str()).unwrap_or_default();
                let lengths: Vec<usize> = serde_json::from_str(arg(3).str()).unwrap_or_default();
                let mut rest = arg(4).bytes();
                let mut new = Vec::with_capacity(metas.len());
                for (m, len) in metas.iter().zip(&lengths) {
                    let (body, after) = rest.split_at_checked(*len).ok_or("TypeError: bad cache write")?;
                    rest = after;
                    new.push((m.as_str(), body));
                }
                Ret::Num(o.change(arg(0).num() as u64, &gone, &new)? as f64)
            }
            _ => return Err(format!("unknown cache op {op}")),
        })
    });
    out.unwrap_or_else(Ret::Throw)
}

#[test]
fn isolation_quota_and_delete() {
    let root = std::env::temp_dir().join(format!("sarko-cache-test-{}", std::process::id()));
    let mut a = Origin::open(&root, "https://a.test").unwrap();
    let id = a.create("\"v1\"").unwrap();
    a.change(id, &[], &[("{}", b"body")]).unwrap();
    // What memory holds is what the disk holds.
    assert_eq!(files()[&a.list_path(id)].as_slice(), std::fs::read(a.list_path(id)).unwrap());
    let e = a.entries(id)[0].id;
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
    // Deleted caches go when too many pile up.
    for n in 0..MAX_DOOMED {
        a.create(&n.to_string()).unwrap();
        a.delete(&n.to_string()).unwrap();
    }
    assert!(!a.body_path(id, e).exists() && a.index.doomed.len() == MAX_DOOMED);
    let _ = std::fs::remove_dir_all(&root);
}
