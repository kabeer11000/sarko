//! A WPT worker process (`browser --selftest --wpt-child`): reads `<url>\t<timeout secs>`
//! lines on stdin, runs each test in a fresh tab and prints one `WPT-RESULT <json>` line per
//! test. The supervisor (mod.rs) owns ordering, crash/hang recovery and reporting.

use crate::engine::App;
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::time::{Duration, Instant};

pub const PREFIX: &str = "WPT-RESULT ";

/// Loads one test and waits for our testharnessreport.js to finish it (#__wpt appears).
/// The harness's own timeout (10 s, 60 s for timeout=long) fires first in a healthy page;
/// `limit` only catches pages where testharness never ran.
pub fn run_one(app: &mut App, base: &str, url: &str, limit: Duration) -> Value {
    let t0 = Instant::now();
    app.new_tab(&format!("{base}{url}"));
    let i = app.tabs.len() - 1;
    app.active = i;
    // The report element, not the title: setting document.title on a page without <title>
    // is itself under test.
    let report = |app: &App| app.tabs[i].root().and_then(|r| r.doc.get_element_by_id("__wpt").and_then(|n| r.doc.get_node(n)).map(|n| n.text_content()));
    let mut page = None;
    let mut driver = super::driver::Driver::default();
    let (mut frame, mut pixels) = (Instant::now(), Vec::new());
    while t0.elapsed() < limit {
        app.pump_network();
        app.tick_js();
        // Frames as in the browser: after a change, which may start an animation, and while one
        // runs. Their events are sent after a rendered frame, so one falls between any two
        // animation frame callbacks.
        if frame.elapsed() >= Duration::from_millis(8) && (app.content_dirty || app.tabs[i].root().is_some_and(|r| r.doc.sarko_needs_frames())) {
            frame = Instant::now();
            app.content_dirty = false;
            pixels.resize(app.w * app.h, 0);
            app.render_content(&mut pixels);
        }
        driver.tick(app, i);
        page = report(app);
        if page.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let page = page.and_then(|t| serde_json::from_str::<Value>(&t).ok());
    app.close_tab(i);
    let ms = t0.elapsed().as_millis() as u64;
    match page {
        Some(mut v) => {
            v["test"] = json!(url);
            v["duration"] = json!(ms);
            v
        }
        None => json!({ "test": url, "status": "TIMEOUT", "message": "no result: harness did not complete", "subtests": [], "duration": ms }),
    }
}

pub fn main(app: &mut App) {
    // Copy/paste tests never touch (or read) the user's clipboard.
    crate::input::use_fake_clipboard();
    // SARKO_WPT_SERVER=http://127.0.0.1:8000: an upstream wptserve (scripts/wpt/wptserve.sh).
    let base = std::env::var("SARKO_WPT_SERVER").unwrap_or_else(|_| format!("http://127.0.0.1:{}", super::serve::start(super::root())));
    // Reftests: an 800x600 viewport painted by an offscreen renderer (reftest.rs).
    let mut reftests = super::reftest_mode().then(|| {
        use super::reftest::{H, W};
        (app.w, app.h) = (W, H + crate::chrome::CHROME_H);
        let want = if std::env::var_os("SARKO_WPT_GPU").is_some() { crate::render::Want::Gpu } else { crate::render::Want::Cpu };
        app.renderer = Some(crate::render::Renderer::offscreen(want, app.w as u32, app.h as u32));
        super::reftest::Reftests::load()
    });
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let (url, secs) = line.split_once('\t').unwrap_or((&line, "15"));
        let limit = Duration::from_secs(secs.trim().parse().unwrap_or(15));
        let r = match reftests.as_mut() {
            Some(rt) => rt.run(app, &base, url, limit),
            None => run_one(app, &base, url, limit),
        };
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{PREFIX}{r}");
        let _ = out.flush();
    }
}
