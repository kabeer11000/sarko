//! Process mode suite (`bench --only proc`, tasks/process2.md): the same real pages in this
//! process and in sandboxed content processes (what `SARKO_PROCESS=1 browser` runs), side by
//! side: hibernate, revive, tab memory, idle CPU and frame time while scrolling. On a GPU the
//! process column is the content process recording a scene and this process rastering it.
//! Needs `sarko_content` beside the bench exe.

use super::*;
use blitz_arena::ipc::os::Sandbox;
use blitz_arena::ipc::tabs::Tabs;
use blitz_arena::ipc::Msg;
use std::fmt::Write as _;

/// Scroll frames measured per page (40 px each, as a wheel notch).
const FRAMES: usize = 30;
const IDLE_SECS: f64 = 3.0;

pub fn suite(app: &mut App, cfg: &Cfg) -> Value {
    let exe = std::env::current_exe().unwrap().with_file_name(format!("sarko_content{}", std::env::consts::EXE_SUFFIX));
    if !exe.exists() {
        return json!({ "error": format!("{} not found", exe.display()) });
    }
    let n = if cfg.quick { 2 } else { 4 };
    let sites: Vec<(String, String)> = cfg.sites.iter().filter(|(name, _)| name != "hn").take(n).cloned().collect();
    let pages: Vec<Value> = sites
        .iter()
        .map(|(name, url)| {
            println!("proc: {name}");
            json!({ "name": name, "in_process": in_process(app, url), "process": process(app, &exe, cfg, url) })
        })
        .collect();
    json!({ "frames": FRAMES, "idle_secs": IDLE_SECS, "pages": pages })
}

fn gpu_renderer() -> Renderer {
    Renderer::offscreen(Want::GpuNoReadback, W as u32, H as u32)
}

