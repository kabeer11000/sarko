//! Render suite (bench `--only render`): per-frame phase times while scrolling, driven like
//! browser.rs (wheel + hover move + input/JS tick, then render_content + chrome + present) on
//! vello_cpu and on the GPU (no readback = surface cost). Phases come from
//! `render::FrameStats`: input (wheel, hover, JS tick), resolve (style + layout), scene
//! (blitz-paint walk), effects (software filters), raster (backend raster + present).
//! Also counts how often each page asks for a repaint with no input (idle repaints/s).
//! Methodology and results: tasks/render-perf.md.

use blitz_arena::chrome::Browser;
use super::*;
use blitz_arena::input::Mods;
use blitz_arena::render::FrameStats;

fn css_fixture(name: &str) -> String {
    let p = blitz_arena::tests_dir().join("css").join(name);
    format!("file:///{}", p.display().to_string().replace('\\', "/"))
}

/// Pages: real sites (long article, link list, glass header) unless --no-net, then fixtures.
fn pages(cfg: &Cfg) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = Vec::new();
    if !cfg.sites.is_empty() {
        for (n, u) in [("wikipedia", "https://en.wikipedia.org/wiki/Web_browser"), ("hn", "https://news.ycombinator.com/")] {
            v.push((n.into(), u.into()));
        }
    }
    v.push(("article".into(), fixture("article.html")));
    v.push(("cards".into(), fixture("cards.html")));
    v.push(("glass".into(), fixture("glass.html")));
    v.push(("panes-header".into(), css_fixture("panes-header.html")));
    // Last: media.rs keeps per-slot video state after a tab closes, and the next document in
    // the slot panics in media::paint (stale node id; reported in tasks/render-perf.md).
    if !cfg.sites.is_empty() {
        v.push(("panes".into(), "https://panes.kabeers.network/".into()));
    }
    v
}

/// Input phases of a frame, ms: wheel (+ input tick: scroll events), hover (pointer move: hit
/// test, mouse events), js (timers, animation frames).
pub(super) struct Input {
    wheel: f64,
    hover: f64,
    js: f64,
}

/// One browser-shaped frame scrolling by `dy`: (input phases, phase stats, GPU ms of a recent
/// frame, total ms).
pub(super) fn scroll_frame(app: &mut Browser, buf: &mut Vec<u32>, dy: f64) -> (Input, FrameStats, f64, f64) {
    let (x, y) = (W as f32 / 2.0, 400.0);
    let t = Instant::now();
    app.app.wheel(x, y, 0.0, dy);
    let t1 = Instant::now();
    app.app.pointer_move(x, y, Mods::default());
    let t2 = Instant::now();
    app.app.tick_input();
    let t3 = Instant::now();
    app.app.tick_js();
    let input = Input { wheel: ms(t) - ms(t1) + ms(t2) - ms(t3), hover: ms(t1) - ms(t2), js: ms(t3) };
    app.app.content_dirty = true;
    app.app.render_content(buf);
    app.paint_chrome();
    let r = app.app.renderer.as_mut().expect("renderer");
    let _ = r.present();
    let (stats, gpu) = (r.last, r.gpu_ms());
    app.app.content_dirty = false;
    (input, stats, gpu, ms(t))
}

