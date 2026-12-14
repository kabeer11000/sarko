//! Load and render suite (bench `--only load`). Methodology: tasks/bench.md.

use super::*;

/// Suite 3: load + style/layout + first paint per site, scroll frame times (CPU and GPU).
pub fn suite_load(app: &mut App, cfg: &Cfg) -> Value {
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
