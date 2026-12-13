//! Preview: a page laid out by Blitz (Stylo + Taffy + Parley) and painted with Vello CPU,
//! with the whole document living in a sarko arena.
//!
//!   cargo run -p blitz-arena --bin preview --release
//!
//! Keys: Space = mutate the page, H = hibernate to disk and relaunch as a new process that
//! revives it, Esc = quit. Mouse wheel scrolls. Status is shown in the window title.

#[path = "../../../../src/arena.rs"]
#[allow(dead_code)]
mod arena;
#[path = "../common.rs"]
mod common;

use anyrender::render_to_buffer;
use anyrender_vello_cpu::VelloCpuImageRenderer;
use arena::{Arena, Hibernated};
use blitz_dom::{BaseDocument, DocumentConfig};
use blitz_html::HtmlDocument;
use blitz_traits::shell::{ColorScheme, Viewport};
use minifb::{Key, KeyRepeat, Window, WindowOptions};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[global_allocator]
static GLOBAL: arena::Router = arena::Router;

const PAGE: &str = r#"<!doctype html>
<html><head><style>
  * { box-sizing: border-box }
  body { margin: 0; font-family: sans-serif; background: #f3f4f8; color: #1d2330 }
  header { background: linear-gradient(120deg, #2457c5, #7b3fe4); color: white; padding: 28px 40px }
  header h1 { margin: 0; font-size: 34px }
  header p { margin: 6px 0 0 0; opacity: 0.85; font-size: 15px }
  .stats { display: flex; gap: 16px; padding: 20px 40px 0 40px }
  .stat { flex: 1; background: white; border-radius: 12px; padding: 14px 18px;
          box-shadow: 0 2px 8px rgba(20, 30, 60, 0.12) }
  .stat b { display: block; font-size: 26px; color: #2457c5 }
  .stat span { font-size: 13px; color: #5b6475 }
  .grid { display: grid; grid-template-columns: repeat(3, 1fr); gap: 16px; padding: 20px 40px }
  .card { background: white; border-radius: 12px; padding: 16px 18px; border: 1px solid #e2e5ec }
  .card h3 { margin: 0 0 6px 0; font-size: 16px }
  .card p { margin: 0; font-size: 13.5px; line-height: 1.5; color: #3b4252 }
  .tag { display: inline-block; margin-top: 10px; padding: 2px 10px; border-radius: 999px;
         background: #e8eefc; color: #2457c5; font-size: 12px }
  .new { border: 2px solid #7b3fe4 }
  footer { padding: 10px 40px 30px 40px; font-size: 13px; color: #5b6475 }
  code { background: #e9ebf1; padding: 1px 5px; border-radius: 4px; font-family: monospace }
</style></head><body>
  <header>
    <h1>Blitz inside a sarko arena</h1>
    <p>Stylo for CSS, Taffy for flexbox and grid, Parley for text. Every byte of this document lives in one hibernatable memory region.</p>
  </header>
  <div class="stats">
    <div class="stat"><b id="mutations">0</b><span>mutations (press Space)</span></div>
    <div class="stat"><b id="revives">0</b><span>revives in a new process (press H)</span></div>
    <div class="stat"><b id="arena">-</b><span>arena size at last hibernate</span></div>
  </div>
  <div class="grid" id="grid">
    <div class="card"><h3>Flexbox</h3><p>The three stat boxes above share the row with <code>flex: 1</code> and a gap.</p><span class="tag">taffy</span></div>
    <div class="card"><h3>Grid</h3><p>These cards are placed by <code>grid-template-columns: repeat(3, 1fr)</code>.</p><span class="tag">taffy</span></div>
    <div class="card"><h3>Text</h3><p>Shaped and wrapped by Parley using fonts from a pinned read-only pack shared by every process.</p><span class="tag">parley</span></div>
    <div class="card"><h3>Cascade</h3><p>Selectors, inheritance and the box model resolved by Stylo, the CSS engine from Firefox.</p><span class="tag">stylo</span></div>
    <div class="card"><h3>Hibernation</h3><p>Press H: the arena is written to disk, this process exits, a new one maps the file back.</p><span class="tag">sarko</span></div>
    <div class="card"><h3>Painting</h3><p>Vello CPU rasterises the display list; the pixel buffer lives outside the arena.</p><span class="tag">vello</span></div>
  </div>
  <footer>Mouse wheel scrolls. Cards added with Space survive hibernation too.</footer>
</body></html>"#;

struct Root {
    doc: HtmlDocument,
    mutations: u32,
    revives: u32,
    scroll: f64,
}

fn snap_path() -> std::path::PathBuf {
    std::env::temp_dir().join("sarko-blitz-preview.snap")
}

fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64() * 1000.0
}

fn by_id(doc: &BaseDocument, id: &str) -> blitz_dom::NodeId {
    doc.query_selector(&format!("#{id}")).unwrap().unwrap()
}

fn set_text(doc: &mut BaseDocument, id: &str, text: &str) {
    let n = by_id(doc, id);
    let t = doc.get_node(n).unwrap().children[0];
    doc.mutate().set_node_text(t, text);
}

fn add_card(root: &mut Root) {
    root.mutations += 1;
    let n = root.mutations;
    let doc = &mut root.doc;
    let grid = by_id(doc, "grid");
    let template = doc.query_selector(".card").unwrap().unwrap();
    let mut m = doc.mutate();
    let card = m.deep_clone_node(template);
    m.append_children(grid, &[card]);
    drop(m);
    // Card children: <h3>, <p>, <span class=tag>; rewrite their text.
    let els: Vec<_> = doc
        .get_node(card)
        .unwrap()
        .children
        .iter()
        .copied()
        .filter(|&c| doc.get_node(c).unwrap().element_data().is_some())
        .collect();
    let texts = [
        format!("Added card #{n}"),
        "Created by a DOM mutation after load. It lives in the arena, so it survives a revive.".to_string(),
        format!("mutation {n}"),
    ];
    for (el, text) in els.iter().zip(texts) {
        let t = doc.get_node(*el).unwrap().children[0];
        doc.mutate().set_node_text(t, &text);
    }
    doc.set_style_property(card, "border", "2px solid #7b3fe4");
    set_text(doc, "mutations", &n.to_string());
}

fn render(a: &Arena, root: &mut Root, w: usize, h: usize, out: &mut [u32]) {
    a.enter(|| {
        let doc = &mut root.doc;
        if doc.viewport().window_size != (w as u32, h as u32) {
            doc.set_viewport(Viewport::new(w as u32, h as u32, 1.0, ColorScheme::Light));
        }
        doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y: root.scroll });
        doc.resolve_at_time_origin();
        // ponytail: the renderer's scratch memory is allocated in the arena too; render
        // outside the arena once paint reads the document without mutating it.
        let rgba = render_to_buffer::<VelloCpuImageRenderer, _>(
            |scene| blitz_paint::paint_scene(scene, doc, 1.0, w as u32, h as u32, 0, 0),
            w as u32,
            h as u32,
        );
        for (px, c) in out.iter_mut().zip(rgba.chunks_exact(4)) {
            *px = (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32;
        }
    });
}

fn main() {
    assert!(foldhash::set_global_seed(0x5a6b_7c8d_9e0f_1234));
    let files = common::pack::map();
    let args: Vec<String> = std::env::args().collect();
    let revive_from = args.iter().position(|a| a == "--revive").map(|i| std::path::PathBuf::from(&args[i + 1]));
    let status;
    let a = match &revive_from {
        Some(path) => {
            let t0 = Instant::now();
            let a = Hibernated::open(path).unwrap().revive(path).unwrap();
            let revive = t0.elapsed();
            let total = std::env::var("SARKO_HIBERNATE_AT").ok().and_then(|v| v.parse::<f64>().ok()).map(|t| now_ms() - t);
            let root = unsafe { &mut *(a.root() as *mut Root) };
            root.revives += 1;
            let r = root.revives;
            a.enter(|| set_text(&mut root.doc, "revives", &r.to_string()));
            status = format!(
                "revived in {:.2} ms (new process pid {}){}",
                revive.as_secs_f64() * 1000.0,
                std::process::id(),
                total.map_or(String::new(), |t| format!(", hibernate + relaunch + revive {t:.0} ms"))
            );
            a
        }
        None => {
            let a = Arena::create().unwrap();
            let t0 = Instant::now();
            a.enter(|| {
                let config = DocumentConfig {
                    viewport: Some(Viewport::new(1100, 760, 1.0, ColorScheme::Light)),
                    font_ctx: Some(common::pack_font_ctx(&files)),
                    ..Default::default()
                };
                let doc = HtmlDocument::from_html(PAGE, config);
                let root = Box::new(Root { doc, mutations: 0, revives: 0, scroll: 0.0 });
                a.set_root(Box::into_raw(root) as usize);
            });
            status = format!("built in {:.1} ms", t0.elapsed().as_secs_f64() * 1000.0);
            a
        }
    };

    let mut window = Window::new("sarko blitz preview", 1100, 760, WindowOptions { resize: true, ..Default::default() })
        .expect("cannot open window");
    window.set_target_fps(60);
    let mut buf: Vec<u32> = Vec::new();
    let mut size = (0, 0);
    let mut dirty = true;
    let root = unsafe { &mut *(a.root() as *mut Root) };
    let mut hibernate = false;
    while window.is_open() && !window.is_key_down(Key::Escape) && !hibernate {
        let (w, h) = window.get_size();
        if (w, h) != size {
            size = (w.max(1), h.max(1));
            buf = vec![0; size.0 * size.1];
            dirty = true;
        }
        for key in window.get_keys_pressed(KeyRepeat::No) {
            match key {
                Key::Space => {
                    a.enter(|| add_card(root));
                    dirty = true;
                }
                Key::H => hibernate = true,
                _ => {}
            }
        }
        if let Some((_, dy)) = window.get_scroll_wheel() {
            root.scroll = (root.scroll - dy as f64 * 6.0).max(0.0);
            dirty = true;
        }
        if dirty {
            let t0 = Instant::now();
            render(&a, root, size.0, size.1, &mut buf);
            let frame = t0.elapsed().as_secs_f64() * 1000.0;
            window.set_title(&format!(
                "sarko blitz preview | {status} | arena {:.1} MB | frame {frame:.0} ms | Space: mutate, H: hibernate + relaunch",
                a.used() as f64 / 1048576.0
            ));
            dirty = false;
            window.update_with_buffer(&buf, size.0, size.1).unwrap();
        } else {
            window.update();
        }
    }
    if hibernate {
        // Nothing may touch `root` after this: hibernate unmaps the arena.
        let mb = a.used() as f64 / 1048576.0;
        a.enter(|| set_text(&mut root.doc, "arena", &format!("{mb:.1} MB")));
        let path = snap_path();
        let started = now_ms();
        let t0 = Instant::now();
        drop(window);
        a.hibernate(&path).expect("hibernate failed");
        eprintln!("hibernated {mb:.1} MB in {:.1} ms, relaunching", t0.elapsed().as_secs_f64() * 1000.0);
        std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--revive")
            .arg(&path)
            .env("SARKO_HIBERNATE_AT", started.to_string())
            .spawn()
            .expect("relaunch failed");
    }
}
