//! `browser --selftest --sleep`: a page and its iframe that long-poll a loopback server which
//! never answers must still hibernate once idle (engine.rs `drop_requests`), and after the
//! revive each sees its request fail like a dropped connection and sends it again.

use crate::arena::Arena;
use crate::engine::{App, State};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// Requests for /hang the server has received and left open.
static HANGING: AtomicUsize = AtomicUsize::new(0);

const POLL: &str = "<script>let drops = 0; (function poll() { fetch('/hang').catch(() => { document.body.setAttribute('data-drops', ++drops); poll(); }); })();</script>";

fn serve(l: TcpListener) {
    for mut s in l.incoming().flatten() {
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            let Ok(n) = s.read(&mut buf) else { return };
            let body = match String::from_utf8_lossy(&buf[..n]).split_whitespace().nth(1) {
                Some("/") => format!("<!doctype html><title>poll</title><body>{POLL}<iframe src=/frame></iframe>"),
                // Filling the arena: the script is ended and the tab unloaded, not the browser.
                Some("/oom") => "<!doctype html><title>oom</title><script>setTimeout(() => { const a = []; for (;;) a.push('x'.repeat(1000) + a.length, new Array(1000).fill(a.length)); }, 0)</script>".into(),
                Some("/frame") => format!("<!doctype html><body>{POLL}"),
                Some("/hang") => {
                    HANGING.fetch_add(1, Ordering::SeqCst);
                    let _ = s.read(&mut buf); // until the client gives up
                    return;
                }
                _ => String::new(),
            };
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        });
    }
}

fn pump_until(app: &mut App, done: impl Fn(&App) -> bool) -> bool {
    let t0 = Instant::now();
    let mut buf = vec![0u32; app.w * app.h];
    while t0.elapsed() < Duration::from_secs(15) {
        app.pump_network();
        app.tick_js();
        if app.content_dirty {
            app.render_content(&mut buf);
            app.content_dirty = false;
        }
        if done(app) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

/// The `data-drops` count of tab 0's page.
fn drops(app: &App) -> String {
    let (Some(a), Some(r)) = (app.tabs[0].arena(), app.tabs[0].root()) else { return String::new() };
    // Entered: the attribute's name atom is the tab arena's own.
    let n = a.enter(|| {
        let body = r.doc.query_selector("body").ok().flatten().and_then(|n| r.doc.get_node(n));
        body.and_then(|n| n.attr(blitz_dom::LocalName::from("data-drops"))).and_then(|v| v.parse::<u32>().ok()).unwrap_or(0)
    });
    n.to_string()
}

pub fn run(app: &mut App) -> bool {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let url = format!("http://127.0.0.1:{}/", l.local_addr().expect("local address").port());
    std::thread::spawn(move || serve(l));
    let mut failed = 0;
    let mut check = |name: &str, ok: bool, detail: &str| {
        println!("  {} {name} {detail}", if ok { "PASS" } else { "FAIL" });
        failed += !ok as u32;
    };
    app.tick_js(); // first frame: profile store
    // With SARKO_TEST_SLOT_MB only (the limit is read once per process): see scripts/check.sh.
    if std::env::var_os("SARKO_TEST_SLOT_MB").is_some() {
        app.new_tab(&format!("{url}oom"));
        app.active = app.tabs.len() - 1;
        let i = app.active;
        // Twice: the first unload reloads the shown tab, the second leaves it unloaded.
        let gone = |a: &App| matches!(a.tabs[i].state, State::Blank) && a.tabs[i].doc_req.is_none() && a.tabs[i].load.filled.is_some() && a.tabs[i].note.starts_with("used too much memory");
        check("a script filling the slot is ended and its tab unloaded", pump_until(app, gone), &app.tabs[i].note);
        std::process::exit(if failed == 0 { println!("OOM PASS"); 0 } else { 1 });
    }
    app.new_tab(&url);
    app.active = 0;
    check("page and iframe both hold a request open", pump_until(app, |_| HANGING.load(Ordering::SeqCst) >= 2), "");
    app.new_tab("about:blank");
    app.active = app.tabs.len() - 1;
    app.idle_after = Duration::ZERO;
    let slept = pump_until(app, |_| true) && {
        app.auto_sleep();
        matches!(app.tabs[0].state, State::Asleep(_))
    };
    check("the idle tab hibernates despite them", slept, &app.status);
    app.idle_after = Duration::from_secs(3600);
    let sent = HANGING.load(Ordering::SeqCst);
    app.active = 0;
    app.ensure_live();
    check("page saw its request fail once", pump_until(app, |a| drops(a) == "1"), &drops(app));
    check("page and iframe send theirs again", pump_until(app, |_| HANGING.load(Ordering::SeqCst) >= sent + 2), &(HANGING.load(Ordering::SeqCst) - sent).to_string());
    // Every arena slot taken: a navigation unloads the oldest hibernated tab, or with none
    // reuses the old page's slot; neither loses a tab or leaves the new one empty.
    let plain = format!("{url}plain");
    let loaded = |i: usize| move |a: &App| a.tabs[i].root().is_some() && a.tabs[i].load.gate.is_none() && a.tabs[i].doc_req.is_none();
    app.new_tab(&plain);
    let old = app.tabs.len() - 1;
    pump_until(app, loaded(old));
    app.new_tab(&plain);
    let cur = old + 1;
    pump_until(app, loaded(cur));
    check("a second tab hibernates", app.sleep(old).is_ok(), "");
    let mut held: Vec<Arena> = std::iter::from_fn(|| Arena::create().ok()).collect();
    for name in ["unload-a-tab", "reuse-the-slot"] {
        let target = format!("{url}{name}");
        app.load(cur, target.clone(), true);
        let ok = pump_until(app, |a| loaded(cur)(a) && a.tabs[cur].root().is_some_and(|r| r.doc.url().as_str() == target));
        check(&format!("slots full: {name} shows the new page"), ok, &app.status);
        check(&format!("slots full: {name} leaves the unloaded tab its address"), app.tabs[old].url() == plain && matches!(app.tabs[old].state, State::Blank), "");
        // Second round: no hibernated tab and no kept page to give up.
        crate::bfcache::forget_tab(app, app.tabs[cur].id);
        held.extend(std::iter::from_fn(|| Arena::create().ok()));
    }
    drop(held);
    println!("SLEEP {}", if failed == 0 { "PASS" } else { "FAIL" });
    failed == 0
}
