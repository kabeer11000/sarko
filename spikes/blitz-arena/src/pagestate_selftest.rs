//! `browser --selftest --pagestate`: the floor under every failed revive (session.rs,
//! webstd/pagestate.js). The parent edits form fields, sessionStorage and the scroll position
//! of tests/pagestate.html, saves the session and deletes the tab's snapshot (as if it could
//! not be revived: a sarko update, an updated DLL, a damaged file); the child restores the
//! session, the tab reloads from its URL and must get the edits back.

use crate::engine::App;
use std::time::{Duration, Instant};

/// Run JS in tab `i` and return `String(expr)` (through the title, as media/selftest.rs).
fn eval(app: &mut App, i: usize, expr: &str) -> String {
    let tab = &app.tabs[i];
    let (Some(a), Some(r)) = (tab.arena(), tab.root()) else { return "<no tab>".into() };
    if !r.js.has_ctx() {
        return "<no js>".into();
    }
    let ctx = r.js.ctx as *mut crate::js::Context;
    let code = format!("try {{ document.title = 'R:' + String({expr}); }} catch (e) {{ document.title = 'R:ERR ' + e; }}");
    a.enter(|| crate::js::eval(ctx, &code, "pagestate-selftest"));
    app.refresh_title(i);
    app.tabs[i].title.strip_prefix("R:").unwrap_or(&app.tabs[i].title).to_string()
}

fn wait(app: &mut App, i: usize, cond: &str, secs: u64) -> bool {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(secs) {
        app.pump_network();
        app.tick_js();
        if eval(app, i, cond) == "true" {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

const CHECK: &str = "document.getElementById('name').value === 'Ada' && document.querySelector('textarea').value === 'line one\\nline two' \
    && document.querySelector('[name=agree]').checked && document.querySelector('select').selectedIndex === 2 \
    && sessionStorage.getItem('draft') === 'kept' && scrollY > 500";

pub fn run(app: &mut App, child: bool, url: &str) -> bool {
    if child {
        assert!(app.restore_session(), "no session");
        app.active = 0;
        app.ensure_live();
        let ok = wait(app, 0, CHECK, 15);
        if !ok {
            let parts = "[document.getElementById('name').value, document.querySelector('textarea').value, document.querySelector('[name=agree]').checked, document.querySelector('select').selectedIndex, sessionStorage.getItem('draft'), scrollY].join('|')";
            println!("PAGESTATE child: got {}", eval(app, 0, parts));
        }
        println!("PAGESTATE child: form fields, sessionStorage and scroll back after a reload: {ok}");
        return ok;
    }
    app.new_tab(url);
    if !wait(app, 0, "document.readyState === 'complete' && !!document.getElementById('name')", 15) {
        println!("PAGESTATE FAIL: page did not load");
        return false;
    }
    eval(
        app,
        0,
        "(document.getElementById('name').value = 'Ada', document.querySelector('textarea').value = 'line one\\nline two', \
         document.querySelector('[name=agree]').checked = true, document.querySelector('select').selectedIndex = 2, \
         sessionStorage.setItem('draft', 'kept'), scrollTo(0, 800), 1)",
    );
    let set = eval(app, 0, CHECK) == "true";
    println!("PAGESTATE parent: edits made: {set}");
    app.save_session();
    // The snapshot cannot be revived: the tab must load from its URL.
    for e in std::fs::read_dir(&app.dir).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().ends_with(".snap") {
            let _ = std::fs::remove_file(e.path());
        }
    }
    let out = std::process::Command::new(crate::common::child_exe()).args(["--selftest-child", "--pagestate"]).output();
    let out = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    print!("{out}");
    let ok = set && out.contains("reload: true");
    println!("PAGESTATE {}", if ok { "PASS" } else { "FAIL" });
    ok
}
