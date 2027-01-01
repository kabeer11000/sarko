//! A scrolled frame that renders only the changed rows (render/scroll.rs) shows the same pixels
//! as one that renders everything again. Read back from the GPU renderer; skipped without a GPU.

use super::{Backend, Link, Renderer, Want};
use crate::arena::Arena;
use blitz_dom::{DocumentConfig, Point};
use blitz_html::HtmlDocument;
use blitz_traits::shell::{ColorScheme, Viewport};

const W: u32 = 640;
const H: u32 = 480;

fn page() -> String {
    let rows: String = (0..60)
        .map(|i| format!("<div class=c><h3>Card {i}</h3><p>The quick brown fox jumps over the lazy dog, gypsy glyphs and <a href=#>a link</a> in row {i}.</p></div>"))
        .collect();
    format!(
        "<html><head><style>body{{margin:0;background:#eef;font:15px/1.4 sans-serif}}\
         header{{position:sticky;top:0;background:#246;color:#fff;padding:10px}}\
         .f{{position:fixed;right:12px;bottom:12px;width:60px;height:40px;background:rgba(200,40,40,.4);border-radius:8px;backdrop-filter:blur(3px)}}.c:nth-of-type(5){{position:relative;backdrop-filter:invert(1);background:rgba(255,255,255,.3)}}\
         .c{{margin:12px;padding:8px 14px;background:linear-gradient(#fff,#dde);border:1px solid #99a;border-radius:10px;box-shadow:0 4px 12px rgba(0,0,0,.3)}}\
         .c h3{{margin:2px 0;border-bottom:2px dotted #c60}}</style></head>\
         <body><div style='height:30px'></div><header>Sticky header</header>{rows}<div class=f></div></body></html>"
    )
}

#[test]
fn partial_scroll_frames_match_full_ones() {
    let (mut part, mut full) = (Renderer::offscreen(Want::Gpu, W, H), Renderer::offscreen(Want::Gpu, W, H));
    if !matches!(part.backend, Backend::Gpu(_)) {
        return;
    }
    let arena = Arena::create().expect("arena");
    for scale in [1.0, 1.25] {
        let config = DocumentConfig { viewport: Some(Viewport::new(W, H, scale as f32, ColorScheme::Light)), ..Default::default() };
        let mut doc = HtmlDocument::from_html(&page(), config);
        doc.resolve_at_time_origin();
        for r in [&mut part, &mut full] {
            r.set_scale(scale);
        }
        let region = (0, 0, (W as f64 / scale) as u32, (H as f64 / scale) as u32);
        // Small steps, both directions, a fraction of a pixel, a jump, a frame without a move.
        let (mut saved, mut spans) = (0, 0);
        for y in [0.0, 0.0, 16.0, 56.0, 137.3, 201.0, 137.3, 120.0, 900.0, 932.0, 932.0, 700.0, 1200.0, 1500.0, 1150.0] {
            doc.set_viewport_scroll(Point { x: 0.0, y });
            let mut shot = |r: &mut Renderer, forget: bool| {
                let mut out = None;
                // Twice at most: a frame that overflows vello's first buffers is held back.
                for _ in 0..3 {
                    if let Backend::Gpu(g) = &mut r.backend
                        && forget
                    {
                        // Not reset(): whole draws would count as churn and drop the band margin,
                        // and blitz-paint culls a box above the viewport with its visible shadow.
                        g.layer_state = Default::default();
                    }
                    r.paint_document(&arena, &mut doc, region);
                    out = r.present().map(<[u32]>::to_vec);
                    if !r.take_repaint() && out.is_some() {
                        break;
                    }
                }
                out.expect("pixels")
            };
            let a = shot(&mut part, false);
            if let Backend::Gpu(g) = &part.backend {
                saved += u32::from(g.layer_state.drawn < H);
                // A band move that kept most of its rows: the render of single spans.
                spans += u32::from(g.layer_state.drawn > 0 && g.layer_state.drawn < H);
            }
            let b = shot(&mut full, true);
            let diff: Vec<usize> = (0..a.len()).filter(|&i| (0..3).any(|k| ((a[i] >> (8 * k)) & 255).abs_diff((b[i] >> (8 * k)) & 255) > 1)).collect();
            assert!(diff.is_empty(), "scale {scale} scroll {y}: {} pixels differ, first at {:?}", diff.len(), diff.first().map(|&i| (i % W as usize, i / W as usize)));
        }
        assert!(spans > 0, "scale {scale}: no frame rendered single rows");
        assert!(saved >= 8, "scale {scale}: only {saved} frames rendered part of the page");
    }
}

