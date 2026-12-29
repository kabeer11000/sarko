//! Scroll suite (bench `--only scroll`, tasks/compositor.md): frame times of a paced wheel scroll
//! at display scale 1.25 on the GPU renderer without readback (the window path minus the
//! swapchain), with the page's own animations, video and scroll-driven script running. Sites:
//! tests/bench/cmp-sites.txt (`SARKO_CMP_SITES=a,b` picks). One fresh child per site.
//!
//! A frame is what browser.rs does per turn while the wheel turns: wheel 40 px + pointer move
//! + input/JS tick + style/layout + paint + hand-off, then the loop waits for the next 16.7 ms
//! tick (vsync stand-in). Columns: main-thread ms per frame p50/p95/p99, render-side ms (filter
//! jobs + layer composite + vello encode on the render thread) p50/p95, GPU ms p50/p95, and
//! the share of frames that miss the 16.7 ms budget on either thread (main ms or render-side
//! ms over budget), input-to-present latency p50/p95 (wheel to the frame on the GPU: main +
//! render-side + GPU ms of each frame) and frames the overflow guard held back. A weak machine: run the bench under `start /affinity F` (4 threads).

use super::render::scroll_frame;
use super::*;

/// Display scale of the owner's machine (1920x1080 at 125%).
const SCALE: f64 = 1.25;

fn pct(v: &[f64], p: f64) -> f64 {
    let mut v = v.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    v.get(((v.len() as f64 * p) as usize).min(v.len().saturating_sub(1))).copied().unwrap_or(0.0)
}

