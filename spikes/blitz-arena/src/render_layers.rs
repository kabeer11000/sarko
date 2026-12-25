//! Retained layers for the page (tasks/perf-plan.md, P3 step 3): a pure scroll frame reuses
//! the textures of the last frame instead of rendering the page with vello again.
//!
//! The content document is painted every frame as before, but recorded (`LayerPainter`) and cut
//! into **items** in paint order:
//! - **runs** of scrolled content, painted at a band origin (`State::origin`) taller than the
//!   viewport: while the viewport stays inside the band their commands do not change;
//! - **runs** of viewport-fixed content (blitz-paint's `GpuFilters::fixed` marks them), moved
//!   to viewport space so scrolling does not change them either;
//! - **backdrops**: the element's fill of its filtered backdrop becomes a coverage mask (the same
//!   fill in white inside the same layers); the render side cuts the backdrop from the
//!   composite so far and mixes it in through the mask (render_compose.rs).
//!
//! Each item is a vello scene and a hash of its encoding (fonts and images by blob id: Mirror
//! ids are stable). An item that hashes like last frame's item at the same index is sent without
//! its scene and the render side keeps its texture. That makes reuse correct by construction:
//! video and canvas frames, DOM changes and nested scrolls change the commands and re-render.
//!
//! A run boundary inside a layer that a split would change (opacity, blend or mask already
//! holding content) cannot be composited apart: the frame falls back to the single-scene path.

use crate::render::Mirror;
use crate::render_fx::FxJob;
use crate::render_mirror::replay_outside;
use anyrender::recording::RenderCommand;
use anyrender::{
    AntiAliasing, BoxShadowKind, Filter, Glyph, GlyphPixelSnap, MaskMode, NonUniformRoundedRect, NormalizedCoord, Paint, PaintRef, PaintScene, RenderContext,
    Scene as Recording,
};
use anyrender_vello::VelloScenePainter;
use blitz_paint::FilterOp;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::hash::{BuildHasher, Hasher};
use std::sync::Arc;
use vello::kurbo::{Affine, Rect, Shape, Stroke, Vec2};
use vello::peniko::{BlendMode, Blob, Color, Fill, FontData, ImageAlphaType, ImageBrush, ImageData, ImageFormat, ImageQuality, StyleRef};

/// Where an item's texture lives.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Space {
    /// Scrolled content: band space (y = 0 at the band origin).
    Band,
    /// Viewport-fixed content: viewport space.
    Viewport,
}

pub(crate) enum Body {
    /// Commands drawn over the composite so far.
    Run,
    /// A backdrop: `region` (item space, device px) of the composite so far at 1/`k` (`w` x
    /// `h`), filtered with `ops`, mixed in through the item's texture (the coverage mask).
    Backdrop { region: Rect, w: u32, h: u32, k: f64, ops: Vec<FilterOp> },
}

pub(crate) struct Item {
    pub space: Space,
    pub hash: u64,
    /// Texture size (device px).
    pub size: (u32, u32),
    /// None: unchanged since the last frame, keep the texture.
    pub scene: Option<vello::Scene>,
    /// Filter regions the scene draws (only with a scene).
    pub jobs: Vec<FxJob>,
    pub body: Body,
}

/// The page's layers for the render side.
pub(crate) struct LayerFrame {
    pub items: Vec<Item>,
    /// Content region size (device px).
    pub size: (u32, u32),
    /// Band space to viewport space: y_viewport = y_band - shift (device px).
    pub shift: f64,
    /// Drawn by the frame's scene at the content region; bound to the composite.
    pub image: ImageData,
}

/// Layer state across frames (main thread).
#[derive(Default)]
pub(crate) struct State {
    /// Band top (CSS px) and margin (CSS px) of the last frame.
    origin: f64,
    margin: f64,
    /// Region size (device px) the items were made for.
    size: (u32, u32),
    /// Item hashes the render side holds, by index.
    held: Vec<u64>,
    /// Frames left without a margin: a scrolled run changed although the band did not move
    /// (video, animation, scroll-driven script), so painting more than the viewport each frame
    /// is wasted. Counted down so a margin change (itself a band move) does not flip it back.
    unstable: u32,
    /// The last frame changed a scrolled run without moving the band.
    churned: bool,
    image: Option<ImageData>,
}

