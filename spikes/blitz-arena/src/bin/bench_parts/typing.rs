//! Typing suite (bench `--only typing`): key-to-paint time per keystroke in a text input and in
//! a textarea (with a page input handler) above a long article (tests/bench/typing.html), on
//! vello_cpu and on the GPU. One keystroke = what browser.rs does for a typed character
//! (`text_input`: keydown, keypress, beforeinput, edit, input, keyup through page JS), then the
//! frame tick (input, JS) and the paint (render_content + chrome + present). Phases come from
//! `render::FrameStats`. Methodology and results: tasks/typing.md.

use blitz_arena::chrome::Browser;
use super::*;
use blitz_arena::input::Mods;

pub fn suite(app: &mut Browser, cfg: &Cfg) -> Value {
    let keys = if cfg.quick { 40 } else { 120 };
    let cpu = Renderer::offscreen(Want::Cpu, W as u32, H as u32);
    let gpu = Renderer::offscreen(Want::GpuNoReadback, W as u32, H as u32);
    let backends = json!({ "cpu": cpu.backend(), "gpu": gpu.backend() });
    let labels: &[(usize, &str)] = if gpu.backend().contains("Basic Render") || gpu.backend().starts_with("cpu") { &[(0, "cpu")] } else { &[(0, "cpu"), (1, "gpu")] };
    let mut rens = [Some(cpu), Some(gpu)];
    let mut buf = vec![0u32; W * H];
    for r in &mut rens {
        app.app.renderer = r.take();
        warm_up(&mut app.app, &mut buf);
        *r = app.app.renderer.take();
    }
    let mut rows = Vec::new();
    // BENCH_TYPING_PAGE="<url> <css selector>": type into a real page's field instead (diagnosis).
    let page = std::env::var("BENCH_TYPING_PAGE").ok().and_then(|v| v.split_once(' ').map(|(u, s)| (u.to_string(), s.to_string())));
    let fields: Vec<String> = match &page {
        Some((_, sel)) => vec![sel.clone()],
        None => vec!["#in".into(), "#ta".into()],
    };
    let url = page.as_ref().map_or_else(|| fixture("typing.html"), |p| p.0.clone());
    for field in &fields {
        for &(k, label) in labels {
            eprintln!("bench: typing {field} {label}");
            app.app.renderer = rens[k].take();
            app.app.new_tab(&url);
            app.app.active = 0;
            wait_idle(&mut app.app, Duration::from_secs(if page.is_some() { 25 } else { 10 }));
            app.render_chrome();
            frame(app, &mut buf);
            // Focus the field with a click, as a user does.
            let rect = app.app.tabs[0].root().and_then(|r| r.doc.query_selector(field).ok().flatten().and_then(|id| r.doc.get_client_bounding_rect(id)));
            let Some(rc) = rect else {
                eprintln!("bench: typing: {field} not found");
                rens[k] = app.app.renderer.take();
                close_all(&mut app.app);
                continue;
            };
            let (x, y) = ((rc.x + 10.0) as f32, (rc.y + rc.height / 2.0) as f32);
            app.app.pointer_move(x, y, Mods::default());
            app.app.pointer_down(x, y, 0, Mods::default());
            app.app.pointer_up(x, y, 0, Mods::default());
            frame(app, &mut buf);
            const COLS: [&str; 7] = ["key", "tick", "resolve", "scene", "raster", "gpu", "total"];
            let mut cols: [Vec<f64>; 7] = Default::default();
            let text = b"the quick brown fox jumps over the lazy dog ";
            // BENCH_TYPING_PROF=<dir>: sample the keystrokes (src/prof.rs; scripts/perf/prof.py).
            let prof = std::env::var("BENCH_TYPING_PROF").ok().and_then(|d| Some((d, blitz_arena::prof::Prof::start()?)));
            for i in 0..keys {
                let c = (text[i % text.len()] as char).to_string();
                let t = Instant::now();
                app.app.text_input(&c);
                let t1 = Instant::now();
                app.app.tick_input();
                app.app.tick_js();
                let t2 = Instant::now();
                let (s, g) = frame(app, &mut buf);
                for (col, v) in cols.iter_mut().zip([ms(t) - ms(t1), ms(t1) - ms(t2), s.resolve, s.scene, s.raster, g, ms(t)]) {
                    col.push(v);
                }
            }
            if let Some((dir, p)) = prof {
                let path = std::path::Path::new(&dir).join(format!("typing-{}-{label}.txt", field.trim_start_matches('#')));
                eprintln!("bench: typing profile {:?} -> {}", p.finish(&path), path.display());
            }
            let mut row = json!({ "field": field, "backend": label, "keys": keys, "url": url });
            for (c, key) in cols.iter().zip(COLS) {
                row[format!("{key}_ms")] = r2(median(c));
            }
            row["total_p90_ms"] = r2(p90(&cols[6]));
            row["total_max_ms"] = r2(cols[6].iter().cloned().fold(0.0, f64::max));
            rows.push(row);
            rens[k] = app.app.renderer.take();
            close_all(&mut app.app);
        }
    }
    json!({ "keys": keys, "viewport": [W, H - CHROME_H], "renderers": backends, "cases": rows })
}

/// Paint like browser.rs when content is dirty: (phase stats, GPU ms of a recent frame).
fn frame(app: &mut Browser, buf: &mut Vec<u32>) -> (blitz_arena::render::FrameStats, f64) {
    if app.app.content_dirty {
        app.app.content_dirty = false;
        app.app.render_content(buf);
    }
    app.paint_chrome();
    let r = app.app.renderer.as_mut().expect("renderer");
    let _ = r.present();
    (r.last, r.gpu_ms())
}

pub fn markdown(s: &mut String, r: &Value) {
    let _ = writeln!(
        s,
        "## Typing (key-to-paint per keystroke, {} keys, viewport {}; medians in ms)\n\nRenderers: cpu `{}`, gpu `{}` (no readback). key = text_input (key events through page JS + edit); tick = input/JS tick; resolve = style + layout; scene = paint walk; raster = backend raster + present; gpu = GPU time of a recent frame.\n",
        f(&r["keys"]), f(&r["viewport"]), f(&r["renderers"]["cpu"]), f(&r["renderers"]["gpu"])
    );
    let _ = writeln!(s, "| field | backend | total med | p90 | max | key | tick | resolve | scene | raster | gpu |\n|---|---|---|---|---|---|---|---|---|---|---|");
    for c in r["cases"].as_array().into_iter().flatten() {
        let g = |k: &str| f(&c[k]);
        let _ = writeln!(
            s,
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            g("field"),
            g("backend"),
            g("total_ms"),
            g("total_p90_ms"),
            g("total_max_ms"),
            g("key_ms"),
            g("tick_ms"),
            g("resolve_ms"),
            g("scene_ms"),
            g("raster_ms"),
            g("gpu_ms")
        );
    }
    let _ = writeln!(s);
}
