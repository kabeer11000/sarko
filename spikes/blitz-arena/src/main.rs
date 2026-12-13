//! Spike S1.1/S1.2a: can a blitz-dom document (Stylo + Taffy + Parley) live in a sarko arena,
//! be hibernated, and be revived in a fresh process where style and layout keep working? And
//! do several tab arenas coexist with Stylo's process-global state (tasks/blitz-statics.md)?
//!
//! Run: cargo run -p blitz-arena --release   (parent; spawns itself as the child)
//! Every check prints `CHECK <name>: PASS|FAIL`; the process exits non-zero on any failure.
//! Env: SPIKE_NO_SEAL=1 skips `style::sarko_seal_statics` (shows what it fixes);
//! SPIKE_SEAL_ONLY=1 replaces the throwaway prewarm document by the seal alone;
//! SPIKE_KB=1 lists KERNELBASE words in the arena, SPIKE_SCRUB_STACK=1 scrubs the stack first.

use blitz_arena::arena::{self, Arena, Hibernated};
use blitz_arena::common::pack;
use blitz_arena::engine::{atom_locator, prewarm};
use blitz_dom::{BaseDocument, DocumentConfig, NodeId};
use blitz_html::HtmlDocument;
use blitz_traits::shell::{ColorScheme, Viewport};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

#[global_allocator]
static GLOBAL: arena::Router = arena::Router;

const HTML: &str = r#"<!doctype html>
<html><head><style>
  @layer { p { letter-spacing: 0 } }
  @scope (.row) { & div { outline: 0 } }
  & #grid { outline: 0 }
  #grid span { font-family: cursive, fantasy, sans-serif }
  body { margin: 0; font-family: sans-serif }
  .row { display: flex; gap: 10px; padding: 8px }
  .row > div { flex: 1; background: #eef; padding: 4px }
  .big { font-size: 28px; font-weight: bold }
  #grid { display: grid; grid-template-columns: 100px 1fr 2fr; gap: 4px }
  p { line-height: 1.4 }
</style></head><body>
  <h1 class="big" id="title">Hibernate me</h1>
  <div class="row"><div id="a">alpha</div><div>beta beta beta</div><div>gamma</div></div>
  <div id="grid"><span>1</span><span>two</span><span>three three three</span></div>
  <p id="para">Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor
  incididunt ut labore et dolore magna aliqua. Ut enim ad minim veniam, quis nostrud
  exercitation ullamco laboris nisi ut aliquip ex ea commodo consequat.</p>
  <ul><li>list</li></ul><table><tr><td>cell</td></tr></table>
</body></html>"#;

struct Root {
    doc: HtmlDocument,
}

static FAILED: AtomicBool = AtomicBool::new(false);

fn check(name: &str, ok: bool) {
    println!("CHECK {name}: {}", if ok { "PASS" } else { "FAIL" });
    if !ok {
        FAILED.store(true, Ordering::Relaxed);
    }
}

fn fingerprint(doc: &BaseDocument) -> String {
    let mut out = String::new();
    let mut stack = vec![doc.root_node().id];
    while let Some(id) = stack.pop() {
        let node = doc.get_node(id).unwrap();
        if node.element_data().is_some() {
            let l = node.final_layout();
            out += &format!(
                "{id}:{:.0},{:.0},{:.0}x{:.0};",
                l.location.x, l.location.y, l.size.width, l.size.height
            );
        }
        stack.extend(node.children.iter().rev().copied());
    }
    out
}

fn by_id(doc: &BaseDocument, id: &str) -> NodeId {
    doc.query_selector(&format!("#{id}")).unwrap().unwrap()
}

/// First mutation round (done before hibernation).
fn mutate1(doc: &mut BaseDocument) {
    let a = by_id(doc, "a");
    doc.set_style_property(a, "flex", "3");
    let title = by_id(doc, "title");
    let text = doc.get_node(title).unwrap().children[0];
    doc.mutate().set_node_text(text, "Hibernate me, then wake me up again");
}

/// Second mutation round (done after revive, in the child). New text and new elements
/// make Stylo and Parley do fresh work in the new process.
fn mutate2(doc: &mut BaseDocument) {
    let para = by_id(doc, "para");
    doc.set_style_property(para, "font-size", "20px");
    let mut m = doc.mutate();
    let t = m.create_text_node(" Revived text with brand new words: zephyr quixotic juxtapose.");
    m.append_children(para, &[t]);
    drop(m);
    let grid = by_id(doc, "grid");
    doc.set_style_property(grid, "grid-template-columns", "1fr 1fr 1fr");
}

fn config() -> DocumentConfig {
    DocumentConfig {
        viewport: Some(Viewport::new(800, 600, 1.0, ColorScheme::Light)),
        font_ctx: Some(blitz_arena::common::pack_font_ctx(PACK.get().unwrap())),
        ..Default::default()
    }
}

static PACK: std::sync::OnceLock<Vec<(&'static str, &'static [u8])>> = std::sync::OnceLock::new();

/// Build the test document in `a` up to the first mutation; returns its fingerprint.
fn build(a: &Arena) -> String {
    a.enter(|| {
        let mut doc = HtmlDocument::from_html(HTML, config());
        doc.resolve_at_time_origin();
        mutate1(&mut doc);
        doc.resolve_at_time_origin();
        a.set_root(Box::into_raw(Box::new(Root { doc })) as usize);
    });
    fingerprint(&root(a).doc)
}

fn root(a: &Arena) -> &'static mut Root {
    unsafe { &mut *(a.root() as *mut Root) }
}

