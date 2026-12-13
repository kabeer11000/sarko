//! First-load suite (bench `--only first`): cold loads of real sites, one fresh child process
//! per load, driven like browser.rs (pump_network, tick_js, render_content + present when
//! dirty, ~60 Hz). Reports the engine's load timeline (loading.rs), time to first paint, time
//! to stable layout (last style/layout pass), visually stable (last frame whose pixels
//! changed), and how often the page visibly changed after first paint. Each site runs with
//! the current pipeline and with `legacy` (the pre-gate pipeline, loading::set_legacy), so
//! the gate's effect is visible in every report. Methodology: tasks/first-load.md.

use super::*;

pub const SITES: [(&str, &str); 8] = [
    ("example", "https://example.com/"),
    ("hn", "https://news.ycombinator.com/"),
    ("wikipedia", "https://en.wikipedia.org/wiki/Web_browser"),
    ("mdn", "https://developer.mozilla.org/en-US/docs/Web/CSS/display"),
    ("github", "https://github.com/servo/servo"),
    ("rustlang", "https://www.rust-lang.org/"),
    ("panes", "https://panes.kabeers.network/"),
    ("docsrs", "https://docs.rs/"),
];

/// After the page goes idle (no request, script or dirty frame), keep the loop running this
/// long to catch late changes (timers, late fonts).
const SETTLE: Duration = Duration::from_millis(1500);
const FRAME: Duration = Duration::from_millis(16);

/// --child-firstload <profile> <url> <current|legacy|warm> <cap secs> <http cache dir>
pub fn child(args: &[String]) {
    use std::hash::{Hash, Hasher};
    let (profile, url, mode, cap) = (PathBuf::from(&args[0]), args[1].clone(), args[2].clone(), args[3].parse::<u64>().unwrap_or(20));
    blitz_arena::loading::set_legacy(mode == "legacy");
    // The suite picks the HTTP cache: an empty folder per cold run, a filled one for `warm`.
    blitz_arena::net::set_cache_dir(args.get(4).map(PathBuf::from));
    let (mut app, _statics) = boot(&profile);
    app.renderer = Some(Renderer::offscreen(Want::Cpu, W as u32, H as u32));
    let mut buf = vec![0u32; W * H];
    let cap = Duration::from_secs(cap);
    let t0 = Instant::now();
    app.new_tab(&url);
    app.active = 0;
    let mut last_hash = None;
    let (mut frames, mut changes_after_paint, mut last_change_ms, mut frame_ms) = (0u32, 0u32, 0.0f64, Vec::new());
    let mut idle_since: Option<Instant> = None;
    loop {
        let tick = Instant::now();
        app.pump_network();
        app.tick_js();
        if app.content_dirty {
            app.content_dirty = false;
            let tf = Instant::now();
            app.render_content(&mut buf);
            let px = app.renderer.as_mut().unwrap().present().map(|f| {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                f[CHROME_H * W..].hash(&mut h);
                h.finish()
            });
            frame_ms.push(ms(tf));
            frames += 1;
            if px != last_hash {
                if last_hash.is_some() && app.tabs[0].load.t.first_paint_ms.is_some() {
                    changes_after_paint += 1;
                }
                last_hash = px;
                last_change_ms = ms(t0);
            }
        }
        let quiet = idle(&app) && !app.content_dirty && app.tabs[0].load.gate.is_none();
        match (quiet, idle_since) {
            (true, None) => idle_since = Some(Instant::now()),
            (false, Some(_)) => idle_since = None,
            _ => {}
        }
        if idle_since.is_some_and(|t| t.elapsed() >= SETTLE) || t0.elapsed() > cap {
            break;
        }
        if let Some(rest) = FRAME.checked_sub(tick.elapsed()) {
            std::thread::sleep(rest);
        }
    }
    let loaded = idle_since.is_some();
    let t = &app.tabs[0].load.t;
    let v = json!({
        "url": url, "mode": mode, "loaded": loaded,
        "response_ms": r2(t.response_ms), "parse_ms": r2(t.parse_ms), "scripts_ms": r2(t.scripts_ms), "commit_ms": r2(t.commit_ms),
        "first_fetch_ms": t.first_fetch_ms.map_or(Value::Null, r2),
        "css": t.css, "css_done_ms": r2(t.css_done_ms), "css_blocking": t.css_blocking, "css_blocking_done_ms": r2(t.css_blocking_done_ms),
        "late_css": t.late_css, "late_fonts": t.late_fonts, "preloads": t.preloads, "preloads_used": t.preloads_used, "fonts": t.fonts, "fonts_done_ms": r2(t.fonts_done_ms), "fonts_dropped": t.fonts_dropped,
        "images": t.images, "images_done_ms": r2(t.images_done_ms), "other": t.other,
        "gate_open_ms": t.gate_open_ms.map_or(Value::Null, r2), "gate_deadline": t.gate_deadline,
        "first_paint_ms": t.first_paint_ms.map_or(Value::Null, r2),
        "stable_layout_ms": r2(t.last_resolve_ms), "visually_stable_ms": r2(last_change_ms),
        "layout_passes": t.resolves, "relayouts_after_paint": t.relayouts, "layout_ms_total": r2(t.resolve_ms), "layout_ms_max": r2(t.max_resolve_ms),
        "frames": frames, "held_frames": t.held_frames, "visible_changes_after_paint": changes_after_paint,
        "frame_ms_median": r2(median(&frame_ms)),
        "title": app.tabs[0].title.clone(),
        // HTTP cache: sub-resources served fresh / revalidated (304) / requested from the network.
        "cache_fresh": blitz_arena::net::cache_stats()[0], "cache_304": blitz_arena::net::cache_stats()[1], "cache_net": blitz_arena::net::cache_stats()[2],
    });
    println!("CHILD {v}");
    std::process::exit(0); // skip teardown of in-flight fetch threads
}

