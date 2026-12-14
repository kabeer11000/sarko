//! `browser --selftest --jsrevive`: cross-process revive of JS-heavy tabs, for any JS backend.
//! Tab 0 is the jstest page plus a hot function warmed until the JIT has compiled it; tab 1 is
//! react.dev. The session is hibernated, a child process restores it and calls the hot
//! function first thing. With SpiderMonkey (SARKO_SM_TESTING=1 exposes the engine's testing
//! function `inIon()`), the child must run the parent's Ion code: inIon() true on the first
//! call and no new JIT code pages.

use crate::engine::{App, QUEUE};
use crate::js;
use std::time::{Duration, Instant};

const HOT: &str = r#"
globalThis.__hot = function (n) {
  let s = 0;
  for (let i = 0; i < n; i++) s = (s + i * i) % 1000003;
  globalThis.__ion = typeof inIon === 'function' ? (inIon() ? 1 : 0) : -1;
  return s;
};
globalThis.__probe = function () { return __hot(2000000); };
globalThis.__ionflag = function () { return globalThis.__ion; };
"#;

fn ctx(app: &App, i: usize) -> Option<*mut js::Context> {
    app.tabs[i].root().filter(|r| r.js.has_ctx()).map(|r| r.js.ctx as *mut js::Context)
}

/// Call a global function of tab `i` inside its arena.
fn call(app: &App, i: usize, f: &str) -> f64 {
    match (app.tabs[i].arena(), ctx(app, i)) {
        (Some(a), Some(c)) => a.enter(|| js::call(c, f, 0.0, None)),
        _ => f64::NAN,
    }
}

fn settle(app: &mut App, secs: u64) {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(secs) {
        app.pump_network();
        app.tick_js();
        let idle = app.tabs.iter().all(|t| t.doc_req.is_none() && t.pending == 0 && !t.root().is_some_and(|r| r.js.busy()));
        if idle && QUEUE.lock().unwrap().is_empty() && app.tabs[0].title.starts_with("JS DONE") {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    println!("  (timed out waiting for loads)");
}

#[cfg(feature = "spidermonkey")]
fn jit_bytes(app: &App, i: usize) -> usize {
    app.tabs[i].arena().map_or(0, |a| crate::js_sm::jit_code_bytes(a.slot()))
}
#[cfg(not(feature = "spidermonkey"))]
fn jit_bytes(_: &App, _: usize) -> usize {
    0
}

/// Returns true on success. `jstest_url` is the file URL of tests/js.html.
pub fn run(app: &mut App, child: bool, jstest_url: &str) -> bool {
    println!("engine: {}", {
        crate::select_js_engine();
        js::engine_name()
    });
    if child {
        assert!(app.restore_session(), "no session");
        let expect: f64 = std::env::var("EXPECT").ok().and_then(|v| v.parse().ok()).unwrap_or(f64::NAN);
        app.active = 0;
        app.ensure_live();
        let jit0 = jit_bytes(app, 0);
        let t = Instant::now();
        let v = call(app, 0, "__probe");
        let ms = t.elapsed().as_secs_f64() * 1e3;
        let ion = call(app, 0, "__ionflag");
        let jit1 = jit_bytes(app, 0);
        println!("child: tab 0 first call hot() = {v} (parent {expect}) in {ms:.1} ms, inIon {ion}, JIT code {} KB before, {} KB after", jit0 / 1024, jit1 / 1024);
        // QuickJS has no inIon (-1); SpiderMonkey must run the parent's Ion code (1).
        let sm = js::engine_name().starts_with("SpiderMonkey");
        let mut ok = v == expect && ion == if sm { 1.0 } else { -1.0 } && jit0 == jit1;
        app.active = 1;
        app.ensure_live();
        let (a, c) = (app.tabs[1].arena(), ctx(app, 1));
        let react = match (a, c) {
            // DOM natives after revive (with SARKO_BINDINGS=gen: the generated bindings, src/bindings).
            (Some(a), Some(c)) => a.enter(|| js::eval(c, "globalThis.__alive = (typeof React === 'object' || document.querySelectorAll('*').length > 0) ? 1 : 0;\n{ const h = document.documentElement;\n  if (h.parentNode !== document || h.firstChild.parentNode !== h || h.nodeName !== 'HTML' || h.nodeType !== 1 || h.getAttribute('lang') === undefined) throw new Error('DOM after revive'); }", "jsrevive")),
            _ => false,
        };
        let heap = match (app.tabs[1].arena(), ctx(app, 1)) {
            (Some(a), Some(c)) => a.enter(|| js::heap_size(c)),
            _ => 0,
        };
        println!("child: tab 1 {:?}: script ran {react}, js heap {} KB, js errors {}", app.tabs[1].title, heap / 1024, app.tabs[1].root().map_or(0, |r| r.js.errors));
        ok &= react;
        println!("JSREVIVE CHILD {}", if ok { "OK" } else { "FAILED" });
        return ok;
    }
    let _ = std::fs::remove_file(app.dir.join("session.txt"));
    // Safety: single-threaded at this point; the child inherits it.
    unsafe { std::env::set_var("SARKO_SM_TESTING", "1") };
    app.new_tab(jstest_url);
    app.new_tab("https://react.dev/");
    settle(app, 60);
    let a = app.tabs[0].arena().expect("tab 0 live");
    let c = ctx(app, 0).expect("tab 0 has JS");
    a.enter(|| js::eval(c, HOT, "jsrevive"));
    let mut v = 0.0;
    for _ in 0..30 {
        v = call(app, 0, "__probe");
    }
    let ion = call(app, 0, "__ionflag");
    println!("parent: {} | tab 1 {:?}", app.tabs[0].title, app.tabs[1].title);
    println!("parent: hot() = {v}, inIon {ion}, JIT code {} KB, js errors {} / {}", jit_bytes(app, 0) / 1024, app.tabs[0].root().map_or(0, |r| r.js.errors), app.tabs[1].root().map_or(0, |r| r.js.errors));
    println!("hibernating both tabs (save_session) and reviving them in a new process");
    app.save_session();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--selftest-child", "--jsrevive"])
        .env("EXPECT", format!("{v}"))
        .output()
        .unwrap();
    print!("{}", String::from_utf8_lossy(&out.stdout));
    let err = String::from_utf8_lossy(&out.stderr);
    if !err.trim().is_empty() {
        println!("--- child stderr ---\n{}", err.lines().take(20).collect::<Vec<_>>().join("\n"));
    }
    let ok = out.status.success() && String::from_utf8_lossy(&out.stdout).contains("JSREVIVE CHILD OK");
    println!("JSREVIVE {}", if ok { "PASS" } else { "FAIL" });
    ok
}
