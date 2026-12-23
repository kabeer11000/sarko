//! `browser --selftest --stencil` (SARKO_DATA = scratch folder): the on-disk script cache
//! (js_sm/stencil.rs) across processes. A page with a large classic script and a large module
//! loads in this process (compiled, written to `<data>/js`); a child loads it again (both
//! decoded from disk, nothing compiled, and the functions the first load ran decoded with their
//! bytecode: delazifications) and hibernates; a second child revives that session and
//! calls a function compiled lazily from the decoded source for the first time; then the
//! script changes on disk under the same URL and a third child must run the new code.

use crate::engine::App;
use crate::js_sm::stencil;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const STAGE: &str = "SARKO_STENCIL_STAGE";

/// A script well over the cache's 16 KB threshold. `lazy` is only compiled when first called
/// (its source must be in the tab's arena, also after a revive).
fn classic(version: &str) -> String {
    let mut s = format!("globalThis.__big = '{version}';\nglobalThis.__lazy = function (n) {{ let s = 0; for (let i = 0; i < n; i++) s += i % 7; return s + '{version}'; }};\nglobalThis.__hot = function (n) {{ return n * 3; }};\n");
    for i in 0..1500 {
        s += &format!("function f{i}(x) {{ return x + {i}; }}\n");
    }
    s + "globalThis.__sum = f1499(1) + f0(1);\n"
}

fn module() -> String {
    let mut s = String::from("globalThis.__mod = 'm1:' + import.meta.url.endsWith('mod.js');\nexport const v = 1;\n");
    for i in 0..1500 {
        s += &format!("export function g{i}(x) {{ return x * {i}; }}\n");
    }
    s
}

fn dir() -> PathBuf {
    crate::engine::data_dir().join("stencil-selftest")
}

fn page_url() -> String {
    format!("file:///{}", dir().join("index.html").display().to_string().replace('\\', "/"))
}

fn write_site(version: &str) {
    let d = dir();
    let _ = std::fs::create_dir_all(&d);
    let _ = std::fs::write(d.join("index.html"), "<!doctype html><title>t</title><script src=big.js></script><script type=module src=mod.js></script>");
    let _ = std::fs::write(d.join("big.js"), classic(version));
    let _ = std::fs::write(d.join("mod.js"), module());
}

/// `String(expr)` in tab 0 (through document.title).
fn eval(app: &mut App, expr: &str) -> String {
    let tab = &app.tabs[0];
    let (Some(a), Some(r)) = (tab.arena(), tab.root()) else { return "<no tab>".into() };
    if !r.js.has_ctx() {
        return "<no js>".into();
    }
    let ctx = r.js.ctx as *mut crate::js::Context;
    let code = format!("try {{ document.title = 'R:' + String({expr}); }} catch (e) {{ document.title = 'R:ERR ' + e; }}");
    a.enter(|| crate::js::eval(ctx, &code, "stencil-selftest"));
    app.refresh_title(0);
    app.tabs[0].title.strip_prefix("R:").unwrap_or(&app.tabs[0].title).to_string()
}