/// The render side moving the shown page by itself (src/offthread.rs) shows the pixels the
/// engine would paint at that scroll: stuck sticky boxes and a blurred fixed box stay put, and
/// the offset stops where a sticky box would stick.
#[test]
fn a_scroll_without_the_engine_matches_an_engine_frame() {
    let mut alone = Renderer::offscreen(Want::Gpu, W, H);
    if !matches!(alone.backend, Backend::Gpu(_)) {
        return;
    }
    let mut full = Renderer::offscreen(Want::Gpu, W, H);
    // Inline, but keeping the shown page scrollable as the render thread does.
    if let Backend::Gpu(g) = &mut alone.backend
        && let Link::Inline(r) = &mut g.link
    {
        r.threaded = true;
    }
    // As one scene, no layers: what the layered page at rest must look like.
    let mut one = Renderer::offscreen(Want::Gpu, W, H).without_layers();
    let arena = Arena::create().expect("arena");
    let cells = "<tr><td>a</td><td>b</td><td>c</td></tr>".repeat(30);
    let rows: String = (0..60).map(|i| format!("<div class=c>Row {i}: the quick brown fox jumps over the lazy dog.</div>")).collect();
    let html = format!(
        "<html><head><style>body{{margin:0;background:#eef;font:15px/1.4 sans-serif}}\
         header{{position:sticky;top:0;background:#246;color:#fff;padding:10px}}\
         nav{{position:sticky;top:60px;float:right;width:120px;background:#c93;padding:8px}}\
         .f{{position:fixed;right:12px;bottom:12px;width:60px;height:40px;background:rgba(200,40,40,.4);backdrop-filter:blur(3px)}}\
         th{{position:sticky;top:44px;background:#9c9;width:90px}}\
         .c{{margin:12px 160px 12px 12px;padding:8px;background:#fff;border:1px solid #99a}}</style></head>\
         <body><header>Sticky header</header><div style='height:200px'>top</div><nav>Sticky side</nav><table><thead><tr><th>A</th><th>B</th><th>C</th></tr></thead>{cells}</table>{rows}<div class=f></div></body></html>"
    );
    let config = DocumentConfig { viewport: Some(Viewport::new(W, H, 1.0, ColorScheme::Light)), ..Default::default() };
    let mut doc = HtmlDocument::from_html(&html, config);
    doc.resolve_at_time_origin();
    let region = (0, 0, W, H);
    // From, by: the side box sticks at 242 - 60 px.
    for (from, by) in [(0.0, 100.0), (400.0, 150.0), (400.0, -100.0), (100.0, 300.0)] {
        doc.set_viewport_scroll(Point { x: 0.0, y: from });
        doc.resolve_at_time_origin();
        let (up, down) = doc.sarko_sticky_slack();
        let acked = crate::offthread::target();
        let page = crate::offthread::Page { scroll: from, max: 1e6, k: 1.0, acked, range: (from - up as f64, from + down as f64), blocking: false, ..Default::default() };
        let mut pixels = vec![0u32; (W * H) as usize];
        for _ in 0..3 {
            alone.set_scroll_page(Ok(page.clone()));
            alone.paint_document(&arena, &mut doc, region);
            let shown = alone.present().is_some();
            if !alone.take_repaint() && shown {
                break;
            }
        }
        crate::offthread::set_hint(Ok(crate::offthread::Hint { rect: [0.0, 0.0, W as f32, H as f32], blockers: Vec::new(), blocking: false, scroll: from, max: 1e6, acked, step: 0.0, bar: None }));
        assert!(crate::offthread::wheel(10.0, 10.0, by, false));
        let Backend::Gpu(g) = &mut alone.backend else { return };
        let Link::Inline(r) = &mut g.link else { panic!("offscreen with readback runs inline") };
        for _ in 0..40 {
            r.redraw();
        }
        assert!(r.read_back(&mut pixels, (W, H)));
        let moved = by.clamp((-(up as f64)).min(0.0), down as f64);
        doc.set_viewport_scroll(Point { x: 0.0, y: from + moved });
        doc.resolve_at_time_origin();
        let mut want = None;
        for _ in 0..3 {
            if let Backend::Gpu(g) = &mut full.backend {
                g.layer_state = Default::default();
            }
            full.paint_document(&arena, &mut doc, region);
            want = full.present().map(<[u32]>::to_vec);
            if !full.take_repaint() && want.is_some() {
                break;
            }
        }
        let want = want.expect("pixels");
        let diff: Vec<usize> = (0..want.len()).filter(|&i| (0..3).any(|k| ((want[i] >> (8 * k)) & 255).abs_diff((pixels[i] >> (8 * k)) & 255) > 2)).collect();
        assert!(diff.is_empty(), "from {from} by {by} (moved {moved}, slack {up} {down}): {} pixels differ, first at {:?}", diff.len(), diff.first().map(|&i| (i % W as usize, i / W as usize)));
        assert!(moved != 0.0, "from {from} by {by}: nothing moved (slack {up} {down})");
        let mut rest = None;
        for _ in 0..3 {
            one.paint_document(&arena, &mut doc, region);
            rest = one.present().map(<[u32]>::to_vec);
            if !one.take_repaint() && rest.is_some() {
                break;
            }
        }
        let rest = rest.expect("pixels");
        let diff = (0..want.len()).filter(|&i| (0..3).any(|k| ((want[i] >> (8 * k)) & 255).abs_diff((rest[i] >> (8 * k)) & 255) > 2)).count();
        // The blurred fixed box is filtered by another path in one scene.
        assert!(diff < 60 * 40, "at {}: layers differ from one scene in {diff} pixels", from + moved);
    }
}

