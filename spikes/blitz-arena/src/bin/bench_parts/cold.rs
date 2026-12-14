//! Cold revive for the hibernation suite (`bench --only hib --cold`): a fresh child process
//! revives a snapshot whose pages were evicted from the OS file cache, next to a child that
//! revives it from the cache (warm). Method and numbers: tasks/snapshot-perf.md, "Cold revive".

use super::*;
use std::fmt::Write as _;

/// Drop `path`'s pages from the OS file cache, this file only (the system standby list and
/// other files stay). Opening a file without buffering makes the file system flush and purge
/// its cached data section when no cached handle is open and no view maps it (FastFAT
/// FatOpenExistingFcb; NTFS and exFAT behave alike, proven per run by `read_ms`), so every
/// handle and view must be closed first (`Hibernated::close_file`, child processes exited).
#[cfg(windows)]
pub fn evict(path: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_NO_BUFFERING;
    std::fs::OpenOptions::new().read(true).custom_flags(FILE_FLAG_NO_BUFFERING).open(path).map(drop)
}

/// Linux: drop the file's clean pages from the page cache (all handles and views closed first,
/// as on Windows: mapped pages stay).
#[cfg(unix)]
pub fn evict(path: &Path) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let f = std::fs::File::open(path)?;
    // Safety: advice on our own descriptor.
    match unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) } {
        0 => Ok(()),
        e => Err(std::io::Error::from_raw_os_error(e)),
    }
}

/// Time to read the whole file through the cache: a memory copy when cached (~1 ms per
/// 10-30 MB), disk speed when evicted (HDD ~100-200 MB/s). The proof that `evict` worked.
pub fn read_ms(path: &Path) -> f64 {
    let t = Instant::now();
    let _ = std::fs::read(path);
    ms(t)
}

/// One JS turn in the revived tab (a DOM-wide query, so it touches the page's JS and DOM
/// state as an event handler would). None when the page has no JS context.
pub fn js_turn(app: &App) -> Option<f64> {
    let tab = &app.tabs[0];
    let (Some(a), Some(r)) = (tab.arena(), tab.root()) else { return None };
    if !r.js.has_ctx() {
        return None;
    }
    let ctx = r.js.ctx as *mut blitz_arena::js::Context;
    let t = Instant::now();
    a.enter(|| blitz_arena::js::eval(ctx, "document.querySelectorAll('*').length", "bench-cold"));
    Some(ms(t))
}

const CHILD_KEYS: [&str; 7] = ["open_ms", "revive_ms", "wake_ms", "first_paint_ms", "js_turn_ms", "interactive_ms", "boot_ms"];

fn medians(children: &[Value]) -> Value {
    let mut m = json!({});
    for k in CHILD_KEYS {
        let v: Vec<f64> = children.iter().filter_map(|c| c[k].as_f64()).collect();
        m[k] = r2(median(&v));
    }
    m["pixels_equal"] = json!(children.iter().all(|c| c["pixels_equal"] == json!(true)));
    if let Some(e) = children.iter().find_map(|c| c.get("error")) {
        m["error"] = e.clone();
    }
    m
}

/// `iters` rounds of: hibernate tab 0 into `dir`, close every handle, revive in a fresh child
/// (warm), evict, prove it with a timed read, evict again, revive in a fresh child (cold),
/// revive and paint here again for the next round.
pub fn measure(app: &mut App, profile: &Path, dir: &Path, px0: &[u32], iters: usize) -> Result<Value, String> {
    app.dir = dir.to_path_buf();
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let (mut warm, mut cold, mut rw, mut rc, mut size, mut buf) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), 0u64, Vec::new());
    for _ in 0..iters {
        sleep_tab(app, 0, Duration::from_secs(10))?;
        let slot = asleep_slot(app, 0).ok_or("not asleep")?;
        if let State::Asleep(h) = &mut app.tabs[0].state {
            h.close_file();
        }
        let path = app.snap_path(slot);
        size = std::fs::metadata(&path).map_or(0, |m| m.len());
        write_pixels(&dir.join("expect.px"), px0);
        let args = ["--child-revive".to_string(), profile.display().to_string(), dir.display().to_string(), slot.to_string()];
        warm.push(spawn_child(&args).0);
        // The first read after a write is slow for another reason (on-access antivirus scan,
        // 7-400 ms here); the second is the cached reference.
        read_ms(&path);
        rw.push(read_ms(&path));
        evict(&path).map_err(|e| format!("evict: {e}"))?;
        rc.push(read_ms(&path));
        evict(&path).map_err(|e| format!("evict: {e}"))?;
        cold.push(spawn_child(&args).0);
        app.wake(0)?;
        frame(app, &mut buf); // as a browser does: the hot list then holds the painted pages
    }
    let mb = size as f64 / MIB;
    Ok(json!({
        "snapshot_mb": r2(mb), "read_warm_ms": r2(median(&rw)), "read_cold_ms": r2(median(&rc)),
        "read_cold_mb_s": r2(mb * 1000.0 / median(&rc)), "warm": medians(&warm), "cold": medians(&cold),
        "runs": { "read_warm_ms": rw, "read_cold_ms": rc, "warm": warm, "cold": cold },
    }))
}

/// Markdown table of the cold rows of a hibernation report.
pub fn markdown(s: &mut String, h: &Value) {
    let rows: Vec<(&Value, &Value)> = h["pages"].as_array().into_iter().flatten().flat_map(|p| p["disks"].as_array().into_iter().flatten().filter(|d| d["cold"].is_object()).map(move |d| (p, d))).collect();
    if rows.is_empty() {
        return;
    }
    let _ = writeln!(s, "Cold revive (fresh child; snapshot evicted from the file cache; warm -> cold, medians):\n\n| page | disk | snapshot MB | file read warm -> cold (MB/s) | open | revive | wake (revive + hooks) | 1st paint | JS turn | open to interactive | pixels | child boot |\n|---|---|---|---|---|---|---|---|---|---|---|---|");
    for (p, d) in rows {
        let c = &d["cold"];
        let (w, k) = (&c["warm"], &c["cold"]);
        let pair = |key: &str| format!("{} -> {}", f(&w[key]), f(&k[key]));
        let err = k.get("error").map(|e| format!(" ({})", f(e))).unwrap_or_default();
        let _ = writeln!(
            s,
            "| {} | {} | {} | {} -> {} ({}) | {} | {} | {} | {} | {} | {} | {} | {}{err} |",
            f(&p["name"]), f(&d["name"]), f(&c["snapshot_mb"]), f(&c["read_warm_ms"]), f(&c["read_cold_ms"]), f(&c["read_cold_mb_s"]),
            pair("open_ms"), pair("revive_ms"), pair("wake_ms"), pair("first_paint_ms"), pair("js_turn_ms"), pair("interactive_ms"),
            format!("{} {}", f(&w["pixels_equal"]), f(&k["pixels_equal"])), pair("boot_ms")
        );
    }
    let _ = writeln!(s);
}