/// Second mutation + restyle in `a`; returns the fingerprint.
fn finish(a: &Arena) -> String {
    let r = root(a);
    a.enter(|| {
        mutate2(&mut r.doc);
        r.doc.resolve_at_time_origin();
    });
    fingerprint(&r.doc)
}

// Process-global id counters, saved in the arena (user word 1) at hibernate and restored as
// max(current, saved) on revive, so ids stored in the arena are never reissued.
const COUNTERS: usize = 4;

fn counters() -> [u64; COUNTERS] {
    let [f, s, b] = fontique::sarko_id_counters();
    [f, s, b, style::sarko_id_counter()]
}

fn save_counters(a: &Arena) {
    let cell = arena::user_word(a.slot(), 1);
    if *cell == 0 {
        *cell = a.enter(|| Box::into_raw(Box::new([0u64; COUNTERS]))) as usize;
    }
    unsafe { *(*cell as *mut [u64; COUNTERS]) = counters() };
}

fn restore_counters(a: &Arena) {
    let p = *arena::user_word(a.slot(), 1);
    if p != 0 {
        let c = unsafe { *(p as *const [u64; COUNTERS]) };
        fontique::sarko_restore_id_counters([c[0], c[1], c[2]]);
        style::sarko_restore_id_counter(c[3]);
    }
}

fn hibernate(a: Arena, path: &PathBuf) -> Hibernated {
    save_counters(&a);
    a.hibernate(path).unwrap()
}

fn revive(h: Hibernated, path: &PathBuf) -> Arena {
    let a = h.revive(path).unwrap();
    restore_counters(&a);
    a
}

fn snap_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("sarko-blitz-spike-{name}-{}.snap", std::process::id()))
}

fn reference() {
    // The full sequence in a normal (non-arena) document, in its own process.
    let mut doc = HtmlDocument::from_html(HTML, config());
    doc.resolve_at_time_origin();
    mutate1(&mut doc);
    doc.resolve_at_time_origin();
    println!("{}", fingerprint(&doc));
    mutate2(&mut doc);
    doc.resolve_at_time_origin();
    println!("{}", fingerprint(&doc));
}

fn print_audit(who: &str, a: &Arena) {
    let audit = a.audit();
    println!("{who}: audit counts {:?}, noise {}", audit.counts, audit.noise);
    for (target, n) in &audit.targets {
        println!("    {n:6}  {target}");
    }
    for (off, v, kind) in audit.samples.iter().filter(|s| s.2 != "heap") {
        println!("    sample {kind} at arena offset {off:#x}: {v:#x}");
    }
}