impl State {
    /// Forget what the render side holds (resize, new render side).
    pub(crate) fn reset(&mut self) {
        self.held.clear();
    }
}

/// An image the render side binds to a texture (`override_image`): an empty blob, unique id.
fn placeholder(w: u32, h: u32) -> ImageData {
    ImageData { data: Blob::new(Arc::new([0u8; 0])), format: ImageFormat::Rgba8, alpha_type: ImageAlphaType::Alpha, width: w, height: h }
}

enum Marker {
    Fixed(bool),
    Backdrop { region: Rect, w: u32, h: u32, k: f64, ops: Vec<FilterOp> },
    /// The composited element's part starts (true) or ends.
    Detach(bool),
}

/// Shared by the painter and the filter hook during one paint.
#[derive(Default)]
struct Shared {
    /// Painting one scene, not layers: backdrops repaint, fixed boxes need no marking.
    plain: bool,
    /// Run boundaries posted by the hook, applied before the next paint command.
    markers: VecDeque<Marker>,
    /// An open layer a split would change has content (see `LayerPainter::blocked`).
    blocked: bool,
    /// A fixed boundary under such a layer: this frame cannot be layered.
    fallback: bool,
    jobs: Vec<FxJob>,
    keeps: Vec<u64>,
    /// The element to paint apart (`paint_parts`), and what the compositor applies to it.
    detach: Option<blitz_dom::NodeId>,
    detached: Option<blitz_paint::Detached>,
}

/// blitz-paint's `GpuFilters` while painting layers.
struct Record<'p> {
    shared: &'p RefCell<Shared>,
    mirror: &'p RefCell<Mirror>,
}

impl blitz_paint::GpuFilters for Record<'_> {
    fn filter(&mut self, rec: &Recording, transform: Affine, w: u32, h: u32, ops: &[FilterOp], clamp_edges: bool) -> Option<ImageData> {
        if ops.is_empty() || w == 0 || h == 0 {
            return None;
        }
        let mut scene = vello::Scene::new();
        replay_outside(rec, &mut scene, transform, self.mirror);
        let image = placeholder(w, h);
        self.shared.borrow_mut().jobs.push(FxJob { scene, w, h, ops: ops.to_vec(), clamp_edges, image: image.clone() });
        Some(image)
    }

    fn keep(&mut self, image: &ImageData) {
        self.shared.borrow_mut().keeps.push(image.data.id());
    }

    fn backdrop(&mut self, region: Rect, w: u32, h: u32, k: f64, ops: &[FilterOp]) -> Option<ImageData> {
        let mut sh = self.shared.borrow_mut();
        if sh.plain || sh.blocked || w == 0 || h == 0 {
            return None; // blitz-paint repaints the backdrop into a filter job instead
        }
        sh.markers.push_back(Marker::Backdrop { region, w, h, k, ops: ops.to_vec() });
        // Never drawn: the fill that uses it becomes the coverage mask.
        Some(placeholder(w, h))
    }

    fn fixed(&mut self, enter: bool) {
        let mut sh = self.shared.borrow_mut();
        if !sh.plain {
            sh.markers.push_back(Marker::Fixed(enter));
        }
    }

    fn detaches(&mut self, node: blitz_dom::NodeId) -> bool {
        self.shared.borrow().detach == Some(node)
    }

    fn detach(&mut self, part: Option<blitz_paint::Detached>) {
        let mut sh = self.shared.borrow_mut();
        sh.markers.push_back(Marker::Detach(part.is_some()));
        sh.detached = part.or(sh.detached);
    }
}

/// A recorded item before it becomes a vello scene.
enum Rec {
    Run(Space, Vec<RenderCommand>),
    Backdrop(Space, Vec<RenderCommand>, Marker),
}