fn in_process(app: &mut App, url: &str) -> Value {
    app.renderer = Some(gpu_renderer());
    let backend = app.renderer.as_ref().unwrap().backend();
    let mut buf = Vec::new();
    app.new_tab(url);
    let i = app.tabs.len() - 1;
    app.active = i;
    if !wait_idle(app, Duration::from_secs(60)) {
        close_all(app);
        return json!({ "error": "page did not settle in 60 s" });
    }
    frame(app, &mut buf);
    let mut times = Vec::new();
    for _ in 0..FRAMES {
        let t = Instant::now();
        app.scroll_by(40.0);
        frame(app, &mut buf);
        times.push(ms(t));
    }
    let arena_mb = app.tabs[i].arena().map_or(0.0, |a| a.used() as f64 / MIB);
    let c0 = self_cpu();
    let t0 = Instant::now();
    while t0.elapsed().as_secs_f64() < IDLE_SECS {
        app.pump_network();
        app.tick_js();
        if app.content_dirty {
            frame(app, &mut buf);
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    let idle_cpu = (self_cpu() - c0) / t0.elapsed().as_secs_f64();
    let hib = sleep_tab(app, i, Duration::from_secs(10));
    let t = Instant::now();
    let woke = app.wake(i);
    let revive_ms = ms(t);
    close_all(app);
    app.renderer = None;
    json!({
        "backend": backend, "frame_ms": r2(median(&times)), "frame_p90_ms": r2(p90(&times)),
        "tab_mb": r2(arena_mb), "idle_cpu_ms_per_s": r2(idle_cpu),
        "hibernate_ms": hib.as_ref().map_or(Value::Null, |(m, _, _)| r2(*m)), "snapshot_mb": hib.as_ref().map_or(Value::Null, |(_, b, _)| r2(*b as f64 / MIB)),
        "revive_ms": if woke.is_ok() { r2(revive_ms) } else { Value::Null },
    })
}

/// Pump until tab i has a frame and nothing loads (or `cap` passes).
fn settle(tabs: &mut Tabs, i: usize, cap: Duration) -> bool {
    let t0 = Instant::now();
    while t0.elapsed() < cap {
        tabs.pump();
        let t = &tabs.tabs[i];
        if t.proc.is_none() {
            return false;
        }
        if !t.loading && !t.rendering && t.frame_w != 0 && !t.dirty {
            return true;
        }
        tabs.request_frame(i);
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

/// One frame of the visible tab: ask, wait, raster the scene here (pixels when not on a GPU).
fn proc_frame(tabs: &mut Tabs, i: usize, r: &mut Renderer) -> bool {
    tabs.tabs[i].dirty = true;
    tabs.request_frame(i);
    let t0 = Instant::now();
    while tabs.tabs[i].rendering && t0.elapsed() < Duration::from_secs(10) {
        tabs.pump();
        std::hint::spin_loop();
    }
    if let Some(p) = &tabs.tabs[i].page {
        r.paint_page((0, CHROME_H as u32, W as u32, (H - CHROME_H) as u32), p, 0);
        r.present();
    } else if let Some(s) = &tabs.tabs[i].scene {
        r.paint_scene(s, (0, CHROME_H as u32, W as u32, (H - CHROME_H) as u32));
        r.present();
    }
    !tabs.tabs[i].rendering
}

fn process(app: &App, exe: &Path, cfg: &Cfg, url: &str) -> Value {
    let data = cfg.profile.join("proc");
    let _ = std::fs::remove_dir_all(&data);
    let mut tabs = Tabs::new(exe.to_path_buf(), Sandbox::AppContainer, profile_seed(&cfg.profile), &data, W as u32, (H - CHROME_H) as u32, W * H);
    let mut r = gpu_renderer();
    tabs.gpu = !r.retains_regions();
    tabs.pack = std::sync::Arc::new(app.files.iter().map(|f| f.1).collect());
    let i = tabs.open(url);
    tabs.active = i;
    if !settle(&mut tabs, i, Duration::from_secs(60)) {
        return json!({ "error": format!("page did not settle in 60 s: {}", tabs.tabs[i].note) });
    }
    proc_frame(&mut tabs, i, &mut r);
    let mut times = Vec::new();
    for _ in 0..FRAMES {
        let t = Instant::now();
        tabs.send(i, &Msg::Wheel { x: 100.0, y: 300.0, dy: 40.0 });
        if !proc_frame(&mut tabs, i, &mut r) {
            break;
        }
        times.push(ms(t));
    }
    let Some(c) = tabs.tabs[i].proc.as_ref() else { return json!({ "error": "content process gone" }) };
    let (pid, (ws, private)) = (c.child.pid, c.child.memory());
    // Idle CPU of the content process plus this process's loop (the in-process column is one
    // process doing both).
    let (_, _, cpu0, _) = tree_stats(pid);
    let self0 = self_cpu();
    let t0 = Instant::now();
    while t0.elapsed().as_secs_f64() < IDLE_SECS {
        tabs.pump();
        if tabs.tabs[i].dirty {
            proc_frame(&mut tabs, i, &mut r);
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    let (_, _, cpu1, _) = tree_stats(pid);
    let idle_cpu = (cpu1 - cpu0 + self_cpu() - self0) / t0.elapsed().as_secs_f64();
    let hib = tabs.hibernate(i, false);
    let t = Instant::now();
    let revive = tabs.revive(i);
    let live_ms = ms(t);
    json!({
        "backend": if tabs.gpu { format!("scene -> {}", r.backend()) } else { "cpu pixels".to_string() },
        "frame_ms": r2(median(&times)), "frame_p90_ms": r2(p90(&times)),
        "process_private_mb": r2(private as f64 / MIB), "process_ws_mb": r2(ws as f64 / MIB), "idle_cpu_ms_per_s": r2(idle_cpu),
        "hibernate_ms": hib.as_ref().map_or(Value::Null, |(m, _)| r2(*m)), "snapshot_mb": hib.as_ref().map_or(Value::Null, |(_, b)| r2(*b as f64 / MIB)),
        "revive_ms": revive.as_ref().map_or(Value::Null, |m| r2(*m)), "revive_live_ms": if revive.is_ok() { r2(live_ms) } else { Value::Null },
    })
}

pub fn markdown(s: &mut String, r: &Value) {
    if !r.is_object() {
        return;
    }
    if let Some(e) = r.get("error") {
        let _ = writeln!(s, "## Process mode\n\nskipped: {}\n", f(e));
        return;
    }
    let _ = writeln!(s, "## Process mode vs in-process ({} scroll frames, idle {} s; ms unless noted)\n", f(&r["frames"]), f(&r["idle_secs"]));
    let _ = writeln!(s, "| page | mode | backend | frame median | frame p90 | tab MB | idle CPU ms/s | hibernate | snapshot MB | revive | revive until live |\n|---|---|---|---|---|---|---|---|---|---|---|");
    for p in r["pages"].as_array().into_iter().flatten() {
        for (mode, v) in [("in-process", &p["in_process"]), ("process", &p["process"])] {
            if let Some(e) = v.get("error") {
                let _ = writeln!(s, "| {} | {mode} | {} ||||||||| ", f(&p["name"]), f(e));
                continue;
            }
            let tab = if mode == "process" { format!("{} private ({} WS)", f(&v["process_private_mb"]), f(&v["process_ws_mb"])) } else { format!("{} arena", f(&v["tab_mb"])) };
            let _ = writeln!(
                s,
                "| {} | {mode} | {} | {} | {} | {tab} | {} | {} | {} | {} | {} |",
                f(&p["name"]), f(&v["backend"]), f(&v["frame_ms"]), f(&v["frame_p90_ms"]), f(&v["idle_cpu_ms_per_s"]), f(&v["hibernate_ms"]), f(&v["snapshot_mb"]), f(&v["revive_ms"]), f(&v.get("revive_live_ms").cloned().unwrap_or(Value::Null))
            );
        }
    }
    let _ = writeln!(s);
}
