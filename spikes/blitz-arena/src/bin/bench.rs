//! sarko benchmark suite: hibernation, memory, load/render, JS speed, DOM bindings, idle CPU,
//! first load.
//!
//!   cargo build -p blitz-arena --release --bin bench
//!   target/release/bench [--quick] [--edge|--no-edge] [--no-net] [--only hib,mem,load,js,dom,first,reload,render]
//!                        [--sites example,wikipedia] (real sites by name from sites.txt)
//!                        [--no-c] (hibernation suite on E: only, no C: temp folder)
//!   target/release/bench --compare <old.json> [<new.json>]   (default new: latest report)
//!
//! Writes .verify/bench/<UTC timestamp>/report.{md,json}. Methodology: tasks/bench.md.
//! Child modes (spawned by the suite itself): --child-revive, --child-mem, --child-firstload,
//! --child-reload.

#[path = "bench_parts/firstload.rs"]
mod firstload;
#[path = "bench_parts/render.rs"]
mod render;
#[path = "bench_parts/memory.rs"]
mod memory;
#[path = "bench_parts/load.rs"]
mod load;
#[path = "bench_parts/dom.rs"]
mod dom;
#[path = "bench_parts/reload.rs"]
mod reload;
use load::suite_load;
use memory::{child_mem, suite_memory};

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
    blitz_arena::tests_dir().join("../../..")
}

fn bench_dir() -> PathBuf {
    repo().join(".verify").join("bench")
}