/// Records the paint and cuts it into items at the posted markers.
pub(crate) struct LayerPainter<'p> {
    rec: Recording,
    shared: &'p RefCell<Shared>,
    /// Push commands of the open layers (re-pushed after a cut), and whether a cut would change
    /// them once they hold content.
    open: Vec<(RenderCommand, bool)>,
    /// Open layers from this index up have had nothing drawn into them yet.
    clean_from: usize,
    /// Depth of viewport-fixed subtrees being painted.
    fixed_depth: usize,
    /// A backdrop whose element fill comes next.
    capture: Option<Marker>,
    /// The last backdrop's coverage, waiting for its element's mask: blitz-paint applies
    /// `mask-image` when the element's isolation layer closes, after the element's content.
    mask: Option<MaskTee>,
    items: Vec<Rec>,
    /// The detached element: where in `items` it goes, the open layers around it, its commands.
    at: usize,
    around: Vec<(RenderCommand, bool)>,
    element: Vec<RenderCommand>,
    clips: Option<Rect>,
}

/// Copies an element's mask commands into its backdrop coverage (see `LayerPainter::mask`).
struct MaskTee {
    /// The coverage item (`items` index) and where in it the mask goes (before its pops).
    item: usize,
    at: usize,
    /// The fewest open layers since the coverage was captured: the element's mask is pushed
    /// onto its isolation layer once its inner layers (opacity, backdrop) have closed, at this
    /// depth; a later element's mask sits deeper.
    depth: usize,
    /// Copying: open mask layers so far (0 = waiting for the mask layer).
    nest: usize,
}