/// Median over runs of every numeric field (first run's non-numeric fields).
fn merge(runs: &[Value]) -> Value {
    let ok: Vec<&Value> = runs.iter().filter(|r| r.get("error").is_none()).collect();
    let Some(first) = ok.first() else { return runs.first().cloned().unwrap_or(Value::Null) };
    let mut out = (*first).clone();
    for (k, v) in first.as_object().unwrap() {
        if v.is_number() {
            let xs: Vec<f64> = ok.iter().filter_map(|r| r[k].as_f64()).collect();
            out[k] = r2(median(&xs));
        }
    }
    out["runs"] = json!(ok.len());
    out
}

pub fn suite(cfg: &Cfg) -> Value {
    let runs = if cfg.quick { 1 } else { 3 };
    let cap = if cfg.quick { 15 } else { 25 };
    let mut rows = Vec::new();
    let cache = |tag: &str| {
        let d = cfg.profile.join(format!("firstload-cache-{tag}"));
        let _ = std::fs::remove_dir_all(&d);
        d.display().to_string()
    };
    for (name, url) in SITES {
        // `warm` = a repeat visit: the HTTP cache holds what one earlier load stored.
        let warm = cache(&format!("warm-{name}"));
        let child = |mode: &str, dir: String| spawn_child(&["--child-firstload".into(), cfg.profile.display().to_string(), url.into(), mode.into(), cap.to_string(), dir]).0;
        child("current", warm.clone());
        for mode in ["legacy", "current", "warm"] {
            eprintln!("bench: first-load {name} ({mode})");
            let mut rs = Vec::new();
            for r in 0..runs {
                rs.push(child(mode, if mode == "warm" { warm.clone() } else { cache(&format!("cold-{r}")) }));
            }
            let mut row = merge(&rs);
            row["name"] = json!(format!("{name}/{mode}"));
            rows.push(row);
        }
    }
    json!({ "runs": runs, "viewport": [W, H - CHROME_H], "pages": rows })
}

pub fn markdown(s: &mut String, r: &Value) {
    let _ = writeln!(s, "## 6. First load (ms since navigation start; median of {} cold runs, fresh process each; CPU renderer)\n", f(&r["runs"]));
    let _ = writeln!(
        s,
        "| site/mode | response | parse | scripts | 1st fetch | css (n/done) | blocking css (n/done) | fonts (n/done/dropped) | images (n/done) | gate open | **1st paint** | **css / fonts applied after paint** | stable layout | visually stable | layout passes (after paint) | layout ms total/max | frames changed after paint | held frames |\n|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|"
    );
    for p in r["pages"].as_array().into_iter().flatten() {
        if let Some(e) = p.get("error") {
            let _ = writeln!(s, "| {} | {} |||||||||||||||||", f(&p["name"]), f(e));
            continue;
        }
        let cap = if p["loaded"] == false { " (cap)" } else { "" };
        let dl = if p["gate_deadline"] == true { " (deadline)" } else { "" };
        let _ = writeln!(
            s,
            "| {} | {} | {} | {} | {} | {} / {} | {} / {} | {} / {} / {} | {} / {} | {}{dl} | **{}** | **{} / {}** | {} | {}{cap} | {} ({}) | {} / {} | {} | {} |",
            f(&p["name"]), f(&p["response_ms"]), f(&p["parse_ms"]), f(&p["scripts_ms"]), f(&p["first_fetch_ms"]), f(&p["css"]), f(&p["css_done_ms"]), f(&p["css_blocking"]), f(&p["css_blocking_done_ms"]),
            f(&p["fonts"]), f(&p["fonts_done_ms"]), f(&p["fonts_dropped"]), f(&p["images"]), f(&p["images_done_ms"]), f(&p["gate_open_ms"]), f(&p["first_paint_ms"]), f(&p["late_css"]), f(&p["late_fonts"]),
            f(&p["stable_layout_ms"]), f(&p["visually_stable_ms"]), f(&p["layout_passes"]), f(&p["relayouts_after_paint"]), f(&p["layout_ms_total"]), f(&p["layout_ms_max"]),
            f(&p["visible_changes_after_paint"]), f(&p["held_frames"])
        );
    }
    let _ = writeln!(s);
}