fn fixture(name: &str) -> String {
    let p = blitz_arena::tests_dir().join("bench").join(name);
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
            // The report keeps a short tail; the whole stderr (crash address, frames) goes here.
            eprintln!("bench: child failed, stderr:\n{}", tail.join("\n"));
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

// ------------------------------------------------------------------------------ suites

struct Cfg {
    quick: bool,
    /// Real sites in the hibernation suite (`--sites` picks them by name and uses them all).
    hib_sites: usize,
    profile: PathBuf,
    sites: Vec<(String, String)>,
    /// `--no-c`: hibernation suite on E: only (agents must not write to C:).
    no_c: bool,
}

/// Suite 1: snapshot size, hibernate / revive time, first paint after revive, pixel equality,
/// in this process and in a fresh child process, on E: and C:.
fn suite_hibernation(app: &mut App, cfg: &Cfg) -> Value {
    let iters = if cfg.quick { 3 } else { 5 };
    let mut disks = vec![("E", cfg.profile.join("snaps")), ("C", std::env::temp_dir().join("sarko-bench"))];
    disks.truncate(if cfg.no_c { 1 } else { 2 });
    let disk_info: Vec<Value> = disks.iter().map(|(n, p)| json!({ "name": n, "path": p.display().to_string(), "fs": fs_name(p) })).collect();
    let mut pages: Vec<(String, String)> = FIXTURES.iter().map(|f| (f.trim_end_matches(".html").to_string(), fixture(f))).collect();
    pages.extend(cfg.sites.iter().take(cfg.hib_sites).cloned());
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
                // One folder, as in the browser: re-hibernating a revived tab to its own snapshot
                // takes the incremental in-place path (arena_snapshot.rs).
                for _ in 0..iters {
                    app.dir = droot.join("a");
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
                // `revive` follows its hibernate at once, so it can include the end of the
                // arena-release thread's unmapping; a tab revived later never waits for it.
                sleep_tab(app, 0, Duration::from_secs(10))?;
                std::thread::sleep(Duration::from_millis(200));
                d["revive_idle_ms"] = r2(app.wake(0)?);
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
    if let Some((_, c)) = disks.get(1) {
        let _ = std::fs::remove_dir_all(c);
    }
    app.dir = cfg.profile.clone();
    json!({ "iterations": iters, "disks": disk_info, "pages": rows })
}

/// Suite 4: Octane subset (richards, deltablue, raytrace, navier-stokes) in a sarko tab.
fn suite_js(app: &mut App) -> Value {
    eprintln!("bench: js (octane subset)");
    let (res, errors, wall) = run_json_page(app, &fixture("js/jsbench.html"), Duration::from_secs(240));
    if res.is_null() {
        return json!({ "error": "no result (timeout or script failure)", "js_errors": errors, "wall_ms": r2(wall) });
    }
    json!({ "engine": blitz_arena::js::engine_name(), "total": res["total"], "results": res["results"], "errors": res["errors"], "js_errors": errors, "wall_ms": r2(wall) })
}

/// Load `url` in a fresh tab and wait (up to `cap`) for the JSON object the page writes into
/// #out. Returns (that JSON or null, console errors, wall ms); closes the tab.
fn run_json_page(app: &mut App, url: &str, cap: Duration) -> (Value, u32, f64) {
    let t0 = Instant::now();
    app.new_tab(url);
    app.active = 0;
    let mut last_poll = Instant::now();
    let mut res = Value::Null;
    while t0.elapsed() < cap {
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
    (res, errors, ms(t0))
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
        let _ = writeln!(s, "\n| page | disk | arena MB | snapshot MB | hibernate | re-hibernate | revive | revive 200 ms later | 1st paint after revive | pixels | child revive | child 1st paint | child px differing (max diff) | child boot | child wall |\n|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|");
        for p in h["pages"].as_array().into_iter().flatten() {
            if let Some(e) = p.get("error") {
                let _ = writeln!(s, "| {} | - | {} | {} ||||||||||||", f(&p["name"]), f(&p["arena_used_mb"]), f(e));
                continue;
            }
            for d in p["disks"].as_array().into_iter().flatten() {
                let c = &d["child"];
                let err = d.get("error").or(c.get("error")).map(|e| format!(" ({})", f(e))).unwrap_or_default();
                let _ = writeln!(
                    s,
                    "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {}{err} |",
                    f(&p["name"]), f(&d["name"]), f(&p["arena_used_mb"]), f(&d["snapshot_mb"]), f(&d["hibernate_ms"]), f(&d["rehibernate_ms"]), f(&d["revive_ms"]), f(&d["revive_idle_ms"]),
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
    if r["dom"].is_object() {
        dom::markdown(&mut s, &r["dom"]);
    }
    if r["first"].is_object() {
        firstload::markdown(&mut s, &r["first"]);
    }
    if r["reload"].is_object() {
        reload::markdown(&mut s, &r["reload"]);
    }
    if r["render"].is_object() {
        render::markdown(&mut s, &r["render"]);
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
    if let Some(i) = args.iter().position(|a| a == "--child-reload") {
        return reload::child(&args[i + 1..]);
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
        std::fs::read_to_string(blitz_arena::tests_dir().join("bench/sites.txt"))
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
            .filter_map(|l| l.split_once(' ').map(|(n, u)| (n.to_string(), u.trim().to_string())))
            .collect()
    };
    let picked: Option<Vec<String>> = args.iter().position(|a| a == "--sites").and_then(|i| args.get(i + 1)).map(|s| s.split(',').map(String::from).collect());
    let sites: Vec<(String, String)> = match &picked {
        Some(names) => sites.into_iter().filter(|(n, _)| names.contains(n)).collect(),
        None => sites,
    };
    let hib_sites = if picked.is_some() { sites.len() } else if quick { 1 } else { 4 };
    let stamp = utc_stamp();
    let out_dir = bench_dir().join(&stamp);
    std::fs::create_dir_all(&out_dir).unwrap();
    let cfg = Cfg { quick, hib_sites, profile: bench_dir().join("data"), sites, no_c: args.iter().any(|a| a == "--no-c") };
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
    if want("dom") {
        report["dom"] = dom::suite(&mut app);
    }
    // Opt-in (not part of the default run): `--only render`.
    if only.iter().any(|o| o == "render") {
        report["render"] = render::suite(&mut app, &cfg);
    }
    if want("first") && !args.iter().any(|a| a == "--no-net") {
        report["first"] = firstload::suite(&cfg);
    }
    if want("reload") {
        report["reload"] = reload::suite(&cfg);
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