/// Frames per second in which the page itself made the content dirty (timers, animations,
/// late loads) with no input, over `secs`, at ~60 Hz.
fn idle_repaints(app: &mut Browser, buf: &mut Vec<u32>, secs: f64) -> f64 {
    let t0 = Instant::now();
    let mut n = 0u32;
    while t0.elapsed().as_secs_f64() < secs {
        app.app.content_dirty = false;
        app.app.pump_network();
        app.app.tick_input();
        app.app.tick_js();
        if app.app.content_dirty {
            n += 1;
            app.app.render_content(buf);
            app.paint_chrome();
            let _ = app.app.renderer.as_mut().expect("renderer").present();
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    n as f64 / secs
}

pub fn suite(app: &mut Browser, cfg: &Cfg) -> Value {
    let frames = if cfg.quick { 30 } else { 90 };
    let cpu = Renderer::offscreen(Want::Cpu, W as u32, H as u32);
    let gpu = Renderer::offscreen(Want::GpuNoReadback, W as u32, H as u32);
    let backends = json!({ "cpu": cpu.backend(), "gpu": gpu.backend() });
    // WARP (the build VM's software DX12 adapter) takes ~1.5 s per frame: CPU numbers only.
    let labels: &[(usize, &str)] = if gpu.backend().contains("Basic Render") || gpu.backend().starts_with("cpu") { &[(0, "cpu")] } else { &[(0, "cpu"), (1, "gpu")] };
    let mut rens = [Some(cpu), Some(gpu)];
    let mut buf = vec![0u32; W * H];
    for r in &mut rens {
        app.app.renderer = r.take();
        warm_up(&mut app.app, &mut buf);
        *r = app.app.renderer.take();
    }
    let cap = Duration::from_secs(if cfg.quick { 12 } else { 20 });
    let mut rows = Vec::new();
    for (name, url) in pages(cfg) {
        eprintln!("bench: render {name}");
        app.app.renderer = rens[0].take();
        app.app.new_tab(&url);
        app.app.active = 0;
        wait_idle(&mut app.app, cap);
        app.render_chrome();
        let idle = idle_repaints(app, &mut buf, if cfg.quick { 2.0 } else { 4.0 });
        let mut row = json!({ "name": name, "url": url, "idle_repaints_per_s": r2(idle) });
        if let Some(root) = app.app.tabs[0].root() {
            row["height_px"] = json!(root.doc.try_root_element().map_or(0.0, |r| r.final_layout().size.height as f64).round());
        }
        rens[0] = app.app.renderer.take();
        for &(k, label) in labels {
            app.app.renderer = rens[k].take();
            if let Some(root) = app.app.tabs[0].root() {
                root.scroll = 0.0;
            }
            let mut dy = 40.0; // px per frame: a fast wheel scroll as browser.rs spreads it
            scroll_frame(app, &mut buf, 0.0); // warm this backend's caches for the page
            const KEYS: [&str; 11] = ["input", "wheel", "hover", "js", "resolve", "scene", "effects", "raster", "gpu", "total", "sum"];
            let mut cols: [Vec<f64>; 11] = Default::default();
            for _ in 0..frames {
                let before = app.app.tabs[0].root().map_or(0.0, |r| r.scroll);
                let (i, s, gpu, total) = scroll_frame(app, &mut buf, dy);
                if app.app.tabs[0].root().is_some_and(|r| r.scroll == before) {
                    dy = -dy; // an end was reached: scroll back
                }
                let input = i.wheel + i.hover + i.js;
                for (c, v) in cols.iter_mut().zip([input, i.wheel, i.hover, i.js, s.resolve, s.scene, s.effects, s.raster, gpu, total, s.total() + input]) {
                    c.push(v);
                }
            }
            for (c, key) in cols.iter().zip(KEYS) {
                row[format!("{label}_{key}_ms")] = r2(median(c));
            }
            row[format!("{label}_total_p90_ms")] = r2(p90(&cols[9]));
            row[format!("{label}_total_max_ms")] = r2(cols[9].iter().cloned().fold(0.0, f64::max));
            rens[k] = app.app.renderer.take();
        }
        rows.push(row);
        close_all(&mut app.app);
    }
    json!({ "frames": frames, "step_px": 40, "viewport": [W, H - CHROME_H], "renderers": backends, "pages": rows })
}

pub fn markdown(s: &mut String, r: &Value) {
    let _ = writeln!(
        s,
        "## Render (scroll, {} frames of {} px, viewport {}; medians in ms)\n\nRenderers: cpu `{}`, gpu `{}` (no readback). input = wheel (+ scroll events) + hover (hit test, mouse events) + js (timers, animation frames); scene = blitz-paint walk without effects; effects = filters (CPU work around GPU filters on the gpu backend); raster = backend raster + submit + present (main thread); gpu = GPU time of the frame (timestamp queries; the GPU works while the CPU builds the next frame).\n",
        f(&r["frames"]), f(&r["step_px"]), f(&r["viewport"]), f(&r["renderers"]["cpu"]), f(&r["renderers"]["gpu"])
    );
    let _ = writeln!(s, "| page | backend | total med | p90 | max | input | wheel | hover | js | resolve | scene | effects | raster | gpu | idle repaints/s |\n|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|");
    for p in r["pages"].as_array().into_iter().flatten() {
        for b in ["cpu", "gpu"] {
            let g = |k: &str| f(&p[format!("{b}_{k}")]);
            let _ = writeln!(
                s,
                "| {} | {b} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                f(&p["name"]),
                g("total_ms"),
                g("total_p90_ms"),
                g("total_max_ms"),
                g("input_ms"),
                g("wheel_ms"),
                g("hover_ms"),
                g("js_ms"),
                g("resolve_ms"),
                g("scene_ms"),
                g("effects_ms"),
                g("raster_ms"),
                g("gpu_ms"),
                f(&p["idle_repaints_per_s"])
            );
        }
    }
    let _ = writeln!(s);
}
