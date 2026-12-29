//! Site corpus (tasks/corpus.md): for each URL, load it in a fresh child process (crash and
//! hang isolation), render the content area at 1100x800 with the CPU renderer, record load
//! time, JS errors and a blank-render check, hibernate the tab, then revive it in another
//! FRESH process and compare pixels and check that page JS still runs.
//!
//!   corpus <list> <out-dir> [--jobs N] [--shard K/N] [--limit N] [name...]
//!   corpus --summary <out-dir>...      (merge shards' results.jsonl into one summary)
//!   corpus --compare <old> <new>       (per-site regressions -> <new>/compare.json, exit 1 if any)
//!
//! <list>: "name url" lines (tests/corpus-top30.txt, tests/corpus/tranco-top500.txt).
//! Writes <out>/<name>.log (network trace + child stderr), half-size PNGs only for failures
//! (<name>-blank.png, <name>-loaded.png + <name>-revived.png when the revive differs),
//! <out>/results.jsonl (one row per site), results.csv, summary.md and summary.json (rates;
//! `bench --compare old/summary.json new/summary.json` diffs two runs). Each site gets a
//! scratch data folder <out>/data/<name> (deleted afterwards unless SARKO_CORPUS_KEEP=1).
//! Env: CORPUS_SECS=20 load cap, CORPUS_NOJS=1 page scripts off, CORPUS_SCROLL=<px> scroll
//! before rendering. Exit code 0 unless the crash rate is above CORPUS_MAX_CRASH_PCT (if set).

use blitz_arena::arena::{self, Arena};
use blitz_arena::common;
use blitz_arena::engine::*;
use blitz_arena::net;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[global_allocator]
static GLOBAL: arena::Router = arena::Router;

const W: usize = 1100;
const H: usize = 800;
/// Extra time over the load cap before a child counts as hung and is killed.
const HANG_GRACE: Duration = Duration::from_secs(45);

fn main() {
    blitz_arena::logging::init(None, true); // stderr only (src/logging)
    // SpiderMonkey runs on the page thread; never return from main (common::on_page_thread).
    std::process::exit(if common::on_page_thread(run) { 0 } else { 101 })
}

fn run() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Pixel comparisons and paint timings decode in the paint call (imagecodec workers).
    if std::env::var_os("SARKO_SYNC_DECODE").is_none() {
        // SAFETY: start of the page thread, before any other thread reads the environment.
        unsafe { std::env::set_var("SARKO_SYNC_DECODE", "1") };
    }
    match args.first().map(String::as_str) {
        Some("--child-load") => child_load(&args[1], &args[2], Path::new(&args[3])),
        Some("--child-revive") => child_revive(&args[1], Path::new(&args[2])),
        Some("--summary") => {
            let dirs: Vec<PathBuf> = args[1..].iter().map(PathBuf::from).collect();
            let rows: Vec<Value> = dirs.iter().flat_map(|d| read_rows(d)).collect();
            write_summary(&dirs[0], &rows);
        }
        Some("--compare") if args.len() == 3 => compare(Path::new(&args[1]), Path::new(&args[2])),
        Some(_) if args.len() >= 2 => parent(&args),
        _ => eprintln!("usage: corpus <list> <out-dir> [--jobs N] [--shard K/N] [--limit N] [name...] | corpus --summary <out-dir>... | corpus --compare <old-dir> <new-dir>"),
    }
    end_now();
}

/// End the process at once. Dropping the App (its hibernated arena is unmapped) or running the
/// CRT exit path with fetches in flight faults (an ImageHandler's Sender dropped in arena
/// memory) and the js_sm crash reporter then deadlocks, so a child never ends
/// (tasks/backlog.md). Result lines are already written (stdout is line-buffered).
fn end_now() -> ! {
    #[cfg(windows)]
    // SAFETY: ends this process; nothing runs after it.
    unsafe {
        windows_sys::Win32::System::Threading::TerminateProcess(windows_sys::Win32::System::Threading::GetCurrentProcess(), 0);
    }
    std::process::exit(0);
}

// ------------------------------------------------------------------------------ child side

fn new_app(dir: PathBuf) -> (App, Arena) {
    string_cache::set_dynamic_set_locator(atom_locator);
    assert!(foldhash::set_global_seed(profile_seed(&dir)), "hash seed already set");
    let files = common::pack::map();
    let statics = prewarm(&files);
    let statics_fp = blitz_arena::common::statics_fp(&statics);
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
        js_enabled: std::env::var_os("CORPUS_NOJS").is_none(),
        renderer: None,
        files,
        statics_fp,
        chrome: Some(chrome),
        chrome_buf: Vec::new(),
        chrome_dirty: true,
        content_dirty: true,
        anim_frames: Default::default(),
        edit: None,
        w: W,
        h: H + CHROME_H,
        hover: None,
        status: String::new(),
        exiting: false,
        shell: Default::default(),
        overrides: Default::default(),
        remote: None,
        insets: Default::default(),
        events: None,
        host_lines: Vec::new(),
        idle_after: Duration::from_secs(3600),
        visible: true,
        shown_views: Vec::new(),
        waking: None,
        dir,
    };
    (app, statics)
}