/// Hazard #6 probe: words in the arena's used range that point into KERNELBASE (includes free
/// blocks, which `audit` skips). Prints offset, value and neighbouring words.
fn kernelbase_words(a: &Arena) {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleA(name: *const u8) -> usize;
    }
    let kb = unsafe { GetModuleHandleA(c"KERNELBASE.dll".as_ptr() as _) };
    let pe = unsafe { *((kb + 0x3c) as *const u32) } as usize;
    let size = unsafe { *((kb + pe + 0x50) as *const u32) } as usize; // SizeOfImage
    let base = arena::BASE + a.slot() * arena::SLOT_SIZE;
    for off in (0..a.used()).step_by(8) {
        let v = unsafe { *((base + off) as *const usize) };
        if v.wrapping_sub(kb) < size {
            let near: Vec<String> = (-2i64..=2).map(|d| format!("{:#x}", unsafe { *((base as i64 + off as i64 + d * 8) as *const usize) })).collect();
            println!("    kernelbase word at offset {off:#x}: kb+{:#x}  [{}]", v - kb, near.join(" "));
        }
    }
}

fn parent() {
    let out = std::process::Command::new(std::env::current_exe().unwrap()).arg("--reference").output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let mut lines = text.lines();
    let expect_before = lines.next().unwrap_or("").to_string();
    let expect_after = lines.next().unwrap_or("").to_string();

    // 1. Discard an arena, then build in another (hazard #3: lazy singletons must not live
    //    in the discarded arena).
    let a = Arena::create().unwrap();
    check("doc A in arena", build(&a) == expect_before);
    let slot_a = a.slot();
    drop(a.reset().unwrap()); // discard contents (pages released), slot freed
    let b = Arena::create().unwrap();
    let t0 = Instant::now();
    let got = build(&b);
    println!("parent: doc B in slot {} after discarding slot {slot_a}, built in {:?}, arena {:.2} MB", b.slot(), t0.elapsed(), b.used() as f64 / 1048576.0);
    check("doc B after discarding arena A", got == expect_before);
    drop(b);

    // 2. Two tabs styled in one process, one hibernated (hazard #4: shared UA cascade data
    //    must not live in either tab's arena).
    let t1 = Arena::create().unwrap();
    let t2 = Arena::create().unwrap();
    check("tab 1 built", build(&t1) == expect_before);
    check("tab 2 built", build(&t2) == expect_before);
    let p1 = snap_path("t1");
    let h1 = hibernate(t1, &p1);
    check("tab 2 restyle after tab 1 hibernated", finish(&t2) == expect_after);
    drop(t2); // discard tab 2 entirely
    let t1 = revive(h1, &p1);
    check("tab 1 revived intact", fingerprint(&root(&t1).doc) == expect_before);
    check("tab 1 restyle after tab 2 discarded", finish(&t1) == expect_after);
    let t3 = Arena::create().unwrap();
    check("tab 3 built after all that", build(&t3) == expect_before);
    drop((t1, t3));
    let _ = std::fs::remove_file(&p1);

    // 3. Cross-process: hibernate here, revive in a child.
    let a = Arena::create().unwrap();
    if std::env::var("SPIKE_SCRUB_STACK").is_ok() {
        scrub_stack();
    }
    build(&a);
    print_audit("parent", &a);
    if std::env::var("SPIKE_KB").is_ok() {
        kernelbase_words(&a);
    }
    let path = snap_path("x");
    let t1 = Instant::now();
    drop(hibernate(a, &path));
    println!("parent: hibernated in {:?}", t1.elapsed());

    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--child")
        .env("SNAP", &path)
        .env("EXPECT_BEFORE", &expect_before)
        .env("EXPECT_AFTER", &expect_after)
        .env("PARENT_COUNTERS", format!("{:?}", counters()))
        .output()
        .unwrap();
    print!("{}", String::from_utf8_lossy(&out.stdout));
    let err = String::from_utf8_lossy(&out.stderr);
    if !err.trim().is_empty() {
        println!("--- child stderr ---\n{}", err.lines().take(20).collect::<Vec<_>>().join("\n"));
    }
    check("child exit 0", out.status.code() == Some(0));
    // Control: revive in this same process.
    let a = revive(Hibernated::open(&path).unwrap(), &path);
    check("same-process revive + restyle", finish(&a) == expect_after);
    drop(a);
    let _ = std::fs::remove_file(path);
}

