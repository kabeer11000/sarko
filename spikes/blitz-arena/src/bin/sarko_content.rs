//! sarko_content: one tab per process (tasks/process-model.md).
//!
//!   sarko_content --content <pipe-in> <pipe-out> <section> <w> <h> <seed>
//!       content process (spawned by a broker; handles are inherited)
//!   sarko_content --selftest [--sandbox none|restricted|limited|appcontainer] [--data DIR]
//!       broker harness: 3 tabs as 3 processes, hibernate = process exit, revive into a new
//!       process (cold and pre-spawned), pixel comparison, crash isolation, timings.
//!
//! The content process composes the engine's `App` with one tab. It has no network of its
//! own: a `net::Interceptor` answers every request with a round trip to the broker.

use blitz_arena::arena::{self, Hibernated};
use blitz_arena::common;
use blitz_arena::engine::*;
use blitz_arena::ipc::broker::{Content, Spawn};
use blitz_arena::ipc::win::{self, Owned, Sandbox, Section};
use blitz_arena::ipc::{self, Msg};
use blitz_arena::net::{self, Interceptor, RequestInfo, Response, Verdict};
use blitz_arena::render::{Renderer, Want};
use std::collections::HashMap;
use std::fs::File;
use std::os::windows::io::FromRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[global_allocator]
static GLOBAL: arena::Router = arena::Router;

/// The content process's tab id. Arena data stores it (TabNet), so a revived tab must keep it.
const TAB: u64 = 1;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).is_some_and(|a| a == "--content") {
        return content_main(&args[2..]);
    }
    if args.iter().any(|a| a == "--selftest") {
        let opt = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
        let sandbox = opt("--sandbox").map_or(Some(Sandbox::Restricted), |s| Sandbox::parse(&s)).expect("--sandbox none|restricted|limited|appcontainer");
        let ok = selftest(sandbox, opt("--data").map(PathBuf::from));
        std::process::exit(if ok { 0 } else { 1 });
    }
    eprintln!("usage: sarko_content --selftest [--sandbox none|restricted|limited|appcontainer] [--data DIR]");
    std::process::exit(2);
}

// ---------------------------------------------------------------------------------------
// Content process

type Waiting = Arc<Mutex<HashMap<u32, Sender<Result<Response, String>>>>>;

/// Routes the Fetcher's requests to the broker (runs on Fetcher worker threads, outside arenas).
struct BrokerNet {
    tx: Arc<Mutex<File>>,
    waiting: Waiting,
    next: AtomicU32,
}

impl Interceptor for BrokerNet {
    fn before(&self, req: &mut RequestInfo) -> Verdict {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (s, r) = channel();
        self.waiting.lock().unwrap().insert(id, s);
        // ponytail: request bodies are not visible to an Interceptor (net.rs), so POST from
        // page fetch() goes out without its body; see process-model.md "engine changes".
        let m = Msg::Fetch { id, url: req.url.clone(), method: req.method.clone(), kind: req.kind.into(), headers: req.headers.clone(), body: None };
        if ipc::send(&mut *self.tx.lock().unwrap(), &m).is_err() {
            return Verdict::Block("broker gone".into());
        }
        r.recv().map_or_else(|_| Verdict::Block("broker gone".into()), Verdict::Respond)
    }
    fn is_download(&self, _: &RequestInfo, _: &net::Head) -> bool {
        false
    }
    fn download(&self, _: &RequestInfo, _: net::Head, _: &mut dyn std::io::Read) {}
    fn after(&self, _: &RequestInfo, _: &Result<Response, String>) {}
}

