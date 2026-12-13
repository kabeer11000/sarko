//! sarko benchmark suite: hibernation, memory, load/render, JS speed, idle CPU, first load.
//!
//!   cargo build -p blitz-arena --release --bin bench
//!   target/release/bench [--quick] [--edge|--no-edge] [--no-net] [--only hib,mem,load,js,first]
//!   target/release/bench --compare <old.json> [<new.json>]   (default new: latest report)
//!
//! Writes .verify/bench/<UTC timestamp>/report.{md,json}. Methodology: tasks/bench.md.
//! Child modes (spawned by the suite itself): --child-revive, --child-mem, --child-firstload.

#[path = "bench_parts/firstload.rs"]
mod firstload;

use blitz_arena::arena::{self, Arena, Hibernated};
use blitz_arena::common;
use blitz_arena::engine::*;
use blitz_arena::net;
use blitz_arena::render::{Renderer, Want};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::WindowsProgramming::QueryProcessCycleTime;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

#[global_allocator]
static GLOBAL: arena::Router = arena::Router;

const W: usize = 1100;
const H: usize = 800 + CHROME_H;
/// Tab mix for the memory / idle-CPU suites. Tab 0 (static) is the visible one.
const MIX: [&str; 5] = ["simple.html", "timers.html", "article.html", "cards.html", "table.html"];
const FIXTURES: [&str; 5] = ["simple.html", "article.html", "cards.html", "table.html", "timers.html"];
const MIB: f64 = 1048576.0;

// ------------------------------------------------------------------------------- setup

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf()
}

fn bench_dir() -> PathBuf {
    repo().join(".verify").join("bench")
}

fn fixture(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("bench").join(name);
    format!("file:///{}", p.display().to_string().replace('\\', "/"))
}

/// Same process setup as browser.rs selftest: per-arena atoms, pinned hash seed, font pack,
/// statics prewarmed and sealed in slot 0, chrome arena in slot 1. Once per process.
fn boot(profile: &Path) -> (App, Arena) {
    string_cache::set_dynamic_set_locator(atom_locator);
    std::fs::create_dir_all(profile).unwrap();
    assert!(foldhash::set_global_seed(profile_seed(profile)), "hash seed already set");
    let files = common::pack::map();
    let statics = prewarm(&files);
    let statics_fp = statics.used();
    let chrome = Arena::create().expect("chrome arena");
    let app = App {
        tabs: Vec::new(),
        active: 0,
        next_tab: 1,
        next_req: 1,
        fetcher: net::Fetcher::new(),
        handlers: HashMap::new(),
        doc_reqs: HashMap::new(),
        script_reqs: HashMap::new(),
        js_fetch_reqs: HashMap::new(),
        js_enabled: true,
        renderer: None,
        files,
        statics_fp,
        chrome: Some(chrome),
        chrome_buf: Vec::new(),
        chrome_dirty: true,
        content_dirty: true,
        edit: None,
        w: W,
        h: H,
        hover: None,
        status: String::new(),
        exiting: false,
        shell: Default::default(),
        idle_after: Duration::from_secs(3600),
        dir: profile.to_path_buf(),
    };
    (app, statics)
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

fn median(v: &[f64]) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    s[s.len() / 2]
}

fn p90(v: &[f64]) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    s[((s.len() as f64 * 0.9) as usize).min(s.len() - 1)]
}

fn r2(x: f64) -> Value {
    if x.is_finite() { json!((x * 100.0).round() / 100.0) } else { Value::Null }
}

fn idle(app: &App) -> bool {
    QUEUE.lock().unwrap().is_empty() && app.tabs.iter().all(|t| t.doc_req.is_none() && t.pending == 0 && !t.root().is_some_and(|r| r.js.busy()))
}

