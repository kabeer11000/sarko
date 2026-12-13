//! End-to-end: a page with live JS state is hibernated in one process and revived in
//! another, where its listeners, timers and DOM must keep working.

use crate::arena::{Arena, Hibernated};
use crate::dom::{NodeId, DOCUMENT};
use crate::fonts::Fonts;
use crate::page::{self, Page};

fn by_id(p: &Page, id: &str) -> NodeId {
    p.dom.descendants(DOCUMENT).into_iter().find(|&n| p.dom.attr(n, "id") == Some(id)).expect(id)
}

fn text(p: &Page, id: &str) -> String {
    p.dom.text_content(by_id(p, id))
}

fn click_id(a: &Arena, p: *mut Page, id: &str) {
    let pg = unsafe { &*p };
    let n = by_id(pg, id);
    let h = pg.layout.as_ref().unwrap().hits.iter().find(|h| h.node == n).expect("element has a hit box");
    let (x, y) = (h.x + h.w / 2.0, h.y + h.h / 2.0);
    a.enter(|| page::click(p, x, y));
}

fn relayout(a: &Arena, p: *mut Page, fonts: &Fonts) {
    a.enter(|| unsafe { (*p).relayout(fonts) });
}

#[test]
fn page_state_survives_process_restart() {
    let fonts = Fonts::load();
    let path = std::env::temp_dir().join(format!("sarko-e2e-{}.snap", std::process::id()));
    let a = Arena::create().unwrap();
    a.enter(|| a.set_root(Box::into_raw(Box::new(Page::new("about:home", 1000.0, 700.0))) as usize));
    let p = a.root() as *mut Page;
    let res = crate::net::fetch("about:home");
    a.enter(|| page::on_response(p, 1, &res));
    relayout(&a, p, &fonts);
    for _ in 0..3 {
        click_id(&a, p, "inc");
    }
    click_id(&a, p, "add");
    relayout(&a, p, &fonts);
    let pg = unsafe { &*p };
    assert_eq!(pg.js_errors, 0);
    assert_eq!(text(pg, "clicks"), "3");
    assert_eq!(text(pg, "notes"), "note 1 written at tick 0");
    let token = text(pg, "token");
    assert_eq!(token.len(), 8);

    a.enter(|| page::lifecycle(p, "freeze"));
    // Heap and named-file hits are reliable; dll hits can be stack garbage copied into struct
    // padding, so they are reported but not fatal.
    let audit = a.audit();
    assert!(
        !audit.counts.contains_key("heap") && !audit.counts.contains_key("mapped"),
        "page arena points outside itself: {audit:?}"
    );
    if !audit.clean() {
        println!("audit (weak evidence): {:?}", audit.targets);
    }
    let slot = a.slot();
    drop(a.hibernate(&path).unwrap());

    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "e2e::child_revives_page", "--ignored", "--nocapture"])
        .env("SARKO_E2E_SNAP", &path)
        .env("SARKO_E2E_TOKEN", &token)
        .env("SARKO_E2E_SLOT", slot.to_string())
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success() && log.contains("E2E CHILD OK"), "child failed:\n{log}");
    if let Some(line) = log.lines().find(|l| l.starts_with("revive took")) {
        println!("{line} (written by parent process, mapped in child)");
    }
}

#[test]
#[ignore]
fn child_revives_page() {
    let Ok(path) = std::env::var("SARKO_E2E_SNAP") else { return };
    let path = std::path::PathBuf::from(path);
    let fonts = Fonts::load();
    let t0 = std::time::Instant::now();
    let a = Hibernated::open(&path).unwrap().revive(&path).unwrap();
    let revive = t0.elapsed();
    assert_eq!(a.slot().to_string(), std::env::var("SARKO_E2E_SLOT").unwrap());
    let p = a.root() as *mut Page;
    a.enter(|| page::on_revive(p));
    let pg = unsafe { &*p };
    // JS state from the parent process.
    assert_eq!(text(pg, "clicks"), "3");
    assert_eq!(text(pg, "frozen"), "1");
    assert_eq!(text(pg, "resumed"), "1");
    assert_eq!(text(pg, "token"), std::env::var("SARKO_E2E_TOKEN").unwrap());
    // Listeners still work in the new process.
    relayout(&a, p, &fonts);
    click_id(&a, p, "inc");
    click_id(&a, p, "add");
    let pg = unsafe { &*p };
    assert_eq!(text(pg, "clicks"), "4");
    assert!(text(pg, "notes").contains("note 2"));
    // The interval created before hibernation fires (once, despite being overdue).
    let before: u32 = text(pg, "ticks").parse().unwrap();
    a.enter(|| page::run_timers(p, page::now_ms() + 60_000.0));
    let after: u32 = text(unsafe { &*p }, "ticks").parse().unwrap();
    assert_eq!(after, before + 1);
    assert_eq!(unsafe { (*p).js_errors }, 0);
    println!("revive took {:?}", revive);
    println!("E2E CHILD OK");
}

/// Loads a real site over the network: `cargo test real_site -- --ignored --nocapture`.
#[test]
#[ignore]
fn real_site_loads_and_lays_out() {
    let fonts = Fonts::load();
    for url in ["https://example.com/", "https://news.ycombinator.com/"] {
        let a = Arena::create().unwrap();
        a.enter(|| a.set_root(Box::into_raw(Box::new(Page::new(url, 1200.0, 800.0))) as usize));
        let p = a.root() as *mut Page;
        let t0 = std::time::Instant::now();
        // Drive requests to completion like the browser loop does.
        let mut rounds = 0;
        while unsafe { (*p).loading() } && rounds < 50 {
            let reqs: Vec<(u32, String)> = unsafe { (*p).requests.iter().map(|r| (r.id, r.url.clone())).collect() };
            for (id, u) in reqs {
                let res = crate::net::fetch(&u);
                a.enter(|| page::on_response(p, id, &res));
            }
            rounds += 1;
        }
        let fetched = t0.elapsed();
        let t1 = std::time::Instant::now();
        relayout(&a, p, &fonts);
        let pg = unsafe { &*p };
        let l = pg.layout.as_ref().unwrap();
        println!(
            "{url}: title {:?}, {} nodes, {} display items, height {:.0}px, fetch {:?}, style+layout {:?}, arena {:.1} MB, js errors {}",
            pg.title,
            pg.dom.nodes.len(),
            l.items.len(),
            l.height,
            fetched,
            t1.elapsed(),
            a.used() as f64 / 1048576.0,
            pg.js_errors
        );
        assert!(l.items.len() > 10);
    }
}
