//! Browsing data of the profile, outside every arena: history (one entry per URL with title,
//! visit count, typed count and last visit), bookmarks and per-site zoom. Kept on the system
//! heap with a URL index, persisted as small tab-separated files in the data folder
//! (`history.tsv`, `bookmarks.tsv`, `zoom.tsv`), each rewritten (tmp + rename) when it changes.
//! Changes come at human rate (a navigation, a click), so a whole-file write is cheap; history
//! is written by `flush` (the chrome's next tick, and at exit), so a burst costs one write.
//! Nothing here points into a tab arena; the browser calls in outside arenas (invariants 4/5).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// History entries kept; the lowest-frecency ones go first.
const HISTORY_MAX: usize = 5000;

#[derive(Clone, Debug, PartialEq)]
pub struct Visit {
    pub url: String,
    pub title: String,
    pub visits: u32,
    /// Visits that came from the address bar (weigh more in suggestions, like Chromium's).
    pub typed: u32,
    /// Unix seconds of the last visit.
    pub last: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Bookmark {
    pub url: String,
    pub title: String,
}

#[derive(Default)]
pub struct Profile {
    /// Data folder; None = in memory only (embedders, content processes).
    dir: Option<PathBuf>,
    pub history: Vec<Visit>,
    /// URL -> index into `history`.
    index: HashMap<String, usize>,
    pub bookmarks: Vec<Bookmark>,
    /// Page zoom per site (host), absent = the default zoom.
    pub zoom: HashMap<String, f32>,
    /// URL the address bar just navigated to: its next visit counts as typed.
    typed_next: Option<String>,
    /// History changed since the last `flush`.
    dirty: bool,
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Recency-weighted visit score (Firefox's frecency buckets, typed visits count double).
pub fn frecency(v: &Visit, now: u64) -> f64 {
    let days = now.saturating_sub(v.last) / 86400;
    let w = match days {
        0..4 => 1.0,
        4..14 => 0.7,
        14..31 => 0.5,
        31..90 => 0.3,
        _ => 0.1,
    };
    (v.visits + 2 * v.typed) as f64 * w
}

/// History key: the URL without its fragment.
fn key(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

/// Pages that go into history: web pages and files, not internal or blank pages.
pub fn recordable(url: &str) -> bool {
    (url.starts_with("https://") || url.starts_with("http://") || url.starts_with("file:")) && !crate::devtools::is_ui_url(url)
}

/// Site key for per-site zoom: the host; URLs without one (files) share their scheme's key,
/// as in Chromium. A slice of `url`, no allocation: page_viewport asks for it every frame.
pub fn site(url: &str) -> &str {
    let Some((scheme, rest)) = url.split_once("://") else { return key(url) };
    let auth = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let host = auth.rsplit_once('@').map_or(auth, |(_, h)| h);
    let host = if host.starts_with('[') { host.split_inclusive(']').next().unwrap_or(host) } else { host.split(':').next().unwrap_or(host) };
    if host.is_empty() { scheme } else { host }
}

fn clean(s: &str) -> String {
    s.chars().map(|c| if c == '\t' || c.is_control() { ' ' } else { c }).collect()
}

fn read(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(name)).unwrap_or_default()
}

fn write(dir: &Path, name: &str, text: &str) {
    let tmp = dir.join(format!("{name}.tmp"));
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, dir.join(name));
    }
}

impl Profile {
    pub fn load(dir: &Path) -> Profile {
        let mut p = Profile { dir: Some(dir.to_path_buf()), ..Default::default() };
        for line in read(dir, "history.tsv").lines() {
            let f: Vec<&str> = line.split('\t').collect();
            if let [url, title, visits, typed, last] = f[..] {
                let v = Visit { url: url.into(), title: title.into(), visits: visits.parse().unwrap_or(1), typed: typed.parse().unwrap_or(0), last: last.parse().unwrap_or(0) };
                if !p.index.contains_key(url) {
                    p.index.insert(v.url.clone(), p.history.len());
                    p.history.push(v);
                }
            }
        }
        for line in read(dir, "bookmarks.tsv").lines() {
            if let Some((url, title)) = line.split_once('\t') {
                p.bookmarks.push(Bookmark { url: url.into(), title: title.into() });
            }
        }
        for line in read(dir, "zoom.tsv").lines() {
            if let Some((site, z)) = line.split_once('\t').and_then(|(s, z)| Some((s, z.parse::<f32>().ok()?))) {
                p.zoom.insert(site.into(), z);
            }
        }
        p
    }

    fn save_history(&mut self) {
        self.dirty = true;
    }

