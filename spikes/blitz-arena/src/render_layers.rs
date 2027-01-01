//! Retained layers for the page (tasks/perf-plan.md, P3 step 3): a frame reuses the textures of
//! the last one and renders only the rows that changed with vello.
//! A frame that scrolls inside the painted band renders nothing for unchanged content.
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
//! Each item's commands are compared with last frame's item at the same index, rows at a time
//! (render/scroll.rs): the newly scrolled-in rows and the rows whose commands differ are
//! rendered, the render side keeps the rest of its texture. That makes reuse correct by
//! construction: video and canvas frames, DOM changes and nested scrolls change the commands.
//!
//! A run boundary inside a layer that a split would change (opacity, blend or mask already
//! holding content) cannot be composited apart: the frame falls back to the single-scene path.

use crate::ipc::scene::Over;
use crate::render::video::{self, Out};
use crate::render::{scroll, Mirror};
use crate::render_fx::FxJob;
use crate::render_mirror::replay_outside;
use anyrender::recording::RenderCommand;
use anyrender::{
    AntiAliasing, BoxShadowKind, Filter, Glyph, GlyphPixelSnap, MaskMode, NonUniformRoundedRect, NormalizedCoord, PaintRef, PaintScene, RenderContext,
    Scene as Recording,
};
use anyrender_vello::VelloScenePainter;
use blitz_paint::FilterOp;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::hash::Hasher;
use std::sync::{Arc, LazyLock};
use vello::kurbo::{Affine, Rect, Shape, Stroke, Vec2};
use vello::peniko::{BlendMode, Blob, Color, Fill, FontData, ImageAlphaType, ImageBrush, ImageData, ImageFormat, ImageQuality, StyleRef};

/// What an item scrolls with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Space {
    /// Scrolled content.
    Band,
    /// Viewport-fixed content.
    Viewport,
}

/// What to render into an item's texture, a ring of rows: texture row (y + offset) % rows
/// shows region row y (`Item::offset`, `Item::rows`).
pub(crate) enum Draw {
    /// Unchanged but for the offset.
    Keep,
    /// The whole item, from texture row 0.
    Full(vello::Scene),
    /// Only these rows: (first texture row, row count, scene with that row at y = 0).
    Rows(Vec<(u32, u32, vello::Scene)>),
}

/// A browser process keeps an item's whole scene and at most this many patches of rows over it
/// (ipc/scene/layers.rs); then the item is sent whole again.
pub(crate) const MAX_PATCHES: usize = 4;

/// Whether a new patch of `new` rows (first, count) hides all of an earlier one of `old`.
pub(crate) fn hides(new: (u32, u32), old: (u32, u32)) -> bool {
    new.0 <= old.0 && new.0 + new.1 >= old.0 + old.1
}

pub(crate) enum Body {
    /// Commands drawn over the composite so far.
    Run,
    /// A backdrop: `region` (item space, device px) of the composite so far at 1/`k` (`w` x
    /// `h`), filtered with `ops`, mixed in through the item's texture (the coverage mask).
    Backdrop { region: Rect, w: u32, h: u32, k: f64, ops: Vec<FilterOp> },
    /// A video frame (render/video.rs) drawn at `rect` (item space, device px) through the
    /// item's texture (the coverage mask).
    Video { out: Arc<Out>, rect: Rect },
}

pub(crate) struct Item {
    /// Scrolled content (moves with the page), else viewport-fixed.
    pub band: bool,
    /// Texture size: the region's width and the band's height; viewport items are cropped to
    /// what they paint, with `origin` their top left corner in the region.
    pub cols: u32,
    pub rows: u32,
    pub origin: [u32; 2],
    /// What the item paints, [x0, y0, x1, y1): band space for scrolled content, else the region.
    pub bounds: [u32; 4],
    pub offset: u32,
    pub draw: Draw,
    pub body: Body,
}

