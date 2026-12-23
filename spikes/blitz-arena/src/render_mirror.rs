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
use vello::peniko::{Blob, BlendMode, Color, Fill, FontData, ImageAlphaType, ImageBrush, ImageData, ImageQuality, StyleRef};

/// Frames a mirrored blob survives without being painted.
const KEEP_FRAMES: u64 = 300;
/// Bytes of mirrors and mip levels kept while not painted (see `end_frame`).
const IDLE_BUDGET: usize = 96 << 20;

/// Outside stand-ins for blobs (fonts, decoded images) that live in tab arenas. Pinned font
/// pack data is borrowed (mapped forever at the same address, shared by every tab, so all tabs
/// share one glyph cache entry per font); anything else is copied once.
#[derive(Default)]
pub(crate) struct Mirror {
    /// (data address, length, arena blob id or 0 for pack data) -> (outside blob, last frame used)
    map: HashMap<(usize, usize, u64), (Blob<u8>, u64)>,
    /// Outside image blob id -> (its mip levels 1.., last frame used): `mip`.
    mips: HashMap<u64, (Vec<ImageData>, u64)>,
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
        // gpu-apis: a WebGPU canvas on the compositor (src/gpu/compose.rs): its stand-in.
        if let Some(s) = crate::gpu::mirror_blob(b.id()) {
            return s;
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

    /// `image` (outside) drawn with `m` (image space to device px) as the mip level for that
    /// scale, and the transform from that level's pixels to `image`'s. Sampling an image shrunk
    /// more than 2x reads only some of its pixels (bilinear has a 2x2 footprint), so fine detail
    /// aliases into moire and jagged lines; Chrome samples a mipmap there. Level `l` is 1/2^l
    /// of the image (box filtered, premultiplied), picked so the remaining shrink is under 2x,
    /// built on first use and kept like the mirrors.
    fn mip(&mut self, image: &ImageData, m: Affine) -> Option<(ImageData, Affine)> {
        let [a, b, c, d, _, _] = m.as_coeffs();
        // The larger axis scale: an image squashed in one axis stays sharp in the other.
        let s = a.hypot(b).max(c.hypot(d));
        if !(s > 0.0 && s <= 0.5) || image.width < 2 || image.height < 2 || crate::gpu::is_stand_in(image.data.id()) {
            return None;
        }
        let want = ((1.0 / s).log2().floor() as usize).min(12);
        let frame = self.frame;
        let (levels, used) = self.mips.entry(image.data.id()).or_insert_with(|| (Vec::new(), frame));
        *used = frame;
        while levels.len() < want {
            let src = levels.last().unwrap_or(image);
            if src.width < 2 && src.height < 2 {
                break;
            }
            let next = half(src);
            levels.push(next);
        }
        let l = levels.last()?;
        Some((l.clone(), Affine::scale_non_uniform(image.width as f64 / l.width as f64, image.height as f64 / l.height as f64)))
    }

    pub(crate) fn end_frame(&mut self) {
        let last = self.frame;
        self.frame += 1;
        let f = self.frame;
        self.map.retain(|_, (_, used)| f - *used <= KEEP_FRAMES);
        self.mips.retain(|_, (_, used)| f - *used <= KEEP_FRAMES);
        // A canvas or animated image gets a new arena blob per update, so every update leaves
        // a full-size copy behind that is never painted again: a page redrawing a large canvas
        // grew private bytes by GBs within KEEP_FRAMES. Copies not painted in the frame just
        // drawn share an IDLE_BUDGET, least recently painted dropped first (pack fonts are
        // borrowed, not copied: they cost nothing).
        // (last painted, bytes, Ok(mirror key) / Err(mip image id)) of the idle entries.
        let mut idle: Vec<(u64, usize, Result<(usize, usize, u64), u64>)> = Vec::new();
        for (k, (b, used)) in &self.map {
            if *used != last && k.2 != 0 {
                idle.push((*used, b.data().len(), Ok(*k)));
            }
        }
        for (k, (levels, used)) in &self.mips {
            if *used != last {
                idle.push((*used, levels.iter().map(|l| l.data.data().len()).sum(), Err(*k)));
            }
        }
        let mut total: usize = idle.iter().map(|e| e.1).sum();
        if total <= IDLE_BUDGET {
            return;
        }
        idle.sort_unstable_by_key(|e| e.0);
        for (_, n, k) in idle {
            if total <= IDLE_BUDGET {
                break;
            }
            match k {
                Ok(k) => drop(self.map.remove(&k)),
                Err(k) => drop(self.mips.remove(&k)),
            }
            total -= n;
        }
    }
}

/// `src` at half size (rounded up; edge pixels repeat): each pixel the mean of a 2x2 block,
/// premultiplied (straight-alpha averaging bleeds the color of transparent pixels into edges).
pub(crate) fn half(src: &ImageData) -> ImageData {
    let (w, h) = (src.width as usize, src.height as usize);
    let (nw, nh) = (w.div_ceil(2), h.div_ceil(2));
    let data = src.data.data();
    let premul = src.alpha_type == ImageAlphaType::Alpha;
    let px = |x: usize, y: usize| {
        let i = (y.min(h - 1) * w + x.min(w - 1)) * 4;
        let p = &data[i..i + 4];
        let a = p[3] as u32;
        if premul { [p[0] as u32 * a / 255, p[1] as u32 * a / 255, p[2] as u32 * a / 255, a] } else { [p[0] as u32, p[1] as u32, p[2] as u32, a] }
    };
    let mut out = Vec::with_capacity(nw * nh * 4);
    for y in 0..nh {
        for x in 0..nw {
            let q = [px(2 * x, 2 * y), px(2 * x + 1, 2 * y), px(2 * x, 2 * y + 1), px(2 * x + 1, 2 * y + 1)];
            for c in 0..4 {
                out.push(((q[0][c] + q[1][c] + q[2][c] + q[3][c] + 2) / 4) as u8);
            }
        }
    }
    ImageData { data: Blob::from(out), format: src.format, alpha_type: ImageAlphaType::AlphaPremultiplied, width: nw as u32, height: nh as u32 }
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

/// `p` with arena images swapped for outside copies; an image shrunk more than 2x by
/// `transform` x `brush` for its mip level (`Mirror::mip`), with the brush transform to match.
fn swap<'b>(m: &mut Mirror, p: PaintRef<'b>, keep: &'b mut Option<ImageData>, transform: Affine, brush: &mut Option<Affine>) -> PaintRef<'b> {
    match p {
        Paint::Image(b) if b.sampler.quality != ImageQuality::Low => {
            let image = m.image(b.image);
            let bt = brush.unwrap_or(Affine::IDENTITY);
            let image = match m.mip(&image, transform * bt) {
                Some((level, to_image)) => {
                    *brush = Some(bt * to_image);
                    level
                }
                None => image,
            };
            Paint::Image(ImageBrush { image: &*keep.insert(image), sampler: b.sampler })
        }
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
        let (mut keep, mut brush_transform) = (None, brush_transform);
        let brush = swap(&mut self.mirror.borrow_mut(), brush.into(), &mut keep, transform, &mut brush_transform);
        self.inner.stroke(style, transform, brush, brush_transform, shape, aa)
    }
    fn fill<'a>(&mut self, style: Fill, transform: Affine, brush: impl Into<PaintRef<'a>>, brush_transform: Option<Affine>, shape: &impl Shape, aa: AntiAliasing) {
        let (mut keep, mut brush_transform) = (None, brush_transform);
        let brush = swap(&mut self.mirror.borrow_mut(), brush.into(), &mut keep, transform, &mut brush_transform);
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
        let brush = swap(&mut self.mirror.borrow_mut(), brush.into(), &mut keep, Affine::IDENTITY, &mut None);
        self.inner.draw_glyphs(&font, font_size, pixel_snap, normalized_coords, embolden, style, brush, brush_alpha, transform, glyph_transform, glyphs, aa)
    }
    fn draw_box_shadow(&mut self, transform: Affine, box_shape: &NonUniformRoundedRect, offset: Vec2, spread: f64, std_dev: f64, color: Color, kind: BoxShadowKind) {
        self.inner.draw_box_shadow(transform, box_shape, offset, spread, std_dev, color, kind)
    }
}
