//! `browser --selftest --iframes`: frame realms (tests/iframes.html): same-origin access,
//! window relations, a sandboxed (opaque origin) frame, postMessage in both directions with the
//! right source and origin, and a cross-process revive after which the frames still work.

use crate::engine::App;
use std::time::{Duration, Instant};

fn page(name: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join(name);
    format!("file:///{}", path.display().to_string().replace('\\', "/"))
}

/// `String(expr)` evaluated in the active tab's top document (through document.title).
fn eval(app: &mut App, expr: &str) -> String {
    let i = app.active;
    let tab = &app.tabs[i];
    let (Some(a), Some(r)) = (tab.arena(), tab.root()) else { return "<no tab>".into() };
    if !r.js.has_ctx() {
        return "<no js>".into();
    }
    let ctx = r.js.ctx as *mut crate::js::Context;
    let code = format!("try {{ document.title = 'R:' + String({expr}); }} catch (e) {{ document.title = 'R:ERR ' + e; }}");
    a.enter(|| crate::js::eval(ctx, &code, "iframes-selftest"));
    app.refresh_title(i);
    app.tabs[i].title.strip_prefix("R:").unwrap_or(&app.tabs[i].title).to_string()
}

/// Run the engine (network, JS of every frame, paint) until `done` or the timeout.
fn settle(app: &mut App, secs: u64, mut done: impl FnMut(&mut App) -> bool) -> bool {
    let t0 = Instant::now();
    let mut buf = vec![0u32; app.w * app.h];
    while t0.elapsed() < Duration::from_secs(secs) {
        app.pump_network();
        app.tick_js();
        app.content_dirty = false;
        app.render_content(&mut buf);
        if done(app) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

struct Checks(u32, u32);
impl Checks {
    fn check(&mut self, name: &str, ok: bool, detail: impl std::fmt::Display) {
        println!("  {} {name} {detail}", if ok { "PASS" } else { "FAIL" });
        if ok { self.0 += 1 } else { self.1 += 1 }
    }
}

const S: &str = "document.getElementById('same')";
const B: &str = "document.getElementById('boxed')";

/// The checks that must hold both before hibernating and after a revive.
fn relations(app: &mut App, c: &mut Checks, when: &str) {
    let n = eval(app, "frames.length");
    c.check(&format!("{when}: two frames"), n == "2", n);
    let t = eval(app, &format!("{S}.contentDocument.getElementById('inner').textContent"));
    c.check(&format!("{when}: same-origin contentDocument"), t == "inner text", t);
    let r = eval(app, &format!("[{S}.contentWindow.parent === window, {S}.contentWindow.top === window, frames[0] === {S}.contentWindow, {S}.contentWindow.frameElement === {S}, {S}.contentWindow.name, window.parent === window, String(window.frameElement)]"));
    c.check(&format!("{when}: parent / top / frames / frameElement / name"), r == "true,true,true,true,kid,true,null", r);
    let x = eval(app, &format!("[{B}.contentDocument, (() => {{ try {{ {B}.contentWindow.document; return 'readable'; }} catch (e) {{ return e.name; }} }})(), {B}.contentWindow.parent === window]"));
    c.check(&format!("{when}: sandboxed frame is cross-origin"), x == ",SecurityError,true", x);
    // postMessage both ways: each frame answers through e.source.
    eval(app, &format!("(__msgs = [], {S}.contentWindow.postMessage('hi', '*'), {B}.contentWindow.postMessage('yo', '*'), 1)"));
    let got = settle(app, 5, |app| eval(app, "__msgs.length") == "2");
    let m = eval(app, "JSON.stringify(__msgs.sort())");
    c.check(&format!("{when}: postMessage round trips (data, origin, source)"), got && m == r#"[[{"echo":"hi","name":"kid"},"null","same"],["boxed:yo:null","null","boxed"]]"#, m);
}

pub fn run(app: &mut App, child: bool) -> bool {
    let mut c = Checks(0, 0);
    if child {
        println!("child: restoring session in a new process");
        assert!(app.restore_session(), "no session");
        app.active = 0;
        app.ensure_live();
        settle(app, 5, |app| eval(app, "frames.length") == "2");
        relations(app, &mut c, "after cross-process revive");
        println!("child: {} passed, {} failed", c.0, c.1);
        return c.1 == 0;
    }
    let _ = std::fs::remove_file(app.dir.join("session.txt"));
    app.new_tab(&page("iframes.html"));
    let up = settle(app, 10, |app| eval(app, &format!("{S}.contentWindow && {S}.contentWindow.name")) == "kid");
    c.check("fixture and frame scripts run", up, "");
    relations(app, &mut c, "live");

    app.save_session();
    let out = std::process::Command::new(std::env::current_exe().unwrap()).args(["--selftest-child", "--iframes"]).output().unwrap();
    print!("{}", String::from_utf8_lossy(&out.stdout));
    if !out.status.success() {
        println!("--- child stderr ---\n{}", String::from_utf8_lossy(&out.stderr).lines().take(20).collect::<Vec<_>>().join("\n"));
    }
    c.check("cross-process revive with frames", out.status.success(), format!("exit {:?}", out.status.code()));
    println!("iframes selftest: {} passed, {} failed", c.0, c.1);
    c.1 == 0
}
