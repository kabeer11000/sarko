//! The dnd drag image (src/dnd): a piece of a page rastered on the CPU and drawn over frames.

use super::{Backend, Renderer};
use crate::arena;
use crate::render_mirror::Outside;
use anyrender::ImageRenderer;
use anyrender_vello_cpu::VelloCpuImageRenderer;
use blitz_dom::BaseDocument;
use vello::kurbo::Affine;
use vello::peniko::{Blob, ImageAlphaType, ImageBrushRef, ImageData, ImageFormat};

impl Renderer {
    /// Raster the page area `rect` (page CSS px: x, y, width, height) of `doc` on the CPU, at
    /// the document's scale and faded to `alpha`: the dnd drag image (src/dnd). Style and layout
    /// must be current. Premultiplied RGBA on the system heap, at most 1024 px a side.
    pub fn snapshot(&mut self, doc: &BaseDocument, rect: (f64, f64, f64, f64), alpha: f32) -> Option<ImageData> {
        let scale = doc.viewport().scale_f64();
        let side = |v: f64| ((v * scale).ceil() as u32).min(1024);
        let (w, h) = (side(rect.2), side(rect.3));
        if w == 0 || h == 0 {
            return None;
        }
        arena::outside(|| {
            let mut r = VelloCpuImageRenderer::new(w, h);
            let mut rgba = vec![0u8; (w * h * 4) as usize];
            let (mirror, fx) = (&self.mirror, &self.fx);
            let scroll = Some(blitz_dom::Point { x: rect.0, y: rect.1 });
            // Fixed backgrounds sit against the document's own viewport (device px tall).
            let view_h = doc.viewport().window_size.1;
            r.render(|s| blitz_paint::paint_scene_scrolled(&mut Outside { inner: s, mirror }, doc, scale, w, h, 0, 0, fx, scroll, view_h), &mut rgba);
            for c in &mut rgba {
                *c = (*c as f32 * alpha) as u8;
            }
            Some(ImageData { data: Blob::from(rgba), format: ImageFormat::Rgba8, alpha_type: ImageAlphaType::AlphaPremultiplied, width: w, height: h })
        })
    }

    /// Draw a premultiplied RGBA image (from `snapshot`) with its top-left corner at device
    /// pixel (x, y), over everything painted so far this frame (the dnd drag image).
    pub fn draw_image(&mut self, img: &ImageData, x: f64, y: f64) {
        let (x, y) = (x.round(), y.round());
        let (fw, fh) = (self.w as i64, self.h as i64);
        arena::outside(|| match &mut self.backend {
            Backend::Gpu(g) => {
                let rect = (x.max(0.0) as u32, y.max(0.0) as u32, img.width, img.height);
                g.frame.list.overlay_scene(rect).draw_image(ImageBrushRef { image: img, sampler: Default::default() }, Affine::translate((x, y)))
            }
            Backend::Scene(s) => s.draw_image(ImageBrushRef { image: img, sampler: Default::default() }, Affine::translate((x, y))),
            Backend::Cpu(_) => {
                let (iw, d) = (img.width as i64, img.data.data());
                for row in 0..img.height as i64 {
                    let fy = y as i64 + row;
                    if fy < 0 || fy >= fh {
                        continue;
                    }
                    for col in 0..iw {
                        let fx = x as i64 + col;
                        if fx < 0 || fx >= fw {
                            continue;
                        }
                        let p = &d[((row * iw + col) * 4) as usize..][..4];
                        let keep = 255 - p[3] as u32;
                        let dst = &mut self.frame[(fy * fw + fx) as usize];
                        let ch = |shift: u32, c: u8| (((*dst >> shift) & 255) * keep / 255 + c as u32).min(255) << shift;
                        *dst = ch(16, p[0]) | ch(8, p[1]) | ch(0, p[2]);
                    }
                }
            }
        })
    }
}
