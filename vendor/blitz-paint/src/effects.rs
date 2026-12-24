// sarko patch: whole module. Software CSS `filter` and `backdrop-filter`.
//
//! Neither renderer sarko paints with applies anyrender layer filters: anyrender_vello (GPU)
//! drops them, anyrender_vello_cpu applies only single-node blur/drop-shadow and only without
//! its `multithreading` feature, and neither implements backdrop filters. So blitz-paint paints
//! the filtered content into a small offscreen vello_cpu pixmap, runs the CSS filter chain on
//! the pixels here, and draws the result into the real scene as an image. That works the same
//! on every backend and implements every filter function exactly (blur and drop-shadow use the
//! three-box-blur Gaussian approximation the Filter Effects spec describes).
//!
//! Cost: one CPU raster of the filtered region per frame, unless the embedder passes an
//! [`EffectsCache`] and the region draws the same commands as in a recent frame (then the
//! previous filtered image is reused). Pages without filters pay nothing. Chains whose blurs
//! are large run at 1/2 or 1/4 resolution ([`downscale`]): 4-16x fewer pixels to raster and blur.

use anyrender::{ImageRenderer, Scene};
use anyrender_vello_cpu::{VelloCpuImageRenderer, VelloCpuScenePainter};
use blitz_dom::util::ToColorColor as _;
use kurbo::{Affine, Rect};
use peniko::{Blob, ImageAlphaType, ImageBrush, ImageData, ImageFormat, ImageQuality};
use std::cell::RefCell;
use std::hash::Hasher;
use std::sync::atomic::{AtomicU64, Ordering};
use style::color::AbsoluteColor;

/// Nanoseconds spent in top-level filter and backdrop passes since process start (a statistic
/// for frame timing; nothing reads it back into painting).
static EFFECTS_NANOS: AtomicU64 = AtomicU64::new(0);

/// Total time spent in software filter and backdrop-filter passes so far.
pub fn effects_time() -> std::time::Duration {
    std::time::Duration::from_nanos(EFFECTS_NANOS.load(Ordering::Relaxed))
}

/// sarko patch: filters on the GPU. While the embedder's GPU renderer paints, it lends a
/// `GpuFilters` ([`with_gpu_filters`]); `filtered` then hands it the recorded commands of the
/// region instead of rastering and filtering them on the CPU (5 stacked backdrop blurs cost
/// ~45 ms a frame on the CPU). It may decline (unsupported ops): the CPU path runs as before.
pub trait GpuFilters {
    /// Render `rec` replayed with `transform` into a `w` x `h` image, apply `ops` (device
    /// pixels of that image), and return an image this frame's scene can draw.
    fn filter(&mut self, rec: &Scene, transform: Affine, w: u32, h: u32, ops: &[Op], clamp_edges: bool) -> Option<ImageData>;
    /// A cached image from `filter` is drawn again this frame: keep its texture alive.
    fn keep(&mut self, image: &ImageData);
    /// `backdrop-filter` from the frame's own pixels: what has been painted so far under
    /// `region` (target pixels), at 1/`k` resolution (`w` x `h`), filtered with `ops`
    /// (edges clamped). None: blitz-paint repaints the backdrop into an offscreen instead.
    fn backdrop(&mut self, _region: Rect, _w: u32, _h: u32, _k: f64, _ops: &[Op]) -> Option<ImageData> {
        None
    }
    /// Painting enters (`true`) or leaves (`false`) a box fixed to the viewport (`position:
    /// fixed` contained by the root): its commands do not move with the root scroll. Nested
    /// calls pair up.
    fn fixed(&mut self, _enter: bool) {}
    /// sarko patch: the embedder composites `node` itself (a running transform / opacity
    /// animation): it is painted without its own transform and at full opacity, between
    /// `detach(Some(..))` and `detach(None)`.
    fn detaches(&mut self, _node: blitz_dom::NodeId) -> bool {
        false
    }
    fn detach(&mut self, _part: Option<Detached>) {}
}

/// sarko patch: what `GpuFilters::detach` leaves to the compositor (scene coordinates).
#[derive(Clone, Copy, Debug)]
pub struct Detached {
    /// Maps the painted pixels to where the element's own transform puts them.
    pub matrix: Affine,
    pub alpha: f32,
    /// The painted box and overflow (shadows and outlines not included).
    pub bounds: Rect,
}

pub(crate) fn gpu_detaches(node: blitz_dom::NodeId) -> bool {
    gpu(|g| g.detaches(node)).unwrap_or(false)
}

pub(crate) fn gpu_detach(part: Option<Detached>) {
    gpu(|g| g.detach(part));
}

/// Tell the embedder's compositor about a viewport-fixed subtree (see [`GpuFilters::fixed`]).
pub(crate) fn gpu_fixed(enter: bool) {
    gpu(|g| g.fixed(enter));
}

