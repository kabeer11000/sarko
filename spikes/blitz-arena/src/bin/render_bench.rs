//! Frame time and tab-arena growth of the paint paths (see tasks/gpu-render.md):
//!   current  = render_to_buffer::<VelloCpuImageRenderer> inside the tab arena (engine.rs today)
//!   cpu      = render::Renderer, vello_cpu, outside the arena
//!   gpu      = render::Renderer, vello on wgpu, offscreen + readback into a 0RGB frame
//!   gpu-nrb  = same without readback (what a window surface costs)
//!
//!   cargo run -p blitz-arena --release --bin render_bench [-- page.html] [--features mt]
//! Env: FRAMES (default 60), W/H (1100x800), SARKO_GLYPH_CACHE=0 (disable vello_cpu glyph atlas).

use blitz_arena::{arena, common, render};

use anyrender::render_to_buffer;
use anyrender_vello_cpu::VelloCpuImageRenderer;
use arena::Arena;
use blitz_arena::engine::{atom_locator, prewarm};
use blitz_dom::DocumentConfig;
use blitz_html::HtmlDocument;
use blitz_traits::net::{Bytes, NetHandler, NetProvider, Request};
use blitz_traits::shell::{ColorScheme, Viewport};
use render::{Renderer, Want};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[global_allocator]
static GLOBAL: arena::Router = arena::Router;

/// Image requests, queued outside the arena and answered inside it (like engine.rs does).
static FETCHES: Mutex<Vec<(String, Box<dyn NetHandler>)>> = Mutex::new(Vec::new());

struct LocalNet;
impl NetProvider for LocalNet {
    fn fetch(&self, _doc_id: usize, request: Request, handler: Box<dyn NetHandler>) {
        arena::outside(|| FETCHES.lock().unwrap().push((request.url.to_string(), handler)));
    }
}

