//! Downloads: what the shell's download handler (forms/nav.rs `save_download`, on a fetch
//! thread) is saving and has saved, for the chrome's toolbar button and
//! `sarko://downloads`. A
//! process-global list on the system heap (never in an arena; nothing in an arena depends on
//! it), kept in `downloads.tsv` in the profile. ponytail: no pause or resume.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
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
    /// Set by the Cancel button; the saving thread polls it between chunks.
    pub cancel: Arc<AtomicBool>,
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

/// Where the list is kept; None (tests, embedders) keeps it in memory only.
static FILE: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Read the profile's list and keep it there from now on. A download that was running when
/// the browser closed did not finish.
pub fn load(dir: &Path) {
    let file = dir.join("downloads.tsv");
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    with(|l| {
        l.retain(|d| d.state == DlState::Running);
        for line in text.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            let [state, received, url, path] = f[..] else { continue };
            let path = PathBuf::from(path);
            let state = match state {
                "done" => DlState::Done,
                "running" => DlState::Failed("interrupted".into()),
                e => DlState::Failed(e.into()),
            };
            let (id, received) = (l.last().map_or(1, |d| d.id + 1), received.parse().unwrap_or(0));
            l.push(Download { id, name: file_name(&path), path, url: url.into(), received, total: None, state, cancel: Arc::default() });
        }
    });
    *FILE.lock().unwrap_or_else(|e| e.into_inner()) = Some(file);
    CHANGED.store(true, Relaxed);
}

fn save() {
    crate::arena::outside(|| {
        let Some(file) = FILE.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return };
        let clean = |s: &str| s.replace(['\t', '\r', '\n'], " ");
        let out: String = list()
            .iter()
            .map(|d| {
                let state = match &d.state {
                    DlState::Running => "running".to_string(),
                    DlState::Done => "done".to_string(),
                    DlState::Failed(e) => clean(e),
                };
                format!("{state}\t{}\t{}\t{}\n", d.received, clean(&d.url), d.path.display())
            })
            .collect();
        if let Err(e) = std::fs::write(&file, out) {
            eprintln!("downloads: {}: {e}", file.display());
        }
    });
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// Stop a running download; its partial file is removed by the saving thread.
pub fn cancel(id: u32) {
    with(|l| {
        if let Some(d) = l.iter_mut().find(|d| d.id == id && d.state == DlState::Running) {
            d.cancel.store(true, Relaxed);
            d.state = DlState::Failed("cancelled".into());
        }
    });
    CHANGED.store(true, Relaxed);
    save();
}

/// A download starts saving to `path`.
pub fn begin(url: &str, path: &Path, total: Option<u64>) -> u32 {
    let name = file_name(path);
    let id = with(|l| {
        let id = l.last().map_or(1, |d| d.id + 1);
        l.push(Download { id, name, path: path.to_path_buf(), url: url.to_string(), received: 0, total, state: DlState::Running, cancel: Arc::default() });
        id
    });
    RUNNING.fetch_add(1, Relaxed);
    CHANGED.store(true, Relaxed);
    save();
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
    save();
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
    save();
}

pub fn take_changed() -> bool {
    CHANGED.swap(false, Relaxed)
}

/// Open a downloaded file with its default program. Programs and scripts are only shown in
/// their folder: one click on a download list must not run what a site sent.
pub fn open(path: &Path) {
    const RUNS: &[&str] = &["exe", "msi", "msix", "appx", "bat", "cmd", "com", "scr", "pif", "cpl", "ps1", "vbs", "vbe", "js", "jse", "wsf", "wsh", "hta", "jar", "lnk", "url", "reg", "inf", "chm", "sh", "desktop", "app"];
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if ext.is_empty() || RUNS.contains(&ext.as_str()) {
        return show_in_folder(path);
    }
    let program = if cfg!(windows) { "explorer" } else if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let _ = std::process::Command::new(program).arg(path).spawn();
}

/// Open the file manager with the file selected.
pub fn show_in_folder(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // explorer parses its own command line: only the path is quoted.
        let _ = std::process::Command::new("explorer").raw_arg(format!("/select,\"{}\"", path.display())).spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open").arg(path.parent().unwrap_or(path)).spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_survives_a_restart_and_cancel_sticks() {
        let dir = std::env::temp_dir().join(format!("sarko-dl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        load(&dir);
        let done = begin("https://a/x.zip", &dir.join("x.zip"), Some(3));
        progress(done, 3);
        end(done, &Ok(dir.join("x.zip")));
        let stopped = begin("https://a/y.zip", &dir.join("y.zip"), None);
        cancel(stopped);
        assert!(get(stopped).unwrap().cancel.load(Relaxed));
        end(stopped, &Err("cancelled".into()));
        begin("https://a/z.zip", &dir.join("z.zip"), None); // still running at "exit"
        with(|l| l.clear());
        load(&dir);
        let states: Vec<_> = list().into_iter().map(|d| (d.name, d.state)).collect();
        let failed = |e: &str| DlState::Failed(e.into());
        assert_eq!(states, [("x.zip".into(), DlState::Done), ("y.zip".into(), failed("cancelled")), ("z.zip".into(), failed("interrupted"))]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
