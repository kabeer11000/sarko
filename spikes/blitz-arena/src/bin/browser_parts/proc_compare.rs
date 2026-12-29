//! `browser --selftest --process --compare`: the same window-loop work in one process and with
//! a process per tab: what a page spinning in a script does to the chrome, tab start, scroll
//! frame time and memory per tab. Offscreen GPU; needs network (Wikipedia). tasks/process2.md.

use super::proc_selftest::{serve, stats, turn, until};
use blitz_arena::chrome::Browser;
use blitz_arena::engine::App;
use blitz_arena::input::Mods;
use blitz_arena::ipc::os::self_memory;
use blitz_arena::render::{Renderer, Want};
use std::net::TcpListener;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const WIKI: &str = "https://en.wikipedia.org/wiki/Hibernation_(computing)";

/// Tab i shows a painted page whose title starts with `title`.
fn shown(app: &Browser, i: usize, title: &str) -> bool {
    let Some(t) = app.app.tabs.get(i).filter(|t| t.title.starts_with(title)) else { return false };
    match app.app.remote_tab(i) {
        Some(r) => !r.loading && !r.rendering && !r.dirty && (r.scene.is_some() || !r.frame.is_empty()),
        None => t.doc_req.is_none() && t.pending == 0,
    }
}

fn mb(b: usize) -> f64 {
    b as f64 / 1048576.0
}

