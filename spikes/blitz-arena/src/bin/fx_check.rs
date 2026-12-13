//! Renders local HTML fixtures (tests/css/*.html) headless through render::Renderer on the CPU
//! (vello_cpu) and GPU (vello, offscreen + readback) backends and writes one PNG per fixture and
//! backend, for pixel comparison against a reference browser (tasks/css-effects.md).
//!
//!   cargo run -p blitz-arena --profile fast --bin fx_check -- <out-dir> <page.html>...
//! Env: W/H (400x300), FX_BACKENDS (cpu,gpu).

use blitz_arena::{arena, common, render};

use arena::Arena;
use blitz_arena::engine::{atom_locator, prewarm};
use blitz_dom::DocumentConfig;
use blitz_html::HtmlDocument;
use blitz_traits::net::{Bytes, NetHandler, NetProvider, Request};
use blitz_traits::shell::{ColorScheme, Viewport};
use render::{Renderer, Want};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[global_allocator]
static GLOBAL: arena::Router = arena::Router;

/// Subresource requests, queued outside the arena and answered inside it (like engine.rs).
static FETCHES: Mutex<Vec<(String, Box<dyn NetHandler>)>> = Mutex::new(Vec::new());

struct LocalNet;
impl NetProvider for LocalNet {
    fn fetch(&self, _doc_id: usize, request: Request, handler: Box<dyn NetHandler>) {
        arena::outside(|| FETCHES.lock().unwrap().push((request.url.to_string(), handler)));
    }
}

fn file_url(p: &Path) -> String {
    format!("file:///{}", p.display().to_string().replace('\\', "/"))
}

fn write_png(path: &Path, frame: &[u32], w: u32, h: u32) -> std::io::Result<()> {
    let px: Vec<u8> = frame.iter().flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8]).collect();
    let mut enc = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(path)?), w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.write_header().map_err(std::io::Error::other)?.write_image_data(&px).map_err(std::io::Error::other)?;
    Ok(())
}

fn main() {
    string_cache::set_dynamic_set_locator(atom_locator);
    assert!(foldhash::set_global_seed(0x5a4b_0001), "hash seed already set");
    let files = common::pack::map();
    let _statics = prewarm(&files);
    let env = |k: &str, d: u32| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
    let (w, h) = (env("W", 400), env("H", 300));
    let backends = std::env::var("FX_BACKENDS").unwrap_or_else(|_| "cpu,gpu".into());
    let mut args = std::env::args().skip(1);
    let out = PathBuf::from(args.next().expect("usage: fx_check <out-dir> <page.html>..."));
    std::fs::create_dir_all(&out).expect("create out dir");
    let pages: Vec<PathBuf> = args.map(PathBuf::from).collect();

    let mut renderers: Vec<(&str, Renderer)> = Vec::new();
    for (name, want) in [("cpu", Want::Cpu), ("gpu", Want::Gpu)] {
        if backends.split(',').any(|b| b == name) {
            let r = Renderer::offscreen(want, w, h);
            if want == Want::Gpu && r.backend().starts_with("cpu") {
                eprintln!("no GPU adapter; skipping gpu");
                continue;
            }
            renderers.push((name, r));
        }
    }

    for page in pages {
        let page = std::fs::canonicalize(&page).unwrap_or(page);
        let Ok(html) = std::fs::read_to_string(&page) else {
            eprintln!("cannot read {}", page.display());
            continue;
        };
        let stem = page.file_stem().map_or("page".into(), |s| s.to_string_lossy().into_owned());
        let tab = Arena::create().expect("tab arena");
        tab.enter(|| {
            let config = DocumentConfig {
                viewport: Some(Viewport::new(w, h, 1.0, ColorScheme::Light)),
                base_url: Some(file_url(&page)),
                net_provider: Some(Arc::new(LocalNet)),
                font_ctx: Some(common::pack_font_ctx(&files)),
                ..Default::default()
            };
            let doc = HtmlDocument::from_html(&html, config);
            tab.set_root(Box::into_raw(Box::new(doc)) as usize);
        });
        // SAFETY: set_root above stored a leaked Box<HtmlDocument>; the arena outlives this loop body.
        let doc = unsafe { &mut *(tab.root() as *mut HtmlDocument) };
        // Style resolution starts some fetches (mask images), so resolve between rounds.
        for _ in 0..8 {
            tab.enter(|| doc.resolve_at_time_origin());
            let fetches = std::mem::take(&mut *FETCHES.lock().unwrap());
            if fetches.is_empty() {
                break;
            }
            for (url, handler) in fetches {
                let path = url.strip_prefix("file:///").unwrap_or(&url).replace("%20", " ");
                let body = match url.strip_prefix("data:").and_then(|r| r.split_once(";base64,")) {
                    Some((_, b64)) => {
                        use base64::Engine as _;
                        base64::engine::general_purpose::STANDARD.decode(b64).map_err(std::io::Error::other)
                    }
                    None => std::fs::read(&path),
                };
                match body {
                    Ok(bytes) => tab.enter(|| handler.bytes(url.clone(), Bytes::from(bytes))),
                    Err(e) => eprintln!("{stem}: cannot fetch {url}: {e}"),
                }
            }
            tab.enter(|| doc.handle_messages());
        }
        tab.enter(|| {
            doc.handle_messages();
            doc.resolve_at_time_origin();
        });
        for (name, r) in &mut renderers {
            let before = tab.used();
            r.paint_document(&tab, doc, (0, 0, w, h));
            let path = out.join(format!("{stem}.{name}.png"));
            match r.present() {
                Some(frame) => match write_png(&path, frame, w, h) {
                    Ok(()) => println!("{} -> {}", stem, path.display()),
                    Err(e) => eprintln!("{}: {e}", path.display()),
                },
                None => eprintln!("{name}: no frame"),
            }
            assert_eq!(tab.used(), before, "painting allocated in the tab arena");
        }
    }
}