/// Hard faults (access violations, aborts in SpiderMonkey) skip the panic hook: print their
/// code, address (no ASLR: look it up in corpus.map) and a backtrace for the parent to group.
#[cfg(windows)]
fn fault_report() {
    use windows_sys::Win32::System::Diagnostics::Debug::*;
    unsafe extern "system" fn on_fatal(ep: *const EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the OS passes valid exception pointers to the filter.
        let (code, addr) = unsafe { ep.as_ref().and_then(|e| e.ExceptionRecord.as_ref()).map_or((0, 0), |r| (r.ExceptionCode as u32, r.ExceptionAddress as usize)) };
        eprintln!("CORPUS FATAL exception {code:#010x} at {addr:#x}\n{}", std::backtrace::Backtrace::force_capture());
        0 // EXCEPTION_CONTINUE_SEARCH: the process ends as before
    }
    // SAFETY: process-wide settings: no Windows error dialogs (a headless child would hang on
    // one), and a filter that only prints.
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
        SetUnhandledExceptionFilter(Some(on_fatal));
    }
}
#[cfg(not(windows))]
fn fault_report() {}

fn quiet(app: &App) -> bool {
    app.tabs.iter().all(|t| t.doc_req.is_none() && t.pending == 0 && !t.root().is_some_and(|r| r.js.busy())) && QUEUE.lock().unwrap().is_empty()
}

/// Render tab 0's content area (CPU) to 0x00RRGGBB pixels.
fn render(app: &mut App) -> Vec<u32> {
    app.active = 0;
    app.content_dirty = true;
    let mut buf = vec![0u32; app.w * app.h];
    app.render_content(&mut buf);
    buf.split_off(CHROME_H * W)
}

/// Full-size PNG (`half` = false: the scratch copy the revive child compares against) or a
/// half-size one (2x2 box filter) for <out>, kept only for failures (disk budget: 5 GB).
fn write_png(path: &Path, px: &[u32], half: bool) -> std::io::Result<()> {
    let ch = |p: u32, s: u32| (p >> s) & 255;
    let (w, h, rgb): (usize, usize, Vec<u8>) = if half {
        let at = |x: usize, y: usize| px[y * W + x];
        let rgb = (0..H / 2).flat_map(|y| (0..W / 2).map(move |x| (x, y))).flat_map(|(x, y)| {
            let q = [at(2 * x, 2 * y), at(2 * x + 1, 2 * y), at(2 * x, 2 * y + 1), at(2 * x + 1, 2 * y + 1)];
            [16, 8, 0].map(|s| (q.iter().map(|&p| ch(p, s)).sum::<u32>() / 4) as u8)
        });
        (W / 2, H / 2, rgb.collect())
    } else {
        (W, H, px.iter().flat_map(|&p| [ch(p, 16) as u8, ch(p, 8) as u8, ch(p, 0) as u8]).collect())
    };
    let mut enc = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(path)?), w as u32, h as u32);
    enc.set_color(png::ColorType::Rgb);
    enc.write_header()?.write_image_data(&rgb).map_err(std::io::Error::other)
}

fn read_png(path: &Path) -> Option<Vec<u32>> {
    let mut r = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).ok()?)).read_info().ok()?;
    let mut buf = vec![0; r.output_buffer_size()?];
    let info = r.next_frame(&mut buf).ok()?;
    Some(buf[..info.buffer_size()].chunks_exact(3).map(|c| (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32).collect())
}

/// (ink %: pixels not white, luma variance): a blank render has almost no ink or no variance.
fn ink_and_variance(px: &[u32]) -> (f64, f64) {
    let luma: Vec<f64> = px.iter().map(|p| 0.299 * ((p >> 16) & 255) as f64 + 0.587 * ((p >> 8) & 255) as f64 + 0.114 * (p & 255) as f64).collect();
    let mean = luma.iter().sum::<f64>() / luma.len() as f64;
    let var = luma.iter().map(|l| (l - mean).powi(2)).sum::<f64>() / luma.len() as f64;
    let ink = px.iter().filter(|&&p| p & 0xffffff != 0xffffff).count() as f64 * 100.0 / px.len() as f64;
    (ink, var)
}

fn hash(px: &[u32]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    px.hash(&mut h);
    h.finish()
}

