//! Lets a `backdrop-filter` on the GPU read the pixels already rendered under its element,
//! instead of repainting everything before it offscreen (tasks/perf-plan.md, P3 step 1).
//!
//! A frame with backdrops is split into **segments** at each backdrop. render_gpu.rs renders the
//! first over the whole frame, the later ones at their own bounds composited over it, and cuts
//! each backdrop from the frame so far (render_fx.rs `run_backdrop`). One full-frame render as
//! before, plus small ones for the parts between backdrops (typically a fixed glass header).
//!
//! - `Record` is blitz-paint's `GpuFilters`: filter regions become jobs (render_fx.rs), tagged
//!   with the segment they belong to. On a backdrop, it posts a split and returns a placeholder
//!   for the filtered crop. It declines (blitz-paint then repaints the backdrop as before)
//!   outside segment mode or under a layer a split would change (opacity, blend mode, mask):
//!   only clips and plain groups composite the same in two halves.
//! - `SegPainter` records the paint (`anyrender::Scene`: owned commands, so a split is a
//!   `mem::take`) and applies a posted split at its next call. It closes the open layers in the
//!   old segment and opens the same layers again in the new one.
//!   vello's painter cannot be split this way: it borrows its scene for the whole paint.
//! - Segment mode costs a recording and a replay of the page, so it is on only while the page
//!   has backdrops: a frame that asked for one turns it on for the next frame.
//!
//! The recording holds Mirror copies only (the painter sits under `Outside`), so the segments
//! are free of arena memory like the plain scene.

use crate::render::Mirror;
use crate::render_fx::{Backdrop, FxJob};
use crate::render_gpu::{Frame, Segment};
use crate::render_mirror::replay_outside;
use anyrender::recording::RenderCommand;
use anyrender::{
    AntiAliasing, BoxShadowKind, Filter, Glyph, GlyphPixelSnap, MaskMode, NonUniformRoundedRect, NormalizedCoord, PaintRef, PaintScene, RenderContext,
    Scene as Recording,
};
use anyrender_vello::VelloScenePainter;
use blitz_paint::FilterOp;
use std::cell::RefCell;
use std::sync::Arc;
use vello::kurbo::{Affine, Rect, Shape, Stroke, Vec2};
use vello::peniko::{BlendMode, Blob, Color, Fill, FontData, ImageAlphaType, ImageData, ImageFormat, StyleRef};

/// State shared by the painter and the filter hook during one paint.
#[derive(Default)]
pub(crate) struct Shared {
    /// Split the frame (`SegPainter`); off: backdrops fall back to blitz-paint's repaint.
    pub segment_mode: bool,
    /// A backdrop was asked for (turns segment mode on for the next frame).
    pub saw_backdrop: bool,
    /// Frame size in device pixels (segment images cover it).
    pub size: (u32, u32),
    /// Filter jobs with the index of the segment that draws them.
    pub jobs: Vec<(usize, FxJob)>,
    pub keeps: Vec<u64>,
    /// Splits posted so far; the one not yet applied.
    splits: usize,
    pending: Option<Backdrop>,
    /// An open layer a split would change: opacity, blend mode or mask with content already
    /// drawn into it. (The element's own layers are still empty when its backdrop is drawn,
    /// so they split exactly.)
    blocked: bool,
    /// Filtered-backdrop placeholders by slot, reused across frames;
    /// this paint's first segment index in the frame.
    stock: Vec<ImageData>,
    slot_base: usize,
}

impl Shared {
    /// `stock`: the placeholders of earlier frames (given back by `take_stock`); `segments`:
    /// segments the frame already has from earlier paints.
    pub(crate) fn new(segment_mode: bool, size: (u32, u32), stock: Vec<ImageData>, segments: usize) -> Shared {
        Shared { segment_mode, size, stock, slot_base: segments, ..Default::default() }
    }

    pub(crate) fn take_stock(&mut self) -> Vec<ImageData> {
        std::mem::take(&mut self.stock)
    }

