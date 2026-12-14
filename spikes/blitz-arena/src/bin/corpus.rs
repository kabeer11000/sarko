//! Headless layout corpus: load each URL in a tab exactly like the browser does, render the
//! content area at 1100x800 to PNG and log what the network glue did.
//!
//!   SARKO_DATA=.verify/corpus/data target/release/corpus <urls.txt> <out-dir> [name...]
//!   (CORPUS_SECS=20 load cap per site, CORPUS_JS=1 runs page scripts, CORPUS_SCROLL=<px> scrolls
//!   the page before rendering, CORPUS_WHITE=1 paints
//!   over a white canvas: the engine.rs render_content fix proposed in tasks/layout-triage.md)
//!
//! urls.txt holds "name url" lines. Writes <out-dir>/<name>.png and <out-dir>/<name>.log.

use blitz_arena::arena::{self, Arena};
use blitz_arena::common;
use blitz_arena::engine::*;
use blitz_arena::net;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

#[global_allocator]
static GLOBAL: arena::Router = arena::Router;

const W: usize = 1100;
const H: usize = 800;

fn idle(app: &App) -> bool {
    app.tabs.iter().all(|t| t.doc_req.is_none() && t.pending == 0) && QUEUE.lock().unwrap().is_empty()
}

/// render_content with the proposed fix: composite the premultiplied RGBA over the white
/// initial canvas instead of dropping alpha (which paints uncovered canvas black).
fn render_white(app: &App, out: &mut [u32]) {
    let tab = &app.tabs[0];
    let (Some(a), Some(root)) = (tab.arena(), tab.root()) else { return };
    a.enter(|| {
        let doc = &mut root.doc;
        doc.handle_messages();
        doc.resolve_at_time_origin();
        let rgba = anyrender::render_to_buffer::<anyrender_vello_cpu::VelloCpuImageRenderer, _>(
            |s| blitz_paint::paint_scene(s, doc, 1.0, W as u32, H as u32, 0, 0),
            W as u32,
            H as u32,
        );
        for (px, c) in out.iter_mut().zip(rgba.chunks_exact(4)) {
            let bg = 255 - c[3] as u32;
            *px = (c[0] as u32 + bg) << 16 | (c[1] as u32 + bg) << 8 | (c[2] as u32 + bg);
        }
    });
}