/// Run JS in tab 0 after revive: a statement, a DOM query and a timer that must fire.
fn js_alive(app: &mut App) -> bool {
    let tab = &app.tabs[0];
    let (Some(a), Some(r)) = (tab.arena(), tab.root()) else { return false };
    if !r.js.has_ctx() {
        return true; // no page JS before hibernation either: nothing to check
    }
    let ctx = r.js.ctx as *mut blitz_arena::js::Context;
    let ok = a.enter(|| blitz_arena::js::eval(ctx, "globalThis.__corpus_t = 0; setTimeout(() => { globalThis.__corpus_t = document.querySelectorAll('*').length > 0 ? 1 : 2; }, 0); globalThis.__corpus_q = () => globalThis.__corpus_t;", "corpus-revive"));
    let t0 = Instant::now();
    while ok && t0.elapsed() < Duration::from_secs(3) {
        app.pump_network();
        app.tick_js();
        let (Some(a), Some(r)) = (app.tabs[0].arena(), app.tabs[0].root()) else { return false };
        let ctx = r.js.ctx as *mut blitz_arena::js::Context;
        if a.enter(|| blitz_arena::js::call(ctx, "__corpus_q", 0.0, None)) == 1.0 {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

/// --child-load <url> <name> <out>: load, render, hibernate (session in SARKO_DATA).
fn child_load(url: &str, name: &str, out: &Path) {
    fault_report();
    let (mut app, _statics) = new_app(data_dir());
    *net::TRACE.lock().unwrap() = Some(Vec::new());
    let secs: u64 = std::env::var("CORPUS_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(20);
    let t0 = Instant::now();
    app.new_tab(url);
    let mut buf = vec![0u32; app.w * app.h];
    let mut idle_since: Option<Instant> = None;
    let mut timed_out = true;
    // Like the browser loop: paint when dirty (first-paint gate, rAF, animations advance).
    while t0.elapsed() < Duration::from_secs(secs) {
        app.pump_network();
        app.tick_js();
        if app.content_dirty {
            app.content_dirty = false;
            app.render_content(&mut buf);
        }
        // Settled: quiet for 500 ms (scripts that start fetches from timers get their turn).
        match (quiet(&app), idle_since) {
            (true, None) => idle_since = Some(Instant::now()),
            (true, Some(t)) if t.elapsed() > Duration::from_millis(500) => {
                timed_out = false;
                break;
            }
            (false, _) => idle_since = None,
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    let load_ms = t0.elapsed().as_millis() as u64;
    if let Some(dy) = std::env::var("CORPUS_SCROLL").ok().and_then(|v| v.parse().ok()) {
        app.scroll_by(dy);
    }
    let px = render(&mut app);
    let (ink, var) = ink_and_variance(&px);
    if ink < 0.2 || var < 1.0 {
        let _ = write_png(&out.join(format!("{name}-blank.png")), &px, true);
    }
    let tab = &app.tabs[0];
    let root = tab.root();
    let trace = net::TRACE.lock().unwrap().take().unwrap_or_default();
    let doc_status = trace.first().and_then(|l| l.split('\t').next()).unwrap_or("-").to_string();
    let failed = trace.iter().filter(|l| !l.split('\t').next().unwrap_or("").starts_with(['1', '2', '3'])).count();
    let mut log = format!("url      {url}\nfinal    {}\ntitle    {}\nload     {load_ms} ms{}\nrequests {} failed {failed}\n--- all (status, ms, bytes, content-type, url)\n", tab.url(), tab.title, if timed_out { " (TIMED OUT)" } else { "" }, trace.len());
    for l in &trace {
        let _ = writeln!(log, "{l}");
    }
    let _ = std::fs::write(out.join(format!("{name}.log")), log);
    let mut v = json!({
        "final_url": tab.url().to_string(), "title": tab.title.chars().take(80).collect::<String>(),
        "load_ms": load_ms, "timed_out": timed_out, "doc_status": doc_status, "requests": trace.len(), "failed_requests": failed,
        "js_errors": root.as_ref().map_or(0, |r| r.js.errors), "scripts": root.as_ref().map_or(0, |r| r.js.scripts.len()),
        "arena_mb": tab.arena().map_or(0.0, |a| a.used() as f64 / 1048576.0),
        "ink_pct": (ink * 100.0).round() / 100.0, "luma_var": var.round(), "blank": ink < 0.2 || var < 1.0, "hash": hash(&px).to_string(),
    });
    // Hibernate for the revive child. Durable like a session save (exiting = true).
    app.active = 0;
    app.exiting = true;
    // A page that never went quiet (polling, streaming) may still have a moment with nothing in
    // flight: keep pumping and retry for a while, as a browser hibernating a background tab would.
    // Page JS runs between attempts, so the revive reference is the render taken right before
    // the attempt that succeeded (nothing runs between a render and its sleep attempt).
    let t = Instant::now();
    let mut reference = px;
    let mut slept = app.sleep(0);
    while slept.is_err() && t.elapsed() < Duration::from_secs(10) {
        app.pump_network();
        app.tick_js();
        std::thread::sleep(Duration::from_millis(16));
        reference = render(&mut app);
        slept = app.sleep(0);
    }
    if slept.is_ok() {
        let _ = write_png(&data_dir().join("load.png"), &reference, false);
    }
    match slept {
        Ok((ms, bytes)) => {
            v["hibernated"] = json!(true);
            v["hib_ms"] = json!((ms * 10.0).round() / 10.0);
            v["snap_mb"] = json!((bytes as f64 / 1048576.0 * 10.0).round() / 10.0);
            app.save_session(); // other tabs (popups) hibernate too; session.txt lists them
        }
        Err(e) => {
            v["hibernated"] = json!(false);
            v["hib_error"] = json!(e);
        }
    }
    v["hib_wall_ms"] = json!(t.elapsed().as_millis() as u64);
    println!("CORPUS {v}");
    end_now();
}

/// --child-revive <name> <out>: restore the session in this fresh process, compare pixels
/// with the load render, run JS.
fn child_revive(name: &str, out: &Path) {
    fault_report();
    let (mut app, _statics) = new_app(data_dir());
    let t = Instant::now();
    if !app.restore_session() {
        println!("CORPUS {}", json!({ "revive": "no session" }));
        end_now();
    }
    app.active = 0;
    let revive_ms = t.elapsed().as_secs_f64() * 1000.0;
    // ensure_live reloads the page when the revive fails: that is a failure here.
    let note = app.tabs[0].note.clone();
    if !note.contains("revived in") {
        println!("CORPUS {}", json!({ "revive": "failed", "revive_error": format!("{} {}", app.status, note) }));
        end_now();
    }
    let px = render(&mut app);
    let expect = read_png(&data_dir().join("load.png")).unwrap_or_default();
    let diff = px.iter().zip(&expect).filter(|(a, b)| (**a & 0xffffff) != (**b & 0xffffff)).count();
    let diff_pct = if expect.len() == px.len() { diff as f64 * 100.0 / px.len() as f64 } else { 100.0 };
    if diff > 0 {
        let _ = write_png(&out.join(format!("{name}-loaded.png")), &expect, true);
        let _ = write_png(&out.join(format!("{name}-revived.png")), &px, true);
    }
    let errors0 = app.tabs[0].root().map_or(0, |r| r.js.errors);
    let js = js_alive(&mut app);
    let v = json!({
        "revive": if diff == 0 { "identical" } else { "differs" }, "revive_ms": (revive_ms * 10.0).round() / 10.0,
        "diff_pct": (diff_pct * 1000.0).round() / 1000.0, "js_after_revive": js,
        "js_errors_after_revive": app.tabs[0].root().map_or(0, |r| r.js.errors).saturating_sub(errors0),
    });
    println!("CORPUS {v}");
    end_now();
}

// ----------------------------------------------------------------------------- parent side

struct Ran {
    row: Option<Value>,
    status: String,
    stderr: String,
    secs: f64,
}

/// Run a child with a hard timeout; a child still running then is killed (it is ours).
fn run_child(args: &[&str], data: &Path, timeout: Duration) -> Ran {
    let t0 = Instant::now();
    let child = Command::new(std::env::current_exe().expect("exe path"))
        .args(args)
        .env("SARKO_DATA", data)
        .env("RUST_BACKTRACE", "1")
        .env("SARKO_LOG", "info,page-console=info")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return Ran { row: None, status: format!("spawn failed: {e}"), stderr: String::new(), secs: 0.0 },
    };
    // Drain both pipes on threads so a chatty child never blocks on a full pipe.
    let drain = |mut r: Box<dyn std::io::Read + Send>| {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = r.read_to_end(&mut b);
            String::from_utf8_lossy(&b).into_owned()
        })
    };
    let out = drain(Box::new(child.stdout.take().expect("stdout pipe")));
    let err = drain(Box::new(child.stderr.take().expect("stderr pipe")));
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break format!("exit {}", s.code().map_or("signal".into(), |c| format!("{c:#x}"))),
            Ok(None) if t0.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                break "hang".to_string();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => break format!("wait failed: {e}"),
        }
    };
    let (stdout, stderr) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
    let row = stdout.lines().find_map(|l| l.strip_prefix("CORPUS ")).and_then(|l| serde_json::from_str(l).ok());
    Ran { row, status, stderr, secs: t0.elapsed().as_secs_f64() }
}

/// A crash's signature: the panic message and location, or the fatal exception code plus the
/// first named frames of its backtrace.
fn crash_signature(stderr: &str) -> String {
    let lines: Vec<&str> = stderr.lines().collect();
    if let Some(i) = lines.iter().position(|l| l.contains("panicked at")) {
        let at = lines[i].split("panicked at").nth(1).unwrap_or("").trim().trim_end_matches(':');
        let msg = lines.get(i + 1).copied().unwrap_or("").trim();
        return format!("panic: {} @ {at}", msg.chars().take(160).collect::<String>());
    }
    // js_sm's reporter (src/js_sm/world.rs) replaces ours once JS starts: code and fault
    // address (no ASLR: the same bug faults at the same address; look it up in corpus.map).
    // Log lines carry a "time ERROR crash: " prefix (src/logging).
    if let Some(l) = lines.iter().find_map(|l| l.find("CRASH code").or_else(|| l.find("CRASH signal")).map(|i| &l[i..])) {
        let w: Vec<&str> = l.split_whitespace().collect();
        let reason = l.split("MOZ_CRASH reason: ").nth(1).and_then(|r| r.split(", live").next()).filter(|r| *r != "-").unwrap_or("");
        return format!("fatal {} at {} {reason}", w.get(2).unwrap_or(&"?"), w.get(4).unwrap_or(&"?").trim_end_matches(',')).trim().to_string();
    }
    if let Some(i) = lines.iter().position(|l| l.starts_with("CORPUS FATAL")) {
        // First frames that name a function (skip the filter itself and std's backtrace code).
        let frames: Vec<&str> = lines[i + 1..]
            .iter()
            .filter_map(|l| l.trim().split_once(": ").map(|(_, f)| f))
            .filter(|f| !f.contains("backtrace") && !f.contains("on_fatal") && !f.starts_with("<unknown>") && !f.contains("UnhandledExceptionFilter") && !f.starts_with("Rtl") && !f.starts_with("Ki"))
            .take(3)
            .collect();
        let code = lines[i].split_whitespace().nth(3).unwrap_or("?");
        return format!("fatal {code}: {}", frames.join(" < "));
    }
    "no message".into()
}

/// Message lines of `[js error]` output, normalised for grouping (URLs, numbers, quoted names).
fn js_errors(stderr: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    // Page errors are logged as "time ERROR page-console: error: <message>" (src/logging).
    for l in stderr.lines().filter_map(|l| l.split_once(" page-console: error: ").map(|(_, m)| m)) {
        // Stack frames ("fn@url:1:2") and bare locations ("url (inline #0):1:2") carry no message.
        let mut tail = l.rsplitn(3, ':');
        let located = tail.next().is_some_and(|c| !c.is_empty() && c.chars().all(|c| c.is_ascii_digit())) && tail.next().is_some_and(|c| !c.is_empty() && c.chars().all(|c| c.is_ascii_digit()));
        let frame = located && !l.contains(": ");
        if frame || l.trim().is_empty() {
            continue;
        }
        let mut n = String::new();
        for w in l.split_whitespace() {
            let w = if w.contains("://") { "<url>" } else { w };
            n.push_str(&w.chars().map(|c| if c.is_ascii_digit() { '0' } else { c }).collect::<String>());
            n.push(' ');
        }
        let n: String = n.trim().chars().take(140).collect();
        if !out.contains(&n) {
            out.push(n);
        }
    }
    out.truncate(30);
    out
}

fn one_site(name: &str, url: &str, out: &Path) -> Value {
    let data = out.join("data").join(name);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::create_dir_all(&data);
    let secs: u64 = std::env::var("CORPUS_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(20);
    let load = run_child(&["--child-load", url, name, &out.display().to_string()], &data, Duration::from_secs(secs) + HANG_GRACE);
    let mut v = load.row.clone().unwrap_or_else(|| json!({}));
    v["name"] = json!(name);
    v["url"] = json!(url);
    v["load_secs"] = json!((load.secs * 10.0).round() / 10.0);
    v["js_error_msgs"] = json!(js_errors(&load.stderr));
    let mut log = format!("--- load child: {}\n{}", load.status, load.stderr);
    // A child that printed its result and then hung or died did so after the measured work
    // (the exit path): keep the row, record the exit.
    if load.row.is_some() && load.status != "exit 0x0" {
        v["exit_problem"] = json!(format!("{} {}", load.status, crash_signature(&load.stderr)));
    }
    v["status"] = json!(match (&load.row, load.status.as_str()) {
        (None, "hang") => "hang",
        (Some(r), _) if !r["doc_status"].as_str().unwrap_or("").starts_with(['2', '3']) => "netfail",
        (Some(_), _) => "ok",
        (None, _) => "crash",
    });
    if v["status"] == "crash" {
        v["crash"] = json!(crash_signature(&load.stderr));
        v["crash_exit"] = json!(load.status);
    }
    if v["hibernated"] == true {
        let rev = run_child(&["--child-revive", name, &out.display().to_string()], &data, Duration::from_secs(60));
        let _ = write!(log, "\n--- revive child: {}\n{}", rev.status, rev.stderr);
        match rev.row {
            Some(r) => {
                for (k, x) in r.as_object().into_iter().flatten() {
                    v[k] = x.clone();
                }
            }
            None if rev.status == "hang" => v["revive"] = json!("hang"),
            None => {
                v["revive"] = json!("crash");
                v["revive_crash"] = json!(crash_signature(&rev.stderr));
                v["revive_exit"] = json!(rev.status);
            }
        }
    }
    let path = out.join(format!("{name}.log"));
    let prev = std::fs::read_to_string(&path).unwrap_or_default();
    let _ = std::fs::write(&path, prev + &log);
    if std::env::var_os("SARKO_CORPUS_KEEP").is_none() {
        let _ = std::fs::remove_dir_all(&data);
    }
    v
}

fn parent(args: &[String]) {
    let list = std::fs::read_to_string(&args[0]).expect("url list");
    let out = PathBuf::from(&args[1]);
    std::fs::create_dir_all(&out).expect("out dir");
    let flag = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
    let jobs: usize = flag("--jobs").and_then(|v| v.parse().ok()).unwrap_or(4).max(1);
    let limit: usize = flag("--limit").and_then(|v| v.parse().ok()).unwrap_or(usize::MAX);
    let shard: Option<(usize, usize)> = flag("--shard").and_then(|s| s.split_once('/').and_then(|(k, n)| Some((k.parse().ok()?, n.parse().ok()?))));
    let values: Vec<&String> = ["--jobs", "--limit", "--shard"].iter().filter_map(|f| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1))).collect();
    let only: Vec<&String> = args[2..].iter().filter(|a| !a.starts_with("--") && !values.contains(a)).collect();
    let sites: Vec<(String, String)> = list
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once(' ').map(|(n, u)| (n.to_string(), u.trim().to_string())))
        .filter(|(n, _)| only.is_empty() || only.iter().any(|o| *o == n))
        .take(limit)
        .enumerate()
        .filter(|(i, _)| shard.is_none_or(|(k, n)| i % n == k - 1))
        .map(|(_, s)| s)
        .collect();
    eprintln!("corpus: {} sites, {jobs} jobs, out {}", sites.len(), out.display());
    // The tranco list is the run's input; results append so an interrupted run can resume
    // (sites already in results.jsonl are skipped).
    let done: Vec<String> = read_rows(&out).iter().filter_map(|r| r["name"].as_str().map(String::from)).collect();
    let next = AtomicUsize::new(0);
    let sink = Mutex::new(std::fs::OpenOptions::new().create(true).append(true).open(out.join("results.jsonl")).expect("results.jsonl"));
    let t0 = Instant::now();
    std::thread::scope(|s| {
        for _ in 0..jobs {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                let Some((name, url)) = sites.get(i) else { break };
                // Snapshots are arena-sized and E: is shared: never fill the disk.
                if free_gb(&out).is_some_and(|g| g < MIN_FREE_GB) {
                    eprintln!("corpus: less than {MIN_FREE_GB} GB free on the output disk, stopping (rerun resumes)");
                    break;
                }
                if done.contains(name) {
                    continue;
                }
                let v = one_site(name, url, &out);
                eprintln!(
                    "corpus: [{}/{}] {name:<24} {:<7} load {:>6} ms  js errors {:>3}  revive {}{}",
                    i + 1,
                    sites.len(),
                    v["status"].as_str().unwrap_or("?"),
                    v["load_ms"].as_u64().unwrap_or(0),
                    v["js_errors"].as_u64().unwrap_or(0),
                    v["revive"].as_str().unwrap_or(v["hib_error"].as_str().map_or("-", |_| "not hibernated")),
                    v["crash"].as_str().map_or(String::new(), |c| format!("  {c}"))
                );
                use std::io::Write;
                let _ = writeln!(sink.lock().unwrap(), "{v}");
            });
        }
    });
    let rows = read_rows(&out);
    write_csv(&out, &rows);
    write_summary(&out, &rows);
    println!("corpus: {:.0} s; results in {}", t0.elapsed().as_secs_f64(), out.display());
    if let Some(max) = std::env::var("CORPUS_MAX_CRASH_PCT").ok().and_then(|v| v.parse::<f64>().ok()) {
        let crashed = rows.iter().filter(|r| is_crash(r)).count();
        if crashed as f64 * 100.0 / rows.len().max(1) as f64 > max {
            std::process::exit(1);
        }
    }
}

