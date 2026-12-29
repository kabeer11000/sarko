//! Speedometer 3.1 (bench `--only speedometer`; Edge side: scripts/perf/edge.mjs --speedometer;
//! results and hotspots: tasks/speedometer.md). The benchmark is not in the repo: fetch it once
//! with scripts/speedometer/fetch.sh (pinned commit, into .verify/speedometer, or
//! SARKO_SPEEDOMETER=<dir>). It is served from 127.0.0.1 by the WPT static server and every
//! suite runs in its own fresh child (a suite that throws leaves Speedometer waiting forever,
//! so one broken suite must not sink the rest), driven like browser.rs (GPU renderer without
//! readback, a frame when dirty, 16 ms pacing: Speedometer's rAF measurement needs real frames).
//! The score is Speedometer's (1000 / geomean of suite totals) over the suites that finished;
//! `complete` says whether that is all of them.
//!
//! Env: SARKO_SPEEDOMETER_SUITES=a,b (default: the 3.1 default set), SARKO_SPEEDOMETER_ITER=n
//! (default 1 quick / 5 full), SARKO_PROF=<dir> samples each suite into <dir>/<suite>.txt,
//! SARKO_SPEEDOMETER_WARM=1 lets each child finish its script cache writes (js_sm/stencil.rs)
//! before exiting, so later runs load the suites with a warm stencil cache (a repeat visit).

use blitz_arena::chrome::Browser;
use super::cmp::turn;
use super::*;

/// Speedometer 3.1's default suites (the pinned commit's tests.mjs entries not disabled).
const SUITES: &[&str] = &[
    "TodoMVC-JavaScript-ES5", "TodoMVC-JavaScript-ES6-Webpack-Complex-DOM", "TodoMVC-WebComponents", "TodoMVC-React-Complex-DOM",
    "TodoMVC-React-Redux", "TodoMVC-Backbone", "TodoMVC-Angular-Complex-DOM", "TodoMVC-Vue", "TodoMVC-jQuery", "TodoMVC-Preact-Complex-DOM",
    "TodoMVC-Svelte-Complex-DOM", "TodoMVC-Lit-Complex-DOM", "NewsSite-Next", "NewsSite-Nuxt", "Editor-CodeMirror", "Editor-TipTap",
    "Charts-observable-plot", "Charts-chartjs", "React-Stockcharts-SVG", "Perf-Dashboard",
];
/// No progress for this long: the suite threw (or hangs) and Speedometer will never finish.
const STALL: Duration = Duration::from_secs(60);

/// The benchmark copy: SARKO_SPEEDOMETER or <repo>/.verify/speedometer.
fn root() -> PathBuf {
    std::env::var_os("SARKO_SPEEDOMETER").map(PathBuf::from).unwrap_or_else(|| repo().join(".verify/speedometer"))
}

/// Polled from Rust: once Speedometer has results (or gave up), write them as JSON into a
/// <pre id=__sarko_sp> the harness reads back. Progress otherwise.
const POLL: &str = r#"(() => {
  const c = globalThis.benchmarkClient;
  if (!c) return;
  let el = document.getElementById('__sarko_sp');
  if (!el) { el = document.createElement('pre'); el.id = '__sarko_sp'; el.style.display = 'none'; document.documentElement.appendChild(el); }
  if (!c._hasResults) { el.textContent = 'RUN ' + c._finishedTestCount + '/' + c.stepCount + ' ' + (document.getElementById('info-label') || {}).textContent; return; }
  const m = {};
  for (const [k, v] of Object.entries(c.metrics)) if (!k.startsWith('Iteration-')) m[k] = Math.round(v.mean * 1000) / 1000;
  const s = c.metrics.Score;
  el.textContent = 'DONE ' + JSON.stringify({ score: s ? s.mean : null, score_delta: s ? s.delta : null, metrics: m });
})()"#;