/// The embedder's backdrop from rendered pixels, if it has one (see [`GpuFilters::backdrop`]).
pub(crate) fn gpu_backdrop(region: Rect, w: u32, h: u32, k: f64, ops: &[Op]) -> Option<ImageData> {
    gpu(|g| g.backdrop(region, w, h, k, ops)).flatten()
}

thread_local! {
    /// The `GpuFilters` lent for the current paint (null outside `with_gpu_filters`).
    static GPU: std::cell::Cell<Option<std::ptr::NonNull<dyn GpuFilters + 'static>>> = const { std::cell::Cell::new(None) };
}

/// Run `paint` with `gpu` handling filters (see [`GpuFilters`]). Not reentrant.
pub fn with_gpu_filters<R>(gpu: &mut dyn GpuFilters, paint: impl FnOnce() -> R) -> R {
    // Safety: the pointer only lives in the thread-local for the duration of `paint`, during
    // which `gpu` is mutably borrowed by this frame (no other access).
    let ptr: std::ptr::NonNull<dyn GpuFilters + 'static> = unsafe { std::mem::transmute(std::ptr::NonNull::from(gpu)) };
    GPU.with(|g| g.set(Some(ptr)));
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            GPU.with(|g| g.set(None));
        }
    }
    let _reset = Reset;
    paint()
}

fn gpu<R>(f: impl FnOnce(&mut dyn GpuFilters) -> R) -> Option<R> {
    // Safety: set only by `with_gpu_filters`, which outlives every use on this thread.
    GPU.with(|g| g.get()).map(|mut p| f(unsafe { p.as_mut() }))
}

pub(crate) fn add_effects_time(t: std::time::Instant) {
    EFFECTS_NANOS.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
}

/// Resolution divisor for a chain. Large blurs lose nothing visible at a lower resolution
/// (Chrome and Skia downsample them too): a Gaussian of deviation s keeps almost nothing above
/// 1 / (2 pi s) cycles per pixel, well under the 1 / (2 k) a 1/k pixmap can hold for s >= k.
/// So 1/2 from a deviation of 2 px, 1/4 from 8 px.
/// Chains with drop shadows keep full resolution (their source is drawn crisp on top), as
/// do chains without a blur.
pub(crate) fn downscale(ops: &[Op]) -> f64 {
    // A/B switch for measurements and pixel comparisons (tasks/render-perf.md).
    if std::env::var_os("SARKO_FX_FULLRES").is_some() {
        return 1.0;
    }
    let mut min = f32::INFINITY;
    for op in ops {
        match *op {
            Op::Blur(s) => min = min.min(s),
            Op::Shadow(..) => return 1.0,
            Op::Color(..) => {}
        }
    }
    if !min.is_finite() || min < 2.0 {
        1.0
    } else if min < 8.0 {
        2.0
    } else {
        4.0
    }
}

/// `ops` for a pixmap at 1/`k` resolution.
pub(crate) fn scale_ops(ops: &[Op], k: f64) -> Vec<Op> {
    let k = k as f32;
    ops.iter()
        .map(|op| match *op {
            Op::Blur(s) => Op::Blur(s / k),
            Op::Shadow(dx, dy, s, c) => Op::Shadow(dx / k, dy / k, s / k, c),
            o => o,
        })
        .collect()
}

/// The pixmap size for region `r` at 1/`k` resolution.
pub(crate) fn scaled_size(r: Rect, k: f64) -> (u32, u32) {
    ((r.width() / k).ceil() as u32, (r.height() / k).ceil() as u32)
}

pub(crate) use style::computed_values::filter::single_value::T as StyloFilter;

/// Largest offscreen side in pixels; bigger regions are clipped (very large filtered elements
/// are clipped to the viewport plus the filter margin anyway).
const MAX_SIDE: u32 = 4096;

/// One filter function in device pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    Blur(f32),
    /// dx, dy, standard deviation, premultiplied RGBA colour.
    Shadow(f32, f32, f32, [f32; 4]),
    /// Row-major 3x4 RGB matrix (last column is the offset) and an alpha factor, applied to
    /// unpremultiplied colour.
    Color([[f32; 4]; 3], f32),
}

/// The product of the `opacity()` functions if the list contains nothing else (no software
/// pass needed: it folds into the layer alpha), else None. `url()` references are ignored.
pub(crate) fn opacity_only(filters: &[StyloFilter]) -> Option<f32> {
    let mut alpha = 1.0;
    for f in filters {
        match f {
            StyloFilter::Opacity(a) => alpha *= a.0.clamp(0.0, 1.0),
            StyloFilter::Url(_) => {}
            _ => return None,
        }
    }
    Some(alpha)
}