/// The page's layers for the render side.
pub(crate) struct LayerFrame {
    /// The viewport's rows within the band, and the band's height (src/offthread.rs).
    pub shift: i64,
    pub band: u32,
    pub items: Vec<Item>,
    /// Content region size (device px).
    pub size: (u32, u32),
    /// Drawn by the frame's scene at the content region; bound to the composite.
    pub image: ImageData,
}

/// What the render side holds of one item.
struct Kept {
    /// Document row at the item's top (0 for viewport content), the one at the texture's row 0
    /// (the last whole render), and the texture's height.
    top: i64,
    base: i64,
    /// The texture's left edge and size.
    x: u32,
    cols: u32,
    rows: u32,
    /// None: cannot be compared, render it whole next time.
    sigs: Option<Vec<scroll::Sig>>,
    /// The rows patched since the whole item was sent to another process.
    patches: Vec<(u32, u32)>,
}

/// Layer state across frames (main thread).
#[derive(Default)]
pub(crate) struct State {
    /// Band top (CSS px) and margin (CSS px) of the last frame.
    origin: f64,
    margin: f64,
    /// Scroll of the last frame, device px.
    last: f64,
    /// Frames left without a margin: scrolled content was rendered whole although the band did
    /// not move (something changes all over it), so painting more than the viewport each frame
    /// is wasted. Counted down so a margin change (itself a band move) does not flip it back.
    unstable: u32,
    /// The last frame did that.
    churned: bool,
    /// Region size (device px) the items were made for.
    size: (u32, u32),
    /// What the render side holds, by index.
    held: Vec<Kept>,
    image: Option<ImageData>,
    /// The content process frame the render side holds the items of (`remote_frame`), and the
    /// scenes it holds of a page sent as layers (ipc/scene/layers.rs `Strip::version`).
    pub(crate) remote: Option<u64>,
    pub(crate) strips: Vec<(u64, u64)>,
    /// Rows rendered for the last frame, all items (trace, tests).
    pub(crate) drawn: u32,
}

impl State {
    /// Forget what the render side holds (resize, new render side, an overflowed frame).
    pub(crate) fn reset(&mut self) {
        self.held.clear();
        self.remote = None;
        self.strips.clear();
    }
}

