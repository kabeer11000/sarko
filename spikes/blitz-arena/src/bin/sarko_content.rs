//! sarko_content: one tab per process (tasks/process-model.md).
//!
//!   sarko_content --content <pipe-in> <pipe-out> <section> <w> <h> <seed> <section bytes> <decoders>
//!       content process (spawned by a broker; handles are inherited): ipc::content
//!   sarko_content --selftest [--sandbox none|restricted|appcontainer] [--data DIR]
//!       broker harness: 3 tabs as 3 processes, hibernate = process exit, revive into a new
//!       process (cold and pre-spawned), pixel comparison, crash isolation, timings.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use blitz_arena::arena;
use blitz_arena::engine::profile_seed;
use blitz_arena::ipc::broker::{Content, Spawn};
use blitz_arena::ipc::content::PROBE_SIBLING;
use blitz_arena::ipc::os::{self as win, Sandbox};
use blitz_arena::ipc::Msg;
use blitz_arena::engine::HOME;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

#[global_allocator]
static GLOBAL: arena::Router = arena::Router;

fn main() {
    blitz_arena::common::attach_console();
    // No log file: a content process has no profile access; stderr when it has one.
    blitz_arena::logging::init(None, std::env::args().any(|a| a == "--selftest"));
    blitz_arena::vsync::disable_display_timing(); // no DWM under win32k lockdown
    // A content process runs SpiderMonkey: page thread on the pinned stack, never return from
    // main (common::on_page_thread, js_sm/hooks).
    std::process::exit(if blitz_arena::common::on_page_thread(run) { 0 } else { 101 })
}

fn run() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).is_some_and(|a| a == "--content") {
        return blitz_arena::ipc::content::main(&args[2..], blitz_arena::chrome::CHROME_H);
    }
    if args.iter().any(|a| a == "--selftest") {
        let opt = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
        let sandbox = opt("--sandbox").map_or(Some(Sandbox::AppContainer), |s| Sandbox::parse(&s)).expect("--sandbox none|restricted|appcontainer");
        let ok = selftest(sandbox, opt("--data").map(PathBuf::from));
        std::process::exit(if ok { 0 } else { 1 });
    }
    eprintln!("usage: sarko_content --selftest [--sandbox none|restricted|appcontainer] [--data DIR]");
    std::process::exit(2);
}


// ---------------------------------------------------------------------------------------
// Broker selftest

fn mb(b: usize) -> String {
    format!("{:.1} MB", b as f64 / 1048576.0)
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(0.0)
}

fn hash(px: &[u32]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    px.hash(&mut h);
    h.finish()
}

struct Harness {
    exe: PathBuf,
    sandbox: Sandbox,
    seed: u64,
}

impl Harness {
    fn spawn(&self) -> Result<(Content, String), String> {
        let o = Spawn { exe: &self.exe, sandbox: self.sandbox, w: 1100, h: 706, cap: 1100 * 706, seed: self.seed, memory_limit: 2 << 30, allow_file: false, snap_dir: &std::env::temp_dir() };
        let c = Content::spawn(&o).map_err(|e| e.to_string())?;
        let info = c.wait_for(30, |m| match m {
            Msg::Ready { backend, fonts, init_us, probe } => Some(format!("{backend}, {fonts} fonts, init {:.1} ms{}{probe}", *init_us as f64 / 1000.0, if probe.is_empty() { "" } else { "; " })),
            _ => None,
        })?;
        Ok((c, info))
    }
}

fn loaded(c: &Content, secs: u64) -> Result<String, String> {
    c.wait_for(secs, |m| match m {
        Msg::State { title, loading: false, .. } => Some(title.clone()),
        _ => None,
    })
}

/// Render and return (frame hash, ink pixels, content-side paint ms).
fn render(c: &Content) -> Result<(u64, usize, f64), String> {
    c.send(&Msg::Render { scene: false }).map_err(|e| e.to_string())?;
    let (w, h, us) = c.wait_for(30, |m| if let Msg::Frame { w, h, us, .. } = m { Some((*w, *h, *us)) } else { None })?;
    let f = c.frame(w, h);
    if let Ok(dir) = std::env::var("SARKO_DUMP") {
        // Debug: raw 0RGB frames, numbered in render order.
        static N: AtomicU32 = AtomicU32::new(0);
        let bytes: Vec<u8> = f.iter().flat_map(|p| p.to_le_bytes()).collect();
        let _ = std::fs::write(Path::new(&dir).join(format!("{:02}-{}x{}.raw", N.fetch_add(1, Ordering::Relaxed), w, h)), bytes);
    }
    Ok((hash(f), f.iter().filter(|&&p| p != 0xffffff).count(), us as f64 / 1000.0))
}