/// --child-scroll <profile> <url> <cap secs>
pub fn child(args: &[String]) {
    let (profile, url, cap) = (PathBuf::from(&args[0]), args[1].clone(), args[2].parse::<u64>().unwrap_or(20));
    let frames = std::env::var("SARKO_SCROLL_FRAMES").ok().and_then(|v| v.parse().ok()).unwrap_or(240usize);
    let (mut app, _statics) = boot(&profile);
    // SARKO_SCROLL_VIEW=<w>x<h>: window size in CSS px (1536x826 = a maximized 1920x1080 window
    // at 1.25, scripts/perf/gpu.sh); default W x H.
    if let Some((w, h)) = std::env::var("SARKO_SCROLL_VIEW").ok().and_then(|v| {
        let (w, h) = v.split_once('x')?;
        Some((w.parse().ok()?, h.parse().ok()?))
    }) {
        (app.app.w, app.app.h) = (w, h);
    }
    let dev = |v: usize| (v as f64 * SCALE).ceil() as u32;
    let mut r = Renderer::offscreen(Want::GpuNoReadback, dev(app.app.w), dev(app.app.h));
    r.set_scale(SCALE);
    app.app.renderer = Some(r);
    let mut buf = vec![0u32; app.app.w * app.app.h];
    let t0 = Instant::now();
    app.app.new_tab(&url);
    app.app.active = 0;
    let d = firstload::drive(&mut app.app, 0, &mut buf, t0, Duration::from_secs(cap));
    // Settle: late images, reveal animations, video start.
    let ts = Instant::now();
    while ts.elapsed() < Duration::from_secs(2) {
        app.app.pump_network();
        app.app.tick_input();
        app.app.tick_js();
        if app.app.content_dirty {
            scroll_frame(&mut app, &mut buf, 0.0);
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    let budget = 1000.0 / 60.0;
    let (mut main, mut render, mut gpu, mut miss) = (Vec::new(), Vec::new(), Vec::new(), 0usize);
    let mut parts: [Vec<f64>; 4] = Default::default();
    // Render-thread composite and vello encode/submit (compositor-layers H0).
    let (mut compose, mut vello) = (Vec::new(), Vec::new());
    let mut dy = 40.0;
    let (mut latency, mut held) = (Vec::new(), 0usize);
    let cpu0 = self_cpu();
    let tw = Instant::now();
    let mut next = Instant::now();
    for _ in 0..frames {
        let before = app.app.tabs[0].root().map_or(0.0, |r| r.scroll);
        app.app.pump_network();
        let (_, _, g, total) = scroll_frame(&mut app, &mut buf, dy);
        let rt = app.app.renderer.as_ref().expect("renderer").render_last;
        let side = rt.fx + rt.compose + rt.vello;
        compose.push(rt.compose);
        vello.push(rt.vello);
        main.push(total);
        render.push(side);
        gpu.push(g);
        latency.push(total + side + g);
        held += app.app.renderer.as_mut().is_some_and(|r| r.take_repaint()) as usize;
        for (v, p) in parts.iter_mut().zip(app.app.renderer.as_ref().expect("renderer").gpu_parts()) {
            v.push(p);
        }
        if total > budget || side > budget {
            miss += 1;
        }
        if app.app.tabs[0].root().is_some_and(|r| r.scroll == before) {
            dy = -dy;
        }
        // The next vsync tick (or now, if this frame overran it).
        next += Duration::from_secs_f64(budget / 1000.0);
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            next = now;
        }
    }
    let wall = tw.elapsed().as_secs_f64();
    let v = json!({
        "url": url, "loaded": d.loaded, "frames": frames,
        "main_p50": r2(pct(&main, 0.5)), "main_p95": r2(pct(&main, 0.95)), "main_p99": r2(pct(&main, 0.99)),
        "render_p50": r2(pct(&render, 0.5)), "render_p95": r2(pct(&render, 0.95)),
        "compose_p50": r2(pct(&compose, 0.5)), "vello_p50": r2(pct(&vello, 0.5)), "vello_p95": r2(pct(&vello, 0.95)),
        "gpu_p50": r2(pct(&gpu, 0.5)), "gpu_p95": r2(pct(&gpu, 0.95)),
        "gpu_items_p50": r2(pct(&parts[0], 0.5)), "gpu_compute_p50": r2(pct(&parts[1], 0.5)), "gpu_frame_p50": r2(pct(&parts[2], 0.5)), "gpu_filters_p50": r2(pct(&parts[3], 0.5)),
        "miss_pct": r2(miss as f64 * 100.0 / frames as f64),
        "latency_p50": r2(pct(&latency, 0.5)), "latency_p95": r2(pct(&latency, 0.95)), "held": held,
        "fps": r2(frames as f64 / wall),
        "cpu_ms_per_frame": r2((self_cpu() - cpu0) / frames as f64),
    });
    println!("CHILD {v}");
    std::process::exit(0); // skip teardown of in-flight fetch threads
}

pub fn suite(cfg: &Cfg) -> Value {
    let runs = if cfg.quick { 1 } else { 3 };
    let mut rows = Vec::new();
    for (name, url) in cmp::sites() {
        eprintln!("bench: scroll {name}");
        let rs: Vec<Value> = (0..runs).map(|_| spawn_child(&["--child-scroll".into(), cfg.profile.display().to_string(), url.clone(), "20".into()]).0).collect();
        let mut row = firstload::merge(&rs);
        row["name"] = json!(name);
        rows.push(row);
    }
    json!({ "runs": runs, "scale": SCALE, "viewport_css": [W, H - CHROME_H], "pages": rows })
}

pub fn markdown(s: &mut String, r: &Value) {
    let _ = writeln!(s, "## Scroll frames (median of {} runs, GPU no readback, scale {}, 40 px per 16.7 ms tick, tasks/compositor.md)\n", f(&r["runs"]), f(&r["scale"]));
    let _ = writeln!(s, "| site | main p50 | p95 | p99 | render-side p50 | p95 | GPU p50 | p95 | miss % | fps | CPU ms/frame | latency p50 | p95 | held |\n|---|---|---|---|---|---|---|---|---|---|---|---|---|---|");
    for p in r["pages"].as_array().into_iter().flatten() {
        if let Some(e) = p.get("error") {
            let _ = writeln!(s, "| {} | {} ||||||||||", f(&p["name"]), f(e));
            continue;
        }
        let g = |k: &str| f(&p[k]);
        let _ = writeln!(
            s,
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            g("name"), g("main_p50"), g("main_p95"), g("main_p99"), g("render_p50"), g("render_p95"), g("gpu_p50"), g("gpu_p95"), g("miss_pct"), g("fps"), g("cpu_ms_per_frame"), g("latency_p50"), g("latency_p95"), g("held")
        );
    }
    let _ = writeln!(s);
}