/// Converts a computed filter list to device-space ops. `linear` is the linear part of the
/// element's transform (scale included): blur radii and shadow offsets are in the element's
/// local space. `current_color` resolves `currentColor` in drop shadows.
pub(crate) fn ops(filters: &[StyloFilter], linear: Affine, current_color: &AbsoluteColor) -> Vec<Op> {
    let c = linear.as_coeffs();
    let scale = (c[0] * c[3] - c[1] * c[2]).abs().sqrt() as f32;
    filters
        .iter()
        .filter_map(|f| {
            Some(match f {
                StyloFilter::Blur(r) => Op::Blur(r.px() * scale),
                StyloFilter::DropShadow(s) => {
                    let off = linear * kurbo::Point::new(s.horizontal.px() as f64, s.vertical.px() as f64);
                    let color = s.color.resolve_to_absolute(current_color).as_color_color();
                    let [r, g, b, a] = color.components;
                    // The shadow's blur value is a radius: the deviation is half of it.
                    Op::Shadow(off.x as f32, off.y as f32, s.blur.px() * scale / 2.0, [r * a, g * a, b * a, a])
                }
                StyloFilter::Opacity(a) => Op::Color(IDENTITY, a.0.clamp(0.0, 1.0)),
                StyloFilter::Brightness(b) => {
                    let b = b.0;
                    Op::Color([[b, 0.0, 0.0, 0.0], [0.0, b, 0.0, 0.0], [0.0, 0.0, b, 0.0]], 1.0)
                }
                StyloFilter::Contrast(k) => {
                    let (k, o) = (k.0, 0.5 - 0.5 * k.0);
                    Op::Color([[k, 0.0, 0.0, o], [0.0, k, 0.0, o], [0.0, 0.0, k, o]], 1.0)
                }
                StyloFilter::Invert(a) => {
                    let a = a.0.clamp(0.0, 1.0);
                    let k = 1.0 - 2.0 * a;
                    Op::Color([[k, 0.0, 0.0, a], [0.0, k, 0.0, a], [0.0, 0.0, k, a]], 1.0)
                }
                StyloFilter::Grayscale(a) => {
                    let s = 1.0 - a.0.clamp(0.0, 1.0);
                    Op::Color(
                        [
                            [0.2126 + 0.7874 * s, 0.7152 - 0.7152 * s, 0.0722 - 0.0722 * s, 0.0],
                            [0.2126 - 0.2126 * s, 0.7152 + 0.2848 * s, 0.0722 - 0.0722 * s, 0.0],
                            [0.2126 - 0.2126 * s, 0.7152 - 0.7152 * s, 0.0722 + 0.9278 * s, 0.0],
                        ],
                        1.0,
                    )
                }
                StyloFilter::Sepia(a) => {
                    let s = 1.0 - a.0.clamp(0.0, 1.0);
                    Op::Color(
                        [
                            [0.393 + 0.607 * s, 0.769 - 0.769 * s, 0.189 - 0.189 * s, 0.0],
                            [0.349 - 0.349 * s, 0.686 + 0.314 * s, 0.168 - 0.168 * s, 0.0],
                            [0.272 - 0.272 * s, 0.534 - 0.534 * s, 0.131 + 0.869 * s, 0.0],
                        ],
                        1.0,
                    )
                }
                StyloFilter::Saturate(s) => {
                    let s = s.0;
                    Op::Color(
                        [
                            [0.213 + 0.787 * s, 0.715 - 0.715 * s, 0.072 - 0.072 * s, 0.0],
                            [0.213 - 0.213 * s, 0.715 + 0.285 * s, 0.072 - 0.072 * s, 0.0],
                            [0.213 - 0.213 * s, 0.715 - 0.715 * s, 0.072 + 0.928 * s, 0.0],
                        ],
                        1.0,
                    )
                }
                StyloFilter::HueRotate(angle) => {
                    let (sin, cos) = angle.radians().sin_cos();
                    Op::Color(
                        [
                            [0.213 + cos * 0.787 - sin * 0.213, 0.715 - cos * 0.715 - sin * 0.715, 0.072 - cos * 0.072 + sin * 0.928, 0.0],
                            [0.213 - cos * 0.213 + sin * 0.143, 0.715 + cos * 0.285 + sin * 0.140, 0.072 - cos * 0.072 - sin * 0.283, 0.0],
                            [0.213 - cos * 0.213 - sin * 0.787, 0.715 - cos * 0.715 + sin * 0.715, 0.072 + cos * 0.928 + sin * 0.072, 0.0],
                        ],
                        1.0,
                    )
                }
                // ponytail: SVG <filter> references are not supported (ignored, like before).
                StyloFilter::Url(_) => return None,
            })
        })
        .collect()
}

const IDENTITY: [[f32; 4]; 3] = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];

