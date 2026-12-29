//! Memory and idle-CPU suites (bench `--only mem` / `cpu`): one fresh `--child-mem N` process
//! per N, plus the Edge comparison. Methodology: tasks/bench.md.

use super::*;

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
pub fn child_mem(args: &[String]) {
    let (profile, n, secs): (PathBuf, usize, f64) = (args[0].clone().into(), args[1].parse().unwrap(), args[2].parse().unwrap());
    let (br, _statics) = boot(&profile);
    let mut app = br.app;
    // SARKO_BENCH_RENDER=cpu: the CPU renderer (memory without the GPU device's pools).
    let want = if std::env::var("SARKO_BENCH_RENDER").is_ok_and(|v| v == "cpu") { Want::Cpu } else { Want::Gpu };
    let breakdown = std::env::var_os("SARKO_MEM_BREAKDOWN").is_some();
    let booted = self_mem();
    app.renderer = Some(Renderer::offscreen(want, W as u32, H as u32));
    let opened = self_mem();
    let backend = app.renderer.as_ref().unwrap().backend();
    let snaps = profile.join(format!("mem-snaps-{n}"));
    std::fs::create_dir_all(&snaps).unwrap();
    app.dir = snaps.clone();
    let mut buf = Vec::new();
    warm_up(&mut app, &mut buf);
    let base = self_mem();
    if breakdown {
        let f = |m: (usize, usize)| format!("{:.1}/{:.1}", m.0 as f64 / MIB, m.1 as f64 / MIB);
        eprintln!("startup (private/WS MB): booted {} renderer {} first frame {}", f(booted), f(opened), f(base));
    }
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
    let arena_bg: usize = app.tabs.iter().filter_map(|t| t.arena()).map(|a| a.used()).sum();
    let (cpu_bg, frames_bg) = idle_loop(&mut app, &mut buf, secs);
    // Measured after the idle window: hibernated arenas are unmapped on the arena-release
    // thread, so right after the sleeps their memory was still counted (tens of MB).
    let bg = self_mem();
    if let Err(e) = sleep_tab(&mut app, 0, Duration::from_secs(5)) {
        errors.push(e);
    }
    std::thread::sleep(Duration::from_millis(300)); // arena-release thread, as above
    let all = self_mem();
    // SARKO_MEM_BREAKDOWN=1: what holds the private bytes left after every tab hibernated
    // (tasks/tab-economy.md): the process heap's free blocks, then the renderer.
    if breakdown {
        let mb = |m: (usize, usize)| m.0 as f64 / MIB;
        #[cfg(windows)]
        unsafe {
            windows_sys::Win32::System::Memory::HeapCompact(windows_sys::Win32::System::Memory::GetProcessHeap(), 0);
        }
        let compact = self_mem();
        app.renderer = None;
        blitz_arena::gpu::poll_shared();
        let no_renderer = self_mem();
        let (stencil, self_hosted) = blitz_arena::js_sm::cache_bytes();
        let m = |b: usize| b as f64 / MIB;
        eprintln!(
            "breakdown n={n}: base {:.1} all-hibernated {:.1} heap-compacted {:.1} renderer-dropped {:.1} | stencil cache {:.1} self-hosted {:.1} decoded images {:.1} http memory {:.1}",
            mb(base), mb(all), mb(compact), mb(no_renderer), m(stencil), m(self_hosted), m(blitz_arena::imagecodec::cache_bytes()), m(blitz_arena::net::cache_hot_bytes())
        );
        app.renderer = Some(Renderer::offscreen(want, W as u32, H as u32));
    }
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
pub fn suite_memory(cfg: &Cfg, edge: bool) -> Value {
    let secs = if cfg.quick { 3.0 } else { 10.0 };
    let mut runs = Vec::new();
    let mut edges = Vec::new();
    for n in [1usize, 5, 10, 20] {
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