fn main() {
    string_cache::set_dynamic_set_locator(atom_locator);
    let dir = data_dir();
    assert!(foldhash::set_global_seed(profile_seed(&dir)), "hash seed already set");
    let files = common::pack::map();
    let statics = prewarm(&files);
    let statics_fp = statics.used();
    let chrome = Arena::create().expect("chrome arena");

    let args: Vec<String> = std::env::args().skip(1).collect();
    let list = std::fs::read_to_string(args.first().expect("usage: corpus <urls.txt> <out-dir> [name...]")).expect("url list");
    let out = std::path::PathBuf::from(args.get(1).expect("out dir"));
    let only = &args[2..];
    std::fs::create_dir_all(&out).unwrap();

    let mut app = App {
        tabs: Vec::new(),
        active: 0,
        next_tab: 1,
        next_req: 1,
        fetcher: net::Fetcher::new(),
        handlers: HashMap::new(),
        doc_reqs: HashMap::new(),
        script_reqs: HashMap::new(),
        js_fetch_reqs: HashMap::new(),
        // The question is layout without JS; CORPUS_JS=1 turns page scripts on.
        js_enabled: std::env::var_os("CORPUS_JS").is_some(),
        renderer: None,
        files,
        statics_fp,
        chrome: Some(chrome),
        chrome_buf: Vec::new(),
        chrome_dirty: true,
        content_dirty: true,
        edit: None,
        w: W,
        h: H + CHROME_H,
        hover: None,
        status: String::new(),
        exiting: false,
        shell: Default::default(),
        idle_after: Duration::from_secs(3600),
        dir,
    };

    let white = std::env::var_os("CORPUS_WHITE").is_some();
    let secs: u64 = std::env::var("CORPUS_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(20);
    let mut summary = String::new();
    for line in list.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#')) {
        let Some((name, url)) = line.split_once(' ') else { continue };
        if !only.is_empty() && !only.iter().any(|o| o == name) {
            continue;
        }
        *net::TRACE.lock().unwrap() = Some(Vec::new());
        let t0 = Instant::now();
        app.new_tab(url.trim());
        let mut timed_out = true;
        while t0.elapsed() < Duration::from_secs(secs) {
            app.pump_network();
            app.tick_js();
            if idle(&app) {
                timed_out = false;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let load_ms = t0.elapsed().as_millis();

        if let Some(dy) = std::env::var("CORPUS_SCROLL").ok().and_then(|v| v.parse().ok()) {
            app.scroll_by(dy);
        }
        let mut buf = vec![0u32; app.w * app.h];
        let t1 = Instant::now();
        if white {
            render_white(&app, &mut buf[CHROME_H * W..]);
        } else {
            app.render_content(&mut buf);
        }
        let render_ms = t1.elapsed().as_millis();
        let rgb: Vec<u8> = buf[CHROME_H * W..].iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
        let f = std::fs::File::create(out.join(format!("{name}.png"))).unwrap();
        let mut enc = png::Encoder::new(std::io::BufWriter::new(f), W as u32, H as u32);
        enc.set_color(png::ColorType::Rgb);
        enc.write_header().unwrap().write_image_data(&rgb).unwrap();

        let tab = &app.tabs[0];
        let arena_bytes = tab.arena().map_or(0, |a| a.used());
        let (links, height) = match (tab.arena(), tab.root()) {
            (Some(a), Some(root)) => a.enter(|| {
                let doc = &root.doc;
                let n = doc.query_selector_all("link[rel~=stylesheet]").map_or(0, |v| v.len());
                let h = doc.try_root_element().map_or(0.0, |r| r.final_layout().size.height);
                (n, h)
            }),
            _ => (0, 0.0),
        };
        let title = tab.title.clone();
        let final_url = tab.url().to_string();
        let trace = net::TRACE.lock().unwrap().take().unwrap_or_default();
        let failed: Vec<&String> = trace.iter().filter(|l| !l.split('\t').next().unwrap_or("").starts_with(['1', '2', '3'])).collect();
        let css_ok = trace.iter().filter(|l| l.starts_with(['2', '3']) && l.split('\t').nth(3).is_some_and(|c| c.contains("css"))).count();
        let mut log = String::new();
        let _ = writeln!(log, "url      {url}\nfinal    {final_url}\ntitle    {title}\narena    {}\nload     {load_ms} ms{}\nrender   {render_ms} ms\nheight   {height:.0}px", mb(arena_bytes), if timed_out { " (TIMED OUT)" } else { "" });
        let _ = writeln!(log, "requests {} (incl. document), failed {}\nsheets   <link rel=stylesheet> {links}, css responses ok {css_ok}", trace.len(), failed.len());
        let _ = writeln!(log, "--- failed");
        for l in &failed {
            let _ = writeln!(log, "{l}");
        }
        let _ = writeln!(log, "--- all (status, ms, bytes, content-type, url)");
        for l in &trace {
            let _ = writeln!(log, "{l}");
        }
        std::fs::write(out.join(format!("{name}.log")), &log).unwrap();
        let s = format!("{name:<14} req {:>3} fail {:>3} css {:>2}/{links:<2} arena {:>9} load {load_ms:>5} ms render {render_ms:>5} ms h {height:>6.0}  {}\n", trace.len(), failed.len(), css_ok, mb(arena_bytes), title.chars().take(50).collect::<String>());
        print!("{s}");
        summary += &s;

        // Drop the tab: its handlers live in its arena, so forget them before the arena goes.
        let id = app.tabs[0].id;
        app.forget_handlers(id);
        app.tabs.clear();
    }
    std::fs::write(out.join("summary.txt"), summary).unwrap();
    drop(statics);
}