/// A Wikipedia-sized article: headings, prose with inline markup, tables, lists, boxes with
/// borders/radii/shadows, and raster images.
fn page(sections: usize) -> String {
    let mut s = String::from(
        "<!doctype html><html><head><style>
        body{font-family:sans-serif;margin:0 24px;line-height:1.5;color:#202122}
        h2{border-bottom:1px solid #a2a9b1;font-family:serif;font-weight:normal}
        .box{float:right;width:260px;margin:0 0 12px 16px;border:1px solid #c8ccd1;background:#f8f9fa;padding:6px;border-radius:6px;box-shadow:0 2px 6px rgba(0,0,0,.2)}
        table{border-collapse:collapse;margin:8px 0} td,th{border:1px solid #a2a9b1;padding:2px 8px}
        th{background:#eaecf0} a{color:#3366cc} code{background:#eee;padding:0 3px;border-radius:3px}
        .grad{height:24px;background:linear-gradient(90deg,#36c,#fc3)}
        </style></head><body><h1>Hibernation (computing)</h1>",
    );
    for i in 0..sections {
        s += &format!("<h2>Section {i}</h2>");
        if i % 4 == 0 {
            s += &format!("<div class=box><img src=\"img{}.png\" width=248 height=160><br>Figure {i}. A caption with <a href=#>a link</a>.</div>", i % 3);
        }
        for p in 0..3 {
            s += &format!(
                "<p>Paragraph {p} of section {i}. <b>Hibernation</b> in computing is powering down a computer while \
                 retaining its state. Upon <a href=#>hibernation</a>, the computer saves the contents of its \
                 <i>random access memory</i> to a hard disk or other <code>non-volatile</code> storage. Upon resumption, \
                 the computer is exactly as it was before entering hibernation.</p>"
            );
        }
        if i % 5 == 2 {
            s += "<table><tr><th>OS</th><th>Name</th><th>Since</th></tr>";
            for r in 0..6 {
                s += &format!("<tr><td>System {r}</td><td>Suspend to disk</td><td>{}</td></tr>", 1990 + r * 5);
            }
            s += "</table><div class=grad></div>";
        }
        if i % 6 == 3 {
            s += "<ul><li>Fast resume</li><li>No power use</li><li>Disk space equal to RAM</li><li>Works across reboots</li></ul>";
        }
    }
    s + "</body></html>"
}

fn png(seed: u32) -> Vec<u8> {
    let (w, h) = (248u32, 160u32);
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            px.extend_from_slice(&[(x * 255 / w) as u8, (y * 255 / h) as u8, (seed * 80) as u8, 255]);
        }
    }
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().unwrap().write_image_data(&px).unwrap();
    }
    out
}

struct Stats {
    name: String,
    first: f64,
    median: f64,
    p90: f64,
    growth: usize,
    audit: String,
    frame: Vec<u32>,
}

fn stats(name: String, mut ms: Vec<f64>, growth: usize, arena: &Arena, frame: Vec<u32>) -> Stats {
    let first = ms.remove(0);
    ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let a = arena.audit();
    let heap: Vec<String> = a.samples.iter().filter(|s| s.2 != "mapped").map(|s| format!("{}@{:#x}", s.2, s.0)).collect();
    let audit = if a.clean() { "clean".into() } else { format!("{:?} {}", a.counts, heap.join(",")) };
    Stats { name, first, median: ms[ms.len() / 2], p90: ms[ms.len() * 9 / 10], growth, audit, frame }
}

/// The tab arena's live bytes as words (for diffing across one paint).
fn words(tab: &Arena) -> Vec<u64> {
    let base = arena::BASE + tab.slot() * arena::SLOT_SIZE;
    unsafe { std::slice::from_raw_parts(base as *const u64, tab.used() / 8) }.to_vec()
}

/// Words that one paint changed to a value that looks like a pointer out of the arena.
fn new_outside_pointers(before: &[u64], tab: &Arena) -> usize {
    let after = words(tab);
    before
        .iter()
        .zip(&after)
        .filter(|(a, b)| a != b && **b % 8 == 0 && (0x10000..0x8000_0000_0000).contains(&**b) && arena::slot_of(**b as usize).is_none())
        .count()
}

/// (private, working set) of this process in MB.
fn mem() -> (f64, f64) {
    let (p, w) = render::process_memory();
    (p as f64 / 1048576.0, w as f64 / 1048576.0)
}

/// --mem: process memory at each renderer stage (fresh process per configuration; the init
/// stages are printed by render.rs with SARKO_RENDER_TRACE=1, which this mode sets).
fn mem_stages(start: (f64, f64), want: Want, w: u32, h: u32, frames: usize, mut paint: impl FnMut(&mut Renderer, usize)) {
    let line = |stage: &str, (p, ws): (f64, f64), ms: f64| println!("{stage:<26} private {p:7.1} MB  ws {ws:7.1} MB  {ms:7.0} ms");
    line("process start", start, 0.0);
    line("page loaded", mem(), 0.0);
    // SAFETY: single-threaded at this point; nothing else reads the environment concurrently.
    unsafe { std::env::set_var("SARKO_RENDER_TRACE", "1") };
    let t = Instant::now();
    let mut r = Renderer::offscreen(want, w, h);
    line(&format!("renderer: {}", r.backend()), mem(), t.elapsed().as_secs_f64() * 1e3);
    for f in 0..frames {
        let t = Instant::now();
        paint(&mut r, f);
        if [0, 1, 9, frames - 1].contains(&f) {
            line(&format!("frame {}", f + 1), mem(), t.elapsed().as_secs_f64() * 1e3);
        }
    }
    if let Some(rep) = r.gpu_report(12) {
        println!("{rep}");
    }
    drop(r);
    line("renderer dropped", mem(), 0.0);
}

fn main() {
    let start = mem();
    string_cache::set_dynamic_set_locator(atom_locator);
    assert!(foldhash::set_global_seed(0x5a4b_0001), "hash seed already set");
    let files = common::pack::map();
    let _statics = prewarm(&files);
    let env = |k: &str, d: u32| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
    let (w, h, frames) = (env("W", 1100), env("H", 800), env("FRAMES", 60) as usize);
    let html = match std::env::args().nth(1).filter(|a| !a.starts_with("--")) {
        Some(path) => std::fs::read_to_string(path).expect("read page"),
        None => page(120),
    };
    let pngs: Vec<Vec<u8>> = (0..3).map(png).collect();

    // The tab, built exactly like engine.rs document_arrived (plus a local image provider).
    let tab = Arena::create().expect("tab arena");
    let t0 = Instant::now();
    tab.enter(|| {
        let config = DocumentConfig {
            viewport: Some(Viewport::new(w, h, 1.0, ColorScheme::Light)),
            base_url: Some("https://bench.local/".into()),
            net_provider: Some(Arc::new(LocalNet)),
            font_ctx: Some(common::pack_font_ctx(&files)),
            ..Default::default()
        };
        let doc = HtmlDocument::from_html(&html, config);
        tab.set_root(Box::into_raw(Box::new(doc)) as usize);
    });
    let doc = unsafe { &mut *(tab.root() as *mut HtmlDocument) };
    let fetches = std::mem::take(&mut *FETCHES.lock().unwrap());
    let n_img = fetches.len();
    tab.enter(|| {
        for (url, handler) in fetches {
            let i = url.bytes().rev().nth(4).map_or(0, |c| (c - b'0') as usize % 3);
            handler.bytes(url, Bytes::from(pngs[i].clone()));
        }
        doc.handle_messages();
        doc.resolve_at_time_origin();
    });
    let height = doc.try_root_element().map_or(0.0, |r| r.final_layout().size.height as f64);
    println!(
        "page: {} KB html, {} images, {:.0} px tall; load+layout {:.0} ms; tab arena {:.1} MB; {w}x{h}, {frames} frames",
        html.len() / 1024,
        n_img,
        height,
        t0.elapsed().as_secs_f64() * 1e3,
        tab.used() as f64 / 1e6
    );

    // Per-frame document work the browser does inside the arena before painting.
    let prepare = |doc: &mut HtmlDocument, f: usize| {
        let y = ((f * 97) as f64) % (height - h as f64).max(1.0);
        tab.enter(|| {
            doc.handle_messages();
            doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y });
            doc.resolve_at_time_origin();
        });
    };
    if std::env::args().any(|a| a == "--mem") {
        let want = if std::env::args().any(|a| a == "--cpu") { Want::Cpu } else if std::env::args().any(|a| a == "--nrb") { Want::GpuNoReadback } else { Want::Gpu };
        mem_stages(start, want, w, h, frames, |r, f| {
            prepare(doc, f);
            r.paint_document(&tab, doc, (0, 0, w, h));
            r.present();
        });
        return;
    }
    if std::env::args().any(|a| a == "--window") {
        // Present straight to a minifb window's surface (the browser's integration), briefly.
        let mut window = minifb::Window::new("render_bench", w as usize, h as usize, Default::default()).expect("window");
        let mut r = Renderer::new(&window, w, h);
        let mut ms = Vec::new();
        let snap = words(&tab);
        for f in 0..frames {
            prepare(doc, f);
            let t = Instant::now();
            r.paint_document(&tab, doc, (0, 0, w, h));
            match r.present() {
                Some(px) => window.update_with_buffer(px, w as usize, h as usize).unwrap(),
                None => window.update(),
            }
            ms.push(t.elapsed().as_secs_f64() * 1e3);
        }
        let s = stats(r.backend().into(), ms, 0, &tab, Vec::new());
        let ptrs = new_outside_pointers(&snap, &tab);
        println!("window: {}  first {:.1} ms, median {:.1} ms, p90 {:.1} ms (includes vsync wait); {ptrs} new outside pointers", s.name, s.first, s.median, s.p90);
        drop(r); // before the window
        return;
    }
    let mut results = Vec::new();

    // Control: prepare only (growth that is not caused by painting).
    let before = tab.used();
    for f in 0..frames {
        prepare(doc, f);
    }
    results.push(stats("prepare only (no paint)".into(), vec![0.0; frames], tab.used() - before, &tab, Vec::new()));

    // Cost of walking the document alone (blitz-paint into a painter that drops everything).
    let mut ms = Vec::new();
    for f in 0..frames {
        prepare(doc, f);
        let t = Instant::now();
        arena::outside(|| blitz_paint::paint_scene(&mut anyrender::NullScenePainter, doc, 1.0, w, h, 0, 0));
        ms.push(t.elapsed().as_secs_f64() * 1e3);
    }
    results.push(stats("paint_scene walk only (null painter)".into(), ms, 0, &tab, Vec::new()));

    // Current path.
    let before = tab.used();
    let mut ms = Vec::new();
    let mut frame = vec![0u32; (w * h) as usize];
    for f in 0..frames {
        prepare(doc, f);
        let t = Instant::now();
        tab.enter(|| {
            let rgba = render_to_buffer::<VelloCpuImageRenderer, _>(|s| blitz_paint::paint_scene(s, doc, 1.0, w, h, 0, 0), w, h);
            for (px, c) in frame.iter_mut().zip(rgba.chunks_exact(4)) {
                // Composited over white like the Renderer, so the frames compare.
                let bg = 255 - c[3] as u32;
                *px = (c[0] as u32 + bg) << 16 | (c[1] as u32 + bg) << 8 | (c[2] as u32 + bg);
            }
        });
        ms.push(t.elapsed().as_secs_f64() * 1e3);
    }
    results.push(stats("current: render_to_buffer in arena".into(), ms, tab.used() - before, &tab, frame));

    // New paths.
    for want in [Want::Cpu, Want::Gpu, Want::GpuNoReadback] {
        let t = Instant::now();
        let mut r = Renderer::offscreen(want, w, h);
        let init = t.elapsed().as_secs_f64() * 1e3;
        if want != Want::Cpu && r.backend().starts_with("cpu") {
            println!("no GPU adapter; skipping {want:?}");
            continue;
        }
        let before = tab.used();
        let mut ms = Vec::new();
        let mut frame = Vec::new();
        let snap = words(&tab);
        for f in 0..frames {
            prepare(doc, f);
            let t = Instant::now();
            r.paint_document(&tab, doc, (0, 0, w, h));
            if let Some(px) = r.present()
                && f == frames - 1
            {
                frame = px.to_vec();
            }
            ms.push(t.elapsed().as_secs_f64() * 1e3);
        }
        let name = format!("{want:?}: {} (init {init:.0} ms, {} new outside pointers)", r.backend(), new_outside_pointers(&snap, &tab));
        results.push(stats(name, ms, tab.used() - before, &tab, frame));
    }

    println!("\n{:<62} {:>8} {:>8} {:>8} {:>12}  audit", "path", "first", "median", "p90", "arena grew");
    for s in &results {
        println!("{:<62} {:>6.1}ms {:>6.1}ms {:>6.1}ms {:>10} B  {}", s.name, s.first, s.median, s.p90, s.growth, s.audit);
    }
    // Same scroll position in every path's last frame: compare against the current path.
    let reference = &results[2].frame;
    for s in results.iter().skip(3).filter(|s| !s.frame.is_empty()) {
        let differ = reference.iter().zip(&s.frame).filter(|(a, b)| {
            let d = |sh: u32| ((**a >> sh) & 255).abs_diff((**b >> sh) & 255);
            d(16).max(d(8)).max(d(0)) > 48
        });
        let ink = s.frame.iter().filter(|&&p| p != 0xffffff).count();
        println!("{}: {} of {} pixels differ from current by > 48/255; non-white {ink}", s.name, differ.count(), reference.len());
    }
}
