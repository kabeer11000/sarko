//! Kept engines (tasks/engine-split.md 5): every content binary the broker has run is kept in
//! `<data>/engines/<engine id>/`, so a tab hibernated by an older build revives in the process
//! that build's code expects instead of reloading after an update.
//!
//! The engine id is the content binary's `arena::build_id`, read from the file without running
//! it (`arena::file_build_id`: the PE link stamp, or the ELF GNU build-id note).

use std::path::{Path, PathBuf};

/// How many engines stay in the store (newest by when they were last the current one).
pub const KEEP: usize = 3;

/// The engine id of the binary at `path`, as its process will report it.
pub fn file_engine_id(path: &Path) -> Option<u64> {
    crate::arena::file_build_id(path)
}

fn dir(store: &Path, id: u64) -> PathBuf {
    store.join(format!("{id:016x}"))
}

/// The kept binary of engine `id`, if the store has it.
pub fn find(store: &Path, id: u64) -> Option<PathBuf> {
    // Kept under its own file name: this exe (`--content`, src/remote.rs) or `sarko_content`.
    let own = std::env::current_exe().ok().and_then(|e| e.file_name().map(|n| n.to_owned()));
    let content = format!("sarko_content{}", std::env::consts::EXE_SUFFIX).into();
    own.into_iter().chain([content]).map(|n| dir(store, id).join(n)).find(|p| p.exists())
}

/// Put the content binary `exe` (and its linker map, which SpiderMonkey's statics layout needs)
/// into the store and mark it as the newest. Returns its id. (`gc` runs at session save, when
/// the engines that snapshots still need are known.)
/// A hard link where the volume allows, else a copy (once per build).
pub fn keep(exe: &Path, store: &Path) -> Option<u64> {
    let id = file_engine_id(exe)?;
    let d = dir(store, id);
    let name = exe.file_name()?;
    if !d.join(name).exists() {
        let tmp = store.join(format!("tmp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).ok()?;
        for src in [exe.to_path_buf(), exe.with_extension("map")] {
            if let Some(n) = src.file_name() {
                if src.exists() && std::fs::hard_link(&src, tmp.join(n)).is_err() && std::fs::copy(&src, tmp.join(n)).is_err() {
                    let _ = std::fs::remove_dir_all(&tmp);
                    return None;
                }
            }
        }
        if std::fs::rename(&tmp, &d).is_err() {
            let _ = std::fs::remove_dir_all(&tmp); // another broker kept it first
        }
    }
    let _ = std::fs::write(d.join("last-current"), now_secs().to_string());
    Some(id)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Keep the `KEEP` engines most recently current and every engine in `needed` (snapshots
/// waiting to revive in it); a removal that fails (a process still runs that binary) is
/// retried at the next save.
pub fn gc(store: &Path, needed: &[u64]) {
    let Ok(rd) = std::fs::read_dir(store) else { return };
    let mut all: Vec<(u64, PathBuf)> = rd
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.len() == 16 && u64::from_str_radix(n, 16).is_ok()))
        .map(|e| (std::fs::read_to_string(e.path().join("last-current")).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0), e.path()))
        .collect();
    all.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, p) in all.into_iter().skip(KEEP) {
        let id = p.file_name().and_then(|n| n.to_str()).and_then(|n| u64::from_str_radix(n, 16).ok());
        if !id.is_some_and(|id| needed.contains(&id)) {
            let _ = std::fs::remove_dir_all(p);
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn keep_find_gc() {
        let store = std::env::temp_dir().join(format!("sarko-engines-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&store);
        let me = std::env::current_exe().unwrap();
        let id = keep(&me, &store).unwrap();
        assert_eq!(Some(id), file_engine_id(&me));
        assert_eq!(find(&store, id), Some(dir(&store, id).join(me.file_name().unwrap())));
        // Older engines beyond KEEP go, newest stay, and so does one a snapshot still needs.
        for k in 0..KEEP as u64 + 2 {
            let d = dir(&store, k + 1);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("last-current"), k.to_string()).unwrap();
        }
        gc(&store, &[1]);
        assert!(dir(&store, id).exists() && dir(&store, 1).exists());
        assert_eq!(std::fs::read_dir(&store).unwrap().count(), KEEP + 1);
        gc(&store, &[]);
        assert!(!dir(&store, 1).exists());
        assert_eq!(std::fs::read_dir(&store).unwrap().count(), KEEP);
        let _ = std::fs::remove_dir_all(&store);
    }
}
