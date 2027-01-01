//! Views saved across host restarts (protocol v3 `restore_key`). At exit a keyed view is
//! hibernated (durably), its snapshot renamed `view-<key>.snap` and its host-side state
//! written to `view-<key>.json`; the next host on the profile claims those snapshots' arena
//! slots at startup and `create_view {restore_key}` adopts one. The tab keeps its id (the
//! document's network provider and forms state hold it inside the arena), so ids of saved
//! tabs are reserved before any new tab is made. Same exe + same profile folder = same hash
//! seed and statics; a snapshot from another build fails the statics check and the view
//! reloads its URL instead.

use super::protocol::Rect;
use super::{hooks, Host, View};
use crate::api::Life;
use crate::arena::Hibernated;
use crate::engine::{App, State, Tab};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Host-side state of a saved view (everything that lives outside its arena).
#[derive(Serialize, Deserialize, Default)]
pub struct Meta {
    pub tab: u64,
    pub history: Vec<String>,
    pub hist: usize,
    pub title: String,
    pub zoom: f32,
    pub dark: bool,
    pub pinned: bool,
    pub preload: Option<String>,
    pub trusted: bool,
    pub user_agent: Option<String>,
    pub languages: Option<Vec<String>>,
    pub javascript: Option<bool>,
    pub images: Option<bool>,
    pub popups: Option<bool>,
}

pub struct Saved {
    pub meta: Meta,
    /// The snapshot's arena slot, claimed at startup (None: the view reloads its URL).
    snap: Option<Hibernated>,
}

pub fn valid_key(k: &str) -> bool {
    !k.is_empty() && k.len() <= 64 && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub(crate) fn files(dir: &Path, key: &str) -> (PathBuf, PathBuf) {
    (dir.join(format!("view-{key}.json")), dir.join(format!("view-{key}.snap")))
}

/// The page-channel nonce of this profile (hooks.rs), made once and kept in the folder:
/// pages revived from snapshots carry it in their JS context.
pub fn profile_nonce(dir: &Path) -> String {
    let path = dir.join("embed.key");
    if let Some(k) = std::fs::read_to_string(&path).ok().map(|s| s.trim().to_string()).filter(|s| s.len() == 32) {
        return k;
    }
    // Two independently keyed SipHashes (std seeds them from the OS RNG).
    let r = || std::collections::hash_map::RandomState::new().build_hasher().finish();
    let k = format!("{:016x}{:016x}", r(), r() ^ std::process::id() as u64);
    let _ = std::fs::write(&path, &k);
    k
}

/// Startup: read every saved view, claim its snapshot's slot, reserve its tab id.
pub fn claim_saved(dir: &Path, app: &mut App) -> HashMap<String, Saved> {
    let mut out = HashMap::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(key) = name.strip_prefix("view-").and_then(|n| n.strip_suffix(".json")).filter(|k| valid_key(k)) else { continue };
        let Some(meta) = std::fs::read(e.path()).ok().and_then(|b| serde_json::from_slice::<Meta>(&b).ok()).filter(|m| !m.history.is_empty()) else { continue };
        let snap = Hibernated::open(&files(dir, key).1).ok();
        app.next_tab = app.next_tab.max(meta.tab + 1);
        out.insert(key.to_string(), Saved { meta, snap });
    }
    out
}

/// Push the tab saved under `key` into `app`: same id, history and title, its snapshot moved
/// back to its slot file. Second value: the tab is asleep (else it must load its URL).
pub(crate) fn adopt_tab(app: &mut App, dir: &Path, key: &str, saved: Saved) -> (Meta, bool) {
    let Saved { meta, snap } = saved;
    let (json_path, snap_path) = files(dir, key);
    let state = match snap {
        Some(h) => {
            let slot_path = app.snap_path(h.slot());
            match std::fs::rename(&snap_path, &slot_path) {
                Ok(()) => State::Asleep(h),
                Err(_) => State::Blank,
            }
        }
        None => State::Blank,
    };
    let _ = std::fs::remove_file(&json_path);
    let hist = meta.hist.min(meta.history.len() - 1);
    let asleep = matches!(state, State::Asleep(_));
    app.tabs.push(Tab {
        id: meta.tab,
        state,
        title: meta.title.clone(),
        history: meta.history.clone(),
        hist,
        doc_req: None,
        pending: 0,
        note: String::new(),
        last_active: Instant::now(),
        load: Default::default(),
    });
    (meta, asleep)
}

/// Exit: hibernate tab `i` durably and move its snapshot under `key` for the next process
/// (a tab still loading keeps only its URL and history). Returns the tab's part of the meta;
/// the caller adds its own settings and writes it with `write_meta`.
pub(crate) fn save_tab(app: &mut App, dir: &Path, key: &str, i: usize) -> Meta {
    app.exiting = true; // durable snapshots
    if app.life(i) == Life::Live {
        let _ = app.sleep(i);
    }
    let snap_path = files(dir, key).1;
    let _ = std::fs::remove_file(&snap_path);
    // Close the snapshot (its file handle) before renaming; the tab keeps no state, so
    // dropping it later deletes nothing.
    if let State::Asleep(h) = std::mem::replace(&mut app.tabs[i].state, State::Blank) {
        let src = app.snap_path(h.slot());
        // The next process reads it: a background write must finish before this one exits.
        let written = h.wait_written();
        drop(h);
        // A failed write can leave the previous snapshot in place: keeping it would show the
        // next process an old page. Without one the tab loads its URL.
        let _ = match written {
            Ok(()) => std::fs::rename(&src, &snap_path),
            Err(e) => {
                log::warn!("tab snapshot not saved: {e}");
                std::fs::remove_file(&src)
            }
        };
    }
    let tab = &app.tabs[i];
    Meta { tab: tab.id, history: tab.history.clone(), hist: tab.hist, title: tab.title.clone(), ..Default::default() }
}