/// Render until two frames in a row match: painting resolves styles, which starts more
/// fetches (CSS background images), so the first frame after load is not the final one.
fn settle(c: &Content) -> Result<(u64, usize, f64), String> {
    let mut last = render(c)?;
    for _ in 0..20 {
        let mut loading = false;
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_millis(300) || loading {
            if t0.elapsed() > Duration::from_secs(30) {
                break;
            }
            if let Some(Msg::State { loading: l, .. }) = c.recv(Duration::from_millis(50))? {
                loading = l;
            }
        }
        let next = render(c)?;
        if next.0 == last.0 {
            return Ok(next);
        }
        last = next;
    }
    Err("page never settled".into())
}

/// A snapshot the harness made: (path, history, hist, bytes, hibernate ms).
type Snap = (PathBuf, Vec<String>, u32, u64, f64);

/// Snapshot into `path` (retrying while the tab is busy); the process ends.
fn hibernate(c: &Content, path: &Path) -> Result<Snap, String> {
    for _ in 0..100 {
        match c.hibernate(path, false) {
            Ok((history, hist, bytes, us)) => return Ok((path.to_path_buf(), history, hist, bytes, us as f64 / 1000.0)),
            Err(e) if e.contains("loading") => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(e),
        }
    }
    Err("tab stayed busy".into())
}

fn revive(c: &Content, snap: &Snap) -> Result<f64, String> {
    c.revive(&snap.0, snap.1.clone(), snap.2).map(|us| us as f64 / 1000.0)
}

fn selftest(sandbox: Sandbox, data: Option<PathBuf>) -> bool {
    match run_selftest(sandbox, data) {
        Ok(ok) => ok,
        Err(e) => {
            println!("SELFTEST ERROR: {e}");
            false
        }
    }
}

/// A copy of this exe in a folder of its own with a file of the user's beside it, and the
/// folder-wide grant earlier builds left there: after sarko's grant the sandboxed process
/// runs and cannot read that file.
fn beside_exe(exe: &Path, sandbox: Sandbox, data: &Path, check: &mut dyn FnMut(&str, bool)) -> Result<(), String> {
    let dir = data.join("portable");
    let copy = dir.join(exe.file_name().ok_or("exe name")?);
    let e = |e: std::io::Error| e.to_string();
    std::fs::create_dir_all(&dir).map_err(e)?;
    std::fs::copy(exe, &copy).map_err(e)?;
    let beside_map = exe.parent().ok_or("exe dir")?.join("deps").join("sarko_content.map");
    let map = [exe.with_extension("map"), beside_map].into_iter().find(|m| m.is_file());
    if let Some(m) = map {
        std::fs::copy(m, copy.with_extension("map")).map_err(e)?;
    }
    std::fs::write(dir.join(PROBE_SIBLING), "the user's file").map_err(e)?;
    #[cfg(windows)]
    {
        let sid = win::app_container_sid_string().map_err(e)?;
        let icacls = |args: &[&str]| std::process::Command::new("icacls").arg(&dir).args(args).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).map_err(e);
        icacls(&["/grant", &format!("*{sid}:(OI)(CI)RX")])?;
        let had = icacls(&[])?.contains(&sid);
        win::grant_app_container(&copy).map_err(e)?;
        check("the folder-wide grant of earlier builds is removed", had && !icacls(&[])?.contains(&sid));
    }
    // Safety: the harness reads the environment on this thread only.
    unsafe { std::env::set_var("SARKO_PROBE", "1") };
    let h = Harness { exe: copy, sandbox, seed: profile_seed(data) };
    let (c, info) = h.spawn()?;
    c.send(&Msg::Open { url: HOME.into(), dir: data.join("beside").display().to_string() }).map_err(|e| e.to_string())?;
    loaded(&c, 30)?;
    println!("  beside the exe: {info}");
    check("a sandboxed process cannot read a file beside the exe", info.contains("read beside exe denied"));
    check("a sandboxed process cannot list the exe's folder", info.contains("list exe folder denied"));
    Ok(())
}