    /// The placeholder of `slot`, the same image (blob id) every frame while its size stays:
    /// vello then keeps its image-atlas slot instead of allocating one per frame.
    fn stable(&mut self, slot: usize, w: u32, h: u32) -> ImageData {
        if self.stock.len() <= slot {
            self.stock.resize_with(slot + 1, || placeholder(0, 0));
        }
        let s = &mut self.stock[slot];
        if (s.width, s.height) != (w, h) {
            *s = placeholder(w, h);
        }
        s.clone()
    }
}

/// An image the render side binds to a texture (`override_image`): an empty blob, unique id.
fn placeholder(w: u32, h: u32) -> ImageData {
    ImageData { data: Blob::new(Arc::new([0u8; 0])), format: ImageFormat::Rgba8, alpha_type: ImageAlphaType::Alpha, width: w, height: h }
}

/// blitz-paint's `GpuFilters` while painting on the GPU.
pub(crate) struct Record<'p> {
    pub shared: &'p RefCell<Shared>,
    /// Arena images and fonts in a replayed region are mirrored outside (render_mirror.rs).
    pub mirror: &'p RefCell<Mirror>,
}

impl blitz_paint::GpuFilters for Record<'_> {
    fn filter(&mut self, rec: &Recording, transform: Affine, w: u32, h: u32, ops: &[FilterOp], clamp_edges: bool) -> Option<ImageData> {
        if ops.is_empty() || w == 0 || h == 0 {
            return None;
        }
        let mut scene = vello::Scene::new();
        replay_outside(rec, &mut scene, transform, self.mirror);
        let image = placeholder(w, h);
        let mut sh = self.shared.borrow_mut();
        let seg = sh.splits;
        sh.jobs.push((seg, FxJob { scene, w, h, ops: ops.to_vec(), clamp_edges, image: image.clone() }));
        Some(image)
    }

    fn keep(&mut self, image: &ImageData) {
        self.shared.borrow_mut().keeps.push(image.data.id());
    }

    fn backdrop(&mut self, region: Rect, w: u32, h: u32, k: f64, ops: &[FilterOp]) -> Option<ImageData> {
        let mut sh = self.shared.borrow_mut();
        sh.saw_backdrop = true;
        // Only one paint per frame splits (`finish` composites its segments over the frame from
        // the start; the chrome has no backdrops).
        let earlier_paint_split = sh.slot_base > 0;
        if !sh.segment_mode || sh.blocked || sh.pending.is_some() || earlier_paint_split || w == 0 || h == 0 {
            if sh.segment_mode && std::env::var_os("SARKO_RENDER_TRACE").is_some() {
                eprintln!("render: backdrop {region:?} repainted (blocked by an open layer with content: {})", sh.blocked);
            }
            return None;
        }
        let slot = sh.slot_base + sh.splits;
        let image = sh.stable(slot, w, h);
        sh.pending = Some(Backdrop { region, w, h, k, ops: ops.to_vec(), image: image.clone() });
        sh.splits += 1;
        Some(image)
    }
}

/// Records the paint into segments (segment mode).
pub(crate) struct SegPainter<'p> {
    pub rec: Recording,
    shared: &'p RefCell<Shared>,
    /// Push commands of the open layers (re-pushed at a split), and whether a split would
    /// change them once they hold content.
    open: Vec<(RenderCommand, bool)>,
    /// Open layers from this index up have had nothing drawn into them yet.
    clean_from: usize,
    /// Closed segments: their commands and the backdrop that closed them.
    closed: Vec<(Vec<RenderCommand>, Backdrop)>,
}