/// Stop starting sites below this much free space (owner's rule for the shared E: drive).
const MIN_FREE_GB: f64 = 20.0;

/// Free space (GB) of the volume holding `dir`.
#[cfg(windows)]
fn free_gb(dir: &Path) -> Option<f64> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0u64;
    // SAFETY: NUL-terminated path; the out pointer is valid; the other outputs are optional.
    let ok = unsafe { windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    (ok != 0).then(|| free as f64 / 1e9)
}
#[cfg(unix)]
fn free_gb(dir: &Path) -> Option<f64> {
    let c = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()).ok()?;
    // SAFETY: NUL-terminated path and a zeroed statvfs the call fills.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statvfs(c.as_ptr(), &mut st) } == 0).then(|| st.f_bavail as f64 * st.f_frsize as f64 / 1e9)
}

fn read_rows(dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(dir.join("results.jsonl")).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

fn is_crash(r: &Value) -> bool {
    r["status"] == "crash" || r["revive"] == "crash"
}

/// A site's problems, for before/after comparison. Network failures say nothing about the
/// engine (live sites), so such a row has no comparable problems (None).
fn problems(r: &Value) -> Option<Vec<&'static str>> {
    if r["status"] == "netfail" {
        return None;
    }
    let checks: [(&str, bool); 7] = [
        ("load crash", r["status"] == "crash"),
        ("load hang", r["status"] == "hang"),
        ("blank", r["status"] == "ok" && r["blank"] == true),
        ("revive crash", r["revive"] == "crash"),
        ("revive hang", r["revive"] == "hang"),
        ("revive failed", matches!(r["revive"].as_str(), Some("failed" | "no session"))),
        ("revive differs", r["revive"] == "differs"),
    ];
    Some(checks.iter().filter(|c| c.1).map(|c| c.0).collect())
}