/// How far (device px) the ops can move ink outwards: (left, top, right, bottom).
pub(crate) fn expansion(ops: &[Op]) -> (f64, f64, f64, f64) {
    let mut e = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    for op in ops {
        match *op {
            Op::Blur(s) => {
                let r = 3.0 * s as f64;
                e = (e.0 + r, e.1 + r, e.2 + r, e.3 + r);
            }
            Op::Shadow(dx, dy, s, _) => {
                let r = 3.0 * s as f64;
                let (dx, dy) = (dx as f64, dy as f64);
                e = (e.0.max(e.0 + r - dx), e.1.max(e.1 + r - dy), e.2.max(e.2 + r + dx), e.3.max(e.3 + r + dy));
            }
            Op::Color(..) => {}
        }
    }
    e
}

/// `rect` grown by an expansion from [`expansion`].
pub(crate) fn expand(rect: Rect, e: (f64, f64, f64, f64)) -> Rect {
    Rect::new(rect.x0 - e.0, rect.y0 - e.1, rect.x1 + e.2, rect.y1 + e.3)
}

/// The pixel-aligned offscreen region for `want` (target space), clipped to `limit`.
pub(crate) fn region(want: Rect, limit: Rect) -> Option<Rect> {
    let r = want.intersect(limit).expand();
    let r = Rect::new(r.x0, r.y0, r.x1.min(r.x0 + MAX_SIDE as f64), r.y1.min(r.y0 + MAX_SIDE as f64));
    (r.width() >= 1.0 && r.height() >= 1.0 && r.is_finite()).then_some(r)
}

/// Rasterises `draw` into a `w` x `h` premultiplied RGBA8 pixmap with vello_cpu.
pub(crate) fn raster(w: u32, h: u32, draw: impl FnOnce(&mut VelloCpuScenePainter)) -> Vec<u8> {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    // ponytail: a fresh renderer per filtered region per frame (a RenderContext plus the
    // pixmap). Cheap for the small regions filters are used on; with the `multithreading`
    // feature it would also spawn a thread pool each time. Upgrade path: a pool of renderers
    // owned by the caller (outside the tab arena, like render.rs's).
    let mut r = VelloCpuImageRenderer::new(w, h);
    r.render(draw, &mut buf);
    buf
}

/// An image brush over a filtered pixmap: pixel-aligned at full resolution (nearest sampling),
/// bilinear when a downscaled pixmap is drawn `k` times larger.
pub(crate) fn brush(image: ImageData, k: f64) -> ImageBrush {
    ImageBrush::new(image).with_quality(if k == 1.0 { ImageQuality::Low } else { ImageQuality::Medium })
}

/// Filtered images of the last frames, keyed by a hash of the drawing commands they were made
/// from (plus size, resolution and filter chain). Owned by the embedder; sarko keeps one per
/// Renderer, outside every arena. Entries hold only filtered pixels (no document data).
#[derive(Default)]
pub struct EffectsCache {
    entries: Vec<(u64, ImageData, u64)>,
    frame: u64,
    /// (hits, misses) since the last `end_frame`, for frame statistics.
    pub stats: (u32, u32),
}

impl EffectsCache {
    /// Call once per presented frame: forgets images not reused in the last two frames.
    pub fn end_frame(&mut self) {
        self.frame += 1;
        let f = self.frame;
        self.entries.retain(|e| f - e.2 <= 2);
        self.stats = (0, 0);
    }
}

/// Feeds formatted text to a hasher (`Debug` output of small values, without a string).
struct HashWrite<'h, H>(&'h mut H);
impl<H: Hasher> std::fmt::Write for HashWrite<'_, H> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.write(s.as_bytes());
        Ok(())
    }
}