pub fn compare(exe: PathBuf, app: &mut Browser) -> bool {
    let Ok(l) = TcpListener::bind("127.0.0.1:0") else { return false };
    let base = format!("http://127.0.0.1:{}", l.local_addr().map_or(0, |a| a.port()));
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || serve(s));
        }
    });
    let scratch = std::env::temp_dir().join(format!("sarko-proc-compare-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&scratch);
    app.app.dir = scratch.clone();
    app.app.renderer = Some(Renderer::offscreen(Want::GpuNoReadback, app.app.w as u32, app.app.h as u32));
    let mut shot = None;
    let ok = run("in-process", app, &base, &mut shot) & {
        blitz_arena::remote::install(&mut app.app, exe, None);
        run("process per tab", app, &base, &mut shot)
    };
    app.app.remote = None;
    app.app.tabs.clear();
    let _ = std::fs::remove_dir_all(&scratch);
    ok
}

/// Say which step failed.
fn step(what: &str, ok: bool) -> bool {
    if !ok {
        println!("  [FAIL] {what}");
    }
    ok
}

/// Ends with every tab closed but one blank one.
fn run(mode: &str, app: &mut Browser, base: &str, shot: &mut Option<Vec<u32>>) -> bool {
    println!("== {mode}");
    app.app.new_tab("about:blank");
    while app.app.tabs.len() > 1 {
        app.app.close_tab(0);
    }
    let mut ok = true;

    // Tab start: how long the new-tab call holds the window loop, and until the page shows.
    // Two at once first (the second finds no started spare), then five one by one.
    let (mut call, mut load) = (Vec::new(), Vec::new());
    for k in 0..7 {
        let t0 = Instant::now();
        app.app.new_tab(&format!("{base}/tall"));
        call.push(t0.elapsed().as_secs_f64() * 1e3);
        if k == 0 {
            continue;
        }
        let i = app.app.active;
        ok &= step("tab start", until(app, |a| shown(a, i, "tall")));
        load.push(t0.elapsed().as_secs_f64() * 1e3);
        if k > 1 {
            app.app.close_tab(i);
            turn(app);
            std::thread::sleep(Duration::from_millis(700)); // the next spare finishes starting
        }
    }
    let (m, x) = stats(&mut call);
    let (lm, lx) = stats(&mut load);
    println!("  tab start: the call blocks the loop median {m:.1} ms, max {x:.1} ms; painted median {lm:.0} ms, max {lx:.0} ms");
    while app.app.tabs.len() > 1 {
        app.app.close_tab(1);
    }

    // Memory and scroll frames on a real page.
    let before = self_memory();
    app.app.new_tab(WIKI);
    let i = app.app.active;
    ok &= step("wiki loads", until(app, |a| shown(a, i, "Hibernation")));
    for _ in 0..50 {
        turn(app);
        std::thread::sleep(Duration::from_millis(20));
    }
    let after = self_memory();
    let grew = |a: usize, b: usize| mb(a) - mb(b);
    match app.app.remote_tab(i).and_then(|t| t.proc.as_ref()) {
        Some(c) => {
            let (ws, private) = c.child.memory();
            println!("  memory: content process {:.0} MB private, {:.0} MB working set; this process grew {:.0} MB private", mb(private), mb(ws), grew(after.1, before.1));
        }
        None => println!("  memory: tab arena {:.0} MB; this process grew {:.0} MB private, {:.0} MB working set", app.app.tabs[i].arena().map_or(0.0, |a| mb(a.used())), grew(after.1, before.1), grew(after.0, before.0)),
    }
    let mut frames = Vec::new();
    for _ in 0..60 {
        app.app.content_dirty = false;
        let t0 = Instant::now();
        app.app.wheel(100.0, 300.0, 0.0, 40.0);
        while t0.elapsed() < Duration::from_secs(5) {
            app.app.tick_js();
            app.apply_tab_events();
            if app.app.content_dirty {
                turn(app);
                frames.push(t0.elapsed().as_secs_f64() * 1e3);
                break;
            }
            std::thread::yield_now();
        }
    }
    let n = frames.len();
    let (m, _) = stats(&mut frames);
    let p90 = frames.get(n * 9 / 10).copied().unwrap_or(0.0);
    println!("  scroll: {n}/60 frames, median {m:.1} ms, p90 {p90:.1} ms");
    ok &= step("scroll frames", n == 60);

    // Find reaches the page.
    app.find_open();
    if let Some(f) = app.shell.find.as_mut() {
        f.query = "hibernation".into();
    }
    app.find_step(0);
    let found = until(app, |a| a.shell.find.as_ref().is_some_and(|f| f.count > 1));
    app.find_step(1);
    let stepped = until(app, |a| a.shell.find.as_ref().is_some_and(|f| f.index == 1));
    println!("  [{}] find: {} matches, next goes to the second", if found && stepped { "PASS" } else { "FAIL" }, app.shell.find.as_ref().map_or(0, |f| f.count));
    ok &= found && stepped;
    app.find_close();
    app.app.close_tab(i);

    // Zoom reaches the page.
    app.app.new_tab(&format!("{base}/width"));
    let i = app.app.active;
    ok &= step("width page", until(app, |a| a.app.tabs[i].title.starts_with("width ")));
    let plain = app.app.tabs[i].title.clone();
    app.zoom_step(1);
    let zoomed = until(app, |a| a.app.tabs[i].title != plain);
    println!("  [{}] zoom: {plain} -> {}", if zoomed { "PASS" } else { "FAIL" }, app.app.tabs[i].title);
    app.set_zoom(1.0);
    ok &= zoomed && step("zoom reset", until(app, |a| a.app.tabs[i].title == plain));
    app.app.close_tab(i);

    // A 150% display: the page's devicePixelRatio, and the pixels against one process.
    let (w, h) = (app.app.w as u32, app.app.h as u32);
    let mut r = Renderer::offscreen(Want::Gpu, w * 3 / 2, h * 3 / 2);
    r.set_scale(1.5);
    let other = app.app.renderer.replace(r);
    app.app.new_tab(&format!("{base}/dpr"));
    let i = app.app.active;
    let ratio = until(app, |a| a.app.tabs[i].title == "dpr 1.5" && shown(a, i, "dpr"));
    for _ in 0..20 {
        turn(app);
        std::thread::sleep(Duration::from_millis(20));
    }
    println!("  [{}] 150% scale: {}", if ratio { "PASS" } else { "FAIL" }, app.app.tabs[i].title);
    ok &= ratio;
    app.app.content_dirty = true;
    app.render_chrome();
    let mut scratch = vec![0u32; app.app.w * app.app.h];
    app.app.render_content(&mut scratch);
    app.paint_chrome();
    let top = (w * 3 / 2) as usize * (h / 2) as usize; // below the browser chrome
    let px = app.app.renderer.as_mut().and_then(|r| r.present()).map_or(Vec::new(), |p| p.get(top..).unwrap_or_default().to_vec());
    match shot.take() {
        None => *shot = Some(px),
        Some(one) => {
            let far = px.iter().zip(&one).filter(|(a, b)| (0..3).any(|k| ((**a >> (8 * k)) & 255).abs_diff((**b >> (8 * k)) & 255) > 48)).count();
            let same = !px.is_empty() && px.len() == one.len() && far * 100 < px.len();
            println!("  [{}] 150% scale: {:.2}% of page pixels differ from one process", if same { "PASS" } else { "FAIL" }, far as f64 * 100.0 / px.len().max(1) as f64);
            ok &= same;
        }
    }
    app.app.close_tab(i);
    app.app.renderer = other;

    // target=_blank and window.open end up as a tab in front.
    for (path, what) in [("blank", "target=_blank link"), ("open", "window.open")] {
        app.app.new_tab(&format!("{base}/{path}"));
        let i = app.app.active;
        ok &= step(what, until(app, |a| shown(a, i, "opener")));
        let tabs = app.app.tabs.len();
        app.app.pointer_down(60.0, 40.0, 0, Mods::default());
        app.app.pointer_up(60.0, 40.0, 0, Mods::default());
        let opened = until(app, |a| a.app.tabs.len() == tabs + 1 && a.app.active == tabs && shown(a, tabs, "tall"));
        println!("  [{}] {what} opens a new tab in front", if opened { "PASS" } else { "FAIL" });
        ok &= opened;
        while app.app.tabs.len() >= tabs {
            app.app.close_tab(app.app.tabs.len() - 1);
        }
    }

    // A page spinning for 3 s: the longest a turn (with an address bar command) takes.
    app.app.new_tab(&format!("{base}/hang"));
    let i = app.app.active;
    ok &= step("hang page", until(app, |a| a.app.tabs[i].title.starts_with("hang") || a.app.tabs[i].title.starts_with("done")));
    let (mut worst, t0) = (0.0f64, Instant::now());
    while t0.elapsed() < Duration::from_secs(8) && !app.app.tabs[i].title.starts_with("done") {
        let t = Instant::now();
        app.command("url");
        turn(app);
        worst = worst.max(t.elapsed().as_secs_f64() * 1e3);
        std::thread::sleep(Duration::from_millis(5));
    }
    app.edit = None;
    println!("  page busy 3 s: longest loop turn with an address bar command {worst:.0} ms");
    app.app.close_tab(i);

    // An endless loop, then the user types another address into that tab.
    app.app.new_tab(&format!("{base}/spin"));
    let i = app.app.active;
    ok &= step("spin page", until(app, |a| a.app.tabs[i].title.starts_with("spin")));
    // Let the loop start (in-process each turn of it lasts until the 10 s watchdog).
    for _ in 0..60 {
        let t = Instant::now();
        turn(app);
        if t.elapsed() > Duration::from_secs(1) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let t0 = Instant::now();
    app.app.load(i, format!("{base}/tall"), true);
    let left = until(app, |a| shown(a, i, "tall"));
    println!("  [{}] navigating a tab stuck in a loop: new page after {:.0} ms", if left { "PASS" } else { "FAIL" }, t0.elapsed().as_secs_f64() * 1e3);
    app.app.close_tab(i);
    ok & left
}