    /// Write history if it changed (cheap check; the chrome calls it every tick).
    pub fn flush(&mut self) {
        if !std::mem::take(&mut self.dirty) {
            return;
        }
        let Some(dir) = &self.dir else { return };
        let mut out = String::with_capacity(self.history.len() * 96);
        for v in &self.history {
            out += &format!("{}\t{}\t{}\t{}\t{}\n", v.url, v.title, v.visits, v.typed, v.last);
        }
        write(dir, "history.tsv", &out);
    }

    fn save_bookmarks(&self) {
        let Some(dir) = &self.dir else { return };
        let out: String = self.bookmarks.iter().map(|b| format!("{}\t{}\n", b.url, b.title)).collect();
        write(dir, "bookmarks.tsv", &out);
    }

    fn save_zoom(&self) {
        let Some(dir) = &self.dir else { return };
        let out: String = self.zoom.iter().map(|(s, z)| format!("{s}\t{z}\n")).collect();
        write(dir, "zoom.tsv", &out);
    }

    pub fn entry(&self, url: &str) -> Option<&Visit> {
        self.index.get(key(url)).map(|&i| &self.history[i])
    }

    /// The address bar navigates to `url`: its visit counts as typed.
    pub fn typed(&mut self, url: &str) {
        self.typed_next = Some(key(url).to_string());
    }

    /// A document finished loading at `url` (after redirects).
    pub fn visit(&mut self, url: &str, title: &str) {
        if !recordable(url) {
            return;
        }
        let k = key(url);
        let typed = self.typed_next.take().is_some_and(|t| t == k) as u32;
        let now = now();
        match self.index.get(k) {
            Some(&i) => {
                let v = &mut self.history[i];
                v.visits += 1;
                v.typed += typed;
                v.last = now;
            }
            None => {
                if self.history.len() >= HISTORY_MAX {
                    self.evict();
                }
                self.index.insert(k.to_string(), self.history.len());
                self.history.push(Visit { url: k.to_string(), title: clean(title), visits: 1, typed, last: now });
            }
        }
        self.save_history();
    }

    /// The page at `url` has (a new) title.
    pub fn title(&mut self, url: &str, title: &str) {
        let Some(&i) = self.index.get(key(url)) else { return };
        let t = clean(title);
        if self.history[i].title != t {
            self.history[i].title = t;
            self.save_history();
        }
    }

    fn evict(&mut self) {
        let now = now();
        let worst = self.history.iter().enumerate().min_by(|a, b| frecency(a.1, now).total_cmp(&frecency(b.1, now))).map(|(i, _)| i);
        if let Some(i) = worst {
            self.remove_at(i);
        }
    }

    fn remove_at(&mut self, i: usize) {
        let v = self.history.swap_remove(i);
        self.index.remove(&v.url);
        if let Some(moved) = self.history.get(i) {
            self.index.insert(moved.url.clone(), i);
        }
    }

    /// Delete one URL from history. True if it was there.
    pub fn forget(&mut self, url: &str) -> bool {
        let Some(&i) = self.index.get(key(url)) else { return false };
        self.remove_at(i);
        self.save_history();
        true
    }

    pub fn clear_history(&mut self) -> usize {
        let n = self.history.len();
        self.history.clear();
        self.index.clear();
        self.save_history();
        n
    }

    /// Most visited pages for the new tab page, best first, one per site.
    pub fn top_sites(&self, n: usize) -> Vec<&Visit> {
        let now = now();
        let mut v: Vec<(f64, &Visit)> = self.history.iter().filter(|v| v.url.starts_with("http")).map(|v| (frecency(v, now), v)).collect();
        v.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut out: Vec<&Visit> = Vec::with_capacity(n);
        for (_, e) in v {
            if out.len() == n {
                break;
            }
            if !out.iter().any(|o| site(&o.url) == site(&e.url)) {
                out.push(e);
            }
        }
        out
    }

    pub fn bookmarked(&self, url: &str) -> bool {
        self.bookmarks.iter().any(|b| b.url == url)
    }

    /// Add or remove a bookmark; returns whether `url` is bookmarked afterwards.
    pub fn toggle_bookmark(&mut self, url: &str, title: &str) -> bool {
        let on = if let Some(i) = self.bookmarks.iter().position(|b| b.url == url) {
            self.bookmarks.remove(i);
            false
        } else {
            self.bookmarks.push(Bookmark { url: url.to_string(), title: clean(title) });
            true
        };
        self.save_bookmarks();
        on
    }

    pub fn site_zoom(&self, url: &str) -> Option<f32> {
        if self.zoom.is_empty() {
            return None;
        }
        self.zoom.get(site(url)).copied()
    }

    /// Remember the zoom of `url`'s site (None = back to the default).
    pub fn set_site_zoom(&mut self, url: &str, z: Option<f32>) {
        let s = site(url).to_string();
        let changed = match z {
            Some(z) => self.zoom.insert(s, z) != Some(z),
            None => self.zoom.remove(&s).is_some(),
        };
        if changed {
            self.save_zoom();
        }
    }
}
