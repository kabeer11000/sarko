//! Mirror: outside copies of arena blobs for the renderer (render.rs, render_fx.rs). Fonts and
//! decoded images that live in tab arenas reach vello / vello_cpu only through `Outside`, which
//! swaps each blob for a stand-in outside every arena (invariant 2): pinned font-pack data is
//! borrowed, anything else is copied once and kept while painted. Split from render.rs.

use crate::arena;
use crate::common::pack;
use anyrender::{
    AntiAliasing, BoxShadowKind, Filter, Glyph, GlyphPixelSnap, MaskMode, NonUniformRoundedRect, NormalizedCoord, Paint, PaintRef, PaintScene,
    RenderContext,
};
use anyrender_vello::VelloScenePainter;
use std::collections::HashMap;
use std::sync::Arc;
use vello::kurbo::{Affine, Shape, Stroke, Vec2};
use vello::peniko::{Blob, BlendMode, Color, Fill, FontData, ImageBrush, ImageData, StyleRef};


/// Frames a mirrored blob survives without being painted.
const KEEP_FRAMES: u64 = 300;

/// Outside stand-ins for blobs (fonts, decoded images) that live in tab arenas. Pinned font
/// pack data is borrowed (mapped forever at the same address, shared by every tab, so all tabs
/// share one glyph cache entry per font); anything else is copied once.
#[derive(Default)]
pub(crate) struct Mirror {
    /// (data address, length, arena blob id or 0 for pack data) -> (outside blob, last frame used)
    map: HashMap<(usize, usize, u64), (Blob<u8>, u64)>,
    frame: u64,
}

struct Pinned(&'static [u8]);
impl AsRef<[u8]> for Pinned {
    fn as_ref(&self) -> &[u8] {
        self.0
    }
}

impl Mirror {
    fn blob(&mut self, b: &Blob<u8>) -> Blob<u8> {
        let d = b.data();
        let addr = d.as_ptr() as usize;
        let pinned = (pack::PACK_BASE..pack::PACK_BASE + pack::FILES.len() * (32 << 20)).contains(&addr);
        // csseffects hook: a blob outside every arena (blitz-paint's per-frame filter images,
        // vendor/blitz-paint/src/effects.rs) cannot dangle; pass it through rather than copy it
        // and retain the copy for KEEP_FRAMES (MBs per frame on filter-heavy pages).
        if !pinned && arena::slot_of(addr).is_none() {
            return b.clone();
        }
        // The id tells apart two blobs that reuse an address after a navigation reset.
        let key = (addr, d.len(), if pinned { 0 } else { b.id() });
        let frame = self.frame;
        let e = self.map.entry(key).or_insert_with(|| {
            let blob = if pinned {
                // SAFETY: the pack is mapped for the life of the process and never written.
                Blob::new(Arc::new(Pinned(unsafe { std::slice::from_raw_parts(d.as_ptr(), d.len()) })))
            } else {
                Blob::from(d.to_vec())
            };
            (blob, frame)
        });
        e.1 = frame;
        e.0.clone()
    }

    fn font(&mut self, f: &FontData) -> FontData {
        FontData::new(self.blob(&f.data), f.index)
    }

    fn image(&mut self, i: &ImageData) -> ImageData {
        ImageData { data: self.blob(&i.data), format: i.format, alpha_type: i.alpha_type, width: i.width, height: i.height }
    }

    pub(crate) fn end_frame(&mut self) {
        self.frame += 1;
        let f = self.frame;
        self.map.retain(|_, (_, used)| f - *used <= KEEP_FRAMES);
    }
}

/// PaintScene adapter that forwards to `inner`, swapping arena fonts and images for mirrors.
// ponytail: Paint::Pattern scenes pass through unmirrored; blitz-paint 0.3.0-beta.7 never
// emits patterns. Mirror pattern scenes (replay through Outside) if it starts to.
/// Replay a recording into a vello scene through the mirror (render_fx.rs): arena fonts and
/// images reach vello only as outside copies, never as references into a tab arena.
pub(crate) fn replay_outside(rec: &anyrender::Scene, scene: &mut vello::Scene, transform: Affine, mirror: &std::cell::RefCell<Mirror>) {
    let mut vp = VelloScenePainter::new(scene);
    rec.replay(&mut Outside { inner: &mut vp, mirror }, transform);
}

pub(crate) struct Outside<'m, S> {
    pub(crate) inner: &'m mut S,
    pub(crate) mirror: &'m std::cell::RefCell<Mirror>,
}