impl<'p> LayerPainter<'p> {
    fn new(shared: &'p RefCell<Shared>) -> LayerPainter<'p> {
        LayerPainter { rec: Recording::new(), shared, open: Vec::new(), clean_from: 0, fixed_depth: 0, capture: None, mask: None, items: Vec::new(), at: 0, around: Vec::new(), element: Vec::new(), clips: None }
    }

    /// After a command was recorded: while an element's mask is being drawn, copy it into the
    /// element's backdrop coverage too. `push` / `pop`: the command opened / closed a layer.
    fn tee(&mut self, push: bool, pop: bool) {
        let Some(t) = &mut self.mask else { return };
        if t.nest == 0 && push && self.open.len() == t.depth + 1 && matches!(self.rec.commands.last(), Some(RenderCommand::PushMaskLayer(_))) {
            t.nest = 1; // the element's mask layer: copy from here
            if let (Some(c), Some(Rec::Backdrop(_, cov, _))) = (self.rec.commands.last(), self.items.get_mut(t.item)) {
                cov.insert(t.at, c.clone());
                t.at += 1;
            }
            return;
        }
        if t.nest == 0 {
            // Waiting for the mask layer (see `MaskTee::depth`); none comes if the element has
            // no mask, and the wait ends with the paint.
            t.depth = t.depth.min(self.open.len());
            return;
        }
        if let (Some(c), Some(Rec::Backdrop(_, cov, _))) = (self.rec.commands.last(), self.items.get_mut(t.item)) {
            cov.insert(t.at, c.clone());
            t.at += 1;
        }
        if push {
            t.nest += 1;
        }
        if pop {
            t.nest -= 1;
            if t.nest == 0 {
                self.mask = None;
            }
        }
    }

    fn space(&self) -> Space {
        if self.fixed_depth > 0 { Space::Viewport } else { Space::Band }
    }

    /// Close the current run (its open layers end here) and start the next one inside the same
    /// layers.
    fn cut(&mut self) {
        for _ in &self.open {
            self.rec.pop_layer();
        }
        let cmds = std::mem::take(&mut self.rec.commands);
        if cmds.iter().any(is_draw) {
            self.items.push(Rec::Run(self.space(), cmds));
        }
        self.rec.commands.extend(self.open.iter().map(|(c, _)| c.clone()));
    }

    /// Apply posted markers (before the command that follows them).
    fn markers(&mut self) {
        loop {
            let Some(m) = self.shared.borrow_mut().markers.pop_front() else { return };
            match m {
                Marker::Fixed(enter) => {
                    let was = self.fixed_depth > 0;
                    let depth = if enter { self.fixed_depth + 1 } else { self.fixed_depth.saturating_sub(1) };
                    if was != (depth > 0) {
                        if self.shared.borrow().blocked {
                            self.shared.borrow_mut().fallback = true;
                        }
                        self.cut();
                    }
                    self.fixed_depth = depth;
                }
                Marker::Detach(true) => {
                    // Under an opacity, blend or mask group the parts cannot be put back together.
                    if self.open.iter().any(|(_, fixed)| *fixed) {
                        self.shared.borrow_mut().fallback = true;
                    }
                    self.cut();
                    self.at = self.items.len();
                    self.clips = rect_clips(&self.open);
                    self.around = std::mem::take(&mut self.open);
                    self.rec.commands.clear();
                    self.clean_from = 0;
                }
                Marker::Detach(false) => {
                    self.element = std::mem::take(&mut self.rec.commands);
                    self.open = std::mem::take(&mut self.around);
                    self.rec.commands.extend(self.open.iter().map(|(c, _)| c.clone()));
                }
                b @ Marker::Backdrop { .. } => {
                    self.cut();
                    self.capture = Some(b);
                }
            }
        }
    }

    fn drawn(&mut self) {
        if self.clean_from != self.open.len() {
            self.clean_from = self.open.len();
            self.update_blocked();
        }
    }

    fn update_blocked(&self) {
        self.shared.borrow_mut().blocked = self.open[..self.clean_from.min(self.open.len())].iter().any(|(_, fixed)| *fixed);
    }

    fn pushed(&mut self, fixed: bool) {
        if let Some(c) = self.rec.commands.last() {
            self.open.push((c.clone(), fixed));
        }
    }

    /// Before a paint command: apply markers; a pending backdrop capture that this command
    /// does not complete is dropped (blitz-paint always fills right after asking).
    fn before(&mut self) {
        self.markers();
        if self.capture.take().is_some() && crate::render::trace_on() {
            log::warn!(target: "render", "layers: backdrop without its fill; dropped");
        }
    }

    /// The recorded items, the run open at the end included.
    fn finish(mut self) -> Vec<Rec> {
        self.markers();
        let cmds = std::mem::take(&mut self.rec.commands);
        if cmds.iter().any(is_draw) {
            self.items.push(Rec::Run(self.space(), cmds));
        }
        self.items
    }
}

fn is_draw(c: &RenderCommand) -> bool {
    matches!(c, RenderCommand::Fill(_) | RenderCommand::Stroke(_) | RenderCommand::GlyphRun(_) | RenderCommand::BoxShadow(_))
}

impl RenderContext for LayerPainter<'_> {}

impl PaintScene for LayerPainter<'_> {
    fn reset(&mut self) {
        self.rec.reset();
        self.open.clear();
        self.items.clear();
    }
    fn push_layer(&mut self, fill: Fill, blend: impl Into<BlendMode>, alpha: f32, transform: Affine, clip: &impl Shape, filter: Option<Arc<Filter>>, backdrop: Option<Arc<Filter>>) {
        self.before();
        let blend = blend.into();
        let fixed = alpha < 1.0 || blend != BlendMode::default() || filter.is_some() || backdrop.is_some();
        self.rec.push_layer(fill, blend, alpha, transform, clip, filter, backdrop);
        self.pushed(fixed);
        self.tee(true, false);
    }
    fn push_clip_layer(&mut self, fill: Fill, transform: Affine, clip: &impl Shape) {
        self.before();
        self.rec.push_clip_layer(fill, transform, clip);
        self.pushed(false);
        self.tee(true, false);
    }
    fn push_mask_layer(&mut self, fill: Fill, mode: MaskMode, transform: Affine, clip: &impl Shape) {
        self.before();
        self.rec.push_mask_layer(fill, mode, transform, clip);
        self.pushed(true);
        self.tee(true, false);
    }
    fn pop_layer(&mut self) {
        self.before();
        self.rec.pop_layer();
        self.open.pop();
        // A popped layer that had content leaves content in its parent.
        self.clean_from = self.clean_from.min(self.open.len());
        self.update_blocked();
        self.tee(false, true);
    }
    fn stroke<'a>(&mut self, style: &Stroke, transform: Affine, brush: impl Into<PaintRef<'a>>, brush_transform: Option<Affine>, shape: &impl Shape, aa: AntiAliasing) {
        self.before();
        self.drawn();
        self.rec.stroke(style, transform, brush, brush_transform, shape, aa);
        self.tee(false, false);
    }
    fn fill<'a>(&mut self, style: Fill, transform: Affine, brush: impl Into<PaintRef<'a>>, brush_transform: Option<Affine>, shape: &impl Shape, aa: AntiAliasing) {
        self.markers();
        if let Some(b) = self.capture.take() {
            // The backdrop's fill: its coverage, inside the open layers, in white.
            let mut cov = Recording::new();
            cov.commands.extend(self.open.iter().map(|(c, _)| c.clone()));
            cov.fill(style, transform, Color::WHITE, None, shape, aa);
            let at = cov.commands.len();
            for _ in &self.open {
                cov.pop_layer();
            }
            self.items.push(Rec::Backdrop(self.space(), cov.commands, b));
            self.mask = Some(MaskTee { item: self.items.len() - 1, at, depth: self.open.len(), nest: 0 });
            return;
        }
        self.drawn();
        self.rec.fill(style, transform, brush, brush_transform, shape, aa);
        self.tee(false, false);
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
        self.before();
        self.drawn();
        // No `tee`: the borrow of `self` lasts as long as the glyph data, and a CSS mask never
        // draws text (blitz-paint masks are images and gradients).
        self.rec.draw_glyphs(font, font_size, pixel_snap, normalized_coords, embolden, style, brush, brush_alpha, transform, glyph_transform, glyphs, aa)
    }
    fn draw_box_shadow(&mut self, transform: Affine, box_shape: &NonUniformRoundedRect, offset: Vec2, spread: f64, std_dev: f64, color: Color, kind: BoxShadowKind) {
        self.before();
        self.drawn();
        self.rec.draw_box_shadow(transform, box_shape, offset, spread, std_dev, color, kind);
        self.tee(false, false);
    }
}

