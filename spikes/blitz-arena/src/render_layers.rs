//! Retained layers for the page (tasks/perf-plan.md P3 step 3, tasks/compositor.md): a scroll
//! frame reuses the raster of the page instead of rendering it with vello again, and a change
//! re-renders only the tiles it touches.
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
//! Runs become tiles (render_tiles.rs): full-width strips on a grid fixed to the page (or the
//! viewport, for fixed content), and one bounds-sized tile per self-repainting box (animation,
//! video, canvas: `GpuFilters::own`). Each is a vello scene and a hash of its encoding (fonts and
//! images by blob id: Mirror ids are stable). The render side keeps textures by hash; a tile it
//! holds is sent without its scene. That makes reuse correct by construction: video and canvas
//! frames, DOM changes and nested scrolls change the commands and re-render.
//!
//! A run boundary inside a layer that a split would change (opacity, blend or mask already
//! holding content) cannot be composited apart: the frame falls back to the single-scene path.

use crate::render::Mirror;
use crate::render_fx::FxJob;
use crate::render_mirror::replay_outside;
use crate::render_tiles;
use anyrender::recording::RenderCommand;
use anyrender::{
    AntiAliasing, BoxShadowKind, Filter, Glyph, GlyphPixelSnap, MaskMode, NonUniformRoundedRect, NormalizedCoord, PaintRef, PaintScene, RenderContext,
    Scene as Recording,
};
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
    /// Scrolled content: page space (device px from the top of the page).
    Band,
    /// Viewport-fixed content: viewport space.
    Viewport,
}

#[derive(Clone)]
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
    /// Where the texture's pixel (0, 0) sits in its space (device px): (0, 0) except for
    /// self-repainting boxes, whose texture covers only their bounds.
    pub origin: (i32, i32),
    /// None: unchanged since the last frame, keep the texture.
    pub scene: Option<vello::Scene>,
    /// Filter regions the scene draws (only with a scene).
    pub jobs: Vec<FxJob>,
    pub body: Body,
    /// A self-repainting box (`GpuFilters::own`): expected to change every frame.
    pub own: bool,
}

/// The page's layers for the render side.
pub(crate) struct LayerFrame {
    pub items: Vec<Item>,
    /// Content region size (device px).
    pub size: (u32, u32),
    /// Page space to viewport space: y_viewport = y_page - scroll (whole device px).
    pub scroll: f64,
    /// Drawn by the frame's scene at the content region; bound to the composite.
    pub image: ImageData,
}

/// Layer state across frames (main thread).
#[derive(Default)]
pub(crate) struct State {
    /// Band top and margin (whole device px) of the last frame; None before the first.
    origin: Option<f64>,
    margin: f64,
    /// Region size (device px) the items were made for.
    size: (u32, u32),
    /// Item hashes the render side holds (the items of the last frame).
    held: std::collections::HashSet<u64>,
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
    Own(bool),
    Backdrop { region: Rect, w: u32, h: u32, k: f64, ops: Vec<FilterOp> },
}

/// Shared by the painter and the filter hook during one paint.
#[derive(Default)]
struct Shared {
    /// Painting one scene, not layers: backdrops repaint, fixed boxes need no marking.
    plain: bool,
    /// SARKO_OWN_LAYERS=0 (A/B): self-repainting boxes share runs with their neighbours.
    no_own: bool,
    /// Run boundaries posted by the hook, applied before the next paint command.
    markers: VecDeque<Marker>,
    /// An open layer a split would change has content (see `LayerPainter::blocked`).
    blocked: bool,
    /// A fixed boundary under such a layer: this frame cannot be layered.
    fallback: bool,
    jobs: Vec<FxJob>,
    keeps: Vec<u64>,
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

    fn own(&mut self, enter: bool) {
        let mut sh = self.shared.borrow_mut();
        if !sh.plain && !sh.no_own {
            sh.markers.push_back(Marker::Own(enter));
        }
    }
}

/// A recorded item before it becomes a vello scene.
enum Rec {
    /// Commands; true for a box that repaints by itself (`GpuFilters::own`).
    Run(Space, Vec<RenderCommand>, bool),
    Backdrop(Space, Vec<RenderCommand>, Marker),
}