fn swap<'b>(m: &mut Mirror, p: PaintRef<'b>, keep: &'b mut Option<ImageData>) -> PaintRef<'b> {
    match p {
        Paint::Image(b) => Paint::Image(ImageBrush { image: &*keep.insert(m.image(b.image)), sampler: b.sampler }),
        p => p,
    }
}

impl<S: PaintScene> RenderContext for Outside<'_, S> {}

impl<S: PaintScene> PaintScene for Outside<'_, S> {
    fn reset(&mut self) {
        self.inner.reset()
    }
    fn push_layer(&mut self, fill: Fill, blend: impl Into<BlendMode>, alpha: f32, transform: Affine, clip: &impl Shape, filter: Option<Arc<Filter>>, backdrop: Option<Arc<Filter>>) {
        self.inner.push_layer(fill, blend, alpha, transform, clip, filter, backdrop)
    }
    fn push_clip_layer(&mut self, fill: Fill, transform: Affine, clip: &impl Shape) {
        self.inner.push_clip_layer(fill, transform, clip)
    }
    fn push_mask_layer(&mut self, fill: Fill, mode: MaskMode, transform: Affine, clip: &impl Shape) {
        self.inner.push_mask_layer(fill, mode, transform, clip)
    }
    fn pop_layer(&mut self) {
        self.inner.pop_layer()
    }
    fn stroke<'a>(&mut self, style: &Stroke, transform: Affine, brush: impl Into<PaintRef<'a>>, brush_transform: Option<Affine>, shape: &impl Shape, aa: AntiAliasing) {
        let mut keep = None;
        let brush = swap(&mut self.mirror.borrow_mut(), brush.into(), &mut keep);
        self.inner.stroke(style, transform, brush, brush_transform, shape, aa)
    }
    fn fill<'a>(&mut self, style: Fill, transform: Affine, brush: impl Into<PaintRef<'a>>, brush_transform: Option<Affine>, shape: &impl Shape, aa: AntiAliasing) {
        let mut keep = None;
        let brush = swap(&mut self.mirror.borrow_mut(), brush.into(), &mut keep);
        self.inner.fill(style, transform, brush, brush_transform, shape, aa)
    }
    fn draw_glyphs<'a, 's: 'a>(
        &'s mut self,
        font: &'a FontData,
        font_size: f32,
        pixel_snap: GlyphPixelSnap,
        normalized_coords: &'a [NormalizedCoord],
        embolden: Vec2,
        style: impl Into<StyleRef<'a>>,
        brush: impl Into<PaintRef<'a>>,
        brush_alpha: f32,
        transform: Affine,
        glyph_transform: Option<Affine>,
        glyphs: impl Iterator<Item = Glyph> + Clone,
        aa: AntiAliasing,
    ) {
        let font = self.mirror.borrow_mut().font(font);
        let style: StyleRef = style.into();
        let mut keep = None;
        let brush = swap(&mut self.mirror.borrow_mut(), brush.into(), &mut keep);
        self.inner.draw_glyphs(&font, font_size, pixel_snap, normalized_coords, embolden, style, brush, brush_alpha, transform, glyph_transform, glyphs, aa)
    }
    fn draw_box_shadow(&mut self, transform: Affine, box_shape: &NonUniformRoundedRect, offset: Vec2, spread: f64, std_dev: f64, color: Color, kind: BoxShadowKind) {
        self.inner.draw_box_shadow(transform, box_shape, offset, spread, std_dev, color, kind)
    }
}