/// Pump network and timers until every tab has loaded (true) or `cap` passes (false).
fn wait_idle(app: &mut App, cap: Duration) -> bool {
    let t0 = Instant::now();
    loop {
        app.pump_network();
        app.tick_js();
        if idle(app) {
            return true;
        }
        if t0.elapsed() > cap {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// app.sleep, retried while the tab still has requests in flight.
fn sleep_tab(app: &mut App, i: usize, cap: Duration) -> Result<(f64, usize), String> {
    let t0 = Instant::now();
    loop {
        match app.sleep(i) {
            Err(e) if e.contains("loading") && t0.elapsed() < cap => {
                app.pump_network();
                app.tick_js();
                std::thread::sleep(Duration::from_millis(10));
            }
            r => return r,
        }
    }
}

fn close_all(app: &mut App) {
    let ids: Vec<u64> = app.tabs.iter().map(|t| t.id).collect();
    for id in ids {
        app.forget_handlers(id);
    }
    app.tabs.clear();
}

fn rm_snaps(dir: &Path) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if n == "expect.px" || (n.starts_with("slot-") && (n.ends_with(".snap") || n.ends_with(".tmp"))) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

fn asleep_slot(app: &App, i: usize) -> Option<usize> {
    match &app.tabs[i].state {
        State::Asleep(h) => Some(h.slot()),
        _ => None,
    }
}

/// Render the active tab through app.renderer and present. Returns (ms, hash of the
/// content area) ; the hash is None for GpuNoReadback.
fn frame(app: &mut App, buf: &mut Vec<u32>) -> (f64, Option<u64>) {
    use std::hash::{Hash, Hasher};
    buf.resize(app.w * app.h, 0);
    app.content_dirty = true;
    let t = Instant::now();
    app.render_content(buf);
    let w = app.w;
    let px = app.renderer.as_mut().expect("renderer").present();
    let elapsed = ms(t);
    let hash = px.map(|f| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        f[CHROME_H * w..].hash(&mut h);
        h.finish()
    });
    app.content_dirty = false;
    (elapsed, hash)
}

/// Load, paint and close one throwaway page (the start page), so one-time renderer and font
/// initialisation is not charged to the first measured page.
fn warm_up(app: &mut App, buf: &mut Vec<u32>) {
    app.new_tab(HOME);
    app.active = 0;
    wait_idle(app, Duration::from_secs(5));
    frame(app, buf);
    close_all(app);
}

/// Content-area pixels of the last presented frame (CPU / readback renderers).
fn content_pixels(app: &mut App) -> Vec<u32> {
    let w = app.w;
    app.renderer.as_mut().and_then(|r| r.present()).map_or(Vec::new(), |f| f[CHROME_H * w..].to_vec())
}

/// (pixels that differ, largest channel difference).
fn pixel_diff(a: &[u32], b: &[u32]) -> (usize, u32) {
    let ch = |p: u32, s: u32| (p >> s) & 0xff;
    a.iter().zip(b).filter(|(x, y)| x != y).fold((a.len().abs_diff(b.len()), 0), |(n, m), (&x, &y)| {
        let d = [0, 8, 16].iter().map(|&s| ch(x, s).abs_diff(ch(y, s))).max().unwrap();
        (n + 1, m.max(d))
    })
}

fn write_pixels(path: &Path, px: &[u32]) {
    let bytes: Vec<u8> = px.iter().flat_map(|p| p.to_le_bytes()).collect();
    std::fs::write(path, bytes).unwrap();
}

fn read_pixels(path: &Path) -> Vec<u32> {
    std::fs::read(path).unwrap_or_default().chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
}

// --------------------------------------------------------------------- process metrics

/// (private bytes, working set) of a process.
fn proc_mem(h: HANDLE) -> (usize, usize) {
    let mut c = PROCESS_MEMORY_COUNTERS_EX { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
    let ok = unsafe { K32GetProcessMemoryInfo(h, &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, c.cb) };
    if ok == 0 { (0, 0) } else { (c.PrivateUsage, c.WorkingSetSize) }
}

fn cycles(h: HANDLE) -> u64 {
    let mut c = 0u64;
    unsafe { QueryProcessCycleTime(h, &mut c) };
    c
}

/// CPU time of a process in ms. GetProcessTimes only moves in 15.6 ms ticks (useless for a
/// mostly idle process over a few seconds), so this counts CPU cycles (QueryProcessCycleTime,
/// constant-rate reference cycles) and converts with a rate measured once by busy-spinning.
fn proc_cpu(h: HANDLE) -> f64 {
    static PER_MS: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    let per_ms = *PER_MS.get_or_init(|| {
        let me = unsafe { GetCurrentProcess() };
        let (c0, t0) = (cycles(me), Instant::now());
        while t0.elapsed() < Duration::from_millis(100) {
            std::hint::spin_loop();
        }
        (cycles(me) - c0) as f64 / ms(t0)
    });
    cycles(h) as f64 / per_ms
}

fn self_mem() -> (usize, usize) {
    proc_mem(unsafe { GetCurrentProcess() })
}

fn self_cpu() -> f64 {
    proc_cpu(unsafe { GetCurrentProcess() })
}

/// `root` and all its descendants (by parent pid).
fn process_tree(root: u32) -> Vec<u32> {
    let mut all = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut e) != 0 {
            loop {
                all.push((e.th32ProcessID, e.th32ParentProcessID));
                if Process32NextW(snap, &mut e) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
    let mut tree = vec![root];
    let mut i = 0;
    while i < tree.len() {
        let p = tree[i];
        tree.extend(all.iter().filter(|(c, pp)| *pp == p && *c != p).map(|(c, _)| *c));
        i += 1;
    }
    tree
}

/// Sum of (private, working set, cpu ms) over a process tree.
fn tree_stats(root: u32) -> (usize, usize, f64, usize) {
    let pids = process_tree(root);
    let (mut p, mut w, mut c) = (0, 0, 0.0);
    for &pid in &pids {
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() {
            continue;
        }
        let (pp, ww) = proc_mem(h);
        p += pp;
        w += ww;
        c += proc_cpu(h);
        unsafe { CloseHandle(h) };
    }
    (p, w, c, pids.len())
}

fn fs_name(path: &Path) -> String {
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;
    let root: Vec<u16> = format!("{}\\", &path.display().to_string()[..2]).encode_utf16().chain([0]).collect();
    let mut name = [0u16; 64];
    let ok = unsafe { GetVolumeInformationW(root.as_ptr(), std::ptr::null_mut(), 0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), name.as_mut_ptr(), 64) };
    if ok == 0 {
        return "?".into();
    }
    let n = name.iter().position(|&c| c == 0).unwrap_or(0);
    String::from_utf16_lossy(&name[..n])
}

fn utc_stamp() -> String {
    let s = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let (days, rem) = (s.div_euclid(86400), s.rem_euclid(86400));
    // civil_from_days (H. Hinnant)
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Run this exe with `args`, return the JSON it prints on its "CHILD " line and the wall ms.
fn spawn_child(args: &[String]) -> (Value, f64) {
    let t = Instant::now();
    let out = std::process::Command::new(std::env::current_exe().unwrap()).args(args).output();
    let wall = ms(t);
    let Ok(out) = out else { return (json!({ "error": "spawn failed" }), wall) };
    let stdout = String::from_utf8_lossy(&out.stdout);
    match stdout.lines().find_map(|l| l.strip_prefix("CHILD ")).and_then(|l| serde_json::from_str(l).ok()) {
        Some(v) => (v, wall),
        None => {
            let err = String::from_utf8_lossy(&out.stderr);
            let tail: Vec<&str> = err.lines().filter(|l| !l.starts_with("[js")).collect();
            let tail = tail[tail.len().saturating_sub(6)..].join(" | ");
            (json!({ "error": format!("child exit {:?}: {tail}", out.status.code()) }), wall)
        }
    }
}

// ------------------------------------------------------------------------ child modes

/// --child-revive <profile> <snapdir> <slot>: revive a snapshot written by the parent in this
/// fresh process, paint, compare with the parent's pixels (<snapdir>/expect.px).
fn child_revive(args: &[String], t_start: Instant) {
    let (profile, dir, slot): (PathBuf, PathBuf, usize) = (args[0].clone().into(), args[1].clone().into(), args[2].parse().unwrap());
    let want = read_pixels(&dir.join("expect.px"));
    let (mut app, _statics) = boot(&profile);
    app.renderer = Some(Renderer::offscreen(Want::Cpu, W as u32, H as u32));
    app.dir = dir;
    let boot_ms = ms(t_start);
    let h = Hibernated::open(&app.snap_path(slot)).expect("open snapshot");
    app.tabs.push(Tab {
        id: 1,
        state: State::Asleep(h),
        history: vec!["about:blank".into()],
        hist: 0,
        title: String::new(),
        doc_req: None,
        pending: 0,
        note: String::new(),
        last_active: Instant::now(),
        load: Default::default(),
    });
    app.next_tab = 2;
    let revive_ms = app.wake(0).expect("revive");
    let mut buf = Vec::new();
    let (fp_ms, _) = frame(&mut app, &mut buf);
    let to_pixels = ms(t_start);
    let (diff, max) = pixel_diff(&content_pixels(&mut app), &want);
    let (warm_ms, _) = frame(&mut app, &mut buf);
    let out = json!({ "boot_ms": r2(boot_ms), "revive_ms": r2(revive_ms), "first_paint_ms": r2(fp_ms), "warm_paint_ms": r2(warm_ms),
        "pixels_equal": diff == 0, "pixels_differing": diff, "max_channel_diff": max, "to_pixels_ms": r2(to_pixels) });
    println!("CHILD {out}");
    // Leave the slot file to the parent; drop the tab without touching disk.
    std::mem::forget(app);
}

/// Main-loop stand-in at ~60 Hz: network, timers, repaint the visible tab when dirty.
/// Returns (CPU ms per wall second, frames painted).
fn idle_loop(app: &mut App, buf: &mut Vec<u32>, secs: f64) -> (f64, u32) {
    let c0 = self_cpu();
    let t0 = Instant::now();
    let mut frames = 0;
    let mut next = t0;
    while t0.elapsed().as_secs_f64() < secs {
        app.pump_network();
        app.tick_js();
        if app.content_dirty {
            frame(app, buf);
            frames += 1;
        }
        next += Duration::from_micros(16_667);
        if let Some(d) = next.checked_duration_since(Instant::now()) {
            std::thread::sleep(d);
        }
    }
    ((self_cpu() - c0) / t0.elapsed().as_secs_f64(), frames)
}

/// --child-mem <profile> <n> <idle-secs>: memory and idle CPU with n tabs live, background
/// tabs hibernated, all hibernated. Fresh process per n so numbers do not leak between runs.
fn child_mem(args: &[String]) {
    let (profile, n, secs): (PathBuf, usize, f64) = (args[0].clone().into(), args[1].parse().unwrap(), args[2].parse().unwrap());
    let (mut app, _statics) = boot(&profile);
    app.renderer = Some(Renderer::offscreen(Want::Gpu, W as u32, H as u32));
    let backend = app.renderer.as_ref().unwrap().backend();
    let snaps = profile.join(format!("mem-snaps-{n}"));
    std::fs::create_dir_all(&snaps).unwrap();
    app.dir = snaps.clone();
    let mut buf = Vec::new();
    warm_up(&mut app, &mut buf);
    let base = self_mem();
    for i in 0..n {
        app.new_tab(&fixture(MIX[i % MIX.len()]));
    }
    let loaded = wait_idle(&mut app, Duration::from_secs(60));
    for i in (0..n).rev() {
        app.active = i;
        frame(&mut app, &mut buf);
    }
    let arena_sum: usize = app.tabs.iter().filter_map(|t| t.arena()).map(|a| a.used()).sum();
    let live = self_mem();
    let (cpu_live, frames_live) = idle_loop(&mut app, &mut buf, secs);
    let mut errors = Vec::new();
    for i in 1..n {
        if let Err(e) = sleep_tab(&mut app, i, Duration::from_secs(5)) {
            errors.push(e);
        }
    }
    let bg = self_mem();
    let arena_bg: usize = app.tabs.iter().filter_map(|t| t.arena()).map(|a| a.used()).sum();
    let (cpu_bg, frames_bg) = idle_loop(&mut app, &mut buf, secs);
    if let Err(e) = sleep_tab(&mut app, 0, Duration::from_secs(5)) {
        errors.push(e);
    }
    let all = self_mem();
    let snap_bytes: u64 = std::fs::read_dir(&snaps).into_iter().flatten().flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum();
    let m = |(p, w): (usize, usize)| json!({ "private_mb": r2(p as f64 / MIB), "ws_mb": r2(w as f64 / MIB) });
    let out = json!({
        "n": n, "backend": backend, "loaded": loaded, "errors": errors,
        "base": m(base), "live": m(live), "bg_hibernated": m(bg), "all_hibernated": m(all),
        "arena_used_mb": r2(arena_sum as f64 / MIB), "arena_used_bg_mb": r2(arena_bg as f64 / MIB),
        "per_tab_live_private_mb": r2((live.0 as f64 - base.0 as f64) / n as f64 / MIB),
        "per_tab_arena_mb": r2(arena_sum as f64 / n as f64 / MIB),
        "snapshot_mb": r2(snap_bytes as f64 / MIB),
        "idle_secs": secs, "cpu_live_ms_per_s": r2(cpu_live), "frames_live": frames_live,
        "cpu_bg_hibernated_ms_per_s": r2(cpu_bg), "frames_bg_hibernated": frames_bg,
    });
    println!("CHILD {out}");
    close_all(&mut app);
    rm_snaps(&snaps);
    let _ = std::fs::remove_dir(&snaps);
}

// ------------------------------------------------------------------------------ suites

struct Cfg {
    quick: bool,
    profile: PathBuf,
    sites: Vec<(String, String)>,
}

/// Suite 1: snapshot size, hibernate / revive time, first paint after revive, pixel equality,
/// in this process and in a fresh child process, on E: and C:.
fn suite_hibernation(app: &mut App, cfg: &Cfg) -> Value {
    let iters = if cfg.quick { 3 } else { 5 };
    let disks = [("E", cfg.profile.join("snaps")), ("C", std::env::temp_dir().join("sarko-bench"))];
    let disk_info: Vec<Value> = disks.iter().map(|(n, p)| json!({ "name": n, "path": p.display().to_string(), "fs": fs_name(p) })).collect();
    let mut pages: Vec<(String, String)> = FIXTURES.iter().map(|f| (f.trim_end_matches(".html").to_string(), fixture(f))).collect();
    let net_n = if cfg.quick { 1 } else { 4 };
    pages.extend(cfg.sites.iter().take(net_n).cloned());
    app.renderer = Some(Renderer::offscreen(Want::Cpu, W as u32, H as u32));
    let mut buf = Vec::new();
    warm_up(app, &mut buf);
    let mut rows = Vec::new();
    for (name, url) in &pages {
        eprintln!("bench: hibernation {name}");
        app.new_tab(url);
        app.active = 0;
        let loaded = wait_idle(app, Duration::from_secs(20));
        let (cold_ms, h0) = frame(app, &mut buf);
        let px0 = content_pixels(app);
        let (warm_ms, _) = frame(app, &mut buf);
        let warm_diff = pixel_diff(&px0, &content_pixels(app)).0;
        let used = app.tabs[0].arena().map_or(0, |a| a.used());
        let mut row = json!({ "name": name, "url": url, "loaded": loaded, "arena_used_mb": r2(used as f64 / MIB), "first_paint_ms": r2(cold_ms), "warm_paint_ms": r2(warm_ms), "cold_vs_warm_px_diff": warm_diff });
        if app.tabs[0].title == "Problem loading page" || h0.is_none() {
            row["error"] = json!("load failed");
            rows.push(row);
            close_all(app);
            continue;
        }
        let mut per_disk = Vec::new();
        for (dname, droot) in &disks {
            let mut d = json!({ "name": dname });
            let res = (|| -> Result<(), String> {
                let (mut hib, mut rev, mut fp, mut eq, mut size) = (Vec::new(), Vec::new(), Vec::new(), true, 0u64);
                for it in 0..iters {
                    app.dir = droot.join(["a", "b"][it % 2]);
                    std::fs::create_dir_all(&app.dir).map_err(|e| e.to_string())?;
                    let (h_ms, _) = sleep_tab(app, 0, Duration::from_secs(10))?;
                    let slot = asleep_slot(app, 0).ok_or("not asleep")?;
                    size = std::fs::metadata(app.snap_path(slot)).map_or(0, |m| m.len());
                    hib.push(h_ms);
                    rev.push(app.wake(0)?);
                    let (f_ms, h1) = frame(app, &mut buf);
                    fp.push(f_ms);
                    eq &= h1 == h0;
                }
                d["snapshot_mb"] = r2(size as f64 / MIB);
                d["hibernate_ms"] = r2(hib[0]);
                d["rehibernate_ms"] = r2(median(&hib[1..]));
                d["revive_ms"] = r2(median(&rev));
                d["first_paint_after_revive_ms"] = r2(median(&fp));
                d["pixels_equal"] = json!(eq);
                // Cross-process: hibernate, revive + paint in a fresh child, then revive here again.
                app.dir = droot.join("c");
                std::fs::create_dir_all(&app.dir).map_err(|e| e.to_string())?;
                sleep_tab(app, 0, Duration::from_secs(10))?;
                let slot = asleep_slot(app, 0).ok_or("not asleep")?;
                let args = ["--child-revive".to_string(), cfg.profile.display().to_string(), app.dir.display().to_string(), slot.to_string()];
                write_pixels(&app.dir.join("expect.px"), &px0);
                let (mut child, wall) = spawn_child(&args);
                child["wall_ms"] = r2(wall);
                d["child"] = child;
                app.wake(0)?;
                Ok(())
            })();
            if let Err(e) = res {
                d["error"] = json!(e);
            }
            per_disk.push(d);
        }
        row["disks"] = json!(per_disk);
        rows.push(row);
        close_all(app);
        for (_, droot) in &disks {
            for sub in ["a", "b", "c"] {
                rm_snaps(&droot.join(sub));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&disks[1].1);
    app.dir = cfg.profile.clone();
    json!({ "iterations": iters, "disks": disk_info, "pages": rows })
}

/// Edge with the same fixture mix: headless, own profile, tabs opened over the DevTools HTTP
/// endpoint; memory summed over its whole process tree.
fn edge_run(n: usize, secs: f64) -> Value {
    let exe = Path::new(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe");
    if !exe.exists() {
        return json!({ "n": n, "error": "msedge.exe not found" });
    }
    let prof = bench_dir().join("edge-profile");
    let _ = std::fs::remove_dir_all(&prof);
    let child = std::process::Command::new(exe)
        .args(["--headless=new", "--remote-debugging-port=0", "--no-first-run", "--no-default-browser-check", "--disable-sync", "--window-size=1100,800"])
        .arg(format!("--user-data-dir={}", prof.display()))
        .arg(fixture(MIX[0]))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    let Ok(mut child) = child else { return json!({ "n": n, "error": "spawn failed" }) };
    let pid = child.id();
    let t0 = Instant::now();
    let port = loop {
        if let Some(p) = std::fs::read_to_string(prof.join("DevToolsActivePort")).ok().and_then(|s| s.lines().next().and_then(|l| l.trim().parse::<u16>().ok())) {
            break Some(p);
        }
        if t0.elapsed() > Duration::from_secs(20) {
            break None;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let mut out = json!({ "n": n });
    if let Some(port) = port {
        for i in 1..n {
            let _ = net::fetch_with(&format!("http://127.0.0.1:{port}/json/new?{}", fixture(MIX[i % MIX.len()])), "PUT", None, &[]);
        }
        std::thread::sleep(Duration::from_secs(8)); // load + settle
        let targets = net::fetch(&format!("http://127.0.0.1:{port}/json/list"))
            .ok()
            .and_then(|r| serde_json::from_slice::<Value>(&r.body).ok())
            .and_then(|v| v.as_array().map(|a| a.iter().filter(|t| t["type"] == "page").count()))
            .unwrap_or(0);
        let (p, w, c0, procs) = tree_stats(pid);
        let t = Instant::now();
        std::thread::sleep(Duration::from_secs_f64(secs));
        let (_, _, c1, _) = tree_stats(pid);
        out = json!({
            "n": n, "pages": targets, "processes": procs,
            "private_mb": r2(p as f64 / MIB), "ws_mb": r2(w as f64 / MIB),
            "per_tab_private_mb": r2(p as f64 / n as f64 / MIB),
            "cpu_ms_per_s": r2((c1 - c0) / t.elapsed().as_secs_f64()),
        });
    } else {
        out["error"] = json!("no DevToolsActivePort");
    }
    // Kill only this Edge instance's tree (never by image name: the user's Edge is running).
    let _ = std::process::Command::new("taskkill").args(["/PID", &pid.to_string(), "/T", "/F"]).output();
    let _ = child.wait();
    for _ in 0..20 {
        if std::fs::remove_dir_all(&prof).is_ok() || !prof.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    out
}

/// Suites 2 + 5: memory and idle CPU, each N in a fresh child process; Edge for comparison.
fn suite_memory(cfg: &Cfg, edge: bool) -> Value {
    let secs = if cfg.quick { 3.0 } else { 10.0 };
    let mut runs = Vec::new();
    let mut edges = Vec::new();
    for n in [1usize, 5, 20] {
        eprintln!("bench: memory/cpu n={n}");
        let (mut v, wall) = spawn_child(&["--child-mem".into(), cfg.profile.display().to_string(), n.to_string(), secs.to_string()]);
        v["name"] = json!(format!("n{n}"));
        v["wall_ms"] = r2(wall);
        runs.push(v);
        if edge {
            eprintln!("bench: edge n={n}");
            let mut e = edge_run(n, secs);
            e["name"] = json!(format!("n{n}"));
            edges.push(e);
        }
    }
    json!({ "mix": MIX, "idle_secs": secs, "runs": runs, "edge": edges })
}

/// Suite 3: load + style/layout + first paint per site, scroll frame times (CPU and GPU).
fn suite_load(app: &mut App, cfg: &Cfg) -> Value {
    let frames = if cfg.quick { 15 } else { 40 };
    let mut pages: Vec<(String, String)> = cfg.sites.iter().take(if cfg.quick { 3 } else { usize::MAX }).cloned().collect();
    pages.extend(FIXTURES.iter().map(|f| (f.trim_end_matches(".html").to_string(), fixture(f))));
    let cpu = Renderer::offscreen(Want::Cpu, W as u32, H as u32);
    let gpu = Renderer::offscreen(Want::GpuNoReadback, W as u32, H as u32);
    let backends = json!({ "cpu": cpu.backend(), "gpu": gpu.backend() });
    let mut rens = [Some(cpu), Some(gpu)];
    let mut buf = Vec::new();
    for r in &mut rens {
        app.renderer = r.take();
        warm_up(app, &mut buf);
        *r = app.renderer.take();
    }
    let mut rows = Vec::new();
    let cap = Duration::from_secs(if cfg.quick { 12 } else { 20 });
    for (name, url) in &pages {
        eprintln!("bench: load {name}");
        app.renderer = rens[0].take();
        let t0 = Instant::now();
        app.new_tab(url);
        app.active = 0;
        let loaded = wait_idle(app, cap);
        let load_ms = ms(t0);
        let (vw, vh) = app.view();
        let mut layout_ms = f64::NAN;
        if let (Some(a), Some(root)) = (app.tabs[0].arena(), app.tabs[0].root()) {
            let t = Instant::now();
            a.enter(|| {
                let doc = &mut root.doc;
                doc.set_viewport(blitz_traits::shell::Viewport::new(vw, vh, 1.0, blitz_traits::shell::ColorScheme::Light));
                doc.handle_messages();
                doc.resolve_at_time_origin();
            });
            layout_ms = ms(t);
        }
        let (paint_ms, _) = frame(app, &mut buf);
        let mut row = json!({
            "name": name, "url": url, "loaded": loaded, "load_ms": r2(load_ms), "layout_ms": r2(layout_ms), "first_paint_ms": r2(paint_ms),
            "total_ms": r2(load_ms + layout_ms + paint_ms),
        });
        if let Some(root) = app.tabs[0].root() {
            row["js_errors"] = json!(root.js.errors);
            row["scripts"] = json!(root.js.scripts.len());
            row["height_px"] = json!(root.doc.try_root_element().map_or(0.0, |r| r.final_layout().size.height as f64).round());
        }
        row["arena_used_mb"] = r2(app.tabs[0].arena().map_or(0, |a| a.used()) as f64 / MIB);
        if app.tabs[0].title == "Problem loading page" {
            row["error"] = json!("load failed");
        }
        for (k, label) in [(0usize, "cpu"), (1, "gpu")] {
            if k == 1 {
                rens[0] = app.renderer.take();
                app.renderer = rens[1].take();
            }
            let mut ts = Vec::new();
            if let Some(root) = app.tabs[0].root() {
                root.scroll = 0.0;
            }
            frame(app, &mut buf); // warm this backend's caches for the page
            for _ in 0..frames {
                let before = app.tabs[0].root().map_or(0.0, |r| r.scroll);
                app.scroll_by(100.0);
                if let Some(root) = app.tabs[0].root().filter(|r| r.scroll == before) {
                    root.scroll = 0.0; // bottom reached: wrap
                }
                ts.push(frame(app, &mut buf).0);
            }
            row[format!("scroll_{label}_median_ms")] = r2(median(&ts));
            row[format!("scroll_{label}_p90_ms")] = r2(p90(&ts));
        }
        rens[1] = app.renderer.take();
        rows.push(row);
        close_all(app);
    }
    json!({ "frames": frames, "viewport": [W, H - CHROME_H], "renderers": backends, "pages": rows })
}

/// Suite 4: Octane subset (richards, deltablue, raytrace, navier-stokes) in a sarko tab.
fn suite_js(app: &mut App) -> Value {
    eprintln!("bench: js (octane subset)");
    let t0 = Instant::now();
    app.new_tab(&fixture("js/jsbench.html"));
    app.active = 0;
    let mut last_poll = Instant::now();
    let mut res = Value::Null;
    while t0.elapsed() < Duration::from_secs(240) {
        app.pump_network();
        app.tick_js();
        if last_poll.elapsed() > Duration::from_millis(100) {
            last_poll = Instant::now();
            if let Some(root) = app.tabs[0].root() {
                let doc = &root.doc;
                let text = doc.get_element_by_id("out").and_then(|n| doc.get_node(n)).map(|n| n.text_content()).unwrap_or_default();
                if text.starts_with('{') {
                    res = serde_json::from_str(&text).unwrap_or(Value::Null);
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let errors = app.tabs[0].root().map_or(0, |r| r.js.errors);
    close_all(app);
    if res.is_null() {
        return json!({ "error": "no result (timeout or script failure)", "js_errors": errors, "wall_ms": r2(ms(t0)) });
    }
    json!({ "engine": "QuickJS-ng (interpreter, in tab arena)", "total": res["total"], "results": res["results"], "errors": res["errors"], "js_errors": errors, "wall_ms": r2(ms(t0)) })
}

// ------------------------------------------------------------------------------ report

fn f(v: &Value) -> String {
    match v {
        Value::Number(n) => {
            let x = n.as_f64().unwrap_or(0.0);
            if x.fract() == 0.0 { format!("{x:.0}") } else if x.abs() >= 100.0 { format!("{x:.0}") } else if x.abs() >= 10.0 { format!("{x:.1}") } else { format!("{x:.2}") }
        }
        Value::Bool(b) => (if *b { "yes" } else { "NO" }).into(),
        Value::String(s) => s.clone(),
        Value::Null => "-".into(),
        _ => v.to_string(),
    }
}

fn markdown(r: &Value) -> String {
    let mut s = String::new();
    let m = &r["meta"];
    let _ = writeln!(s, "# sarko bench {}\n\nmode {}, {} threads, exe `{}`, wall {} s. Methodology: tasks/bench.md.\n", f(&m["timestamp"]), f(&m["mode"]), f(&m["threads"]), f(&m["exe"]), f(&m["wall_s"]));
    let h = &r["hibernation"];
    if h.is_object() {
        let _ = writeln!(s, "## 1. Hibernation ({} iterations; CPU renderer; times in ms)\n", f(&h["iterations"]));
        for d in h["disks"].as_array().into_iter().flatten() {
            let _ = writeln!(s, "- disk {}: `{}` ({})", f(&d["name"]), f(&d["path"]), f(&d["fs"]));
        }
        let _ = writeln!(s, "\n| page | disk | arena MB | snapshot MB | hibernate | re-hibernate | revive | 1st paint after revive | pixels | child revive | child 1st paint | child px differing (max diff) | child boot | child wall |\n|---|---|---|---|---|---|---|---|---|---|---|---|---|---|");
        for p in h["pages"].as_array().into_iter().flatten() {
            if let Some(e) = p.get("error") {
                let _ = writeln!(s, "| {} | - | {} | {} |||||||||||", f(&p["name"]), f(&p["arena_used_mb"]), f(e));
                continue;
            }
            for d in p["disks"].as_array().into_iter().flatten() {
                let c = &d["child"];
                let err = d.get("error").or(c.get("error")).map(|e| format!(" ({})", f(e))).unwrap_or_default();
                let _ = writeln!(
                    s,
                    "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {}{err} |",
                    f(&p["name"]), f(&d["name"]), f(&p["arena_used_mb"]), f(&d["snapshot_mb"]), f(&d["hibernate_ms"]), f(&d["rehibernate_ms"]), f(&d["revive_ms"]),
                    f(&d["first_paint_after_revive_ms"]), f(&d["pixels_equal"]), f(&c["revive_ms"]), f(&c["first_paint_ms"]), format!("{} ({})", f(&c["pixels_differing"]), f(&c["max_channel_diff"])), f(&c["boot_ms"]), f(&c["wall_ms"])
                );
            }
        }
        let _ = writeln!(s);
    }
    let mem = &r["memory"];
    if mem.is_object() {
        let _ = writeln!(s, "## 2. Memory (MB; fresh process per N; tab mix {})\n", mem["mix"]);
        let _ = writeln!(s, "| N | renderer | base private | live private | live WS | arena used | per-tab private | per-tab arena | bg hibernated private | all hibernated private | all hibernated WS | snapshots on disk |\n|---|---|---|---|---|---|---|---|---|---|---|---|");
        for v in mem["runs"].as_array().into_iter().flatten() {
            if let Some(e) = v.get("error") {
                let _ = writeln!(s, "| {} | {} ||||||||||||", f(&v["name"]), f(e));
                continue;
            }
            let _ = writeln!(
                s,
                "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                f(&v["n"]), f(&v["backend"]), f(&v["base"]["private_mb"]), f(&v["live"]["private_mb"]), f(&v["live"]["ws_mb"]), f(&v["arena_used_mb"]), f(&v["per_tab_live_private_mb"]),
                f(&v["per_tab_arena_mb"]), f(&v["bg_hibernated"]["private_mb"]), f(&v["all_hibernated"]["private_mb"]), f(&v["all_hibernated"]["ws_mb"]), f(&v["snapshot_mb"])
            );
        }
        if let Some(edge) = mem["edge"].as_array().filter(|a| !a.is_empty()) {
            let _ = writeln!(s, "\nMicrosoft Edge (headless, same fixtures, sum over its process tree; WS double-counts shared pages):\n\n| N | pages | processes | private | WS | per-tab private | idle CPU ms/s |\n|---|---|---|---|---|---|---|");
            for e in edge {
                let err = e.get("error").map(|x| format!(" ({})", f(x))).unwrap_or_default();
                let _ = writeln!(s, "| {} | {} | {} | {} | {} | {} | {}{err} |", f(&e["n"]), f(&e["pages"]), f(&e["processes"]), f(&e["private_mb"]), f(&e["ws_mb"]), f(&e["per_tab_private_mb"]), f(&e["cpu_ms_per_s"]));
            }
        }
        let _ = writeln!(s, "\n## 5. CPU at idle ({} s window, ~60 Hz main loop, visible tab = static page)\n", f(&mem["idle_secs"]));
        let _ = writeln!(s, "| N | all live: CPU ms/s | frames | background hibernated: CPU ms/s | frames |\n|---|---|---|---|---|");
        for v in mem["runs"].as_array().into_iter().flatten() {
            let _ = writeln!(s, "| {} | {} | {} | {} | {} |", f(&v["n"]), f(&v["cpu_live_ms_per_s"]), f(&v["frames_live"]), f(&v["cpu_bg_hibernated_ms_per_s"]), f(&v["frames_bg_hibernated"]));
        }
        let _ = writeln!(s);
    }
    let l = &r["load"];
    if l.is_object() {
        let _ = writeln!(s, "## 3. Load and render (ms; viewport {}; scroll = {} frames of 100 px)\n\nRenderers: cpu `{}`, gpu `{}` (no readback).\n", l["viewport"], f(&l["frames"]), f(&l["renderers"]["cpu"]), f(&l["renderers"]["gpu"]));
        let _ = writeln!(s, "| page | load | style+layout | 1st paint | total | scroll CPU med/p90 | scroll GPU med/p90 | JS errors | scripts | arena MB | height |\n|---|---|---|---|---|---|---|---|---|---|---|");
        for p in l["pages"].as_array().into_iter().flatten() {
            let err = p.get("error").map(|x| format!(" ({})", f(x))).unwrap_or_default();
            let to = if p["loaded"] == false { " (cap)" } else { "" };
            let _ = writeln!(
                s,
                "| {}{err} | {}{to} | {} | {} | {} | {} / {} | {} / {} | {} | {} | {} | {} |",
                f(&p["name"]), f(&p["load_ms"]), f(&p["layout_ms"]), f(&p["first_paint_ms"]), f(&p["total_ms"]), f(&p["scroll_cpu_median_ms"]), f(&p["scroll_cpu_p90_ms"]),
                f(&p["scroll_gpu_median_ms"]), f(&p["scroll_gpu_p90_ms"]), f(&p["js_errors"]), f(&p["scripts"]), f(&p["arena_used_mb"]), f(&p["height_px"])
            );
        }
        let _ = writeln!(s);
    }
    let j = &r["js"];
    if j.is_object() {
        let _ = writeln!(s, "## 4. JS speed (Octane v2 scores, higher is better; {})\n", f(&j["engine"]));
        if let Some(e) = j.get("error") {
            let _ = writeln!(s, "error: {}\n", f(e));
        } else {
            let _ = writeln!(s, "| benchmark | score |\n|---|---|");
            for (k, v) in j["results"].as_object().into_iter().flatten() {
                let _ = writeln!(s, "| {k} | {} |", f(v));
            }
            let _ = writeln!(s, "| **geomean** | **{}** |\n\nself-check errors: {}, console errors: {}, wall {} ms\n", f(&j["total"]), j["errors"], f(&j["js_errors"]), f(&j["wall_ms"]));
        }
    }
    if r["first"].is_object() {
        firstload::markdown(&mut s, &r["first"]);
    }
    s
}

/// Numeric (and bool) leaves keyed by path; array items keyed by their "name" field.
fn flatten(v: &Value, path: &str, out: &mut BTreeMap<String, f64>) {
    match v {
        Value::Number(n) => {
            out.insert(path.to_string(), n.as_f64().unwrap_or(0.0));
        }
        Value::Bool(b) => {
            out.insert(path.to_string(), *b as u8 as f64);
        }
        Value::Object(o) => {
            for (k, c) in o {
                if path.is_empty() && k == "meta" {
                    continue;
                }
                flatten(c, &if path.is_empty() { k.clone() } else { format!("{path}.{k}") }, out);
            }
        }
        Value::Array(a) => {
            for (i, c) in a.iter().enumerate() {
                let key = c.get("name").and_then(|n| n.as_str()).map_or(i.to_string(), String::from);
                flatten(c, &format!("{path}.{key}"), out);
            }
        }
        _ => {}
    }
}

fn latest_report() -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(bench_dir()).ok()?.flatten().map(|e| e.path().join("report.json")).filter(|p| p.exists()).collect();
    dirs.sort();
    dirs.pop()
}

fn compare(old: &Path, new: &Path) {
    let load = |p: &Path| -> Value { serde_json::from_str(&std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))).expect("report json") };
    let (a, b) = (load(old), load(new));
    let (mut fa, mut fb) = (BTreeMap::new(), BTreeMap::new());
    flatten(&a, "", &mut fa);
    flatten(&b, "", &mut fb);
    println!("compare {} ({})\n     -> {} ({})\n", old.display(), f(&a["meta"]["timestamp"]), new.display(), f(&b["meta"]["timestamp"]));
    println!("{:<78} {:>11} {:>11} {:>10} {:>8}", "metric", "old", "new", "delta", "%");
    let mut same = 0;
    for (k, &x) in &fa {
        let Some(&y) = fb.get(k) else { continue };
        if x == y {
            same += 1;
            continue;
        }
        let pct = if x != 0.0 { format!("{:+.1}", (y - x) / x.abs() * 100.0) } else { "-".into() };
        println!("{k:<78} {x:>11.2} {y:>11.2} {:>+10.2} {pct:>8}", y - x);
    }
    let only_old = fa.keys().filter(|k| !fb.contains_key(*k)).count();
    let only_new = fb.keys().filter(|k| !fa.contains_key(*k)).count();
    println!("\n{same} unchanged, {only_old} only in old, {only_new} only in new. Lower is better for ms/MB/CPU, higher for JS scores.");
}

fn main() {
    let t_start = Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(i) = args.iter().position(|a| a == "--child-revive") {
        return child_revive(&args[i + 1..], t_start);
    }
    if let Some(i) = args.iter().position(|a| a == "--child-mem") {
        return child_mem(&args[i + 1..]);
    }
    if let Some(i) = args.iter().position(|a| a == "--child-firstload") {
        return firstload::child(&args[i + 1..]);
    }
    if let Some(i) = args.iter().position(|a| a == "--compare") {
        let old = PathBuf::from(args.get(i + 1).expect("--compare <old.json> [<new.json>]"));
        let new = args.get(i + 2).map(PathBuf::from).or_else(latest_report).expect("no report to compare against");
        return compare(&old, &new);
    }
    let quick = args.iter().any(|a| a == "--quick");
    let edge = if quick { args.iter().any(|a| a == "--edge") } else { !args.iter().any(|a| a == "--no-edge") };
    let only: Vec<String> = args.iter().position(|a| a == "--only").and_then(|i| args.get(i + 1)).map(|s| s.split(',').map(String::from).collect()).unwrap_or_default();
    let want = |s: &str| only.is_empty() || only.iter().any(|o| o == s);
    let sites: Vec<(String, String)> = if args.iter().any(|a| a == "--no-net") {
        Vec::new()
    } else {
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/bench/sites.txt"))
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
            .filter_map(|l| l.split_once(' ').map(|(n, u)| (n.to_string(), u.trim().to_string())))
            .collect()
    };
    let stamp = utc_stamp();
    let out_dir = bench_dir().join(&stamp);
    std::fs::create_dir_all(&out_dir).unwrap();
    let cfg = Cfg { quick, profile: bench_dir().join("data"), sites };
    let (mut app, statics) = boot(&cfg.profile);

    let mut report = json!({ "meta": {
        "timestamp": stamp, "mode": if quick { "quick" } else { "full" },
        "threads": std::thread::available_parallelism().map_or(0, |n| n.get()),
        "exe": std::env::current_exe().unwrap().display().to_string(),
        "data_dir": cfg.profile.display().to_string(), "data_fs": fs_name(&cfg.profile),
    }});
    if want("hib") {
        report["hibernation"] = suite_hibernation(&mut app, &cfg);
    }
    if want("mem") || want("cpu") {
        report["memory"] = suite_memory(&cfg, edge);
    }
    if want("load") {
        report["load"] = suite_load(&mut app, &cfg);
    }
    if want("js") {
        report["js"] = suite_js(&mut app);
    }
    if want("first") && !args.iter().any(|a| a == "--no-net") {
        report["first"] = firstload::suite(&cfg);
    }
    report["meta"]["wall_s"] = r2(t_start.elapsed().as_secs_f64());
    let md = markdown(&report);
    std::fs::write(out_dir.join("report.json"), serde_json::to_string_pretty(&report).unwrap()).unwrap();
    std::fs::write(out_dir.join("report.md"), &md).unwrap();
    println!("{md}");
    println!("report: {}", out_dir.join("report.md").display());
    drop(app);
    drop(statics);
}