/// Bytes of a slice of plain-data values.
fn bytes<T: Copy>(v: &[T]) -> &[u8] {
    // SAFETY: called only on vello's `Pod` encoding types (no padding, no pointers) and u32.
    unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, std::mem::size_of_val(v)) }
}

/// What a vello scene draws, as a hash: the encoding streams, and fonts and images by blob id.
pub(crate) fn scene_hash(h: &mut impl Hasher, s: &vello::Scene) {
    let e = s.encoding();
    for b in [bytes(&e.path_tags), bytes(&e.path_data), bytes(&e.draw_tags), bytes(&e.draw_data), bytes(&e.transforms), bytes(&e.styles)] {
        h.write_usize(b.len());
        h.write(b);
    }
    let r = &e.resources;
    for g in &r.glyphs {
        h.write_u32(g.id);
        h.write_u32(g.x.to_bits());
        h.write_u32(g.y.to_bits());
    }
    for g in &r.glyph_runs {
        h.write_u64(g.font.data.id());
        h.write_u32(g.font.index);
        h.write(bytes(std::slice::from_ref(&g.transform)));
        h.write_u32(g.font_size.to_bits());
        h.write_u8(g.hint as u8);
        h.write_usize(g.glyphs.start);
        h.write_usize(g.glyphs.end);
    }
    for c in &r.normalized_coords {
        h.write_i16(*c);
    }
    for s in &r.color_stops {
        h.write_u32(s.offset.to_bits());
        s.color.components.iter().for_each(|c| h.write_u32(c.to_bits()));
    }
    for p in &r.patches {
        if let vello::low_level::vello_encoding::Patch::Image { image, .. } = p {
            h.write_u64(image.data.id());
            h.write_u32(image.width);
            h.write_u32(image.height);
        }
    }
}

/// Images the commands draw (to send each filter job with the item that draws it).
fn images(cmds: &[RenderCommand]) -> Vec<u64> {
    let id = |p: &Paint| if let Paint::Image(b) = p { Some(b.image.data.id()) } else { None };
    cmds.iter()
        .filter_map(|c| match c {
            RenderCommand::Fill(f) => id(&f.brush),
            RenderCommand::Stroke(s) => id(&s.brush),
            _ => None,
        })
        .collect()
}