/// Records the paint and cuts it into items at the posted markers.
struct LayerPainter<'p> {
    rec: Recording,
    shared: &'p RefCell<Shared>,
    /// Push commands of the open layers (re-pushed after a cut), and whether a cut would change
    /// them once they hold content.
    open: Vec<(RenderCommand, bool)>,
    /// Open layers from this index up have had nothing drawn into them yet.
    clean_from: usize,
    /// Depth of viewport-fixed subtrees being painted.
    fixed_depth: usize,
    /// Depth of self-repainting boxes (`GpuFilters::own`) being painted, and whether the run
    /// being recorded is one (its start was cut).
    own_depth: usize,
    own_run: bool,
    /// A backdrop whose element fill comes next.
    capture: Option<Marker>,
    /// The last backdrop's coverage, waiting for its element's mask: blitz-paint applies
    /// `mask-image` when the element's isolation layer closes, after the element's content.
    mask: Option<MaskTee>,
    items: Vec<Rec>,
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
        LayerPainter { rec: Recording::new(), shared, open: Vec::new(), clean_from: 0, fixed_depth: 0, own_depth: 0, own_run: false, capture: None, mask: None, items: Vec::new() }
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
            self.items.push(Rec::Run(self.space(), cmds, self.own_run));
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
                Marker::Own(enter) => {
                    // Its own run, so the runs around it keep their raster while it changes. A
                    // cut under a layer that a split would change is skipped: the box then shares
                    // a run with its neighbours (same pixels, less reuse).
                    let was = self.own_depth > 0;
                    self.own_depth = if enter { self.own_depth + 1 } else { self.own_depth.saturating_sub(1) };
                    if was != (self.own_depth > 0) && !self.shared.borrow().blocked {
                        self.cut();
                        self.own_run = self.own_depth > 0;
                    }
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
            eprintln!("render: layers: backdrop without its fill; dropped");
        }
    }

    /// The recorded items, the run open at the end included.
    fn finish(mut self) -> Vec<Rec> {
        self.markers();
        let cmds = std::mem::take(&mut self.rec.commands);
        if cmds.iter().any(is_draw) {
            self.items.push(Rec::Run(self.space(), cmds, self.own_run));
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
    // The band: the viewport plus a margin above and below, kept while the viewport is inside,
    // in whole device pixels. Painting rounds the root scroll to whole device pixels too, so
    // the band painted at `origin` and shown `scroll - origin` lower is what painting at the
    // scroll would draw, and the composite samples tiles 1:1 (no resampling blur).
    let scroll = doc.viewport_scroll();
    let s_dev = (scroll.y * scale).round().max(0.0);
    // SARKO_LAYERS_MARGIN=0: band = viewport (tests the composite without a band shift).
    let no_margin = std::env::var_os("SARKO_LAYERS_MARGIN").is_some_and(|v| v == "0");
    let margin_dev = if no_margin { 0.0 } else { (h as f64 / 2.0).floor() };
    let band_h = h + 2 * margin_dev as u32;
    let origin = match state.origin {
        Some(o) if state.margin == margin_dev && s_dev >= o && s_dev + h as f64 <= o + band_h as f64 => o,
        _ => s_dev - margin_dev.min(s_dev),
    };
    (state.origin, state.margin) = (Some(origin), margin_dev);
    let shift = s_dev - origin;

    let shared = RefCell::new(Shared { no_own: std::env::var_os("SARKO_OWN_LAYERS").is_some_and(|v| v == "0"), ..Default::default() });
    let t_rec = std::time::Instant::now();
    let recs = {
        let mut lp = LayerPainter::new(&shared);
        let mut rec = Record { shared: &shared, mirror };
        {
            let mut p = crate::render_mirror::Outside { inner: &mut lp, mirror };
            let origin = blitz_dom::Point { x: scroll.x, y: origin / scale };
            blitz_paint::with_gpu_filters(&mut rec, || blitz_paint::paint_scene_scrolled(&mut p, doc, scale, w, band_h, 0, 0, fx, Some(origin), h));
        }
        lp.finish()
    };
    let rec_ms = t_rec.elapsed().as_secs_f64() * 1e3;
    let mut tile_ms = 0.0;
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

    // Items: tiles in their space, hashed; the render side keeps what it holds by hash.
    let hasher = foldhash::fast::FixedState::default();
    let mut items = Vec::with_capacity(recs.len());
    // Band runs are recorded in band space; tiles live in page space (a band move keeps them).
    let to_page = Affine::translate((0.0, origin));
    let to_viewport = Affine::translate((0.0, -shift));
    for r in recs {
        let (space, cmds, body, own) = match r {
            Rec::Run(space, cmds, own) => (space, cmds, Body::Run, own),
            Rec::Backdrop(space, cmds, Marker::Backdrop { region, w, h, k, ops }) => {
                let region = match space {
                    Space::Band => region + Vec2::new(0.0, origin),
                    Space::Viewport => region + Vec2::new(0.0, -shift),
                };
                (space, cmds, Body::Backdrop { region, w, h, k, ops }, true)
            }
            Rec::Backdrop(..) => continue,
        };
        let (t, rows) = match space {
            Space::Band => (to_page, (origin, origin + band_h as f64)),
            Space::Viewport => (to_viewport, (0.0, h as f64)),
        };
        // The item's space and body go into every tile hash; a backdrop's coverage is one tile
        // of its bounds within its region.
        let mut salt = hasher.build_hasher();
        salt.write_u8(space as u8);
        let rows = match &body {
            Body::Run => rows,
            Body::Backdrop { region, w, h, k, ops } => {
                for v in [region.x0, region.y0, region.x1, region.y1, *k] {
                    salt.write_u64(v.to_bits());
                }
                salt.write_u32(*w);
                salt.write_u32(*h);
                salt.write(format!("{ops:?}").as_bytes());
                (region.y0.min(region.y1), region.y0.max(region.y1))
            }
        };
        let t0 = std::time::Instant::now();
        let tiles = render_tiles::tiles(cmds, t, w, rows, own, salt.finish(), &state.held);
        tile_ms += t0.elapsed().as_secs_f64() * 1e3;
        let own = own && matches!(body, Body::Run);
        for tile in tiles {
            let jobs: Vec<FxJob> = if tile.scene.is_none() {
                Vec::new()
            } else {
                let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut sh.jobs).into_iter().partition(|j| tile.images.contains(&j.image.data.id()));
                sh.jobs = rest;
                mine
            };
            items.push(Item { space, hash: tile.hash, size: tile.size, origin: tile.origin, scene: tile.scene, jobs, body: body.clone(), own });
        }
    }
    // Jobs no changed item draws directly: a filter nested in another filter's region (the
    // outer job's scene draws it). They run with the frame's jobs, before the items.
    jobs.append(&mut sh.jobs);
    if crate::render::trace_on() {
        let changed = items.iter().filter(|i| i.scene.is_some()).count();
        let desc: Vec<String> = items
            .iter()
            .filter(|i| i.scene.is_some())
            .map(|i| {
                let b = match &i.body {
                    Body::Run => "run".to_string(),
                    Body::Backdrop { region, k, .. } => format!("backdrop {:.0},{:.0} {:.0}x{:.0} k{k}", region.x0, region.y0, region.width(), region.height()),
                };
                format!("{:?} {}x{}@{},{} {b}{}", i.space, i.size.0, i.size.1, i.origin.0, i.origin.1, if i.own { " own" } else { "" })
            })
            .collect();
        eprintln!(
            "render: layers scroll {s_dev} origin {origin} (paint+record {rec_ms:.2} ms, tiles {tile_ms:.2}): {changed}/{} tiles new: {}",
            items.len(),
            desc.join(" | ")
        );
    }
    state.held = items.iter().map(|i| i.hash).collect();
    let image = state.image.get_or_insert_with(|| placeholder(w, h)).clone();
    Some(LayerFrame { items, size, scroll: s_dev, image })
}

/// The frame's draw of the composited page: the layer image at the content region.
pub(crate) fn draw(scene: &mut vello::Scene, frame: &LayerFrame, x: u32, y: u32) {
    let brush = ImageBrush::new(frame.image.clone()).with_quality(ImageQuality::Low);
    let (w, h) = frame.size;
    scene.fill(Fill::NonZero, Affine::translate((x as f64, y as f64)), &brush, None, &Rect::new(0.0, 0.0, w as f64, h as f64));
}
