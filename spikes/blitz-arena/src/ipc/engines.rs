//! Kept engines (tasks/engine-split.md 5): every content binary the broker has run is kept in
//! `<data>/engines/<engine id>/`, so a tab hibernated by an older build revives in the process
//! that build's code expects instead of reloading after an update.
//!
//! The engine id is the content binary's `arena::build_id`, read here from the file without
//! running it: PE TimeDateStamp and SizeOfImage (arena_os/windows.rs `image_stamp`).

use std::path::{Path, PathBuf};

/// How many engines stay in the store (newest by when they were last the current one).
pub const KEEP: usize = 3;

/// The engine id of the binary at `path`, as its process will report it.
#[cfg(windows)]
pub fn file_engine_id(path: &Path) -> Option<u64> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let mut dos = [0u8; 64];
    f.read_exact(&mut dos).ok()?;
    let pe = u32::from_le_bytes(dos[0x3c..0x40].try_into().ok()?) as u64;
    let mut h = [0u8; 24 + 60];
    f.seek(SeekFrom::Start(pe)).ok()?;
    f.read_exact(&mut h).ok()?;
    if &h[0..4] != b"PE\0\0" {
        return None;
    }
    let stamp = u32::from_le_bytes(h[8..12].try_into().ok()?) as u64;
    let size = u32::from_le_bytes(h[24 + 56..24 + 60].try_into().ok()?) as u64;
    Some(stamp << 32 | size)
}

/// ponytail: no store off Windows yet (build ids there come from file metadata, which a copy
/// changes); read the ELF build-id note when Linux ships process mode updates.
#[cfg(not(windows))]
pub fn file_engine_id(_path: &Path) -> Option<u64> {
    None
}

fn dir(store: &Path, id: u64) -> PathBuf {
    store.join(format!("{id:016x}"))
}

/// The kept binary of engine `id`, if the store has it.
pub fn find(store: &Path, id: u64) -> Option<PathBuf> {
    let exe = dir(store, id).join(format!("sarko_content{}", std::env::consts::EXE_SUFFIX));
    exe.exists().then_some(exe)
}

/// Put the content binary `exe` (and its linker map, which SpiderMonkey's statics layout needs)
/// into the store, mark it as the newest and drop engines beyond `KEEP`. Returns its id.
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
    gc(store);
    Some(id)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Keep the `KEEP` engines most recently current; a removal that fails (a process still runs
/// that binary) is retried at the next start.
fn gc(store: &Path) {
    let Ok(rd) = std::fs::read_dir(store) else { return };
    let mut all: Vec<(u64, PathBuf)> = rd
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.len() == 16 && u64::from_str_radix(n, 16).is_ok()))
        .map(|e| (std::fs::read_to_string(e.path().join("last-current")).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0), e.path()))
        .collect();
    all.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, p) in all.into_iter().skip(KEEP) {
        let _ = std::fs::remove_dir_all(p);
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
        assert!(find(&store, id).is_none(), "kept under its own file name, found by the content name");
        assert!(dir(&store, id).join(me.file_name().unwrap()).exists());
        // Older engines beyond KEEP go, newest stay.
        for k in 0..KEEP as u64 + 2 {
            let d = dir(&store, k + 1);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("last-current"), k.to_string()).unwrap();
        }
        gc(&store);
        assert!(dir(&store, id).exists());
        assert_eq!(std::fs::read_dir(&store).unwrap().count(), KEEP);
        let _ = std::fs::remove_dir_all(&store);
    }
}