fn poll(app: &Browser) -> String {
    let tab = &app.app.tabs[0];
    let (Some(a), Some(r)) = (tab.arena(), tab.root()) else { return String::new() };
    if !r.js.has_ctx() {
        return String::new();
    }
    let ctx = r.js.ctx as *mut blitz_arena::js::Context;
    a.enter(|| {
        blitz_arena::js::eval(ctx, POLL, "speedometer-poll");
        let doc = &r.doc;
        let text = doc.get_element_by_id("__sarko_sp").and_then(|n| doc.get_node(n)).map(|n| n.text_content()).unwrap_or_default();
        arena::outside(|| text.to_string())
    })
}

/// --child-speedometer <profile> <url> <cap secs> <name>
pub fn child(args: &[String]) {
    let (profile, url, cap) = (PathBuf::from(&args[0]), args[1].clone(), args[2].parse::<u64>().unwrap_or(600));
    let name = args.get(3).cloned().unwrap_or_else(|| "speedometer".into());
    let (mut app, _statics) = boot(&profile);
    app.app.renderer = Some(Renderer::offscreen(Want::GpuNoReadback, W as u32, H as u32));
    // After the GPU open: a sample taken while the driver DLLs load deadlocked the sampler
    // (RtlLookupFunctionEntry vs. the loader's function-table lock, prof.rs), and start-up is
    // outside Speedometer's measured time anyway.
    let prof = std::env::var_os("SARKO_PROF").map(PathBuf::from).and_then(|d| blitz_arena::prof::Prof::start().map(|p| (p, d.join(format!("{name}.txt")))));
    let mut buf = vec![0u32; W * H];
    let t0 = Instant::now();
    app.app.new_tab(&url);
    app.app.active = 0;
    let (mut last_poll, mut state, mut changed) = (Instant::now(), String::new(), Instant::now());
    while t0.elapsed() < Duration::from_secs(cap) && changed.elapsed() < STALL {
        let tick = Instant::now();
        let painted = turn(&mut app, &mut buf) != 0;
        if last_poll.elapsed() > Duration::from_millis(250) {
            last_poll = Instant::now();
            let now = poll(&app);
            if now != state {
                changed = Instant::now();
                state = now;
            }
            if state.starts_with("DONE ") {
                break;
            }
        }
        let frame = if painted { 16 } else { 4 };
        if let Some(rest) = Duration::from_millis(frame).checked_sub(tick.elapsed()) {
            std::thread::sleep(rest);
        }
    }
    if let Some((p, path)) = prof {
        let _ = p.finish(&path);
    }
    let errors = app.app.tabs[0].root().map_or(0, |r| r.js.errors);
    let mut v = match state.strip_prefix("DONE ").and_then(|s| serde_json::from_str::<Value>(s).ok()) {
        Some(v) => v,
        None => json!({ "error": format!("{} after {} s: {}", if changed.elapsed() >= STALL { "stalled" } else { "not finished" }, t0.elapsed().as_secs(), if state.is_empty() { "no benchmark client" } else { &state }) }),
    };
    v["wall_s"] = r2(t0.elapsed().as_secs_f64());
    v["js_errors"] = json!(errors);
    let (n, ms) = blitz_arena::js_sm::drain_waits();
    v["sm_drain"] = json!({ "waits": n, "ms": r2(ms) });
    println!("CHILD {v}");
    if std::env::var_os("SARKO_SPEEDOMETER_WARM").is_some() {
        blitz_arena::js_sm::flush_script_cache();
    }
    std::process::exit(0); // skip teardown of in-flight fetch threads
}