impl<'p> SegPainter<'p> {
    pub(crate) fn new(shared: &'p RefCell<Shared>) -> SegPainter<'p> {
        SegPainter { rec: Recording::new(), shared, open: Vec::new(), clean_from: 0, closed: Vec::new() }
    }

    /// Something is drawn: every open layer now has content.
    fn drawn(&mut self) {
        if self.clean_from != self.open.len() {
            self.clean_from = self.open.len();
            self.update_blocked();
        }
    }

    fn update_blocked(&self) {
        self.shared.borrow_mut().blocked = self.open[..self.clean_from.min(self.open.len())].iter().any(|(_, fixed)| *fixed);
    }

    /// Apply a split posted by `Record::backdrop` (before the command that follows it): the
    /// open layers close here and open again in the next segment.
    fn split(&mut self) {
        let Some(backdrop) = self.shared.borrow_mut().pending.take() else { return };
        for _ in &self.open {
            self.rec.pop_layer();
        }
        let cmds = std::mem::take(&mut self.rec.commands);
        self.closed.push((cmds, backdrop));
        self.rec.commands.extend(self.open.iter().map(|(c, _)| c.clone()));
    }

    /// Track the push command just recorded (a new layer starts empty).
    fn pushed(&mut self, fixed: bool) {
        if let Some(c) = self.rec.commands.last() {
            self.open.push((c.clone(), fixed));
        }
    }

    /// The paint as vello scenes: closed segments into `frame.segments` (the first one
    /// continues `frame.scene`, which may hold earlier paints of this frame), the rest into
    /// `frame.scene`; jobs and keeps to their segments.
    pub(crate) fn finish(self, frame: &mut Frame) {
        let SegPainter { rec, shared, closed, .. } = self;
        let mut sh = shared.borrow_mut();
        let mut jobs = std::mem::take(&mut sh.jobs);
        let size = sh.size;
        let replay = |cmds: Vec<RenderCommand>, scene: &mut vello::Scene, t: Affine| Recording { tolerance: rec.tolerance, commands: cmds }.replay(&mut VelloScenePainter::new(scene), t);
        if closed.is_empty() {
            replay(rec.commands, &mut frame.scene, Affine::IDENTITY);
            frame.jobs.extend(jobs.into_iter().map(|(_, j)| j));
            frame.keeps.append(&mut sh.keeps);
            return;
        }
        // The segments, then the part after the last backdrop (no backdrop of its own).
        let parts = closed.into_iter().map(|(c, b)| (c, Some(b))).chain(std::iter::once((rec.commands, None)));
        for (i, (cmds, backdrop)) in parts.enumerate() {
            let mut scene = vello::Scene::new();
            let bbox = if i == 0 {
                // Everything up to the first backdrop: the whole frame.
                scene = std::mem::take(&mut frame.scene);
                replay(cmds, &mut scene, Affine::IDENTITY);
                None
            } else {
                // Later parts are composited over the frame so far at their own bounds
                // (render_gpu.rs): no second full-frame render.
                let b = bounds(&cmds, size);
                if let Some(b) = b {
                    replay(cmds, &mut scene, Affine::translate((-b.x0, -b.y0)));
                }
                Some(b.unwrap_or(Rect::ZERO))
            };
            let (mine, rest): (Vec<_>, Vec<_>) = jobs.into_iter().partition(|(s, _)| *s == i);
            jobs = rest;
            frame.segments.push(Segment { scene, bbox, jobs: mine.into_iter().map(|(_, j)| j).collect(), backdrop });
        }
        debug_assert!(jobs.is_empty());
        frame.keeps.append(&mut sh.keeps);
    }
}

/// Device-pixel bounds of what `cmds` draw, whole pixels, within the frame; None if nothing.
/// Conservative: layer clips are ignored, glyphs count with a font-size margin, strokes with
/// their width, shadows with three deviations.
fn bounds(cmds: &[RenderCommand], (fw, fh): (u32, u32)) -> Option<Rect> {
    let mut b: Option<Rect> = None;
    let mut add = |r: Rect| b = Some(b.map_or(r, |b| b.union(r)));
    for c in cmds {
        match c {
            RenderCommand::Fill(c) => add(c.transform.transform_rect_bbox(c.shape.bounding_box())),
            RenderCommand::Stroke(c) => add(c.transform.transform_rect_bbox(c.shape.bounding_box().inflate(c.style.width * 2.0, c.style.width * 2.0))),
            RenderCommand::GlyphRun(c) => {
                let t = c.transform * c.glyph_transform.unwrap_or(Affine::IDENTITY);
                let mut g = c.glyphs.iter().map(|g| (g.x as f64, g.y as f64));
                let Some((x, y)) = g.next() else { continue };
                let r = g.fold(Rect::new(x, y, x, y), |r, (x, y)| r.union_pt(vello::kurbo::Point::new(x, y)));
                let m = c.font_size as f64 * 2.0 + c.embolden.x.abs().max(c.embolden.y.abs());
                add(t.transform_rect_bbox(r.inflate(m, m)));
            }
            RenderCommand::BoxShadow(c) => {
                let m = c.spread.abs() + c.std_dev * 3.0 + c.offset.x.abs().max(c.offset.y.abs());
                add(c.transform.transform_rect_bbox(c.box_shape.rect.inflate(m, m)));
            }
            _ => {}
        }
    }
    let r = b?.inflate(2.0, 2.0).intersect(Rect::new(0.0, 0.0, fw as f64, fh as f64));
    let r = Rect::new(r.x0.floor(), r.y0.floor(), r.x1.ceil(), r.y1.ceil());
    (r.width() >= 1.0 && r.height() >= 1.0).then_some(r)
}

impl RenderContext for SegPainter<'_> {}

impl PaintScene for SegPainter<'_> {
    fn reset(&mut self) {
        self.rec.reset();
        self.open.clear();
        self.closed.clear();
    }
    fn push_layer(&mut self, fill: Fill, blend: impl Into<BlendMode>, alpha: f32, transform: Affine, clip: &impl Shape, filter: Option<Arc<Filter>>, backdrop: Option<Arc<Filter>>) {
        self.split();
        let blend = blend.into();
        let fixed = alpha < 1.0 || blend != BlendMode::default() || filter.is_some() || backdrop.is_some();
        self.rec.push_layer(fill, blend, alpha, transform, clip, filter, backdrop);
        self.pushed(fixed);
    }
    fn push_clip_layer(&mut self, fill: Fill, transform: Affine, clip: &impl Shape) {
        self.split();
        self.rec.push_clip_layer(fill, transform, clip);
        self.pushed(false);
    }
    fn push_mask_layer(&mut self, fill: Fill, mode: MaskMode, transform: Affine, clip: &impl Shape) {
        self.split();
        self.rec.push_mask_layer(fill, mode, transform, clip);
        self.pushed(true);
    }
    fn pop_layer(&mut self) {
        self.split();
        self.rec.pop_layer();
        self.open.pop();
        // A popped layer that had content leaves content in its parent.
        self.clean_from = self.clean_from.min(self.open.len());
        self.update_blocked();
    }
    fn stroke<'a>(&mut self, style: &Stroke, transform: Affine, brush: impl Into<PaintRef<'a>>, brush_transform: Option<Affine>, shape: &impl Shape, aa: AntiAliasing) {
        self.split();
        self.drawn();
        self.rec.stroke(style, transform, brush, brush_transform, shape, aa)
    }
    fn fill<'a>(&mut self, style: Fill, transform: Affine, brush: impl Into<PaintRef<'a>>, brush_transform: Option<Affine>, shape: &impl Shape, aa: AntiAliasing) {
        self.split();
        self.drawn();
        self.rec.fill(style, transform, brush, brush_transform, shape, aa)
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
        self.split();
        self.drawn();
        self.rec.draw_glyphs(font, font_size, pixel_snap, normalized_coords, embolden, style, brush, brush_alpha, transform, glyph_transform, glyphs, aa)
    }
    fn draw_box_shadow(&mut self, transform: Affine, box_shape: &NonUniformRoundedRect, offset: Vec2, spread: f64, std_dev: f64, color: Color, kind: BoxShadowKind) {
        self.split();
        self.drawn();
        self.rec.draw_box_shadow(transform, box_shape, offset, spread, std_dev, color, kind)
    }
}