/// What a sandboxed process can still do (SARKO_PROBE=1): user files, temp, network.
fn probe() -> String {
    if std::env::var_os("SARKO_PROBE").is_none() {
        return String::new();
    }
    let ok = |b: bool| if b { "ALLOWED" } else { "denied" };
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    let w_home = std::fs::write(Path::new(&home).join("sarko-probe.tmp"), b"x").is_ok();
    let _ = std::fs::remove_file(Path::new(&home).join("sarko-probe.tmp"));
    let r_docs = std::fs::read_dir(Path::new(&home).join("Documents")).is_ok();
    let w_temp = std::fs::write(std::env::temp_dir().join("sarko-probe.tmp"), b"x").is_ok();
    let net = "1.1.1.1:443".parse().ok().is_some_and(|a| std::net::TcpStream::connect_timeout(&a, Duration::from_secs(2)).is_ok());
    // Snapshots need the exe at its linked base and its metadata readable (arena build_id).
    let base = unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) } as usize;
    let meta = std::env::current_exe().ok().and_then(|p| std::fs::metadata(p).ok()).is_some();
    if let Ok(dir) = std::env::var("SARKO_PROBE_DIR") {
        let p = Path::new(&dir).join("probe.tmp");
        let w = std::fs::write(&p, b"x").map_err(|e| e.to_string());
        let mv = std::fs::rename(&p, p.with_extension("snap")).map_err(|e| e.to_string());
        let m = std::env::current_exe().map_err(|e| e.to_string()).and_then(|p| std::fs::metadata(&p).map_err(|e| format!("{}: {e}", p.display())));
        eprintln!("probe dir {dir}: write {w:?}, rename {mv:?}, exe metadata {:?}", m.map(|_| ()));
    }
    format!("write profile {}, list Documents {}, write temp {}, tcp connect {}, exe base {base:#x}, exe metadata {}", ok(w_home), ok(r_docs), ok(w_temp), ok(net), ok(meta))
}

