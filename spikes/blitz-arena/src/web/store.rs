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
const LS_QUOTA: usize = 5 << 20;
const FLUSH_EVERY: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Area {
    map: BTreeMap<String, String>,
    bytes: usize,
    dirty: bool,
}

struct Profile {
    dir: PathBuf,
    /// (origin, "ls" | "idb") -> area
    areas: HashMap<(String, &'static str), Area>,
    cookies: String,
    flushed: Instant,
}

static PROFILE: Mutex<Option<Profile>> = Mutex::new(None);

fn file_name(origin: &str, area: &str) -> String {
    let safe: String = origin.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' }).collect();
    format!("{safe}.{area}.json")
}

impl Profile {
    fn area(&mut self, origin: &str, kind: &'static str) -> &mut Area {
        let dir = self.dir.join("webstorage");
        self.areas.entry((origin.to_string(), kind)).or_insert_with(|| {
            let map: BTreeMap<String, String> = std::fs::read_to_string(dir.join(file_name(origin, kind))).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
            let bytes = map.iter().map(|(k, v)| k.len() + v.len()).sum();
            Area { map, bytes, dirty: false }
        })
    }

    fn flush(&mut self) {
        let dir = self.dir.join("webstorage");
        for ((origin, kind), a) in self.areas.iter_mut().filter(|(_, a)| a.dirty) {
            let _ = std::fs::create_dir_all(&dir);
            let path = dir.join(file_name(origin, kind));
            let res = if a.map.is_empty() {
                std::fs::remove_file(&path).or(Ok(()))
            } else {
                serde_json::to_string(&a.map).map_err(std::io::Error::other).and_then(|t| {
                    // Write-then-rename so a crash never leaves a truncated file.
                    let tmp = path.with_extension("tmp");
                    std::fs::write(&tmp, t)?;
                    std::fs::rename(&tmp, &path)
                })
            };
            if res.is_ok() {
                a.dirty = false;
            }
        }
        let jar = net::save_cookies();
        if jar != self.cookies {
            if std::fs::write(self.dir.join("cookies.txt"), &jar).is_ok() {
                self.cookies = jar;
            }
        }
        self.flushed = Instant::now();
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
            let f: Vec<&str> = l.splitn(8, '\t').collect();
            f.len() == 8 && !have.iter().any(|c| c.domain == f[0] && c.path == f[2] && c.name == f[6])
        })
        .map(|l| format!("{l}\n"))
        .collect();
    net::load_cookies(&fresh);
    net::save_cookies()
}

pub(super) fn frame(dir: &Path) {
    arena::outside(|| {
        let Ok(mut g) = PROFILE.lock() else { return };
        match g.as_mut() {
            None => {
                let cookies = load_cookies(dir);
                // The HTTP cache lives beside the cookies (network threads use it, never pages).
                if net::cache_dir().is_none() {
                    // (bench first-load sets its own cold/warm cache before the first frame)
                    net::set_cache_dir(Some(dir.join("http-cache")));
                }
                *g = Some(Profile { dir: dir.to_path_buf(), areas: HashMap::new(), cookies, flushed: Instant::now() });
            }
            Some(p) if p.flushed.elapsed() >= FLUSH_EVERY => p.flush(),
            _ => {}
        }
    });
}

pub(super) fn flush() {
    arena::outside(|| {
        if let Ok(mut g) = PROFILE.lock() {
            if let Some(p) = g.as_mut() {
                p.flush();
            }
        }
    });
}

/// The storage origin of a page ("https://host[:port]"; file pages share "file").
fn origin_of(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(u) if u.scheme() == "file" => "file".into(),
        Ok(u) => u.origin().ascii_serialization(),
        Err(_) => "null".into(),
    }
}

fn with_area<R>(origin: &str, kind: &'static str, f: impl FnOnce(&mut Area) -> R) -> R {
    arena::outside(|| {
        let mut g = PROFILE.lock().unwrap_or_else(|e| e.into_inner());
        // Engines without a frame() call (unit tests) get a profile in the data folder.
        let p = g.get_or_insert_with(|| Profile { dir: crate::engine::data_dir(), areas: HashMap::new(), cookies: String::new(), flushed: Instant::now() });
        f(p.area(origin, kind))
    })
}

fn set(a: &mut Area, k: &str, v: Option<&str>, quota: usize) -> bool {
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
    list.iter().map(|c| if c.name.is_empty() { c.value.clone() } else { format!("{}={}", c.name, c.value) }).collect::<Vec<_>>().join("; ")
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

pub(super) fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    let url = page_url(p);
    let origin = origin_of(&url);
    match op {
        300 => with_area(&origin, "ls", |a| a.map.get(arg(0).str()).cloned()).map_or(Ret::Null, Ret::Str),
        301 => match with_area(&origin, "ls", |a| set(a, arg(0).str(), Some(arg(1).str()), LS_QUOTA)) {
            true => Ret::Undef,
            false => Ret::Throw("QuotaExceededError: localStorage is full".into()),
        },
        302 => {
            with_area(&origin, "ls", |a| set(a, arg(0).str(), None, usize::MAX));
            Ret::Undef
        }
        303 => {
            with_area(&origin, "ls", |a| {
                if !a.map.is_empty() {
                    a.map.clear();
                    a.bytes = 0;
                    a.dirty = true;
                }
            });
            Ret::Undef
        }
        304 => Ret::Str(with_area(&origin, "ls", |a| a.map.keys().cloned().collect::<Vec<_>>().join("\u{1}"))),
        305 if url.starts_with("http") => Ret::Str(arena::outside(|| cookie_get(&url))),
        306 if url.starts_with("http") => {
            arena::outside(|| cookie_set(&url, arg(0).str()));
            Ret::Undef
        }
        305 => Ret::Str(String::new()),
        306 => Ret::Undef,
        307 => with_area(&origin, "idb", |a| a.map.get(arg(0).str()).cloned()).map_or(Ret::Null, Ret::Str),
        308 => {
            let v = (!arg(1).str().is_empty()).then(|| arg(1).str());
            with_area(&origin, "idb", |a| set(a, arg(0).str(), v, usize::MAX));
            Ret::Undef
        }
        309 => Ret::Str(with_area(&origin, "idb", |a| a.map.keys().cloned().collect::<Vec<_>>().join("\u{1}"))),
        _ => Ret::Throw(format!("unknown storage op {op}")),
    }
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