fn child() {
    let path = PathBuf::from(std::env::var("SNAP").unwrap());
    let t0 = Instant::now();
    let a = revive(Hibernated::open(&path).unwrap(), &path);
    println!("child: revived in {:?}", t0.elapsed());
    println!("child: id counters after restore {:?} (parent had {})", counters(), std::env::var("PARENT_COUNTERS").unwrap());
    let r = root(&a);
    let before = fingerprint(&r.doc);
    check("child: stored layout intact", before == std::env::var("EXPECT_BEFORE").unwrap());
    a.enter(|| r.doc.resolve_at_time_origin());
    check("child: unchanged after re-resolve", fingerprint(&r.doc) == before);
    let after = finish(&a);
    let expect = std::env::var("EXPECT_AFTER").unwrap();
    check("child: restyle after mutation matches reference", after == expect);
    if after != expect {
        for (g, e) in after.split(';').zip(expect.split(';')) {
            if g != e {
                println!("    got {g:<28} expected {e}");
            }
        }
    }
    // Drop the revived document (runs destructors on objects whose references into the statics
    // region were never counted in this process), then build fresh documents that share it.
    // Probe: the default UA sheet lives in the statics region and is held by the static in
    // blitz-dom plus `probe`. If dropping the revived document decremented its refcount (a
    // reference this process never counted), `probe` would look unique, and dropping it would
    // free the sheet under the static.
    let probe = blitz_dom::UserAgentStylesheet::default_sheet();
    a.enter(|| drop(unsafe { Box::from_raw(a.root() as *mut Root) }));
    check("child: shared UA sheet refcount intact after dropping revived doc", !probe.sheet().0.is_unique());
    std::mem::forget(probe);
    drop(a);
    for i in 0..2 {
        let b = Arena::create().unwrap();
        check(&format!("child: fresh doc {i} after dropping the revived one"), build(&b) == std::env::var("EXPECT_BEFORE").unwrap());
        check(&format!("child: fresh doc {i} restyle"), finish(&b) == expect);
    }
}

fn main() {
    // One secret per profile in the real engine; any fixed value works for the spike.
    assert!(foldhash::set_global_seed(0x5a6b_7c8d_9e0f_1234));
    string_cache::set_dynamic_set_locator(atom_locator);
    let files = pack::map();
    PACK.set(files.clone()).unwrap();
    // SPIKE_SEAL_ONLY=1: no throwaway prewarm document; only the explicit forcing below. Shows
    // that the seal (plus blitz's UA sheet) covers every lazy Stylo/Blitz singleton by itself.
    let statics = if std::env::var("SPIKE_SEAL_ONLY").is_ok() {
        let s = Arena::create().unwrap();
        s.enter(|| drop(blitz_dom::UserAgentStylesheet::default_sheet()));
        s
    } else {
        prewarm(&files)
    };
    if std::env::var("SPIKE_NO_SEAL").is_err() {
        statics.enter(|| style::sarko_seal_statics(arena::BASE, arena::SLOT_SIZE));
    }
    if std::env::args().any(|a| a == "--child") {
        child();
    } else if std::env::args().any(|a| a == "--reference") {
        reference();
        return;
    } else {
        parent();
    }
    std::mem::forget(statics); // the statics region is never freed
    let failed = FAILED.load(Ordering::Relaxed);
    println!("{}", if failed { "SOME CHECKS FAILED" } else { "ALL CHECKS PASSED" });
    std::process::exit(failed as i32);
}

/// Hazard #6 experiment: overwrite 512 KiB of stack below us with a pattern. If KERNELBASE
/// words in the arena change or vanish afterwards, they were stack garbage copied into
/// padding / uninitialised bytes, not fields.
#[inline(never)]
fn scrub_stack() {
    let buf = [0x5au8; 512 * 1024];
    std::hint::black_box(&buf);
}
