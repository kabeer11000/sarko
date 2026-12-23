//! Downloads of this session: what the shell's download handler (forms/nav.rs
//! `save_download`, on a fetch thread) is saving and has saved, for the toolbar button and
//! `sarko://downloads`. A process-global list on the system heap (never in an arena; nothing
//! in an arena depends on it). ponytail: not persisted across restarts, no pause/cancel.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

#[derive(Clone, Debug, PartialEq)]
pub enum DlState {
    Running,
    Done,
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct Download {
    pub id: u32,
    pub name: String,
    pub path: PathBuf,
    pub url: String,
    pub received: u64,
    pub total: Option<u64>,
    pub state: DlState,
}

static LIST: Mutex<Vec<Download>> = Mutex::new(Vec::new());
/// Set on every change; the chrome repaints (and refreshes sarko://downloads) when it sees it.
static CHANGED: AtomicBool = AtomicBool::new(false);
/// Downloads still saving (the browser loop polls while any is: `App::polling`, per frame).
static RUNNING: AtomicUsize = AtomicUsize::new(0);

pub fn running() -> bool {
    RUNNING.load(Relaxed) > 0
}

fn with<R>(f: impl FnOnce(&mut Vec<Download>) -> R) -> R {
    // Fetch threads and the main thread outside arenas: the list stays on the system heap.
    crate::arena::outside(|| f(&mut LIST.lock().unwrap_or_else(|e| e.into_inner())))
}

/// A download starts saving to `path`.
pub fn begin(url: &str, path: &Path, total: Option<u64>) -> u32 {
    let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
    let id = with(|l| {
        let id = l.last().map_or(1, |d| d.id + 1);
        l.push(Download { id, name, path: path.to_path_buf(), url: url.to_string(), received: 0, total, state: DlState::Running });
        id
    });
    RUNNING.fetch_add(1, Relaxed);
    CHANGED.store(true, Relaxed);
    id
}

pub fn progress(id: u32, received: u64) {
    with(|l| {
        if let Some(d) = l.iter_mut().find(|d| d.id == id) {
            d.received = received;
        }
    });
    CHANGED.store(true, Relaxed);
}

pub fn end(id: u32, res: &Result<PathBuf, String>) {
    RUNNING.fetch_sub(1, Relaxed);
    with(|l| {
        if let Some(d) = l.iter_mut().find(|d| d.id == id) {
            d.state = match res {
                Ok(_) => DlState::Done,
                Err(e) => DlState::Failed(e.clone()),
            };
        }
    });
    CHANGED.store(true, Relaxed);
}

pub fn list() -> Vec<Download> {
    with(|l| l.clone())
}

pub fn get(id: u32) -> Option<Download> {
    with(|l| l.iter().find(|d| d.id == id).cloned())
}

/// (any download listed, running count, overall progress 0..1 of the running ones if known).
pub fn summary() -> (bool, usize, Option<f64>) {
    with(|l| {
        let running: Vec<&Download> = l.iter().filter(|d| d.state == DlState::Running).collect();
        let (got, total) = running.iter().fold((0u64, 0u64), |(g, t), d| (g + d.received, t + d.total.unwrap_or(0)));
        let known = running.iter().all(|d| d.total.is_some()) && total > 0;
        (!l.is_empty(), running.len(), known.then(|| got as f64 / total as f64))
    })
}

pub fn clear_finished() {
    with(|l| l.retain(|d| d.state == DlState::Running));
    CHANGED.store(true, Relaxed);
}

pub fn take_changed() -> bool {
    CHANGED.swap(false, Relaxed)
}

/// Open Explorer with the file selected.
pub fn show_in_folder(path: &Path) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer").arg(format!("/select,{}", path.display())).spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open").arg(path.parent().unwrap_or(path)).spawn();
    }
}