/// --compare <old> <new>: per-site problems that appeared (regressions) or went away (fixed)
/// between two runs, as <new>/compare.json; exit 1 on any regression (quality-gates nightly).
fn compare(old: &Path, new: &Path) {
    let before: HashMap<String, Value> = read_rows(old).into_iter().filter_map(|r| Some((r["name"].as_str()?.to_string(), r))).collect();
    let (mut regressed, mut fixed) = (Vec::new(), Vec::new());
    let mut compared = 0;
    for r in read_rows(new) {
        let Some(name) = r["name"].as_str() else { continue };
        let (Some(a), Some(b)) = (before.get(name).and_then(problems), problems(&r)) else { continue };
        compared += 1;
        let new_p: Vec<_> = b.iter().filter(|p| !a.contains(p)).collect();
        let gone: Vec<_> = a.iter().filter(|p| !b.contains(p)).collect();
        if !new_p.is_empty() {
            regressed.push(json!({ "name": name, "problems": new_p }));
        }
        if !gone.is_empty() {
            fixed.push(json!({ "name": name, "problems": gone }));
        }
    }
    let v = json!({ "compared": compared, "regressed": regressed, "fixed": fixed });
    let _ = std::fs::write(new.join("compare.json"), serde_json::to_string_pretty(&v).unwrap_or_default());
    println!("corpus compare: {compared} sites, {} regressed, {} fixed", regressed.len(), fixed.len());
    for (tag, list) in [("regressed", &regressed), ("fixed", &fixed)] {
        for x in list {
            println!("  {tag:<9} {:<24} {}", x["name"].as_str().unwrap_or("?"), x["problems"]);
        }
    }
    if !regressed.is_empty() {
        std::process::exit(1);
    }
}

