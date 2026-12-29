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

/// --child-firstload <profile> <url> <current|legacy> <cap secs>
pub fn child(args: &[String]) {
    let (profile, url, mode, cap) = (PathBuf::from(&args[0]), args[1].clone(), args[2].clone(), args[3].parse::<u64>().unwrap_or(20));
    blitz_arena::loading::set_legacy(mode == "legacy");
    let (br, _statics) = boot(&profile);
    let mut app = br.app;
    app.renderer = Some(Renderer::offscreen(Want::Cpu, W as u32, H as u32));
    let mut buf = vec![0u32; W * H];
    let t0 = Instant::now();
    app.new_tab(&url);
    app.active = 0;
    let d = drive(&mut app, 0, &mut buf, t0, Duration::from_secs(cap));
    let (loaded, frames, changes_after_paint, last_change_ms, frame_ms) = (d.loaded, d.frames, d.changes_after_paint, d.last_change_ms, d.frame_ms);
    let t = &app.tabs[0].load.t;
    let v = json!({
        "url": url, "mode": mode, "loaded": loaded,
        "response_ms": r2(t.response_ms), "parse_ms": r2(t.parse_ms), "scripts_ms": r2(t.scripts_ms), "js_ms": r2(t.js_ms), "image_ms": r2(t.image_ms), "sub_ms": r2(t.sub_ms), "commit_ms": r2(t.commit_ms),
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
    });
    println!("CHILD {v}");
    std::process::exit(0); // skip teardown of in-flight fetch threads
}

/// What `drive` saw from the action at `t0` until the tab settled.
pub struct Drive {
    pub loaded: bool,
    pub frames: u32,
    pub changes_after_paint: u32,
    pub last_change_ms: f64,
    pub frame_ms: Vec<f64>,
    /// First frame presented with tab `i` committed and its first-paint gate open.
    pub paint_ms: Option<f64>,
}

/// Run the browser loop (pump_network, tick_js, render + present when dirty, ~60 Hz) with
/// tab `i` active until it is idle for `SETTLE` or `cap` passes.
pub fn drive(app: &mut App, i: usize, buf: &mut Vec<u32>, t0: Instant, cap: Duration) -> Drive {
    use std::hash::{Hash, Hasher};
    let mut last_hash = None;
    let mut d = Drive { loaded: false, frames: 0, changes_after_paint: 0, last_change_ms: 0.0, frame_ms: Vec::new(), paint_ms: None };
    let mut idle_since: Option<Instant> = None;
    loop {
        let tick = Instant::now();
        app.pump_network();
        app.tick_js();
        if app.content_dirty && !app.hold_paint() {
            app.content_dirty = false;
            let tf = Instant::now();
            app.render_content(buf);
            let px = app.renderer.as_mut().unwrap().present().map(|f| {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                f[CHROME_H * W..].hash(&mut h);
                h.finish()
            });
            d.frame_ms.push(ms(tf));
            d.frames += 1;
            let tab = &app.tabs[i];
            if d.paint_ms.is_none() && tab.doc_req.is_none() && tab.load.gate.is_none() && tab.root().is_some() {
                d.paint_ms = Some(ms(t0));
            }
            if px != last_hash {
                if last_hash.is_some() && tab.load.t.first_paint_ms.is_some() {
                    d.changes_after_paint += 1;
                }
                last_hash = px;
                d.last_change_ms = ms(t0);
            }
        }
        let quiet = idle(app) && !app.content_dirty && app.tabs[i].load.gate.is_none();
        match (quiet, idle_since) {
            (true, None) => idle_since = Some(Instant::now()),
            (false, Some(_)) => idle_since = None,
            _ => {}
        }
        if idle_since.is_some_and(|t| t.elapsed() >= SETTLE) || t0.elapsed() > cap {
            break;
        }
        let backlog = app.next_js_due().is_some_and(|at| at <= blitz_arena::jsdom::now_ms());
        if let Some(rest) = FRAME.checked_sub(tick.elapsed()).filter(|_| !backlog) {
            std::thread::sleep(rest);
        }
    }
    d.loaded = idle_since.is_some();
    d
}

/// Median over runs of every numeric field (first run's non-numeric fields).
pub fn merge(runs: &[Value]) -> Value {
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
    for (name, url) in SITES {
        for mode in ["legacy", "current"] {
            eprintln!("bench: first-load {name} ({mode})");
            let mut rs = Vec::new();
            for _ in 0..runs {
                let (v, _) = spawn_child(&["--child-firstload".into(), cfg.profile.display().to_string(), url.into(), mode.into(), cap.to_string()]);
                rs.push(v);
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