fn run_selftest(sandbox: Sandbox, data: Option<PathBuf>) -> Result<bool, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    // The broker (this process) opens every snapshot file, so any folder works.
    let data = data.unwrap_or_else(|| std::env::temp_dir().join("sarko-content-selftest"));
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir_all(&data).map_err(|e| format!("{}: {e}", data.display()))?;
    let mut ok = true;
    let mut check = |name: &str, pass: bool| {
        println!("  [{}] {name}", if pass { "PASS" } else { "FAIL" });
        ok &= pass;
    };
    if sandbox == Sandbox::AppContainer {
        beside_exe(&exe, sandbox, &data, &mut check)?;
    }
    let h = Harness { exe, sandbox, seed: profile_seed(&data) };
    println!("sandbox: {sandbox:?}; exe {}; data {}", h.exe.display(), data.display());

    // 1. Fresh tab: spawn -> ready -> first frame of a page with no network work.
    let mut fresh = Vec::new();
    for i in 0..5 {
        let t0 = Instant::now();
        let (c, info) = h.spawn()?;
        let ready = ms(t0.elapsed());
        c.send(&Msg::Open { url: HOME.into(), dir: data.join("fresh").display().to_string() }).map_err(|e| e.to_string())?;
        loaded(&c, 10)?;
        let (_, ink, paint) = render(&c)?;
        let total = ms(t0.elapsed());
        if i == 0 {
            println!("content process: {info}");
            check("fresh tab paints", ink > 0);
        }
        println!("  fresh tab {i}: spawn->ready {ready:.1} ms, ->first frame {total:.1} ms (paint {paint:.1} ms)");
        fresh.push(total);
    }

    // 2. Three tabs, three processes.
    let sites = ["https://example.com/", "https://en.wikipedia.org/wiki/Hibernation_(computing)", "https://news.ycombinator.com/"];
    let mut tabs = Vec::new();
    for (i, url) in sites.iter().enumerate() {
        let (c, _) = h.spawn()?;
        // The fixed cost of a content process: initialised (statics, fonts, renderer), no page.
        std::thread::sleep(Duration::from_millis(200));
        let (ws, private) = c.child.memory();
        println!("  empty content process {}: working set {}, private {}", c.child.pid, mb(ws), mb(private));
        let dir = data.join(format!("tab-{i}"));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        c.send(&Msg::Open { url: url.to_string(), dir: dir.display().to_string() }).map_err(|e| e.to_string())?;
        tabs.push(c);
    }
    let mut hashes = Vec::new();
    for (i, c) in tabs.iter().enumerate() {
        let title = loaded(c, 60)?;
        let (ws, private) = c.child.memory();
        println!("  tab {i} loaded, not painted yet: working set {}, private {}", mb(ws), mb(private));
        let (hh, ink, paint) = settle(c)?;
        let (ws, private) = c.child.memory();
        println!("  tab {i} pid {}: {title:.50}  ink {ink}  paint {paint:.0} ms  working set {}  private {}", c.child.pid, mb(ws), mb(private));
        check(&format!("tab {i} has pixels"), ink > 1000);
        hashes.push(hh);
    }
    let total_ws = |t: &[Content]| t.iter().map(|c| c.child.memory().0).sum::<usize>();
    println!("  broker working set {}", mb(win::self_memory().0));

    // 3. Hibernate tab 1: the process writes its snapshot and exits.
    let before = total_ws(&tabs);
    let tab1_ws = tabs[1].child.memory().0;
    let snap_path = data.join("tab-1").join("slot-1.snap");
    let snap = hibernate(&tabs[1], &snap_path)?;
    let after = total_ws(&tabs);
    println!("  hibernated tab 1: {} in {:.1} ms; process exit code {:?}", mb(snap.3 as usize), snap.4, tabs[1].child.exit_code());
    println!("  content working sets: {} -> {} (tab 1 had {}, now 0)", mb(before), mb(after), mb(tab1_ws));
    check("hibernated process exited and its memory is gone", tabs[1].child.exit_code() == Some(0) && tabs[1].child.memory().0 == 0);

    // 4. Cold revive: spawn a new process and map the snapshot.
    let t0 = Instant::now();
    let (c, _) = h.spawn()?;
    let ready = ms(t0.elapsed());
    let map = revive(&c, &snap)?;
    let (hh, _, paint) = render(&c)?;
    println!("  cold revive: spawn->ready {ready:.1} ms, map {map:.2} ms, paint {paint:.1} ms, total {:.1} ms (pid {})", ms(t0.elapsed()), c.child.pid);
    check("cold revive in a new process is pixel-identical", hh == hashes[1]);
    tabs[1] = c;

    // 5. Revive into a pre-spawned (warm) process, several rounds.
    let mut warm = Vec::new();
    let mut warm_map = Vec::new();
    for round in 0..5 {
        let (spare, _) = h.spawn()?;
        let snap = hibernate(&tabs[1], &snap_path)?;
        let t0 = Instant::now();
        let map = revive(&spare, &snap)?;
        let to_live = ms(t0.elapsed());
        let (hh, _, paint) = render(&spare)?;
        let total = ms(t0.elapsed());
        println!("  warm revive {round}: map {map:.2} ms, revive round trip {to_live:.2} ms, +paint {paint:.1} ms = {total:.1} ms; hibernate {:.1} ms", snap.4);
        check(&format!("warm revive {round} pixel-identical"), hh == hashes[1]);
        warm.push(to_live);
        warm_map.push(total);
        tabs[1] = spare;
    }

    // 6. Crash isolation: fault inside tab 2's process; the broker and tab 0 carry on.
    tabs[2].send(&Msg::Crash).map_err(|e| e.to_string())?;
    let gone = tabs[2].wait_for(10, |_| None::<()>).err().unwrap_or_default();
    println!("  tab 2 after fault: {gone}");
    check("crashed process reported, broker alive", gone.contains("exited"));
    let (hh, _, _) = render(&tabs[0])?;
    check("tab 0 still renders identically after tab 2 crashed", hh == hashes[0]);

    println!(
        "summary: fresh tab first frame median {:.1} ms; warm revive to live median {:.2} ms, to first frame {:.1} ms",
        median(fresh),
        median(warm),
        median(warm_map)
    );
    println!("{}", if ok { "SELFTEST PASS" } else { "SELFTEST FAIL" });
    Ok(ok)
}