fn content_main(a: &[String]) {
    let t0 = Instant::now();
    win::quiet_crashes();
    let num = |i: usize| a.get(i).and_then(|s| s.parse::<u64>().ok()).unwrap_or_else(|| {
        eprintln!("sarko_content: bad --content arguments");
        std::process::exit(2)
    });
    let (w, h) = (num(3) as u32, num(4) as u32);
    // Safety: the broker passed these inherited handles for us alone.
    let tx = Arc::new(Mutex::new(unsafe { File::from_raw_handle(num(1) as usize as _) }));
    let mut from = unsafe { File::from_raw_handle(num(0) as usize as _) };
    let section = Section::map(Owned(num(2) as usize as _), (w * h * 4) as usize).expect("frame section");

    string_cache::set_dynamic_set_locator(atom_locator);
    assert!(foldhash::set_global_seed(num(5)), "hash seed already set");
    let files = common::pack::map();
    let fonts = files.len() as u32;
    let statics = prewarm(&files);
    let want = if std::env::var("SARKO_RENDER").is_ok_and(|v| v == "gpu") { Want::Gpu } else { Want::Cpu };
    let renderer = Renderer::offscreen(want, w, h + CHROME_H as u32);
    let backend = renderer.backend().to_string();
    let mut app = App {
        tabs: Vec::new(),
        active: 0,
        next_tab: TAB,
        next_req: 1,
        fetcher: net::Fetcher::new(),
        handlers: HashMap::new(),
        doc_reqs: HashMap::new(),
        script_reqs: HashMap::new(),
        js_fetch_reqs: HashMap::new(),
        js_enabled: true,
        renderer: Some(renderer),
        files,
        statics_fp: statics.used(),
        chrome: None,
        chrome_buf: Vec::new(),
        chrome_dirty: false,
        content_dirty: true,
        edit: None,
        w: w as usize,
        h: h as usize + CHROME_H,
        hover: None,
        status: String::new(),
        dir: PathBuf::new(),
        idle_after: Duration::from_secs(u64::MAX / 4),
        exiting: false,
    };
    let waiting: Waiting = Arc::default();
    app.fetcher.set_interceptor(Some(Arc::new(BrokerNet { tx: tx.clone(), waiting: waiting.clone(), next: AtomicU32::new(1) })));

    let (mtx, mrx) = channel();
    std::thread::spawn(move || loop {
        match ipc::recv(&mut from) {
            Ok(Some(Msg::FetchDone { id, res })) => {
                if let Some(s) = waiting.lock().unwrap().remove(&id) {
                    let _ = s.send(res);
                }
            }
            Ok(Some(m)) => {
                let _ = mtx.send(m);
            }
            // Broker gone: nothing left to serve.
            _ => std::process::exit(0),
        }
    });
    let reply = |m: Msg| {
        if ipc::send(&mut *tx.lock().unwrap(), &m).is_err() {
            std::process::exit(0);
        }
    };
    let init_us = t0.elapsed().as_micros() as u64;
    reply(Msg::Ready { backend, fonts, init_us, probe: probe() });

    let scratch_len = app.w * CHROME_H; // render_content wants the chrome rows; the renderer ignores them
    let mut scratch = vec![0u32; scratch_len];
    let mut last = (String::new(), String::new(), false);
    loop {
        let busy = app.tabs.iter().any(|t| t.doc_req.is_some() || t.pending > 0)
            || !app.script_reqs.is_empty()
            || !app.js_fetch_reqs.is_empty()
            || !QUEUE.lock().unwrap().is_empty();
        // Sleep until the next timer / animation frame (or a message); idle pages cost nothing.
        let due = app.next_js_due().map(|d| Duration::from_secs_f64(((d - blitz_arena::jsdom::now_ms()).max(0.0)) / 1000.0));
        let m = match (busy, due) {
            (true, d) => mrx.recv_timeout(d.map_or(Duration::from_millis(5), |d| d.min(Duration::from_millis(5)))),
            (false, Some(d)) => mrx.recv_timeout(d),
            (false, None) => mrx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match m {
            Ok(m) => handle(&mut app, m, &section, &mut scratch, &reply),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        app.pump_network();
        app.tick_js();
        if let Some(t) = app.tabs.first() {
            let loading = t.doc_req.is_some() || t.pending > 0 || busy;
            if (t.url(), t.title.as_str(), loading) != (last.0.as_str(), last.1.as_str(), last.2) {
                last = (t.url().to_string(), t.title.clone(), loading);
                reply(Msg::State { url: last.0.clone(), title: last.1.clone(), loading });
            }
        }
    }
}

fn handle(app: &mut App, m: Msg, section: &Section, scratch: &mut [u32], reply: &impl Fn(Msg)) {
    let err = |text: String| reply(Msg::Error { text });
    match m {
        Msg::Open { url, dir } if app.tabs.is_empty() => {
            app.dir = PathBuf::from(dir);
            app.new_tab(&url);
        }
        Msg::Navigate { url } if !app.tabs.is_empty() => app.load(0, normalize_url(&url), true),
        Msg::Revive { path, history, hist } if app.tabs.is_empty() && (hist as usize) < history.len() => {
            let t0 = Instant::now();
            let path = PathBuf::from(path);
            let h = match Hibernated::open(&path) {
                Ok(h) => h,
                Err(e) => return err(format!("revive: {e}")),
            };
            app.dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
            if app.snap_path(h.slot()) != path {
                return err("revive: snapshot is not named slot-<n>.snap".into());
            }
            let title = history[hist as usize].clone();
            app.tabs.push(Tab { id: TAB, state: State::Asleep(h), history, hist: hist as usize, title, doc_req: None, pending: 0, note: String::new(), last_active: Instant::now(), load: Default::default() });
            match app.wake(0) {
                Ok(_) => reply(Msg::Revived { us: t0.elapsed().as_micros() as u64 }),
                Err(e) => {
                    app.tabs.clear();
                    err(format!("revive: {e}"))
                }
            }
        }
        Msg::Click { x, y } if !app.tabs.is_empty() => {
            if let Some(url) = app.click(x, y + CHROME_H as f32) {
                app.load(0, url, true);
            }
        }
        Msg::Scroll { dy } if !app.tabs.is_empty() => app.scroll_by(dy as f64),
        Msg::Render => {
            let t0 = Instant::now();
            if app.tabs.is_empty() {
                return err("no tab".into());
            }
            app.render_content(scratch);
            let (w, h) = (app.w, app.h - CHROME_H);
            let Some(frame) = app.renderer.as_mut().and_then(|r| r.present()) else { return err("no frame".into()) };
            // Safety: the section holds w * h u32s (the broker sized it from the same w, h).
            let out = unsafe { std::slice::from_raw_parts_mut(section.ptr as *mut u32, w * h) };
            out.copy_from_slice(&frame[CHROME_H * w..CHROME_H * w + w * h]);
            reply(Msg::Frame { w: w as u32, h: h as u32, us: t0.elapsed().as_micros() as u64 });
        }
        Msg::Hibernate if !app.tabs.is_empty() => {
            let t0 = Instant::now();
            match app.sleep(0) {
                Ok((_, bytes)) => {
                    let State::Asleep(h) = &app.tabs[0].state else { return err("not asleep".into()) };
                    let t = &app.tabs[0];
                    let path = app.snap_path(h.slot()).display().to_string();
                    reply(Msg::Hibernated { path, history: t.history.clone(), hist: t.hist as u32, bytes: bytes as u64, us: t0.elapsed().as_micros() as u64 });
                    // The snapshot is the tab now: the process ends and its memory goes back to the OS.
                    std::process::exit(0);
                }
                Err(e) => err(e),
            }
        }
        // Safety: deliberate fault for the crash isolation test.
        Msg::Crash => unsafe { std::ptr::null_mut::<u8>().write_volatile(1) },
        _ => err("unexpected message".into()),
    }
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
        let o = Spawn { exe: &self.exe, sandbox: self.sandbox, w: 1100, h: 706, seed: self.seed, memory_limit: 2 << 30, allow_file: false };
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
    c.send(&Msg::Render).map_err(|e| e.to_string())?;
    let us = c.wait_for(30, |m| if let Msg::Frame { us, .. } = m { Some(*us) } else { None })?;
    let f = c.frame();
    if let Ok(dir) = std::env::var("SARKO_DUMP") {
        // Debug: raw 0RGB frames, numbered in render order.
        static N: AtomicU32 = AtomicU32::new(0);
        let bytes: Vec<u8> = f.iter().flat_map(|p| p.to_le_bytes()).collect();
        let _ = std::fs::write(Path::new(&dir).join(format!("{:02}-{}x{}.raw", N.fetch_add(1, Ordering::Relaxed), c.w, c.h)), bytes);
    }
    Ok((hash(f),f.iter().filter(|&&p| p != 0xffffff).count(), us as f64 / 1000.0))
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

/// Ask for a snapshot (retrying while the tab is busy) and wait for the process to end.
fn hibernate(c: &Content) -> Result<(String, Vec<String>, u32, u64, f64), String> {
    for _ in 0..100 {
        c.send(&Msg::Hibernate).map_err(|e| e.to_string())?;
        match c.wait_for(30, |m| if let Msg::Hibernated { path, history, hist, bytes, us } = m { Some((path.clone(), history.clone(), *hist, *bytes, *us as f64 / 1000.0)) } else { None }) {
            Ok(v) => {
                c.child.wait(5000).ok_or("process did not exit after hibernating")?;
                return Ok(v);
            }
            Err(e) if e.contains("loading") => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(e),
        }
    }
    Err("tab stayed busy".into())
}

fn revive(c: &Content, snap: &(String, Vec<String>, u32, u64, f64)) -> Result<f64, String> {
    c.send(&Msg::Revive { path: snap.0.clone(), history: snap.1.clone(), hist: snap.2 }).map_err(|e| e.to_string())?;
    c.wait_for(30, |m| if let Msg::Revived { us } = m { Some(*us as f64 / 1000.0) } else { None })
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

fn run_selftest(sandbox: Sandbox, data: Option<PathBuf>) -> Result<bool, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let data = match (data, sandbox) {
        (Some(d), _) => d,
        (None, Sandbox::AppContainer) => win::app_container_folder().ok_or("no LOCALAPPDATA")?.join("selftest"),
        (None, Sandbox::None) => std::env::temp_dir().join("sarko-content-selftest"),
        // Low integrity can write only below LocalLow on NTFS (process-model.md).
        (None, _) => PathBuf::from(std::env::var_os("USERPROFILE").ok_or("no USERPROFILE")?).join("AppData").join("LocalLow").join("sarko-content-selftest"),
    };
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir_all(&data).map_err(|e| format!("{}: {e}", data.display()))?;
    if matches!(sandbox, Sandbox::Restricted | Sandbox::Limited) {
        if let Err(e) = win::label_low(&data) {
            println!("note: cannot label {} low ({e}); fine on exFAT (no security)", data.display());
        }
    }
    if sandbox == Sandbox::AppContainer {
        // The container must read and run the exe; grant its folder (no-op on exFAT).
        let sid = win::app_container_sid_string().map_err(|e| e.to_string())?;
        let dir = exe.parent().ok_or("exe dir")?;
        let ok = std::process::Command::new("icacls").arg(dir).arg("/grant").arg(format!("*{sid}:(OI)(CI)RX")).output().is_ok_and(|o| o.status.success());
        println!("appcontainer {sid}: grant read+execute on {}: {}", dir.display(), if ok { "ok" } else { "failed (exFAT has no ACLs)" });
    }
    let h = Harness { exe, sandbox, seed: profile_seed(&data) };
    let mut ok = true;
    let mut check = |name: &str, pass: bool| {
        println!("  [{}] {name}", if pass { "PASS" } else { "FAIL" });
        ok &= pass;
    };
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
        let dir = data.join(format!("tab-{i}"));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        c.send(&Msg::Open { url: url.to_string(), dir: dir.display().to_string() }).map_err(|e| e.to_string())?;
        tabs.push(c);
    }
    let mut hashes = Vec::new();
    for (i, c) in tabs.iter().enumerate() {
        let title = loaded(c, 60)?;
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
    let snap = hibernate(&tabs[1])?;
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
        let snap = hibernate(&tabs[1])?;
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