pub(crate) fn write_meta(dir: &Path, key: &str, meta: &Meta) {
    if let Ok(b) = serde_json::to_vec(meta) {
        let _ = std::fs::write(files(dir, key).0, b);
    }
}

/// Take the profile folder `dir` (created if missing) for this process: snapshots and saved
/// views live there, so two processes on it would overwrite each other's. Held while the
/// returned file is open. Snapshots named by slot belong to tabs of a process that is gone
/// (saved tabs are renamed to their key at exit) and are deleted.
pub(crate) fn lock_profile(dir: &Path) -> Result<std::fs::File, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut o, 0);
    let in_use = || format!("{} is in use by another sarko process", dir.display());
    let lock = o.open(dir.join("host.lock")).map_err(|_| in_use())?;
    #[cfg(not(windows))]
    lock.try_lock().map_err(|_| in_use())?;
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("slot-") && name.ends_with(".snap") {
            let _ = std::fs::remove_file(e.path());
        }
    }
    Ok(lock)
}

impl Host {
    /// Create view `id` from the view saved under `key`, if there is one: its tab (same id,
    /// history and snapshot) and host-side settings. A visible view is revived at once; a
    /// hidden one stays on disk until shown.
    pub(super) fn restore_view(&mut self, key: &str, id: &str, hwnd: super::win::Hwnd, rect: Rect, scale: Option<f32>, visible: bool) -> Option<usize> {
        let saved = self.saved.remove(key)?;
        let (meta, asleep) = adopt_tab(&mut self.eng.app, &self.dir, key, saved);
        let blank = !asleep;
        let tab = meta.tab;
        hooks::set_cfg(tab, |c| {
            c.preload = meta.preload.clone();
            c.trusted = meta.trusted;
            c.user_agent = meta.user_agent.clone();
            c.languages = meta.languages.clone();
        });
        {
            let mut h = self.net.headers.write().unwrap();
            let e = h.entry(tab).or_default();
            e.user_agent = meta.user_agent.clone();
            e.images = meta.images;
            if let Some(l) = &meta.languages {
                e.extra.insert("accept-language".into(), l.join(","));
            }
        }
        {
            let mut p = self.policy.lock().unwrap();
            if let Some(j) = meta.javascript {
                p.javascript.insert(tab, j);
            }
            if let Some(j) = meta.popups {
                p.popups.insert(tab, j);
            }
        }
        let mut view = View::new(id.to_string(), tab, hwnd, rect, scale, visible);
        view.zoom = meta.zoom;
        view.dark = meta.dark;
        view.pinned = meta.pinned;
        view.restore_key = Some(key.to_string());
        let g = view.geometry();
        self.eng.set_geometry(tab, &g);
        self.views.push(view);
        let v = self.views.len() - 1;
        let i = self.eng.app.tabs.len() - 1;
        if blank {
            let url = self.eng.app.tab_info(i).map_or_else(String::new, |t| t.url.to_string());
            self.load(i, url, false);
        } else if visible {
            let _ = self.revive(v);
        }
        Some(v)
    }

    /// Exit: hibernate every keyed view durably and keep its snapshot and state for the next
    /// host. A view still loading is saved as its URL and history only.
    pub(super) fn save_views(&mut self) {
        for v in 0..self.views.len() {
            let Some(key) = self.views[v].restore_key.clone() else { continue };
            let Some(i) = self.eng.tab_index(self.views[v].tab) else { continue };
            let base = save_tab(&mut self.eng.app, &self.dir, &key, i);
            let cfg = hooks::cfg(base.tab);
            let (images, js, popups) = {
                let p = self.policy.lock().unwrap();
                (self.net.headers.read().unwrap().get(&base.tab).and_then(|h| h.images), p.javascript.get(&base.tab).copied(), p.popups.get(&base.tab).copied())
            };
            let view = &self.views[v];
            let meta = Meta {
                zoom: view.zoom,
                dark: view.dark,
                pinned: view.pinned,
                preload: cfg.preload,
                trusted: cfg.trusted,
                user_agent: cfg.user_agent,
                languages: cfg.languages,
                javascript: js,
                images,
                popups,
                ..base
            };
            write_meta(&self.dir, &key, &meta);
        }
    }

    /// A keyed view was closed by the embedder: it is not restored.
    pub(super) fn discard_saved(&mut self, key: &str) -> bool {
        let (j, s) = files(&self.dir, key);
        let had = self.saved.remove(key).is_some() | std::fs::remove_file(&j).is_ok();
        let _ = std::fs::remove_file(&s);
        had
    }

    pub(super) fn saved_views(&self) -> Value {
        let list: Vec<Value> = self.saved.iter().map(|(k, s)| json!({ "key": k, "url": s.meta.history[s.meta.hist.min(s.meta.history.len() - 1)], "title": s.meta.title, "snapshot": s.snap.is_some() })).collect();
        json!({ "views": list })
    }

}
