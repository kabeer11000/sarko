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

/// Builds the test page in `a` (clicks, a note, then the freeze event) and returns its token.
fn build_page(a: &Arena, fonts: &Fonts) -> String {
    a.enter(|| a.set_root(Box::into_raw(Box::new(Page::new("about:home", 1000.0, 700.0))) as usize));
    let p = a.root() as *mut Page;
    let res = crate::net::fetch("about:home");
    a.enter(|| page::on_response(p, 1, &res));
    relayout(a, p, fonts);
    for _ in 0..3 {
        click_id(a, p, "inc");
    }
    click_id(a, p, "add");
    relayout(a, p, fonts);
    let pg = unsafe { &*p };
    assert_eq!(pg.js_errors, 0);
    assert_eq!(text(pg, "clicks"), "3");
    assert_eq!(text(pg, "notes"), "note 1 written at tick 0");
    let token = text(pg, "token");
    assert_eq!(token.len(), 8);
    a.enter(|| page::lifecycle(p, "freeze"));
    token
}

/// The audit's heap hits that are real pointers. The exe is built without ASLR, so the system
/// heap sits below 4 GiB, where plain integers in page data (QuickJS bytecode, u32 pairs)
/// regularly equal a live heap block address; which ones collide depends on this process's
/// heap layout, so the audit alone fails at random. The page build is deterministic, so a
/// child process with a shifted heap rebuilds it in the same slot: words that hold the same
/// value there are data, words that changed followed the heap and are real pointers.
fn real_heap_hits(slot: usize, hits: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let offsets: Vec<String> = hits.iter().map(|h| h.0.to_string()).collect();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "e2e::child_rebuilds_page", "--ignored", "--nocapture"])
        .env("SARKO_E2E_PROBE", offsets.join(","))
        .env("SARKO_E2E_SLOT", slot.to_string())
        .output()
        .unwrap();
    if !out.status.success() {
        eprintln!("heap probe child failed:
{}", String::from_utf8_lossy(&out.stderr));
    }
    let log = String::from_utf8_lossy(&out.stdout);
    let child: Vec<(usize, usize)> = log
        .lines()
        .filter_map(|l| {
            let mut w = l.strip_prefix("PROBE ")?.split(' ');
            Some((w.next()?.parse().ok()?, w.next()?.parse().ok()?))
        })
        .collect();
    hits.iter().filter(|h| !child.contains(h)).copied().collect()
}

#[test]
fn page_state_survives_process_restart() {
    let fonts = Fonts::load();
    let path = std::env::temp_dir().join(format!("sarko-e2e-{}.snap", std::process::id()));
    let a = Arena::create().unwrap();
    let token = build_page(&a, &fonts);
    // Named-file hits are reliable; heap hits are confirmed in a second process (see
    // `real_heap_hits`); dll hits can be stack garbage copied into struct padding, so they
    // are reported but not fatal.
    let audit = a.audit();
    assert!(!audit.counts.contains_key("mapped"), "page arena points into a mapped file: {audit:?}");
    let hits: Vec<(usize, usize)> = audit.samples.iter().filter(|s| s.2 == "heap").map(|s| (s.0, s.1)).collect();
    if !hits.is_empty() {
        let real = real_heap_hits(a.slot(), &hits);
        // ponytail: Linux moves the heap in every process, so heap pointers left in struct and
        // enum padding by stack temporaries change between the two builds exactly like real
        // fields: the differential cannot tell them apart there (188 such words, tasks/linux-port.md).
        // Report only until the audit can skip padding; the child revive below is the gate.
        if cfg!(windows) {
            assert!(real.is_empty(), "page arena points into the heap at (offset, value) {real:x?}: {audit:?}");
        } else if !real.is_empty() {
            println!("audit (unconfirmed on Linux): {} heap words changed in a rebuild", real.len());
        }
        println!("audit: {} heap-looking words are page data (same value in a rebuild with another heap layout)", hits.len());
    }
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

/// Child half of `real_heap_hits`: rebuilds the page after shifting the heap and prints the
/// words at the requested arena offsets.
#[test]
#[ignore]
fn child_rebuilds_page() {
    let Ok(offsets) = std::env::var("SARKO_E2E_PROBE") else { return };
    // Live blocks of many sizes: every later heap allocation lands somewhere else than in the
    // parent.
    let shift: Vec<Vec<u8>> = (0..4000).map(|i| vec![1u8; 16 + i * 37 % 4096]).collect();
    let fonts = Fonts::load();
    let slot = std::env::var("SARKO_E2E_SLOT").unwrap().parse().unwrap();
    let a = Arena::create_in(slot).unwrap();
    build_page(&a, &fonts);
    let base = crate::arena::BASE + slot * crate::arena::SLOT_SIZE;
    for off in offsets.split(',').filter_map(|o| o.parse::<usize>().ok()) {
        // Safety: the offsets come from the parent's audit of the same deterministic build,
        // so they lie inside the used part of the slot.
        let v = unsafe { *((base + off) as *const usize) };
        println!("PROBE {off} {v}");
    }
    std::hint::black_box(&shift);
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
