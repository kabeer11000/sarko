//! `browser --selftest --sleep`: a page and its iframe that long-poll a loopback server which
//! never answers must still hibernate once idle (engine.rs `drop_requests`), and after the
//! revive each sees its request fail like a dropped connection and sends it again.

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
    println!("SLEEP {}", if failed == 0 { "PASS" } else { "FAIL" });
    failed == 0
}