/// Hashes recorded commands: numbers by their bits (paths, transforms, glyph positions), small
/// enums and styles by `Debug`, blobs by id and size (never their bytes). Blob ids are unique
/// among the live blobs of this process, and cache entries live two frames.
fn hash_commands(h: &mut impl Hasher, cmds: &[anyrender::recording::RenderCommand]) {
    use anyrender::Paint;
    use anyrender::recording::RenderCommand as C;
    use std::fmt::Write as _;
    fn dbg(h: &mut impl Hasher, v: &impl std::fmt::Debug) {
        let _ = write!(HashWrite(h), "{v:?}");
    }
    fn affine(h: &mut impl Hasher, a: &Affine) {
        a.as_coeffs().iter().for_each(|c| h.write_u64(c.to_bits()));
    }
    // Hot commands hash numbers by their bits and enums by discriminant: `Debug` formatting
    // of floats cost ~5 us a command (2.6 ms a frame on panes-header, cache hits included).
    fn disc<T>(h: &mut impl Hasher, v: &T) {
        use std::hash::Hash as _;
        std::mem::discriminant(v).hash(h);
    }
    fn opt_affine(h: &mut impl Hasher, a: &Option<Affine>) {
        match a {
            Some(a) => {
                h.write_u8(1);
                affine(h, a);
            }
            None => h.write_u8(0),
        }
    }
    fn stroke(h: &mut impl Hasher, s: &kurbo::Stroke) {
        for v in [s.width, s.miter_limit, s.dash_offset] {
            h.write_u64(v.to_bits());
        }
        disc(h, &s.join);
        disc(h, &s.start_cap);
        disc(h, &s.end_cap);
        s.dash_pattern.iter().for_each(|d| h.write_u64(d.to_bits()));
    }
    fn path(h: &mut impl Hasher, p: &kurbo::BezPath) {
        for el in p.elements() {
            let (tag, pts) = match el {
                kurbo::PathEl::MoveTo(a) => (0, [a, a, a]),
                kurbo::PathEl::LineTo(a) => (1, [a, a, a]),
                kurbo::PathEl::QuadTo(a, b) => (2, [a, b, b]),
                kurbo::PathEl::CurveTo(a, b, c) => (3, [a, b, c]),
                kurbo::PathEl::ClosePath => (4, [&kurbo::Point::ZERO; 3]),
            };
            h.write_u8(tag);
            for p in pts {
                h.write_u64(p.x.to_bits());
                h.write_u64(p.y.to_bits());
            }
        }
    }
    fn paint(h: &mut impl Hasher, p: &anyrender::Paint) {
        match p {
            Paint::Solid(c) => c.components.iter().for_each(|v| h.write_u32(v.to_bits())),
            Paint::Image(i) => {
                h.write_u64(i.image.data.id());
                h.write_u32(i.image.width);
                h.write_u32(i.image.height);
                dbg(h, &(i.image.format, i.image.alpha_type, i.sampler));
            }
            other => dbg(h, other), // gradients, resources, patterns: small
        }
    }
    for cmd in cmds {
        h.write_u8(0xc0);
        match cmd {
            C::PushLayer(c) => {
                disc(h, &c.fill);
                disc(h, &c.blend.mix);
                disc(h, &c.blend.compose);
                h.write_u32(c.alpha.to_bits());
                h.write_u8(c.filter.is_some() as u8 | (c.backdrop_filter.is_some() as u8) << 1);
                affine(h, &c.transform);
                path(h, &c.clip);
            }
            C::PushClipLayer(c) => {
                disc(h, &c.fill);
                affine(h, &c.transform);
                path(h, &c.clip);
            }
            C::PushMaskLayer(c) => {
                disc(h, &c.fill);
                disc(h, &c.mode);
                affine(h, &c.transform);
                path(h, &c.clip);
            }
            C::PopLayer => h.write_u8(1),
            C::Stroke(c) => {
                stroke(h, &c.style);
                opt_affine(h, &c.brush_transform);
                disc(h, &c.anti_aliasing);
                affine(h, &c.transform);
                paint(h, &c.brush);
                path(h, &c.shape);
            }
            C::Fill(c) => {
                disc(h, &c.fill);
                opt_affine(h, &c.brush_transform);
                disc(h, &c.anti_aliasing);
                affine(h, &c.transform);
                paint(h, &c.brush);
                path(h, &c.shape);
            }
            C::GlyphRun(c) => {
                h.write_u64(c.font_data.data.id());
                h.write_u32(c.font_data.index);
                h.write_u32(c.font_size.to_bits());
                disc(h, &c.pixel_snap);
                c.normalized_coords.iter().for_each(|v| h.write_i16(*v));
                h.write_u64(c.embolden.x.to_bits());
                h.write_u64(c.embolden.y.to_bits());
                match &c.style {
                    peniko::Style::Fill(f) => disc(h, f),
                    peniko::Style::Stroke(s) => stroke(h, s),
                }
                h.write_u32(c.brush_alpha.to_bits());
                opt_affine(h, &c.glyph_transform);
                disc(h, &c.anti_aliasing);
                affine(h, &c.transform);
                paint(h, &c.brush);
                for g in &c.glyphs {
                    h.write_u32(g.id);
                    h.write_u32(g.x.to_bits());
                    h.write_u32(g.y.to_bits());
                }
            }
            C::BoxShadow(c) => dbg(h, c),
        }
    }
}