/// An image the render side binds to a texture (`override_image`): an empty blob, unique id.
pub(crate) fn placeholder(w: u32, h: u32) -> ImageData {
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
    /// `video_parts`: cut at every video, whatever surrounds it (its pixels are not here).
    cut_videos: bool,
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
        self.shared.borrow_mut().jobs.push(FxJob { scene, w, h, ops: ops.to_vec(), clamp_edges, image: image.clone(), needs: Vec::new() });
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
    /// Coverage, source and frame rectangle (band space).
    Video(Space, Vec<RenderCommand>, Arc<Out>, Rect),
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
            self.run(cmds);
        }
        self.rec.commands.extend(self.open.iter().map(|(c, _)| c.clone()));
    }

    /// Add a run; one that follows a run of the same space joins it (adjacent stuck table
    /// cells would otherwise be an item, a full-size texture, each).
    fn run(&mut self, mut cmds: Vec<RenderCommand>) {
        let space = self.space();
        match self.items.last_mut() {
            // Not across a detached element's place (`at`).
            Some(Rec::Run(s, last)) if *s == space && self.shared.borrow().detach.is_none() => last.append(&mut cmds),
            _ => self.items.push(Rec::Run(space, cmds)),
        }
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
            self.run(cmds);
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
        let brush: PaintRef<'a> = brush.into();
        if let anyrender::Paint::Image(image) = &brush
            && let Some((out, picture)) = video::take(image.image.data.id())
        {
            self.capture = None;
            let [a, b, c, d, _, _] = transform.as_coeffs();
            // Under an opacity, blend or mask group, or turned: the frame is drawn in place (the
            // page then repaints for every video frame).
            // ponytail: with `cut_videos` a turned video fills its bounding box, and one inside a
            // group gets the group's alpha but is not isolated with it.
            if !self.shared.borrow().cut_videos && (b != 0.0 || c != 0.0 || a <= 0.0 || d <= 0.0 || self.open.iter().any(|(_, group)| *group)) {
                let Some(frame) = picture.pixels() else { return };
                let to_stand_in = Affine::scale_non_uniform(1.0 / frame.width as f64, 1.0 / frame.height as f64);
                let real = ImageBrush { image: &frame, sampler: image.sampler };
                self.drawn();
                self.rec.fill(style, transform, anyrender::Paint::Image(real), Some(to_stand_in), shape, aa);
                self.tee(false, false);
                return;
            }
            self.cut();
            let mut cov: Vec<RenderCommand> = self.open.iter().map(|(c, _)| c.clone()).collect();
            let mut rec = Recording::new();
            rec.fill(style, transform, Color::WHITE, None, shape, aa);
            for _ in &self.open {
                rec.pop_layer();
            }
            cov.append(&mut rec.commands);
            self.items.push(Rec::Video(self.space(), cov, out, transform.transform_rect_bbox(shape.bounding_box())));
            return;
        }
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

/// Cropped item textures are cut on multiples of this.
const CROP: u32 = 64;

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
/// not be layered (see module doc); paint it as one scene instead. `remote`: for another process,
/// which keeps the scenes and has the videos' pixels.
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
    remote: bool,
) -> Option<LayerFrame> {
    let (w, h) = size;
    if state.size != size {
        state.reset();
        state.size = size;
        state.image = None;
    }
    // The band: the viewport plus a margin above and below, kept while the viewport is inside.
    // The root scroll paints at whole device pixels (blitz-paint), so rows move exactly.
    let scroll = doc.viewport_scroll();
    let view = h as f64 / scale;
    // SARKO_LAYERS_MARGIN=0: band = viewport (tests the composite without a band shift).
    static NO_MARGIN: LazyLock<bool> = LazyLock::new(|| std::env::var_os("SARKO_LAYERS_MARGIN").is_some_and(|v| v == "0"));
    let no_margin = *NO_MARGIN;
    // Nothing to scroll (an app shell, a login wall): a margin would only hold memory.
    let tall = doc.try_root_element().is_some_and(|r| r.final_layout().size.height.max(r.scroll_height()) as f64 > view + 0.5);
    // After a stall the user scrolled through: twice the margin (within the largest texture),
    // churning or not, or the next stall has nothing to scroll.
    let half = (h as f64 / 2.0).floor();
    let stalled = crate::offthread::stalled_recently();
    let margin_dev = if no_margin || !tall || (state.unstable > 0 && !stalled) {
        0.0
    } else if stalled {
        (h as f64).min((8192u32.saturating_sub(h) / 2) as f64).max(half).floor()
    } else {
        half
    };
    let margin = margin_dev / scale;
    let s_dev = (scroll.y * scale).round();
    let shift_now = s_dev - (state.origin * scale).round();
    // Keep headroom in the direction of travel: the render thread scrolls inside the band
    // while the page is busy (src/offthread.rs). The band moves when less than half a margin is
    // left ahead, and then has one and a half ahead.
    let down = s_dev - state.last;
    state.last = s_dev;
    let low = (down > 0.0 && shift_now > 1.5 * margin_dev) || (down < 0.0 && shift_now < 0.5 * margin_dev && state.origin > 0.0);
    let moved = margin != state.margin || shift_now < 0.0 || shift_now > 2.0 * margin_dev || low;
    if moved {
        let above = if down > 0.0 { 0.5 } else if down < 0.0 { 1.5 } else { 1.0 };
        state.origin = (s_dev - (margin_dev * above).floor().min(s_dev)) / scale;
        state.margin = margin;
    }
    let band_h = h + 2 * margin_dev as u32;
    let top = (state.origin * scale).round() as i64;
    let shift = s_dev as i64 - top;

    let shared = RefCell::new(Shared { cut_videos: remote, ..Default::default() });
    let t_rec = std::time::Instant::now();
    let (recs, lost_video) = video::capture(|| {
        let mut lp = LayerPainter::new(&shared);
        let mut rec = Record { shared: &shared, mirror };
        {
            let mut p = crate::render_mirror::Outside { inner: &mut lp, mirror };
            let origin = blitz_dom::Point { x: scroll.x, y: state.origin };
            blitz_paint::with_gpu_filters(&mut rec, || blitz_paint::paint_scene_scrolled(&mut p, doc, scale, w, band_h, 0, 0, fx, Some(origin), h));
        }
        lp.finish()
    });
    let rec_ms = t_rec.elapsed().as_secs_f64() * 1e3;
    let mut sh = shared.into_inner();
    // Every filter job recorded goes to the render side, whatever becomes of this frame:
    // blitz-paint's EffectsCache now holds their placeholder images and draws them again next
    // frame without a job, so a dropped job is an unbound image on the render side (the
    // "unbound placeholder" of tasks/render-quality.md: the single-scene repaint after a
    // fallback hit the cache entries of the abandoned layer paint).
    keeps.append(&mut sh.keeps);
    if sh.fallback || lost_video {
        state.reset();
        jobs.append(&mut sh.jobs);
        return None;
    }

    // Every filter job runs before the items (a re-filtered image has a new id, so the rows
    // that draw it differ and are rendered).
    jobs.append(&mut sh.jobs);

    // SARKO_LAYERS_PARTIAL=0: render changed items whole (A/B, pixel comparisons).
    static PARTIAL: LazyLock<bool> = LazyLock::new(|| std::env::var_os("SARKO_LAYERS_PARTIAL").is_none_or(|v| v != "0"));
    let partial = *PARTIAL;
    let t_diff = std::time::Instant::now();
    state.remote = None; // the render side's items are replaced
    state.strips.clear();
    let mut old = std::mem::take(&mut state.held).into_iter();
    let mut items = Vec::with_capacity(recs.len());
    let mut drawn = Vec::new();
    // Scrolled items, and those of them that changed all over.
    let (mut bands, mut churned) = (0, 0);
    for r in recs {
        let (space, cmds, body) = match r {
            Rec::Run(space, cmds) => (space, cmds, Body::Run),
            // The composite works in viewport space.
            Rec::Backdrop(space, cmds, Marker::Backdrop { region, w, h, k, ops }) => (space, cmds, Body::Backdrop { region: region + Vec2::new(0.0, -shift as f64), w, h, k, ops }),
            Rec::Backdrop(..) => continue,
            Rec::Video(space, cmds, out, rect) => (space, cmds, Body::Video { out, rect: rect + Vec2::new(0.0, -shift as f64) }),
        };
        // Where the commands (recorded in band space) go in item space: the band, or the
        // viewport.
        let band = space == Space::Band;
        let at = if band { 0 } else { -shift };
        let tall = if band { band_h } else { h };
        let bounds = scroll::bounds(&cmds, Affine::translate((0.0, at as f64))).map_or([0, 0, w, tall], |r| {
            let cut = |v: f64, max: u32| v.clamp(0.0, max as f64) as u32;
            [cut(r.x0.floor(), w), cut(r.y0.floor(), tall), cut(r.x1.ceil(), w), cut(r.y1.ceil(), tall)]
        });
        let mut prev = old.next();
        // The texture's rectangle: the whole band, or a viewport item's bounds on a coarse grid,
        // kept while they stay inside it and it is not over twice their size (a box that moves or
        // pulses would otherwise make a new texture, and a new composite plan, every few frames).
        let [x, y, cols, rows] = if band {
            [0, 0, w, band_h]
        } else {
            let span = |a: u32, b: u32, max: u32| {
                let a = a.min(max - 1) / CROP * CROP;
                (a, b.max(a + 1).next_multiple_of(CROP).min(max) - a)
            };
            let ((x, cols), (y, rows)) = (span(bounds[0], bounds[2], w), span(bounds[1], bounds[3], h));
            let holds = |k: &&Kept| {
                let (px, py) = (k.x, k.top as u32);
                k.top >= 0 && px <= x && py <= y && px + k.cols >= x + cols && py + k.rows >= y + rows && k.cols * k.rows <= 2 * cols * rows && px + k.cols <= w && py + k.rows <= h
            };
            prev.as_ref().filter(holds).map_or([x, y, cols, rows], |k| [k.x, k.top as u32, k.cols, k.rows])
        };
        // The document row at the texture's top (the viewport row for viewport content).
        let top = if band { top } else { y as i64 };
        let sigs = scroll::signatures(&cmds, if band { top } else { at });
        let spans = match (&prev, &sigs) {
            (Some(Kept { top: t, rows: r, x: px, cols: c, sigs: Some(s), .. }), Some(new)) if (*r, *px, *c) == (rows, x, cols) && (band || *t == top) => scroll::dirty(s, *t, new, top, rows),
            _ => None,
        };
        bands += u32::from(band);
        // Nothing held (first paint, a reset after an overflow) is not churn.
        churned += u32::from(band && !moved && prev.is_some() && spans.is_none());
        // Another process patches rows of the scene it has: not once the band moved.
        let still = prev.as_ref().is_some_and(|p| p.top == top && p.base == top);
        let mut patches = prev.as_mut().map(|p| std::mem::take(&mut p.patches)).unwrap_or_default();
        if remote {
            for &(a, b) in spans.iter().flatten() {
                patches.retain(|p| !hides((a, b - a), *p));
                patches.push((a, b - a));
            }
        }
        let spans = spans.filter(|s| s.is_empty() || (partial && (!remote || (still && patches.len() <= MAX_PATCHES))));
        if spans.is_none() {
            patches.clear();
        }
        let render = |cmds: Vec<RenderCommand>, row: u32| {
            let mut scene = vello::Scene::new();
            let to = Affine::translate((-(x as f64), (at - y as i64 - row as i64) as f64));
            Recording { tolerance: 0.1, commands: cmds }.replay(&mut VelloScenePainter::new(&mut scene), to);
            scene
        };
        let base = match (&spans, &prev) {
            (Some(_), Some(p)) => p.base,
            _ => top,
        };
        let draw = match spans {
            None => {
                drawn.push(rows);
                Draw::Full(render(cmds, 0))
            }
            Some(spans) if spans.is_empty() => {
                drawn.push(0);
                Draw::Keep
            }
            Some(spans) => {
                drawn.push(spans.iter().map(|(a, b)| b - a).sum());
                let new = sigs.as_deref().unwrap_or_default();
                let ring = |y: u32| (y as i64 + top - base).rem_euclid(rows as i64) as u32;
                Draw::Rows(spans.into_iter().map(|span| (ring(span.0), span.1 - span.0, render(scroll::cull(&cmds, new, top, span), span.0))).collect())
            }
        };
        state.held.push(Kept { top, base, x, cols, rows, sigs, patches });
        // Scrolled items are read from the viewport's row on.
        let view_at = if band { shift } else { 0 };
        items.push(Item { band, cols, rows, origin: [x, y], bounds, offset: (top - base + view_at).rem_euclid(rows as i64) as u32, draw, body });
    }
    // One busy item among still ones is cheaper drawn taller than all the others drawn per scroll.
    let churn = churned > 0 && churned * 2 >= bands;
    state.unstable = if churn && state.churned { 60 } else { state.unstable.saturating_sub(1) };
    state.churned = churn;
    state.drawn = drawn.iter().sum();
    if crate::render::trace_on() {
        log::info!(target: "render", "layers scroll {:.1} shift {shift} (paint+record {rec_ms:.2} ms, compare+replay {:.2} ms): rows drawn per item {drawn:?} of {band_h}", scroll.y, t_diff.elapsed().as_secs_f64() * 1e3);
    }
    let image = state.image.get_or_insert_with(|| placeholder(w, h)).clone();
    Some(LayerFrame { shift, band: band_h, items, size, image })
}

