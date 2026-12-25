//! A scrolled frame that renders only the changed rows (render/scroll.rs) shows the same pixels
//! as one that renders everything again. Read back from the GPU renderer; skipped without a GPU.

use super::{Backend, Renderer, Want};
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