/// Records `draw` (in the region's target pixel space), then returns its filtered image at
/// 1/`k` resolution (`w` x `h`, premultiplied): from `cache` if the same commands were filtered
/// in a recent frame, else rastered with vello_cpu and filtered with `ops` (already scaled with
/// [`scale_ops`]). `clamp_edges`: see [`apply`].
pub(crate) fn filtered(
    cache: Option<&RefCell<EffectsCache>>,
    w: u32,
    h: u32,
    k: f64,
    ops: &[Op],
    clamp_edges: bool,
    draw: impl FnOnce(&mut Scene),
) -> ImageData {
    use std::fmt::Write as _;
    let mut rec = Scene::new();
    draw(&mut rec);
    // foldhash with a fixed seed: no process-global state; ~10x SipHash's speed on the many
    // small writes (glyph positions, path points) of a backdrop's recording.
    let mut hasher = std::hash::BuildHasher::build_hasher(&foldhash::fast::FixedState::default());
    let _ = write!(HashWrite(&mut hasher), "{w} {h} {k} {clamp_edges} {ops:?}");
    hash_commands(&mut hasher, &rec.commands);
    let key = hasher.finish();
    if let Some(c) = cache {
        let mut c = c.borrow_mut();
        let frame = c.frame;
        if let Some(e) = c.entries.iter_mut().find(|e| e.0 == key) {
            e.2 = frame;
            let image = e.1.clone();
            c.stats.0 += 1;
            gpu(|g| g.keep(&image));
            return image;
        }
        c.stats.1 += 1;
    }
    let image = match gpu(|g| g.filter(&rec, Affine::scale(1.0 / k), w, h, ops, clamp_edges)).flatten() {
        Some(image) => image,
        None => {
            let mut px = raster(w, h, |s| rec.replay(s, Affine::scale(1.0 / k)));
            apply(&mut px, w as usize, h as usize, ops, clamp_edges);
            ImageData {
                data: Blob::from(px),
                format: ImageFormat::Rgba8,
                alpha_type: ImageAlphaType::AlphaPremultiplied,
                width: w,
                height: h,
            }
        }
    };
    if let Some(c) = cache {
        let mut c = c.borrow_mut();
        let frame = c.frame;
        c.entries.push((key, image.clone(), frame));
    }
    image
}

/// Runs the filter chain on a premultiplied RGBA8 pixmap in place. `clamp_edges` extends the
/// edge pixels outwards for blurs (backdrop filters) instead of treating outside as transparent.
pub fn apply(px: &mut [u8], w: usize, h: usize, ops: &[Op], clamp_edges: bool) {
    for op in ops {
        match *op {
            Op::Blur(s) => blur(px, w, h, s, clamp_edges),
            Op::Shadow(dx, dy, s, color) => shadow(px, w, h, dx, dy, s, color),
            Op::Color(m, a) => color(px, m, a),
        }
    }
}

fn color(px: &mut [u8], m: [[f32; 4]; 3], alpha: f32) {
    for p in px.chunks_exact_mut(4) {
        if p[3] == 0 {
            continue;
        }
        let a = p[3] as f32 / 255.0;
        let c = [p[0] as f32 / 255.0 / a, p[1] as f32 / 255.0 / a, p[2] as f32 / 255.0 / a];
        let na = (a * alpha).clamp(0.0, 1.0);
        for (i, row) in m.iter().enumerate() {
            let v = (row[0] * c[0] + row[1] * c[1] + row[2] * c[2] + row[3]).clamp(0.0, 1.0);
            p[i] = (v * na * 255.0 + 0.5) as u8;
        }
        p[3] = (na * 255.0 + 0.5) as u8;
    }
}

fn shadow(px: &mut [u8], w: usize, h: usize, dx: f32, dy: f32, s: f32, color: [f32; 4]) {
    let mut a: Vec<u8> = px.chunks_exact(4).map(|p| p[3]).collect();
    blur_channels::<1>(&mut a, w, h, s, false);
    let (dx, dy) = (dx.round() as isize, dy.round() as isize);
    for y in 0..h {
        let sy = y as isize - dy;
        for x in 0..w {
            let sx = x as isize - dx;
            let sa = if sx < 0 || sy < 0 || sx >= w as isize || sy >= h as isize {
                0.0
            } else {
                a[sy as usize * w + sx as usize] as f32 / 255.0
            };
            if sa == 0.0 {
                continue;
            }
            // Source over the shadow.
            let p = &mut px[(y * w + x) * 4..][..4];
            let keep = 1.0 - p[3] as f32 / 255.0;
            for i in 0..4 {
                p[i] = (p[i] as f32 + color[i] * sa * keep * 255.0 + 0.5).min(255.0) as u8;
            }
        }
    }
}

fn blur(px: &mut [u8], w: usize, h: usize, s: f32, clamp_edges: bool) {
    blur_channels::<4>(px, w, h, s, clamp_edges);
}

/// Gaussian blur with standard deviation `s` on interleaved `N`-channel u8 data: an exact
/// kernel for small deviations, else three box blurs per axis (Filter Effects 1, feGaussianBlur).
fn blur_channels<const N: usize>(px: &mut [u8], w: usize, h: usize, s: f32, clamp_edges: bool) {
    if s <= 0.0 || w == 0 || h == 0 {
        return;
    }
    let kernel = Kernel::new(s);
    // Rows are blurred in place (contiguous); columns as rows of the transposed image.
    let mut img: Vec<[f32; N]> = px.chunks_exact(N).map(|p| std::array::from_fn(|c| p[c] as f32)).collect();
    let mut t = vec![[0.0f32; N]; img.len()];
    blur_lines(&kernel, &mut img, w, clamp_edges);
    transpose(&img, &mut t, w, h);
    blur_lines(&kernel, &mut t, h, clamp_edges);
    transpose(&t, &mut img, h, w);
    for (p, v) in px.chunks_exact_mut(N).zip(&img) {
        for c in 0..N {
            p[c] = (v[c] + 0.5).clamp(0.0, 255.0) as u8;
        }
    }
}