/// Paint a frame cut at its videos, for the broker's compositor: what is under the first one,
/// then each video with what is above it.
pub(crate) fn video_parts(mirror: &RefCell<Mirror>, paint: impl FnOnce(&mut crate::render_mirror::Outside<'_, LayerPainter<'_>>)) -> (vello::Scene, Vec<Over>) {
    let shared = RefCell::new(Shared { plain: true, cut_videos: true, ..Default::default() });
    let (recs, _) = video::capture(|| {
        let mut lp = LayerPainter::new(&shared);
        paint(&mut crate::render_mirror::Outside { inner: &mut lp, mirror });
        lp.finish()
    });
    let replay = |cmds: Vec<RenderCommand>, into: &mut vello::Scene| Recording { tolerance: 0.1, commands: cmds }.replay(&mut VelloScenePainter::new(into), Affine::IDENTITY);
    let (mut base, mut overs) = (vello::Scene::new(), Vec::<Over>::new());
    for r in recs {
        match r {
            Rec::Run(_, cmds) => replay(cmds, overs.last_mut().map_or(&mut base, |o| &mut o.above)),
            Rec::Video(_, cmds, out, rect) => {
                let mut cov = vello::Scene::new();
                replay(cmds, &mut cov);
                overs.push(Over { handle: crate::media::handle_of(&out), rect, cov, above: vello::Scene::new() });
            }
            Rec::Backdrop(..) => {} // none without the filter hook
        }
    }
    (base, overs)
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

/// The layers of a content process's frame with videos (ipc/scene.rs), device px of a `size`
/// region: `base`, then per video its frames under `cov` and the scene `above` it. `new`: the
/// scenes were not held by the render side yet (else only the videos' frames change).
pub(crate) fn remote_frame(state: &mut State, size: (u32, u32), base: &vello::Scene, overs: &[(&Over, Arc<Out>)], to: Affine, new: bool) -> LayerFrame {
    let (w, h) = size;
    let full = |scene: &vello::Scene, at: Affine| {
        if !new {
            return Draw::Keep;
        }
        let mut s = vello::Scene::new();
        s.append(scene, Some(at));
        Draw::Full(s)
    };
    let run = |scene: &vello::Scene| Item { band: false, cols: w, rows: h, origin: [0, 0], bounds: [0, 0, w, h], offset: 0, draw: full(scene, to), body: Body::Run };
    let mut items = vec![run(base)];
    for (o, out) in overs {
        let rect = to.transform_rect_bbox(o.rect);
        let cut = |v: f64, max: u32| v.clamp(0.0, max as f64) as u32;
        let (x0, y0) = (cut(rect.x0.floor(), w.saturating_sub(1)), cut(rect.y0.floor(), h.saturating_sub(1)));
        let (x1, y1) = (cut(rect.x1.ceil(), w).max(x0 + 1), cut(rect.y1.ceil(), h).max(y0 + 1));
        let cov = full(&o.cov, Affine::translate((-(x0 as f64), -(y0 as f64))) * to);
        items.push(Item { band: false, cols: x1 - x0, rows: y1 - y0, origin: [x0, y0], bounds: [x0, y0, x1, y1], offset: 0, draw: cov, body: Body::Video { out: out.clone(), rect } });
        if !o.above.encoding().is_empty() {
            items.push(run(&o.above));
        }
    }
    let image = page_image(state, size);
    LayerFrame { shift: 0, band: h, items, size, image }
}

/// The image the composite of a page of `size` is drawn as.
pub(crate) fn page_image(state: &mut State, size: (u32, u32)) -> ImageData {
    match &state.image {
        Some(i) if (i.width, i.height) == size => i.clone(),
        _ => state.image.insert(placeholder(size.0, size.1)).clone(),
    }
}

/// The frame's draw of the composited page: the layer image at the content region.
pub(crate) fn draw(scene: &mut vello::Scene, image: &ImageData, x: u32, y: u32) {
    let brush = ImageBrush::new(image.clone()).with_quality(ImageQuality::Low);
    let (w, h) = (image.width, image.height);
    scene.fill(Fill::NonZero, Affine::translate((x as f64, y as f64)), &brush, None, &Rect::new(0.0, 0.0, w as f64, h as f64));
}