/// Regions at least this tall (device px) are layered: the page, not the chrome's bars.
pub(crate) const MIN_HEIGHT: u32 = 300;

/// Run `paint` (one scene, no layers) with blitz-paint's filter regions recorded as jobs for
/// the render side (render_fx.rs).
pub(crate) fn with_filter_jobs<R>(mirror: &RefCell<Mirror>, jobs: &mut Vec<FxJob>, keeps: &mut Vec<u64>, paint: impl FnOnce() -> R) -> R {
    let shared = RefCell::new(Shared { plain: true, ..Default::default() });
    let mut rec = Record { shared: &shared, mirror };
    let r = blitz_paint::with_gpu_filters(&mut rec, paint);
    let sh = shared.into_inner();
    jobs.extend(sh.jobs);
    keeps.extend(sh.keeps);
    r
}

/// Paint `doc` as layers for a content region of `size` (device px). None: the frame could
/// not be layered (see module doc); paint it as one scene instead.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint(
    state: &mut State,
    doc: &blitz_dom::BaseDocument,
    scale: f64,
    size: (u32, u32),
    mirror: &RefCell<Mirror>,
    fx: &RefCell<blitz_paint::EffectsCache>,
    keeps: &mut Vec<u64>,
    jobs: &mut Vec<FxJob>,
) -> Option<LayerFrame> {
    let (w, h) = size;
    if state.size != size {
        state.reset();
        state.size = size;
        state.image = None;
    }
    // The band: the viewport plus a margin above and below, kept while the viewport is inside.
    // The shift between band and viewport stays a whole number of device pixels, so the
    // composite samples band pixels 1:1 (a fractional shift would resample and blur text).
    let scroll = doc.viewport_scroll();
    let view = h as f64 / scale;
    // SARKO_LAYERS_MARGIN=0: band = viewport (tests the composite without a band shift).
    let no_margin = std::env::var_os("SARKO_LAYERS_MARGIN").is_some_and(|v| v == "0");
    // Nothing to scroll (an app shell, a login wall): a margin would only hold memory.
    let tall = doc.try_root_element().is_some_and(|r| r.final_layout().size.height.max(r.scroll_height()) as f64 > view + 0.5);
    let margin_dev = if state.unstable > 0 || no_margin || !tall { 0.0 } else { (h as f64 / 2.0).floor() };
    let margin = margin_dev / scale;
    let shift_now = (scroll.y - state.origin) * scale;
    let aligned = (shift_now - shift_now.round()).abs() < 1e-3;
    let inside = aligned && scroll.y >= state.origin && scroll.y + view <= state.origin + view + 2.0 * state.margin + 1e-6;
    let moved = !inside || margin != state.margin;
    if moved {
        let s_dev = scroll.y * scale;
        let back = margin_dev.min(s_dev.floor());
        state.origin = (s_dev - back) / scale;
        state.margin = margin;
    }
    let band_h = h + 2 * margin_dev as u32;
    let shift = ((scroll.y - state.origin) * scale).round();

    let shared = RefCell::new(Shared::default());
    let t_rec = std::time::Instant::now();
    let recs = {
        let mut lp = LayerPainter::new(&shared);
        let mut rec = Record { shared: &shared, mirror };
        {
            let mut p = crate::render_mirror::Outside { inner: &mut lp, mirror };
            let origin = blitz_dom::Point { x: scroll.x, y: state.origin };
            blitz_paint::with_gpu_filters(&mut rec, || blitz_paint::paint_scene_scrolled(&mut p, doc, scale, w, band_h, 0, 0, fx, Some(origin), h));
        }
        lp.finish()
    };
    let rec_ms = t_rec.elapsed().as_secs_f64() * 1e3;
    let (mut replay_ms, mut hash_ms) = (0.0, 0.0);
    let mut sh = shared.into_inner();
    // Every filter job recorded goes to the render side, whatever becomes of this frame:
    // blitz-paint's EffectsCache now holds their placeholder images and draws them again next
    // frame without a job, so a dropped job is an unbound image on the render side (the
    // "unbound placeholder" of tasks/render-quality.md: the single-scene repaint after a
    // fallback hit the cache entries of the abandoned layer paint).
    keeps.append(&mut sh.keeps);
    if sh.fallback {
        state.reset();
        jobs.append(&mut sh.jobs);
        return None;
    }

    // Items: scenes in their space, hashed against what the render side holds.
    let hasher = foldhash::fast::FixedState::default();
    let mut items = Vec::with_capacity(recs.len());
    let mut held = Vec::with_capacity(recs.len());
    let mut band_changed = false;
    let to_viewport = Affine::translate((0.0, -shift));
    for r in recs {
        let (space, cmds, body) = match r {
            Rec::Run(space, cmds) => (space, cmds, Body::Run),
            Rec::Backdrop(space, cmds, Marker::Backdrop { region, w, h, k, ops }) => {
                let region = if space == Space::Viewport { region + Vec2::new(0.0, -shift) } else { region };
                (space, cmds, Body::Backdrop { region, w, h, k, ops })
            }
            Rec::Backdrop(..) => continue,
        };
        let used = images(&cmds);
        let mut scene = vello::Scene::new();
        let t = if space == Space::Viewport { to_viewport } else { Affine::IDENTITY };
        let t0 = std::time::Instant::now();
        Recording { tolerance: 0.1, commands: cmds }.replay(&mut VelloScenePainter::new(&mut scene), t);
        replay_ms += t0.elapsed().as_secs_f64() * 1e3;
        let t0 = std::time::Instant::now();
        let size = if space == Space::Viewport { (w, h) } else { (w, band_h) };
        let mut hs = hasher.build_hasher();
        scene_hash(&mut hs, &scene);
        hs.write_u8(space as u8);
        hs.write_u32(size.0);
        hs.write_u32(size.1);
        if let Body::Backdrop { region, w, h, k, ops } = &body {
            for v in [region.x0, region.y0, region.x1, region.y1, *k] {
                hs.write_u64(v.to_bits());
            }
            hs.write_u32(*w);
            hs.write_u32(*h);
            hs.write(format!("{ops:?}").as_bytes());
        }
        let hash = hs.finish();
        hash_ms += t0.elapsed().as_secs_f64() * 1e3;
        let same = state.held.get(held.len()) == Some(&hash);
        if !same && space == Space::Band {
            band_changed = true;
        }
        let jobs: Vec<FxJob> = if same {
            Vec::new()
        } else {
            let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut sh.jobs).into_iter().partition(|j| used.contains(&j.image.data.id()));
            sh.jobs = rest;
            mine
        };
        held.push(hash);
        items.push(Item { space, hash, size, scene: (!same).then_some(scene), jobs, body });
    }
    // Jobs no changed item draws directly: a filter nested in another filter's region (the
    // outer job's scene draws it). They run with the frame's jobs, before the items.
    jobs.append(&mut sh.jobs);
    if crate::render::trace_on() {
        let desc: Vec<String> = items
            .iter()
            .map(|i| {
                let b = match &i.body {
                    Body::Run => "run".to_string(),
                    Body::Backdrop { region, k, .. } => format!("backdrop {:.0},{:.0} {:.0}x{:.0} k{k}", region.x0, region.y0, region.width(), region.height()),
                };
                format!("{:?} {}x{} {}{b}", i.space, i.size.0, i.size.1, if i.scene.is_some() { "*" } else { "" })
            })
            .collect();
        log::info!(target: "render", "layers scroll {:.1} origin {:.1} shift {shift} (paint+record {rec_ms:.2} ms, replay {replay_ms:.2}, hash {hash_ms:.2}): {}", scroll.y, state.origin, desc.join(" | "));
    }
    // A scrolled run that changes while the band stays, two frames running (video, animation;
    // not a one-off late image), gets no margin for a while: no point painting more than the
    // viewport every frame.
    let churn = band_changed && !moved;
    state.unstable = if churn && state.churned { 60 } else { state.unstable.saturating_sub(1) };
    state.churned = churn;
    // Then the scrolled content re-renders every frame anyway (hover under a scrolling pointer,
    // video, animation), and only backdrops still gain from layers (the filter work on the
    // composite instead of a repaint). Without one, paint the page as one scene: no composite,
    // no second image draw.
    // ponytail: one band for the whole page, so any change re-renders all of it. Tiles of the
    // band with their own hashes would keep the rest; each costs a vello render (~0.7 ms fixed).
    if state.unstable > 0 && !items.iter().any(|i| matches!(i.body, Body::Backdrop { .. })) {
        state.reset();
        jobs.extend(items.into_iter().flat_map(|i| i.jobs));
        return None;
    }
    state.held = held;
    let image = state.image.get_or_insert_with(|| placeholder(w, h)).clone();
    Some(LayerFrame { items, size, shift, image })
}