/// Run the engine until tab 0's scripts have set `__mod` (the module runs last).
fn settle(app: &mut App) -> bool {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(20) {
        app.pump_network();
        app.tick_js();
        if app.tabs[0].root().is_some_and(|r| r.js.has_ctx()) && eval(app, "typeof __mod") == "string" {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

fn check(name: &str, got: &str, want: &str) -> bool {
    let ok = got == want;
    println!("  {} {name}: {got}{}", if ok { "ok  " } else { "FAIL" }, if ok { String::new() } else { format!(" (want {want})") });
    ok
}

/// The page's script results, as both loads must see them.
fn results(app: &mut App, version: &str) -> bool {
    let mut ok = check("classic script ran", &eval(app, "__big"), version);
    ok &= check("module ran with import.meta", &eval(app, "__mod"), "m1:true");
    ok & check("functions of the decoded script", &eval(app, "__sum"), "1501")
}

fn js_files(data: &Path) -> usize {
    std::fs::read_dir(data.join("js")).map_or(0, |d| d.flatten().filter(|e| !e.file_name().to_string_lossy().starts_with("tmp-")).count())
}

fn stats_line(what: &str) -> [u64; 3] {
    let s = stencil::stats();
    println!("  {what}: page scripts compiled {}, decoded from memory {}, from disk {}", s[0], s[1], s[2]);
    s
}

fn child(stage: &str) -> bool {
    let out = std::process::Command::new(std::env::current_exe().unwrap()).args(["--selftest-child", "--stencil"]).env(STAGE, stage).env("SARKO_SM_TESTING", "1").output();
    let Ok(out) = out else { return false };
    print!("{}", String::from_utf8_lossy(&out.stdout));
    let err = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() && !err.trim().is_empty() {
        println!("--- child stderr ---\n{}", err.lines().take(20).collect::<Vec<_>>().join("\n"));
    }
    out.status.success() && String::from_utf8_lossy(&out.stdout).contains(&format!("STENCIL {stage} OK"))
}

pub fn run(app: &mut App, is_child: bool) -> bool {
    let ok = if is_child { run_child(app) } else { run_parent(app) };
    if !is_child {
        let _ = std::fs::remove_dir_all(dir());
    }
    ok
}

fn run_parent(app: &mut App) -> bool {
    let _ = std::fs::remove_file(app.dir.join("session.txt"));
    let _ = std::fs::remove_dir_all(app.dir.join("js"));
    write_site("v1");
    println!("stencil: first load (compile, write to disk)");
    app.new_tab(&page_url());
    let mut ok = settle(app) && results(app, "v1");
    let s = stats_line("first load");
    // Only this process calls __hot (the page's own load runs the same code everywhere). An
    // engine entry once the collection time is over re-encodes the entries with the
    // functions compiled lazily so far (stencil.rs `finish`).
    ok &= check("a function only this process calls", &eval(app, "__hot(2)"), "6");
    std::thread::sleep(stencil::COLLECT + Duration::from_millis(100));
    eval(app, "0");
    stencil::flush();
    let files = js_files(&app.dir);
    ok &= check("compiled both scripts", &(s[0] >= 2).to_string(), "true");
    ok &= check("files in <data>/js", &(files >= 2).to_string(), "true");
    println!("stencil: second process loads the page (decode from disk) and hibernates it");
    ok &= child("load");
    println!("stencil: third process revives that session");
    ok &= child("revive");
    write_site("v2");
    println!("stencil: big.js changed under the same URL; a new process must run the new code");
    ok &= child("stale");
    println!("STENCIL {}", if ok { "PASS" } else { "FAIL" });
    ok
}

fn run_child(app: &mut App) -> bool {
    let stage = std::env::var(STAGE).unwrap_or_default();
    let mut ok;
    match stage.as_str() {
        "load" => {
            app.new_tab(&page_url());
            ok = settle(app) && results(app, "v1");
            let s = stats_line("second process");
            ok &= check("both scripts from disk, none compiled", &format!("{} {}", s[2], s[0]), "2 0");
            // isLazyFunction: SpiderMonkey testing function (SARKO_SM_TESTING). Classic script
            // only: module functions after an export are never lazy (tasks/perf-js.md).
            let lazy = "[__hot, f700].map(f => isLazyFunction(f)).join()";
            ok &= check("what the first process called has bytecode, the rest is lazy", &eval(app, lazy), "false,true");
            app.save_session();
        }
        "revive" => {
            ok = app.restore_session();
            app.active = 0;
            app.ensure_live();
            ok &= results(app, "v1");
            ok &= check("lazy function first called after revive", &eval(app, "__lazy(1000)"), "2997v1");
        }
        "stale" => {
            app.new_tab(&page_url());
            ok = settle(app) && results(app, "v2");
            let s = stats_line("after the change");
            ok &= check("changed script compiled, module from disk", &format!("{} {}", s[0], s[2]), "1 1");
        }
        _ => ok = false,
    }
    println!("STENCIL {stage} {}", if ok { "OK" } else { "FAILED" });
    ok
}