/// Blurs every `len`-pixel line of `data` with `kernel`, on up to 4 scoped threads for large
/// images (lines are independent). Workers allocate only their scratch lines, on whatever heap
/// their (arena-less) thread uses, and finish before this returns.
fn blur_lines<const N: usize>(kernel: &Kernel, data: &mut [[f32; N]], len: usize, clamp_edges: bool) {
    let run = |chunk: &mut [[f32; N]]| {
        let (mut padded, mut tmp) = (Vec::new(), Vec::new());
        for line in chunk.chunks_exact_mut(len) {
            kernel.run(line, &mut padded, &mut tmp, clamp_edges);
        }
    };
    let lines = data.len() / len;
    // ponytail: threads are spawned per pass (~20-50 us each); a persistent pool owned by the
    // embedder would save that if many small filtered regions show up per frame.
    let threads = if data.len() < 32 * 1024 { 1 } else { std::thread::available_parallelism().map_or(1, |n| n.get()).min(4) };
    if threads <= 1 {
        return run(data);
    }
    let per = lines.div_ceil(threads) * len;
    std::thread::scope(|s| {
        for chunk in data.chunks_mut(per) {
            s.spawn(|| run(chunk));
        }
    });
}

/// `src` is `h` rows of `w` pixels; `dst` gets `w` rows of `h`.
fn transpose<T: Copy>(src: &[T], dst: &mut [T], w: usize, h: usize) {
    for y in 0..h {
        for x in 0..w {
            dst[x * h + y] = src[y * w + x];
        }
    }
}

/// A 1D Gaussian: an exact kernel for small deviations, else three box blurs (Filter Effects 1,
/// feGaussianBlur: d odd -> three boxes of d centred; d even -> two boxes of d offset left then
/// right, and one of d + 1 centred).
// sarko patch: public so the GPU filters (render_fx.rs) use the same kernels.
pub enum Kernel {
    Exact(Vec<f32>),
    Boxes([(usize, usize); 3]),
}

fn add<const N: usize>(a: [f32; N], b: [f32; N]) -> [f32; N] {
    std::array::from_fn(|c| a[c] + b[c])
}

impl Kernel {
    pub fn new(s: f32) -> Kernel {
        if s < 2.0 {
            let r = (3.0 * s).ceil() as i32;
            let k: Vec<f32> = (-r..=r).map(|i| (-(i * i) as f32 / (2.0 * s * s)).exp()).collect();
            let sum: f32 = k.iter().sum();
            Kernel::Exact(k.into_iter().map(|v| v / sum).collect())
        } else {
            let d = (s * 3.0 * (2.0 * std::f32::consts::PI).sqrt() / 4.0 + 0.5).floor() as usize;
            Kernel::Boxes(if d % 2 == 1 {
                [(d / 2, d / 2); 3]
            } else {
                [(d / 2, d / 2 - 1), (d / 2 - 1, d / 2), (d / 2, d / 2)]
            })
        }
    }