/// A frame cut around one element (`paint_parts`), as recorded commands in scene coordinates.
pub(crate) struct Parts {
    pub below: Vec<RenderCommand>,
    pub element: Vec<RenderCommand>,
    pub above: Vec<RenderCommand>,
    pub detached: blitz_paint::Detached,
    /// The clips around the element (rectangles only), intersected.
    pub clip: Rect,
}

/// Run `paint` recording `node` apart from what is painted before and after it. None: the
/// element was not painted, or its surroundings cannot be taken apart (groups or rounded clips
/// around it, filters, blend modes above it). Filter jobs recorded on the way go to `jobs` /
/// `keeps` whatever the outcome (see `paint`).
pub(crate) fn paint_parts(node: blitz_dom::NodeId, mirror: &RefCell<Mirror>, jobs: &mut Vec<FxJob>, keeps: &mut Vec<u64>, paint: impl FnOnce(&mut crate::render_mirror::Outside<'_, LayerPainter<'_>>)) -> Option<Parts> {
    let shared = RefCell::new(Shared { plain: true, detach: Some(node), ..Default::default() });
    let (items, at, element, clips) = {
        let mut lp = LayerPainter::new(&shared);
        let mut rec = Record { shared: &shared, mirror };
        {
            let mut p = crate::render_mirror::Outside { inner: &mut lp, mirror };
            blitz_paint::with_gpu_filters(&mut rec, || paint(&mut p));
        }
        lp.markers();
        let (at, element, clips) = (lp.at, std::mem::take(&mut lp.element), std::mem::take(&mut lp.clips));
        (lp.finish(), at, element, clips)
    };
    let sh = shared.into_inner();
    let filtered = !sh.jobs.is_empty() || !sh.keeps.is_empty();
    jobs.extend(sh.jobs);
    keeps.extend(sh.keeps);
    let (detached, clip) = (sh.detached?, clips?);
    if filtered || sh.fallback {
        return None;
    }
    let (mut below, mut above) = (Vec::new(), Vec::new());
    for (i, r) in items.into_iter().enumerate() {
        let Rec::Run(_, cmds) = r else { return None };
        (if i < at { &mut below } else { &mut above }).extend(cmds);
    }
    let blends = above.iter().any(|c| matches!(c, RenderCommand::PushLayer(l) if l.blend != BlendMode::default()));
    (!blends).then_some(Parts { below, element, above, detached, clip })
}

/// The intersection of `open`'s clips; None unless each is an axis-aligned rectangle.
fn rect_clips(open: &[(RenderCommand, bool)]) -> Option<Rect> {
    let mut all = Rect::new(-1e9, -1e9, 1e9, 1e9);
    for (c, _) in open {
        let RenderCommand::PushClipLayer(l) = c else { return None };
        let [_, b, c, _, _, _] = l.transform.as_coeffs();
        let bbox = l.clip.bounding_box();
        if b != 0.0 || c != 0.0 || (l.clip.area().abs() - bbox.area()).abs() > 0.5 {
            return None;
        }
        all = all.intersect(l.transform.transform_rect_bbox(bbox));
    }
    Some(all)
}

/// The frame's draw of the composited page: the layer image at the content region.
pub(crate) fn draw(scene: &mut vello::Scene, image: &ImageData, x: u32, y: u32) {
    let brush = ImageBrush::new(image.clone()).with_quality(ImageQuality::Low);
    let (w, h) = (image.width, image.height);
    scene.fill(Fill::NonZero, Affine::translate((x as f64, y as f64)), &brush, None, &Rect::new(0.0, 0.0, w as f64, h as f64));
}