fn write_csv(out: &Path, rows: &[Value]) {
    let cols = ["name", "url", "status", "load_ms", "timed_out", "doc_status", "js_errors", "blank", "ink_pct", "arena_mb", "hibernated", "hib_ms", "snap_mb", "revive", "revive_ms", "diff_pct", "js_after_revive", "crash", "crash_exit", "revive_crash", "revive_exit", "exit_problem", "hib_error"];
    let mut s = cols.join(",") + "\n";
    for r in rows {
        let cells: Vec<String> = cols
            .iter()
            .map(|c| match &r[*c] {
                Value::Null => String::new(),
                Value::String(x) => format!("\"{}\"", x.replace('"', "'")),
                x => x.to_string(),
            })
            .collect();
        s += &(cells.join(",") + "\n");
    }
    let _ = std::fs::write(out.join("results.csv"), s);
}

/// summary.md for people, summary.json (rates; bench --compare compatible: a "meta" object and
/// numbers) for the nightly gate (tasks/quality-gates.md).
fn write_summary(dir: &Path, rows: &[Value]) {
    let md = summary(rows);
    println!("{md}");
    let _ = std::fs::write(dir.join("summary.md"), md);
    let n = rows.len().max(1) as f64;
    let count = |f: &dyn Fn(&Value) -> bool| rows.iter().filter(|r| f(r)).count() as f64;
    let ok = count(&|r| r["status"] == "ok").max(1.0);
    let hib = count(&|r| r["hibernated"] == true).max(1.0);
    let r2 = |x: f64| (x * 100.0).round() / 100.0;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let v = json!({
        "meta": { "timestamp": stamp.to_string(), "sites": rows.len() },
        "corpus": {
            "load_ok_pct": r2(count(&|r| r["status"] == "ok") * 100.0 / n),
            "netfail_pct": r2(count(&|r| r["status"] == "netfail") * 100.0 / n),
            "crash_pct": r2(count(&|r| is_crash(r)) * 100.0 / n),
            "hang_pct": r2(count(&|r| r["status"] == "hang" || r["revive"] == "hang") * 100.0 / n),
            "blank_pct_of_ok": r2(count(&|r| r["status"] == "ok" && r["blank"] == true) * 100.0 / ok),
            "js_error_sites_pct_of_ok": r2(count(&|r| r["status"] == "ok" && r["js_errors"].as_u64().unwrap_or(0) > 0) * 100.0 / ok),
            "hibernated_pct_of_ok": r2(count(&|r| r["status"] == "ok" && r["hibernated"] == true) * 100.0 / ok),
            "revive_identical_pct": r2(count(&|r| r["revive"] == "identical") * 100.0 / hib),
            "revive_failed_pct": r2(count(&|r| matches!(r["revive"].as_str(), Some("failed" | "crash" | "hang" | "no session"))) * 100.0 / hib),
            "js_after_revive_pct": r2(count(&|r| r["js_after_revive"] == true) * 100.0 / hib),
        }
    });
    let _ = std::fs::write(dir.join("summary.json"), serde_json::to_string_pretty(&v).unwrap_or_default());
}