    /// Blurs `line` in place. Outside the line is transparent, or the edge pixel repeated if
    /// `clamp_edges`.
    fn run<const N: usize>(&self, line: &mut [[f32; N]], padded: &mut Vec<[f32; N]>, tmp: &mut Vec<[f32; N]>, clamp_edges: bool) {
        let len = line.len();
        if len == 0 {
            return;
        }
        // `padded` = `left` pixels before the line, the line, `right` pixels after it.
        let pad = |padded: &mut Vec<[f32; N]>, line: &[[f32; N]], left: usize, right: usize| {
            let (first, last) = if clamp_edges { (line[0], line[line.len() - 1]) } else { ([0.0; N], [0.0; N]) };
            padded.clear();
            padded.extend(std::iter::repeat_n(first, left));
            padded.extend_from_slice(line);
            padded.extend(std::iter::repeat_n(last, right));
        };
        match self {
            Kernel::Exact(k) => {
                let r = k.len() / 2;
                pad(padded, line, r, r);
                for (i, out) in line.iter_mut().enumerate() {
                    let mut acc = [0.0; N];
                    for (p, &wt) in padded[i..i + k.len()].iter().zip(k) {
                        for c in 0..N {
                            acc[c] += wt * p[c];
                        }
                    }
                    *out = acc;
                }
            }
            Kernel::Boxes(boxes) => {
                tmp.clear();
                tmp.extend_from_slice(line);
                for &(left, right) in boxes {
                    pad(padded, tmp, left, right + 1);
                    let span = left + right + 1;
                    let inv = 1.0 / span as f32;
                    let mut acc = padded[..span].iter().fold([0.0; N], |a, &p| add(a, p));
                    for (i, out) in tmp.iter_mut().enumerate() {
                        *out = std::array::from_fn(|c| acc[c] * inv);
                        let (add_p, sub_p) = (padded[i + span], padded[i]);
                        for c in 0..N {
                            acc[c] += add_p[c] - sub_p[c];
                        }
                    }
                }
                line.copy_from_slice(tmp);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blur_preserves_total_and_spreads() {
        let (w, h) = (41, 41);
        let mut px = vec![0u8; w * h * 4];
        for y in 15..26 {
            for x in 15..26 {
                px[(y * w + x) * 4 + 3] = 255;
            }
        }
        let before: u64 = px.iter().map(|&v| v as u64).sum();
        blur(&mut px, w, h, 3.0, false);
        let after: u64 = px.iter().map(|&v| v as u64).sum();
        assert!((before as f64 - after as f64).abs() / (before as f64) < 0.02, "{before} {after}");
        assert!(px[(20 * w + 11) * 4 + 3] > 0, "ink spread outwards");
        assert!(px[(20 * w + 20) * 4 + 3] > 200, "centre stays dense");
    }

    #[test]
    fn color_ops_match_spec_endpoints() {
        let red = || vec![255u8, 0, 0, 255];
        let run = |f: &[Op]| {
            let mut p = red();
            apply(&mut p, 1, 1, f, false);
            p
        };
        let gray = ops(&[StyloFilter::Grayscale(style::values::generics::ZeroToOne(1.0))], Affine::IDENTITY, &AbsoluteColor::BLACK);
        assert_eq!(run(&gray), vec![54, 54, 54, 255]);
        let inv = ops(&[StyloFilter::Invert(style::values::generics::ZeroToOne(1.0))], Affine::IDENTITY, &AbsoluteColor::BLACK);
        assert_eq!(run(&inv), vec![0, 255, 255, 255]);
        let op = ops(&[StyloFilter::Opacity(style::values::generics::ZeroToOne(0.5))], Affine::IDENTITY, &AbsoluteColor::BLACK);
        assert_eq!(run(&op), vec![128, 0, 0, 128]);
    }

    #[test]
    fn downscale_thresholds() {
        assert_eq!(downscale(&[Op::Blur(1.4)]), 1.0);
        assert_eq!(downscale(&[Op::Blur(2.8)]), 2.0);
        assert_eq!(downscale(&[Op::Blur(5.6)]), 2.0);
        assert_eq!(downscale(&[Op::Blur(20.0), Op::Color(IDENTITY, 1.0)]), 4.0);
        assert_eq!(downscale(&[Op::Blur(20.0), Op::Shadow(1.0, 1.0, 20.0, [0.0; 4])]), 1.0);
        assert_eq!(downscale(&[Op::Color(IDENTITY, 0.5)]), 1.0);
        assert_eq!(scale_ops(&[Op::Blur(8.0)], 2.0), vec![Op::Blur(4.0)]);
    }

    #[test]
    fn cache_hits_same_commands_only() {
        use anyrender::{AntiAliasing, PaintScene};
        use peniko::{Color, Fill};
        let cache = RefCell::new(EffectsCache::default());
        let run = |c: Color| {
            filtered(Some(&cache), 10, 10, 1.0, &[Op::Blur(1.0)], false, |s| {
                s.fill(Fill::NonZero, Affine::IDENTITY, c, None, &Rect::new(2.0, 2.0, 8.0, 8.0), AntiAliasing::Enabled)
            })
        };
        let (red, blue) = (Color::from_rgb8(255, 0, 0), Color::from_rgb8(0, 0, 255));
        let a = run(red);
        assert_eq!(a.data.id(), run(red).data.id(), "same commands: cached image");
        let b = run(blue);
        assert_ne!(a.data.id(), b.data.id(), "different commands: new image");
        assert!(b.data.data()[(5 * 10 + 5) * 4 + 2] > 200, "rastered and filtered");
        for _ in 0..3 {
            cache.borrow_mut().end_frame();
        }
        assert_ne!(a.data.id(), run(red).data.id(), "unused entries expire");
    }

    #[test]
    fn shadow_goes_under_and_offsets() {
        let (w, h) = (10, 10);
        let mut px = vec![0u8; w * h * 4];
        px[(2 * w + 2) * 4..][..4].copy_from_slice(&[255, 0, 0, 255]);
        shadow(&mut px, w, h, 3.0, 4.0, 0.0, [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(&px[(2 * w + 2) * 4..][..4], &[255, 0, 0, 255]);
        assert_eq!(&px[(6 * w + 5) * 4..][..4], &[0, 0, 0, 255]);
    }
}