/// A page for the browser process (`remote`), scrolled by fractions of a pixel while one row
/// changes: the band keeps its margin, only the changed rows are to be drawn, and a fixed box with
/// a z-index stays where it is. The browser process shows the same pixels drawing those rows as
/// drawing everything.
#[test]
fn a_remote_page_scrolls_without_drawing_what_stays() {
    use crate::ipc::scene::layers::{Page, Patch, Strip, What};
    use crate::render_layers::{hides, Draw};
    let (mut part, mut full) = (Renderer::offscreen(Want::Gpu, W, H), Renderer::offscreen(Want::Gpu, W, H));
    let gpu = matches!(part.backend, Backend::Gpu(_));
    let arena = Arena::create().expect("arena");
    let rows: String = (0..60).map(|i| format!("<div class=c id=r{i}>Row {i}: the quick brown fox</div>")).collect();
    let html = format!(
        "<html><head><style>body{{margin:0;font:15px/1.4 sans-serif}}.c{{height:40px;background:#cde}}\
         header{{position:fixed;top:0;left:0;right:0;height:50px;z-index:5;background:#246;color:#fff}}</style></head>\
         <body><header>Fixed header</header>{rows}</body></html>"
    );
    let mut version = 0;
    for scale in [1.0, 1.25] {
        let config = DocumentConfig { viewport: Some(Viewport::new(W, H, scale as f32, ColorScheme::Light)), ..Default::default() };
        let mut doc = HtmlDocument::from_html(&html, config);
        doc.resolve_at_time_origin();
        let busy = doc.query_selector("#r12").expect("selector").expect("row 12");
        let mut r = Renderer::recorder(W, H);
        r.set_scale(scale);
        let region = (0, 0, (W as f64 / scale) as u32, (H as f64 / scale) as u32);
        // The items as the browser process keeps them (`Rx::decode_page`).
        let mut kept = Page::default();
        for (i, y) in [300.0, 300.0, 310.3, 320.7, 331.1, 341.9].into_iter().enumerate() {
            let color = if i % 2 == 0 { "background:#fff" } else { "background:#000" };
            doc.mutate().set_attribute(busy, blitz_dom::qual_name!("style"), color);
            doc.resolve_at_time_origin();
            doc.set_viewport_scroll(Point { x: 0.0, y });
            r.paint_document(&arena, &mut doc, region);
            let page = r.take_page().expect("layers");
            let mut old = std::mem::take(&mut kept.strips).into_iter();
            for item in &page.items {
                let before = old.next();
                let (scene, v, patches) = match &item.draw {
                    Draw::Keep => before.map(|s| (s.scene, s.version, s.patches)).expect("kept"),
                    Draw::Full(s) => {
                        version += 1;
                        (s.clone().into(), version, Vec::new())
                    }
                    Draw::Rows(rows) => {
                        let mut s = before.expect("patched");
                        for (at, n, scene) in rows {
                            version += 1;
                            s.patches.retain(|p| !hides((*at, *n), p.rows));
                            s.patches.push(Patch { rows: (*at, *n), scene: scene.clone().into(), filters: Vec::new(), version });
                        }
                        (s.scene, s.version, s.patches)
                    }
                };
                kept.strips.push(Strip { band: item.band, cols: item.cols, rows: item.rows, origin: item.origin, bounds: item.bounds, offset: item.offset, what: What::Run, scene, filters: Vec::new(), version: v, patches });
            }
            (kept.shift, kept.band, kept.size) = (page.shift, page.band, page.size);
            if gpu {
                let mut shot = |r: &mut Renderer, forget: bool| {
                    // Twice at most: a frame that overflows vello's first buffers is held back.
                    for _ in 0..3 {
                        if let Backend::Gpu(g) = &mut r.backend
                            && forget
                        {
                            g.layer_state = Default::default();
                        }
                        r.paint_page((0, 0, W, H), &kept, 0);
                        let out = r.present().map(<[u32]>::to_vec);
                        if !r.take_repaint() && out.is_some() {
                            return out.expect("pixels");
                        }
                    }
                    panic!("no frame");
                };
                let (a, b) = (shot(&mut part, false), shot(&mut full, true));
                let diff = a.iter().zip(&b).filter(|(a, b)| (0..3).any(|k| ((*a >> (8 * k)) & 255).abs_diff((*b >> (8 * k)) & 255) > 1)).count();
                assert_eq!(diff, 0, "scale {scale}, scroll {y}: pixels differ");
                assert!(a.iter().any(|p| *p != a[0]), "a blank page");
            }
            if i == 0 {
                continue;
            }
            assert!(page.shift > 0 && page.band > page.size.1, "scale {scale}, scroll {y}: no margin");
            for item in &page.items {
                match &item.draw {
                    Draw::Rows(rows) => assert!(item.band && rows.iter().map(|r| r.1).sum::<u32>() <= 192, "scale {scale}, scroll {y}: too many rows"),
                    Draw::Keep => assert!(!item.band),
                    Draw::Full(_) => panic!("scale {scale}, scroll {y}: an item drawn whole (scrolled content: {})", item.band),
                }
            }
        }
    }
}