fn pct(n: usize, d: usize) -> String {
    format!("{n}/{d} ({:.1}%)", n as f64 * 100.0 / d.max(1) as f64)
}

fn summary(rows: &[Value]) -> String {
    let n = rows.len();
    let count = |f: &dyn Fn(&Value) -> bool| rows.iter().filter(|r| f(r)).count();
    let ok = count(&|r| r["status"] == "ok");
    let hib = count(&|r| r["hibernated"] == true);
    let mut s = String::new();
    let _ = writeln!(s, "## Corpus summary ({n} sites)\n");
    let _ = writeln!(s, "| metric | value |\n|---|---|");
    let _ = writeln!(s, "| load ok (document 2xx/3xx, no crash/hang) | {} |", pct(ok, n));
    let _ = writeln!(s, "| network failure (document) | {} |", pct(count(&|r| r["status"] == "netfail"), n));
    let _ = writeln!(s, "| crash (load or revive process died) | {} |", pct(count(&|r| is_crash(r)), n));
    let _ = writeln!(s, "| hang (load or revive child killed) | {} |", pct(count(&|r| r["status"] == "hang" || r["revive"] == "hang"), n));
    let _ = writeln!(s, "| process exit failed after the result (crash or hang in exit) | {} |", pct(count(&|r| r["exit_problem"].is_string()), n));
    let _ = writeln!(s, "| load hit the cap (never quiet) | {} |", pct(count(&|r| r["timed_out"] == true), n));
    let _ = writeln!(s, "| blank render (of load ok) | {} |", pct(count(&|r| r["status"] == "ok" && r["blank"] == true), ok));
    let _ = writeln!(s, "| sites with JS errors (of load ok) | {} |", pct(count(&|r| r["status"] == "ok" && r["js_errors"].as_u64().unwrap_or(0) > 0), ok));
    let _ = writeln!(s, "| hibernated (of load ok) | {} |", pct(count(&|r| r["status"] == "ok" && r["hibernated"] == true), ok));
    let _ = writeln!(s, "| revive pixel-identical (of hibernated) | {} |", pct(count(&|r| r["revive"] == "identical"), hib));
    let _ = writeln!(s, "| revive differs < 1% pixels (of hibernated) | {} |", pct(count(&|r| r["revive"] == "differs" && r["diff_pct"].as_f64().unwrap_or(100.0) < 1.0), hib));
    let _ = writeln!(s, "| revive failed / crash / hang (of hibernated) | {} |", pct(count(&|r| matches!(r["revive"].as_str(), Some("failed" | "crash" | "hang" | "no session"))), hib));
    let _ = writeln!(s, "| JS runs after revive (of hibernated) | {} |", pct(count(&|r| r["js_after_revive"] == true), hib));
    let mut loads: Vec<f64> = rows.iter().filter(|r| r["status"] == "ok").filter_map(|r| r["load_ms"].as_f64()).collect();
    loads.sort_by(f64::total_cmp);
    if !loads.is_empty() {
        let _ = writeln!(s, "| load ms median / p90 (of load ok) | {:.0} / {:.0} |", loads[loads.len() / 2], loads[(loads.len() * 9 / 10).min(loads.len() - 1)]);
    }

    // Crash clusters: signature -> sites.
    let mut crashes: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for r in rows {
        let name = r["name"].as_str().unwrap_or("?").to_string();
        for (k, phase) in [("crash", "load"), ("revive_crash", "revive")] {
            if let Some(sig) = r[k].as_str() {
                crashes.entry(format!("[{phase}] {sig}")).or_default().push(name.clone());
            }
        }
    }
    let mut crashes: Vec<_> = crashes.into_iter().collect();
    crashes.sort_by(|a, b| b.1.len().cmp(&a.1.len()));
    let _ = writeln!(s, "\n### Crash clusters\n\n| sites | signature | examples |\n|---|---|---|");
    for (sig, sites) in crashes.iter().take(20) {
        let _ = writeln!(s, "| {} | `{}` | {} |", sites.len(), sig.replace('|', "/"), sites.iter().take(4).cloned().collect::<Vec<_>>().join(", "));
    }
    let hangs: Vec<&str> = rows.iter().filter(|r| r["status"] == "hang" || r["revive"] == "hang").filter_map(|r| r["name"].as_str()).collect();
    if !hangs.is_empty() {
        let _ = writeln!(s, "\nHangs: {}", hangs.join(", "));
    }

    // JS error clusters: normalised message -> sites.
    let mut errs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for r in rows {
        for m in r["js_error_msgs"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            errs.entry(m.to_string()).or_default().push(r["name"].as_str().unwrap_or("?").to_string());
        }
    }
    let mut errs: Vec<_> = errs.into_iter().collect();
    errs.sort_by(|a, b| b.1.len().cmp(&a.1.len()));
    let _ = writeln!(s, "\n### Top JS error messages (sites per message)\n\n| sites | message | examples |\n|---|---|---|");
    for (m, sites) in errs.iter().take(25) {
        let _ = writeln!(s, "| {} | `{}` | {} |", sites.len(), m.replace('|', "/").replace('`', "'"), sites.iter().take(3).cloned().collect::<Vec<_>>().join(", "));
    }

    // Revive mismatches and failures, worst first.
    let mut bad: Vec<&Value> = rows.iter().filter(|r| r["revive"] != "identical" && r["hibernated"] == true).collect();
    bad.sort_by(|a, b| b["diff_pct"].as_f64().unwrap_or(100.0).total_cmp(&a["diff_pct"].as_f64().unwrap_or(100.0)));
    let _ = writeln!(s, "\n### Revive not identical\n\n| site | revive | diff % | JS after |\n|---|---|---|---|");
    for r in bad.iter().take(40) {
        let _ = writeln!(s, "| {} | {} | {} | {} |", r["name"].as_str().unwrap_or("?"), r["revive"].as_str().unwrap_or("?"), r["diff_pct"], r["js_after_revive"]);
    }
    let mut nohib: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for r in rows.iter().filter(|r| r["status"] == "ok" && r["hibernated"] == false) {
        nohib.entry(r["hib_error"].as_str().unwrap_or("?").to_string()).or_default().push(r["name"].as_str().unwrap_or("?").to_string());
    }
    if !nohib.is_empty() {
        let _ = writeln!(s, "\n### Not hibernated (load ok)\n");
        for (e, sites) in &nohib {
            let _ = writeln!(s, "- {e}: {} ({})", sites.len(), sites.iter().take(8).cloned().collect::<Vec<_>>().join(", "));
        }
    }
    s
}