pub fn suite(cfg: &Cfg) -> Value {
    let dir = root();
    if !dir.join("index.html").exists() {
        return json!({ "error": format!("no Speedometer at {} (scripts/speedometer/fetch.sh)", dir.display()) });
    }
    let port = blitz_arena::webstd::wpt::serve::start(dir);
    let iter = std::env::var("SARKO_SPEEDOMETER_ITER").ok().and_then(|v| v.parse().ok()).unwrap_or(if cfg.quick { 1 } else { 5 });
    let picked: Vec<String> = std::env::var("SARKO_SPEEDOMETER_SUITES").map_or_else(|_| SUITES.iter().map(|s| s.to_string()).collect(), |s| s.split(',').map(String::from).collect());
    let (mut metrics, mut suites, mut totals) = (serde_json::Map::new(), Vec::new(), Vec::new());
    for name in &picked {
        let url = format!("http://127.0.0.1:{port}/index.html?startAutomatically&iterationCount={iter}&suites={name}");
        eprintln!("bench: speedometer {name}");
        let (v, _) = spawn_child(&["--child-speedometer".into(), cfg.profile.display().to_string(), url, "900".into(), name.clone()]);
        let total = v["metrics"][name.as_str()].as_f64();
        if let Some(m) = v["metrics"].as_object() {
            metrics.extend(m.iter().filter(|(k, _)| *k != "Score" && *k != "Geomean").map(|(k, x)| (k.clone(), x.clone())));
        }
        totals.extend(total);
        suites.push(json!({ "name": name, "total_ms": total, "wall_s": v["wall_s"], "js_errors": v["js_errors"], "sm_drain": v["sm_drain"], "error": v.get("error") }));
    }
    let geomean = (totals.iter().map(|t| t.ln()).sum::<f64>() / totals.len().max(1) as f64).exp();
    json!({
        "iterations": iter, "score": if totals.is_empty() { Value::Null } else { r2(1000.0 / geomean) },
        "suites_ok": totals.len(), "suites_run": picked.len(), "complete": totals.len() == picked.len(),
        "suites": suites, "metrics": metrics,
    })
}

pub fn markdown(s: &mut String, r: &Value) {
    let _ = writeln!(s, "## Speedometer 3.1 ({} iteration(s), fresh process, GPU; Edge: scripts/perf/edge.mjs --speedometer)\n", f(&r["iterations"]));
    if let Some(e) = r.get("error") {
        let _ = writeln!(s, "error: {}\n", f(e));
        return;
    }
    let _ = writeln!(s, "score **{}** over {} of {} suites (1000 / geomean of suite totals, a fresh process per suite)\n", f(&r["score"]), f(&r["suites_ok"]), f(&r["suites_run"]));
    for x in r["suites"].as_array().into_iter().flatten().filter(|x| x["error"].is_string()) {
        let _ = writeln!(s, "- {} failed: {}", f(&x["name"]), f(&x["error"]));
    }
    // Per-suite totals, then the slowest subtests (sync + async), as Speedometer reports them.
    let m = r["metrics"].as_object().cloned().unwrap_or_default();
    let mut suites: Vec<(&String, f64)> = m.iter().filter(|(k, _)| !k.contains('/') && *k != "Score" && *k != "Geomean").map(|(k, v)| (k, v.as_f64().unwrap_or(0.0))).collect();
    suites.sort_by(|a, b| b.1.total_cmp(&a.1));
    let _ = writeln!(s, "| suite | ms |\n|---|---|");
    for (k, v) in suites {
        let _ = writeln!(s, "| {k} | {v:.1} |");
    }
    let mut tests: Vec<(&String, f64)> = m.iter().filter(|(k, _)| k.matches('/').count() == 1).map(|(k, v)| (k, v.as_f64().unwrap_or(0.0))).collect();
    tests.sort_by(|a, b| b.1.total_cmp(&a.1));
    let _ = writeln!(s, "\n| slowest subtests | ms | sync | async |\n|---|---|---|---|");
    for (k, v) in tests.iter().take(15) {
        let part = |p: &str| m.get(&format!("{k}/{p}")).and_then(Value::as_f64).map_or("-".into(), |x| format!("{x:.1}"));
        let _ = writeln!(s, "| {k} | {v:.1} | {} | {} |", part("Sync"), part("Async"));
    }
    let _ = writeln!(s);
}
