//! Canvas 2D. canvas.js mirrors the context state for getters and forwards every state change
//! and draw call as a command batch (op 320). Here, state commands update `Canvas` and draw
//! calls are recorded as fully resolved `Op`s (paths in device space, paint, clip, alpha,
//! composite) in the tab arena. Once per tick (and before any read) the recorded ops are
//! rasterized outside the arena with vello_cpu over the previous bitmap; the result becomes
//! the <canvas> element's raster image (`SpecialElementData::Image`), which Blitz lays out as
//! a replaced element and paints like an <img>.
//!
//! Hibernation: the bitmap lives in the arena (the element's image blob), so a revived tab
//! shows the same pixels without replaying anything; pending ops are rasterized on freeze.
//! A bitmap costs w*h*4 bytes of snapshot; replaying recorded commands instead would be
//! unbounded for animated canvases.

use super::canvas_blit::{self, device_area, place, Draw, Place};
use super::canvas_text::{align_offset, baseline_y, metrics, shape, text_ctx};
use super::state;
use crate::arena;
use crate::engine::Root;
use crate::js::{Arg, Ret};
use anyrender::{AntiAliasing, Glyph, GlyphPixelSnap, ImageRenderer, Paint, PaintScene};
use anyrender_vello_cpu::VelloCpuImageRenderer;
use blitz_dom::node::{ImageData as DomImage, RasterImageData, SpecialElementData};
use blitz_dom::NodeId;
use std::sync::{Arc, Mutex};
use vello::kurbo::{Affine, BezPath, Cap, Join, Point, Rect, Shape, Stroke};
use vello::peniko::{self, color::palette, BlendMode, Blob, Color, Compose, Fill, FontData, ImageAlphaType, ImageBrush, ImageFormat, ImageQuality, ImageSampler, Mix};

/// Largest canvas side we rasterize (vello_cpu takes u16 sizes).
const MAX_SIDE: u32 = 8192;

/// Most coverage bytes and ops of one raster: vello_cpu panics at 2 GiB of coverage, and an op
/// holds its path and clips in the tab's arena.
const MAX_COST: u64 = 1 << 30;
const MAX_OPS: usize = 32 << 10;

enum Kind {
    Fill(BezPath, Fill),
    /// fillRect.
    Rect(Rect),
    Stroke(BezPath, Stroke),
    Clear(Rect),
    /// Image drawn into `rect` (user space) with `map` from image to user space.
    Image(peniko::ImageData, Rect, Affine),
    /// `ink`: the box the glyphs stay in, if known.
    Glyphs { font: FontData, size: f32, coords: Vec<i16>, glyphs: Vec<Glyph>, stroke: Option<Stroke>, ink: Option<Rect> },
}

struct Op {
    kind: Kind,
    paint: Paint,
    /// Shape transform (identity for device-space paths).
    transform: Affine,
    /// Paint (gradient/pattern) space, as the CTM at draw time.
    paint_transform: Affine,
    alpha: f32,
    blend: BlendMode,
    clips: Vec<BezPath>,
    smooth: bool,
}

pub struct Canvas {
    w: u32,
    h: u32,
    bits: Bitmap,
    /// The image asked about last (blob id) and whether all of it is opaque (`hides_all`).
    opaque: (u64, bool),
    ops: Vec<Op>,
    /// Pixels in the boxes of `ops`: no less than the coverage bytes they rasterize to.
    cost: u64,
    path: BezPath,
    ctm: Affine,
    fill: Paint,
    stroke_paint: Paint,
    line: Stroke,
    alpha: f32,
    blend: BlendMode,
    /// imageSmoothingEnabled
    smooth: bool,
    clips: Vec<BezPath>,
    saved: Vec<usize>,
    font: String,
    align: String,
    baseline: String,
    /// `direction` resolved to rtl (canvas.js resolves "inherit" from the element).
    rtl: bool,
    /// Bitmap changed since it was handed to the element.
    fresh: bool,
    /// The bitmap may hold pixels of another origin's image (HTML: the origin-clean flag is
    /// false): nothing of it may be read back. A new or reset bitmap is clean again.
    tainted: bool,
}

/// The pixels, straight-alpha RGBA. The element's image, queued draws of other canvases and the
/// renderer hold blobs of them and keep what they were given: an edit then goes on in another
/// buffer, and the two take turns while the canvas is animated.
struct Bitmap {
    px: Arc<Vec<u8>>,
    blob: Option<Blob<u8>>,
    spare: Option<Arc<Vec<u8>>>,
    /// Ticks since the last edit.
    still: u8,
}

impl Bitmap {
    fn new(w: u32, h: u32) -> Bitmap {
        Bitmap { px: Arc::new(vec![0u8; (w * h * 4) as usize]), blob: None, spare: None, still: 0 }
    }

    fn blob(&mut self) -> Blob<u8> {
        self.blob.get_or_insert_with(|| Blob::new(self.px.clone())).clone()
    }

    fn edit(&mut self) -> &mut [u8] {
        self.blob = None;
        self.still = 0;
        if Arc::get_mut(&mut self.px).is_none() {
            let mut next = self.spare.take().unwrap_or_default();
            match Arc::get_mut(&mut next) {
                Some(d) if d.len() == self.px.len() => d.copy_from_slice(&self.px),
                _ => next = Arc::new(self.px.to_vec()),
            }
            self.spare = Some(std::mem::replace(&mut self.px, next));
        }
        Arc::get_mut(&mut self.px).expect("no blob of it is out")
    }
}

impl Canvas {
    fn new(w: u32, h: u32) -> Canvas {
        Canvas {
            w,
            h,
            bits: Bitmap::new(w, h),
            opaque: (u64::MAX, false),
            ops: Vec::new(),
            cost: 0,
            path: BezPath::new(),
            ctm: Affine::IDENTITY,
            fill: Paint::Solid(palette::css::BLACK),
            stroke_paint: Paint::Solid(palette::css::BLACK),
            line: Stroke::new(1.0),
            alpha: 1.0,
            blend: BlendMode::default(),
            smooth: true,
            clips: Vec::new(),
            saved: Vec::new(),
            font: "10px sans-serif".into(),
            align: "start".into(),
            baseline: "alphabetic".into(),
            rtl: false,
            fresh: true,
            tainted: false,
        }
    }

    fn record(&mut self, kind: Kind, paint: Paint, transform: Affine) {
        let op = Op { kind, paint, transform, paint_transform: self.ctm, alpha: self.alpha, blend: self.blend, clips: self.clips.clone(), smooth: self.smooth };
        // A game's background: nothing below it shows.
        if !self.ops.is_empty() && hides_all(&op, self.full(), &mut self.opaque) {
            self.ops.clear();
            self.cost = 0;
        }
        let b = extent(&op, self.full()).inflate(4.0, 4.0);
        self.cost += (b.width() * b.height()).max(0.0) as u64;
        self.ops.push(op);
        // A task may draw without end before the canvas is shown or read.
        if self.cost > MAX_COST || self.ops.len() >= MAX_OPS {
            raster(self);
        }
    }

    fn full(&self) -> Rect {
        Rect::new(0.0, 0.0, self.w as f64, self.h as f64)
    }
}


// ---------------------------------------------------------------------------------------
// Command parsing.

fn color(s: &str) -> Option<Color> {
    let s = s.trim();
    if s.eq_ignore_ascii_case("transparent") {
        return Some(Color::TRANSPARENT);
    }
    peniko::color::parse_color(s).ok().map(|c| c.to_alpha_color())
}

fn nums(f: &[&str]) -> Vec<f64> {
    f.iter().map(|v| v.parse::<f64>().unwrap_or(0.0)).collect()
}

/// fillStyle/strokeStyle: a CSS color, "L x0 y0 x1 y1 (off color)*", "R x0 y0 r0 x1 y1 r1
/// (off color)*", or "P <node> <repetition>" (pattern from an image or canvas).
fn paint(p: *mut Root, spec: &str) -> Option<Paint> {
    let parts: Vec<&str> = spec.split('\u{3}').collect();
    let stops = |from: usize| -> Vec<(f32, Color)> {
        parts[from..].chunks(2).filter_map(|c| Some((c.first()?.parse().ok()?, color(c.get(1)?)?))).collect()
    };
    let g = match parts[0] {
        "L" if parts.len() >= 5 => {
            let n = nums(&parts[1..5]);
            peniko::Gradient::new_linear((n[0], n[1]), (n[2], n[3])).with_stops(stops(5).as_slice())
        }
        "R" if parts.len() >= 7 => {
            let n = nums(&parts[1..7]);
            peniko::Gradient::new_two_point_radial((n[0], n[1]), n[2] as f32, (n[3], n[4]), n[5] as f32).with_stops(stops(7).as_slice())
        }
        "P" if parts.len() >= 2 => {
            let (img, _) = source_image(p, parts[1].parse().unwrap_or(0))?;
            let rep = parts.get(2).copied().unwrap_or("repeat");
            let ext = |on: bool| if on { peniko::Extend::Repeat } else { peniko::Extend::Pad };
            let (rx, ry) = (rep == "repeat" || rep == "repeat-x" || rep.is_empty(), rep == "repeat" || rep == "repeat-y" || rep.is_empty());
            return Some(Paint::Image(ImageBrush { image: img, sampler: ImageSampler { x_extend: ext(rx), y_extend: ext(ry), quality: ImageQuality::Medium, alpha: 1.0 } }));
        }
        _ => return color(spec).map(Paint::Solid),
    };
    Some(Paint::Gradient(g))
}

fn blend(op: &str) -> BlendMode {
    let c = |c| BlendMode::new(Mix::Normal, c);
    let m = |m| BlendMode::new(m, Compose::SrcOver);
    match op {
        "source-in" => c(Compose::SrcIn),
        "source-out" => c(Compose::SrcOut),
        "source-atop" => c(Compose::SrcAtop),
        "destination-over" => c(Compose::DestOver),
        "destination-in" => c(Compose::DestIn),
        "destination-out" => c(Compose::DestOut),
        "destination-atop" => c(Compose::DestAtop),
        "lighter" => c(Compose::Plus),
        "copy" => c(Compose::Copy),
        "xor" => c(Compose::Xor),
        "multiply" => m(Mix::Multiply),
        "screen" => m(Mix::Screen),
        "overlay" => m(Mix::Overlay),
        "darken" => m(Mix::Darken),
        "lighten" => m(Mix::Lighten),
        "color-dodge" => m(Mix::ColorDodge),
        "color-burn" => m(Mix::ColorBurn),
        "hard-light" => m(Mix::HardLight),
        "soft-light" => m(Mix::SoftLight),
        "difference" => m(Mix::Difference),
        "exclusion" => m(Mix::Exclusion),
        "hue" => m(Mix::Hue),
        "saturation" => m(Mix::Saturation),
        "color" => m(Mix::Color),
        "luminosity" => m(Mix::Luminosity),
        _ => BlendMode::default(),
    }
}

/// Append an arc (center, radius, angles, direction) to `path` in user space mapped by `t`.
fn arc(path: &mut BezPath, t: Affine, c: Point, rx: f64, ry: f64, rot: f64, a0: f64, a1: f64, ccw: bool) {
    use std::f64::consts::TAU;
    let mut sweep = a1 - a0;
    if !ccw {
        if sweep >= TAU {
            sweep = TAU;
        } else {
            sweep = sweep.rem_euclid(TAU);
            if sweep == 0.0 && a1 != a0 {
                sweep = TAU;
            }
        }
    } else if -sweep >= TAU {
        sweep = -TAU;
    } else {
        sweep = -((-sweep).rem_euclid(TAU));
        if sweep == 0.0 && a1 != a0 {
            sweep = -TAU;
        }
    }
    let a = vello::kurbo::Arc::new(c, (rx, ry), a0, sweep, rot);
    let start = t * a.path_elements(0.1).next().map_or(c, |e| match e {
        vello::kurbo::PathEl::MoveTo(p) => p,
        _ => c,
    });
    if path.elements().is_empty() {
        path.move_to(start);
    } else {
        path.line_to(start);
    }
    a.to_cubic_beziers(0.1, |p1, p2, p| path.curve_to(t * p1, t * p2, t * p));
}

fn last_point(path: &BezPath) -> Option<Point> {
    path.elements().last().and_then(|e| e.end_point())
}

fn ensure_start(path: &mut BezPath, p: Point) {
    if path.elements().is_empty() {
        path.move_to(p);
    }
}

/// Apply one command (fields split by U+0002) to canvas `c`.
fn command(p: *mut Root, c: &mut Canvas, cmd: &str) {
    let f: Vec<&str> = cmd.split('\u{2}').collect();
    let n = || nums(&f[1..]);
    let t = c.ctm;
    match f[0] {
        "bp" => c.path = BezPath::new(),
        "m" => {
            let v = n();
            c.path.move_to(t * Point::new(v[0], v[1]));
        }
        "l" => {
            let v = n();
            let pt = t * Point::new(v[0], v[1]);
            if c.path.elements().is_empty() { c.path.move_to(pt) } else { c.path.line_to(pt) }
        }
        "q" => {
            let v = n();
            ensure_start(&mut c.path, t * Point::new(v[0], v[1]));
            c.path.quad_to(t * Point::new(v[0], v[1]), t * Point::new(v[2], v[3]));
        }
        "c" => {
            let v = n();
            ensure_start(&mut c.path, t * Point::new(v[0], v[1]));
            c.path.curve_to(t * Point::new(v[0], v[1]), t * Point::new(v[2], v[3]), t * Point::new(v[4], v[5]));
        }
        "z" => {
            if !c.path.elements().is_empty() {
                c.path.close_path();
            }
        }
        "r" => {
            let v = n();
            let (x, y, w, h) = (v[0], v[1], v[2], v[3]);
            c.path.move_to(t * Point::new(x, y));
            c.path.line_to(t * Point::new(x + w, y));
            c.path.line_to(t * Point::new(x + w, y + h));
            c.path.line_to(t * Point::new(x, y + h));
            c.path.close_path();
            c.path.move_to(t * Point::new(x, y));
        }
        "rr" => {
            let v = n();
            let rr = vello::kurbo::RoundedRect::new(v[0], v[1], v[0] + v[2], v[1] + v[3], v[4].max(0.0));
            for el in rr.path_elements(0.1) {
                c.path.push(t * el);
            }
        }
        "a" => {
            let v = n();
            arc(&mut c.path, t, Point::new(v[0], v[1]), v[2], v[2], 0.0, v[3], v[4], v[5] != 0.0);
        }
        "e" => {
            let v = n();
            arc(&mut c.path, t, Point::new(v[0], v[1]), v[2], v[3], v[4], v[5], v[6], v[7] != 0.0);
        }
        "at" => {
            // arcTo(x1, y1, x2, y2, r): tangent arc from the current point (user space).
            let v = n();
            let inv = t.inverse();
            let p1 = Point::new(v[0], v[1]);
            let p2 = Point::new(v[2], v[3]);
            let r = v[4];
            let Some(p0) = last_point(&c.path).map(|d| inv * d) else {
                c.path.move_to(t * p1);
                return;
            };
            let (d0, d2) = (p0 - p1, p2 - p1);
            let cross = d0.x * d2.y - d0.y * d2.x;
            if r == 0.0 || cross.abs() < 1e-9 || d0.hypot() == 0.0 || d2.hypot() == 0.0 {
                c.path.line_to(t * p1);
                return;
            }
            let ang = (d0.dot(d2) / (d0.hypot() * d2.hypot())).clamp(-1.0, 1.0).acos();
            let dist = r / (ang / 2.0).tan();
            let t0 = p1 + d0.normalize() * dist;
            let t2 = p1 + d2.normalize() * dist;
            let bis = (d0.normalize() + d2.normalize()).normalize();
            let center = p1 + bis * (r / (ang / 2.0).sin());
            let a0 = (t0.y - center.y).atan2(t0.x - center.x);
            let a1 = (t2.y - center.y).atan2(t2.x - center.x);
            c.path.line_to(t * t0);
            arc(&mut c.path, t, center, r, r, 0.0, a0, a1, cross > 0.0);
        }
        "t" => {
            let v = n();
            c.ctm = Affine::new([v[0], v[1], v[2], v[3], v[4], v[5]]);
        }
        "fs" => {
            c.tainted |= pattern_tainted(p, f[1]);
            if let Some(pt) = paint(p, f[1]) {
                c.fill = pt;
            }
        }
        "ss" => {
            c.tainted |= pattern_tainted(p, f[1]);
            if let Some(pt) = paint(p, f[1]) {
                c.stroke_paint = pt;
            }
        }
        "lw" => {
            let w = n()[0];
            if w > 0.0 && w.is_finite() {
                c.line.width = w;
            }
        }
        "lc" => c.line.start_cap = match f[1] { "round" => Cap::Round, "square" => Cap::Square, _ => Cap::Butt },
        "lj" => c.line.join = match f[1] { "round" => Join::Round, "bevel" => Join::Bevel, _ => Join::Miter },
        "ml" => c.line.miter_limit = n()[0],
        "ld" => {
            let v = n();
            c.line.dash_offset = v[0];
            c.line.dash_pattern = v[1..].iter().copied().collect();
        }
        "ga" => c.alpha = (n()[0] as f32).clamp(0.0, 1.0),
        "gc" => c.blend = blend(f[1]),
        "is" => c.smooth = f[1] == "true",
        "font" => c.font = f[1].to_string(),
        "ta" => c.align = f[1].to_string(),
        "tb" => c.baseline = f[1].to_string(),
        "dir" => c.rtl = f[1] == "rtl",
        "sv" => c.saved.push(c.clips.len()),
        "rs" => {
            if let Some(k) = c.saved.pop() {
                c.clips.truncate(k);
            }
        }
        "cl" => {
            let mut clip = c.path.clone();
            if f.get(1) == Some(&"evenodd") {
                // ponytail: even-odd clips are approximated by non-zero (clip layers are non-zero here).
                clip = c.path.clone();
            }
            c.clips.push(clip);
        }
        "fi" => {
            let rule = if f.get(1) == Some(&"evenodd") { Fill::EvenOdd } else { Fill::NonZero };
            let (path, paint) = (c.path.clone(), c.fill.clone());
            c.record(Kind::Fill(path, rule), paint, Affine::IDENTITY);
        }
        "st" => {
            let mut stroke = c.line.clone();
            stroke.end_cap = stroke.start_cap;
            let path = t.inverse() * c.path.clone();
            let paint = c.stroke_paint.clone();
            c.record(Kind::Stroke(path, stroke), paint, t);
        }
        "fr" => {
            let v = n();
            let rect = Rect::new(v[0], v[1], v[0] + v[2], v[1] + v[3]).abs();
            let paint = c.fill.clone();
            c.record(Kind::Rect(rect), paint, t);
        }
        "sr" => {
            let v = n();
            let mut stroke = c.line.clone();
            stroke.end_cap = stroke.start_cap;
            let rect = Rect::new(v[0], v[1], v[0] + v[2], v[1] + v[3]);
            let paint = c.stroke_paint.clone();
            c.record(Kind::Stroke(rect.to_path(0.1), stroke), paint, t);
        }
        "cr" => {
            let v = n();
            let rect = Rect::new(v[0], v[1], v[0] + v[2], v[1] + v[3]).abs();
            let dev = (t * rect.to_path(0.1)).bounding_box();
            if c.clips.is_empty() && dev.contains_rect(c.full()) && t.as_coeffs()[1] == 0.0 && t.as_coeffs()[2] == 0.0 {
                // Clearing everything: drop pending work instead of compositing it.
                c.ops.clear();
                c.cost = 0;
                c.bits.edit().fill(0);
                c.fresh = true;
            } else {
                c.record(Kind::Clear(rect), Paint::Solid(palette::css::BLACK), t);
            }
        }
        "ft" | "stt" => {
            let v = nums(&f[2..]);
            let Some(tc) = text_ctx(p) else { return };
            let sh = shape(tc, &c.font, f[1], c.rtl);
            // maxWidth: squeeze horizontally (the spec allows a condensed font or scaling).
            let max_w = v.get(2).copied().filter(|m| *m >= 0.0 && *m < sh.width);
            if max_w == Some(0.0) {
                return;
            }
            let sx = max_w.map_or(1.0, |m| m / sh.width);
            let dx = -align_offset(&c.align, c.rtl, sh.width * sx);
            let dy = baseline_y(&c.baseline, &sh);
            let at = t * Affine::translate((v[0] + dx, v[1] + dy)) * Affine::scale_non_uniform(sx, 1.0);
            let stroke = (f[0] == "stt").then(|| c.line.clone());
            let paint = if stroke.is_some() { c.stroke_paint.clone() } else { c.fill.clone() };
            let ink = sh.bounded.then(|| Rect::new(sh.ink[0], sh.ink[1], sh.ink[2], sh.ink[3]));
            for (font, size, coords, glyphs) in sh.runs.iter().cloned() {
                c.record(Kind::Glyphs { font, size, coords, glyphs, stroke: stroke.clone(), ink }, paint.clone(), at);
            }
        }
        "di" => {
            // drawImage(node, sx, sy, sw, sh, dx, dy, dw, dh); negative sw = whole image.
            let v = nums(&f[1..]);
            let Some((img, _)) = source_image(p, v[0] as u64) else { return };
            c.tainted |= source_tainted(p, v[0] as u64);
            let (iw, ih) = (img.width as f64, img.height as f64);
            let (sx, sy, sw, sh) = if v[3] < 0.0 { (0.0, 0.0, iw, ih) } else { (v[1], v[2], v[3], v[4]) };
            let (dx, dy) = (v[5], v[6]);
            let (dw, dh) = if v[7] < 0.0 { (sw, sh) } else { (v[7], v[8]) };
            if sw == 0.0 || sh == 0.0 || iw == 0.0 {
                return;
            }
            let rect = Rect::new(dx, dy, dx + dw, dy + dh).abs();
            let map = Affine::translate((dx, dy)) * Affine::scale_non_uniform(dw / sw, dh / sh) * Affine::translate((-sx, -sy));
            c.record(Kind::Image(img, rect, map), Paint::Solid(palette::css::BLACK), t);
        }
        _ => {}
    }
}

/// The bitmap of <canvas> `node`, if it has a 2D context.
pub(crate) fn canvas_2d(p: *mut Root, node: u64) -> Option<(u32, u32, Blob<u8>)> {
    let c = super::peek(p)?.canvases.get_mut(&node)?;
    if !c.ops.is_empty() {
        raster(c);
    }
    Some((c.w, c.h, c.bits.blob()))
}

/// Whether the pixels `source_image` gives for `node` are another origin's.
pub(crate) fn source_tainted(p: *mut Root, node: u64) -> bool {
    match state(p).canvases.get(&node) {
        Some(c) => c.tainted,
        None => !crate::frames::image_readable(p, NodeId::from_u64(node)),
    }
}

/// The same for a fillStyle/strokeStyle string (`paint`): only a pattern can be.
fn pattern_tainted(p: *mut Root, spec: &str) -> bool {
    let mut parts = spec.split('\u{3}');
    parts.next() == Some("P") && parts.next().and_then(|n| n.parse().ok()).is_some_and(|n| source_image(p, n).is_some() && source_tainted(p, n))
}

/// Pixels of an <img> or <canvas> element as an image (straight alpha) and whether it is a
/// canvas.
fn source_image(p: *mut Root, node: u64) -> Option<(peniko::ImageData, bool)> {
    if let Some((w, h, blob)) = crate::gpu::canvas_pixels(p, node) {
        return Some((image_of(&blob, w, h), true));
    }
    let s = state(p);
    if let Some(c) = s.canvases.get_mut(&node) {
        if !c.ops.is_empty() {
            raster(c);
        }
        return Some((image_of(&c.bits.blob(), c.w, c.h), true));
    }
    let r = unsafe { &mut *p };
    let n = r.doc.get_node(NodeId::from_u64(node))?;
    let img = n.element_data()?.raster_image_data()?;
    // An image kept encoded is decoded at natural size into the cache outside the arena
    // (imagecodec.rs). Pending ops may hold that blob until the next raster; on_freeze rasters
    // every canvas before a hibernate, so no arena data points at it in a snapshot.
    // Not queued to the decode workers: a draw that finds no pixels draws nothing for good.
    let (blob, w, h, _) = crate::imagecodec::decoding_now(|| img.pixels(0))?;
    Some((image_of(&blob, w, h), false))
}

fn image_of(blob: &Blob<u8>, w: u32, h: u32) -> peniko::ImageData {
    peniko::ImageData { data: blob.clone(), format: ImageFormat::Rgba8, alpha_type: ImageAlphaType::Alpha, width: w, height: h }
}

/// `op` as a draw of the CPU fast path (canvas_blit.rs), if it can be one.
fn direct(op: &Op) -> Option<Draw<'_>> {
    if !op.clips.is_empty() {
        return None;
    }
    match &op.kind {
        Kind::Clear(rect) => device_area(op.transform, *rect).map(Draw::Clear),
        Kind::Rect(rect) if op.blend == BlendMode::default() && upright(op.transform) => {
            let Paint::Solid(color) = &op.paint else { return None };
            let r = op.transform.transform_rect_bbox(*rect);
            let r = [r.x0, r.y0, r.x1, r.y1];
            r.iter().all(|v| v.abs() < 1e9).then(|| Draw::Fill(r, color.multiply_alpha(op.alpha).to_rgba8().to_u8_array()))
        }
        Kind::Image(img, rect, map) if op.blend == BlendMode::default() && img.format == ImageFormat::Rgba8 && img.alpha_type == ImageAlphaType::Alpha => {
            let at = Place { smooth: op.smooth, ..place(op.transform, *map, *rect, img.width, img.height)? };
            Some(Draw::Image { src: img.data.data(), size: (img.width, img.height), at, alpha: (op.alpha * 255.0).round() as u8 })
        }
        _ => None,
    }
}

fn upright(t: Affine) -> bool {
    let t = t.as_coeffs();
    t[1] == 0.0 && t[2] == 0.0
}

/// Whether nothing drawn before `op` can be seen after it.
fn hides_all(op: &Op, full: Rect, opaque: &mut (u64, bool)) -> bool {
    if op.blend != BlendMode::default() || op.alpha < 1.0 || !op.clips.is_empty() || !upright(op.transform) {
        return false;
    }
    let covers = |r: &Rect| op.transform.transform_rect_bbox(*r).contains_rect(full);
    match &op.kind {
        Kind::Rect(r) => matches!(&op.paint, Paint::Solid(c) if c.components[3] >= 1.0) && covers(r),
        // Drawn from inside the image (`place`), so all of `r` is painted.
        Kind::Image(img, r, map) => covers(r) && place(op.transform, *map, *r, img.width, img.height).is_some() && {
            if opaque.0 != img.data.id() {
                *opaque = (img.data.id(), img.data.data().chunks_exact(4).all(|p| p[3] == 255));
            }
            opaque.1
        },
        _ => false,
    }
}

/// The pixels `op` can touch: whole ones, on the canvas.
fn extent(op: &Op, full: Rect) -> Rect {
    // A miter join reaches miter_limit half widths out, a square cap sqrt(2).
    let reach = |s: &Stroke| s.width / 2.0 * s.miter_limit.max(std::f64::consts::SQRT_2);
    let b = match &op.kind {
        Kind::Fill(path, _) => path.bounding_box(),
        Kind::Stroke(path, s) => path.bounding_box().inflate(reach(s), reach(s)),
        Kind::Image(_, rect, _) | Kind::Rect(rect) | Kind::Clear(rect) => *rect,
        Kind::Glyphs { ink: Some(ink), stroke, .. } => {
            let r = stroke.as_ref().map_or(0.0, reach);
            ink.inflate(r, r)
        }
        Kind::Glyphs { .. } => return full,
    };
    let b = op.transform.transform_rect_bbox(b).inflate(1.0, 1.0).expand().intersect(full);
    if b.is_finite() { b } else { full }
}

/// The box of the layer `op` is composited through, None if it can be drawn straight in: a
/// source-over draw only needs its alpha in the paint. A layer costs its box in blending, so
/// it covers what the draw touches; the modes that also change the canvas outside the draw
/// (HTML: source-in, source-out, destination-in, destination-atop, copy) need all of it.
fn layer_box(op: &Op, full: Rect) -> Option<Rect> {
    if op.blend == BlendMode::default() {
        return None;
    }
    if !matches!(op.blend.compose, Compose::SrcOver | Compose::SrcAtop | Compose::DestOver | Compose::DestOut | Compose::Plus | Compose::Xor) {
        return Some(full);
    }
    Some(extent(op, full)) // whole pixels: the layer's own edge never antialiases the draw
}

/// Renderers between rasters: they keep outlines of glyphs and their buffers. System heap.
static RENDERERS: Mutex<Vec<VelloCpuImageRenderer>> = Mutex::new(Vec::new());

/// Work (pixels, about) worth a thread of its own.
const BAND: f64 = 200_000.0;

/// Rasterize pending ops into the bitmap: only the box they touch, in bands on several threads
/// when that is much.
fn raster(c: &mut Canvas) {
    c.cost = 0;
    let (w, h) = (c.w, c.h);
    let full = c.full();
    let mut ops = std::mem::take(&mut c.ops);
    // Leading tile draws, clears and plain rectangles are done directly; vello only gets what
    // is left.
    let plain = ops.iter().position(|op| direct(op).is_none()).unwrap_or(ops.len());
    if plain > 0 {
        let px = c.bits.edit();
        arena::outside(|| {
            let draws: Vec<Draw> = ops[..plain].iter().filter_map(direct).collect();
            canvas_blit::run(px, (w, h), &draws);
        });
        // The ops' own data is arena memory: dropped here, inside.
        ops.drain(..plain);
        c.fresh = true;
    }
    if ops.is_empty() {
        return;
    }
    let px = c.bits.edit();
    arena::outside(|| {
        let boxes: Vec<Rect> = ops.iter().map(|op| layer_box(op, full).unwrap_or_else(|| extent(op, full))).collect();
        let Some(area) = boxes.iter().copied().filter(|b| b.area() > 0.0).reduce(|a, b| a.union(b)) else { return };
        // On vello's tile grid, so that a box or band edge changes no coverage.
        let (x0, y0) = (area.x0 as usize / 16 * 16, area.y0 as usize / 16 * 16);
        let (x1, y1) = ((area.x1 as usize).next_multiple_of(16).min(w as usize), (area.y1 as usize).next_multiple_of(16).min(h as usize));
        let work = boxes.iter().map(|b| b.area() + 2000.0).sum::<f64>() + area.area();
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
        let bands = ((work / BAND) as usize).clamp(1, threads);
        let rows = (y1 - y0).div_ceil(bands).next_multiple_of(16);
        let stride = w as usize * 4;
        let (ops, boxes) = (&ops[..], &boxes[..]);
        std::thread::scope(|s| {
            let mut parts = px[y0 * stride..y1 * stride].chunks_mut(rows * stride).enumerate();
            let first = parts.next();
            for (i, part) in parts {
                s.spawn(move || raster_band(ops, boxes, (x0, y0 + i * rows), x1 - x0, part, stride));
            }
            if let Some((_, part)) = first {
                raster_band(ops, boxes, (x0, y0), x1 - x0, part, stride);
            }
        });
    });
    drop(ops);
    c.fresh = true;
}

/// The part of `ops` that lands on `w` pixels from `at.0` of the canvas rows in `px`, which start
/// at row `at.1`. `boxes`: what each op touches.
fn raster_band(ops: &[Op], boxes: &[Rect], at: (usize, usize), w: usize, px: &mut [u8], stride: usize) {
    let h = px.len() / stride;
    let mut prev = Vec::with_capacity(w * h * 4);
    px.chunks_exact(stride).for_each(|r| prev.extend_from_slice(&r[at.0 * 4..(at.0 + w) * 4]));
    let prev = image_of(&Blob::new(Arc::new(prev)), w as u32, h as u32);
    let here = Rect::new(at.0 as f64, at.1 as f64, (at.0 + w) as f64, (at.1 + h) as f64);
    let to = Affine::translate((-here.x0, -here.y0));
    let pooled = RENDERERS.lock().unwrap_or_else(|e| e.into_inner()).pop();
    let mut r = pooled.unwrap_or_else(|| VelloCpuImageRenderer::new(w as u32, h as u32));
    r.resize(w as u32, h as u32);
    let mut out = vec![0u8; w * h * 4];
    r.render(
        |s| {
            s.draw_image(ImageBrush { image: &prev, sampler: ImageSampler::default() }, Affine::IDENTITY);
            let mut clips: &[BezPath] = &[];
            for (op, area) in ops.iter().zip(boxes) {
                if area.intersect(here).area() <= 0.0 {
                    continue;
                }
                // Draws under the same clip share it.
                if op.clips != clips {
                    clips.iter().for_each(|_| s.pop_layer());
                    clips = &op.clips;
                    for clip in clips {
                        s.push_clip_layer(Fill::NonZero, to, clip);
                    }
                }
                draw(s, op, to, area);
            }
            clips.iter().for_each(|_| s.pop_layer());
        },
        &mut out,
    );
    // Its image conversions are of this canvas only.
    r.clear_image_cache();
    RENDERERS.lock().unwrap_or_else(|e| e.into_inner()).push(r);
    for (d, s) in px.chunks_exact_mut(stride).zip(out.chunks_exact(w * 4)) {
        unpremultiply(&mut d[at.0 * 4..(at.0 + w) * 4], s);
    }
}

/// Draw `op` moved by `to`; `area`: its `layer_box`, if it has one.
fn draw(s: &mut impl PaintScene, op: &Op, to: Affine, area: &Rect) {
    let layered = op.blend != BlendMode::default();
    if layered {
        s.push_layer(Fill::NonZero, op.blend, op.alpha, to, area, None, None);
    }
    let alpha = if layered { 1.0 } else { op.alpha };
    let faded;
    let paint = if alpha < 1.0 {
        faded = match &op.paint {
            Paint::Solid(c) => Paint::Solid(c.multiply_alpha(alpha)),
            Paint::Gradient(g) => Paint::Gradient(g.clone().multiply_alpha(alpha)),
            Paint::Image(i) => Paint::Image(i.clone().multiply_alpha(alpha)),
            other => other.clone(), // paint() makes no others
        };
        &faded
    } else {
        &op.paint
    };
    // Device-space paths carry identity; user-space shapes the CTM.
    let brush_t = (op.transform == Affine::IDENTITY).then_some(op.paint_transform);
    let t = to * op.transform;
    match &op.kind {
        Kind::Fill(path, rule) => s.fill(*rule, t, paint, brush_t, path, AntiAliasing::Enabled),
        Kind::Rect(rect) => s.fill(Fill::NonZero, t, paint, brush_t, rect, AntiAliasing::Enabled),
        Kind::Stroke(path, stroke) => s.stroke(stroke, t, paint, None, path, AntiAliasing::Enabled),
        Kind::Clear(rect) => {
            s.push_layer(Fill::NonZero, BlendMode::new(Mix::Normal, Compose::DestOut), 1.0, t, rect, None, None);
            s.fill(Fill::NonZero, t, Paint::Solid(palette::css::BLACK).as_ref(), None, rect, AntiAliasing::Enabled);
            s.pop_layer();
        }
        Kind::Image(img, rect, map) => {
            let quality = if op.smooth { ImageQuality::Medium } else { ImageQuality::Low };
            // Only the drawn part, so that what is next to it in the image does not bleed in.
            // ponytail: copied for each draw and band; cache it if a sprite game shows it.
            let r = map.inverse().transform_rect_bbox(*rect);
            let from = canvas_blit::part([r.x0, r.y0, r.x1, r.y1], img.width, img.height);
            let (w, h) = (from[2] - from[0], from[3] - from[1]);
            let cut;
            let (img, map) = if op.smooth && (w, h) != (img.width as usize, img.height as usize) {
                let px: Vec<u8> = (from[1]..from[3]).flat_map(|y| &img.data.data()[(y * img.width as usize + from[0]) * 4..][..w * 4]).copied().collect();
                cut = peniko::ImageData { data: Blob::new(Arc::new(px)), width: w as u32, height: h as u32, ..img.clone() };
                (&cut, *map * Affine::translate((from[0] as f64, from[1] as f64)))
            } else {
                (img, *map)
            };
            let brush = ImageBrush { image: img, sampler: ImageSampler { alpha, quality, ..Default::default() } };
            s.fill(Fill::NonZero, t, brush, Some(map), rect, AntiAliasing::Enabled);
        }
        Kind::Glyphs { font, size, coords, glyphs, stroke, .. } => {
            let style: vello::peniko::StyleRef = match stroke {
                Some(st) => st.into(),
                None => Fill::NonZero.into(),
            };
            s.draw_glyphs(font, *size, GlyphPixelSnap::None, coords, Default::default(), style, paint, 1.0, t, None, glyphs.iter().copied(), AntiAliasing::Enabled);
        }
    }
    if layered {
        s.pop_layer();
    }
}

fn unpremultiply(dst: &mut [u8], src: &[u8]) {
    for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
        let a = s[3] as u32;
        d.copy_from_slice(s);
        // Opaque pixels (nearly all of a map or a chart) are the same premultiplied or not.
        if a != 0 && a != 255 {
            for i in 0..3 {
                d[i] = ((s[i] as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
}
/// Bytes of a canvas's bitmap.
pub(super) fn bytes(c: &Canvas) -> usize {
    c.bits.px.len() + c.bits.spare.as_ref().map_or(0, |s| s.len())
}

/// Before a snapshot: memory only the next edit would use.
pub(super) fn on_freeze(p: *mut Root) {
    let Some(s) = super::peek(p) else { return };
    s.canvases.values_mut().for_each(|c| c.bits.spare = None);
}

/// A canvas element script can no longer reach (its weak reflector was collected,
/// bindings/sm.rs): free its state and bitmap, in WebState and on the element.
pub(super) fn drop_canvas(p: *mut Root, node: u64) {
    let Some(s) = super::peek(p) else { return };
    if s.canvases.remove(&node).is_none() {
        return;
    }
    let r = unsafe { &mut *p };
    if let Some(el) = r.doc.get_node_mut(NodeId::from_u64(node)).and_then(|n| n.element_data_mut()) {
        if matches!(el.special_data, SpecialElementData::Image(_)) {
            el.special_data = SpecialElementData::None;
        }
    }
}

/// Rasterize every canvas with pending ops and hand fresh bitmaps to their elements.
/// Returns true if any element image changed.
pub(super) fn raster_dirty(p: *mut Root) -> bool {
    let Some(s) = super::peek(p) else { return false };
    let r = unsafe { &mut *p };
    let mut changed = false;
    for (&id, c) in s.canvases.iter_mut() {
        if !c.ops.is_empty() {
            raster(c);
        }
        if !c.fresh && c.bits.spare.is_some() {
            // Not animated any more.
            c.bits.still = c.bits.still.saturating_add(1);
            if c.bits.still > 120 {
                c.bits.spare = None;
            }
        }
        if c.fresh {
            c.fresh = false;
            changed = true;
            if let Some(el) = r.doc.get_node_mut(NodeId::from_u64(id)).and_then(|n| n.element_data_mut()) {
                el.special_data = SpecialElementData::Image(Box::new(DomImage::Raster(RasterImageData { width: c.w, height: c.h, data: c.bits.blob(), encoded: None })));
            }
        }
    }
    changed
}

fn canvas<'a>(p: *mut Root, node: u64, w: u32, h: u32) -> &'a mut Canvas {
    let (w, h) = (w.clamp(1, MAX_SIDE), h.clamp(1, MAX_SIDE));
    let s = state(p);
    let c = s.canvases.entry(node).or_insert_with(|| Canvas::new(w, h));
    if (c.w, c.h) != (w, h) {
        *c = Canvas::new(w, h);
    }
    // SAFETY: WebState lives as long as the arena.
    unsafe { &mut *(c as *mut Canvas) }
}

/// The rows of a `size` rectangle at `at` that lie on a `canvas`-sized bitmap: (byte offset in
/// the rectangle, byte offset in the bitmap, bytes). Both are RGBA.
fn rows(at: (i64, i64), size: (i64, i64), canvas: (u32, u32)) -> impl Iterator<Item = (usize, usize, usize)> {
    let (cw, ch) = (canvas.0 as i64, canvas.1 as i64);
    let (x0, x1) = ((-at.0).clamp(0, size.0), (cw - at.0).clamp(0, size.0));
    let (y0, y1) = ((-at.1).clamp(0, size.1), (ch - at.1).clamp(0, size.1));
    let n = ((x1 - x0).max(0) * 4) as usize;
    (y0..y1).filter(move |_| n > 0).map(move |j| (((j * size.0 + x0) * 4) as usize, (((at.1 + j) * cw + at.0 + x0) * 4) as usize, n))
}

pub(super) fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    let node = arg(0).num() as u64;
    let size = || (arg(1).num().max(0.0) as u32, arg(2).num().max(0.0) as u32);
    match op {
        320 => {
            let (w, h) = size();
            let c = canvas(p, node, w, h);
            for cmd in arg(3).str().split('\u{1}').filter(|s| !s.is_empty()) {
                command(p, c, cmd);
            }
            Ret::Undef
        }
        321 => {
            let (w, h) = size();
            let c = canvas(p, node, w, h);
            if c.tainted {
                return Ret::Null; // canvas.js: SecurityError
            }
            if !c.ops.is_empty() {
                raster(c);
            }
            let (x, y, rw, rh) = (arg(3).num() as i64, arg(4).num() as i64, arg(5).num().max(0.0) as i64, arg(6).num().max(0.0) as i64);
            let data = &c.bits.px;
            let mut out = vec![0u8; (rw * rh * 4) as usize];
            for (d, s, n) in rows((x, y), (rw, rh), (c.w, c.h)) {
                out[d..d + n].copy_from_slice(&data[s..s + n]);
            }
            Ret::Bytes(out)
        }
        322 => {
            // putImageData(node, w, h, dx, dy, iw, ih, data): replaces pixels, no compositing.
            let (w, h) = size();
            let c = canvas(p, node, w, h);
            if !c.ops.is_empty() {
                raster(c);
            }
            let (dx, dy, iw, ih) = (arg(3).num() as i64, arg(4).num() as i64, arg(5).num().max(0.0) as i64, arg(6).num().max(0.0) as i64);
            let src = arg(7).bytes();
            if (src.len() as i64) < iw.saturating_mul(ih).saturating_mul(4) {
                return Ret::Undef; // a detached buffer
            }
            let size = (c.w, c.h);
            let px = c.bits.edit();
            for (s, d, n) in rows((dx, dy), (iw, ih), size) {
                px[d..d + n].copy_from_slice(&src[s..s + n]);
            }
            c.fresh = true;
            Ret::Undef
        }
        323 => {
            if let Some((w, h, data)) = crate::gpu::canvas_pixels(p, node) {
                return Ret::Str(arena::outside(|| png_data_url(w, h, data.data())));
            }
            let (w, h) = size();
            let c = canvas(p, node, w, h);
            if c.tainted {
                return Ret::Null; // canvas.js: SecurityError
            }
            if !c.ops.is_empty() {
                raster(c);
            }
            let (cw, ch, data) = (c.w, c.h, c.bits.blob());
            Ret::Str(arena::outside(|| png_data_url(cw, ch, data.data())))
        }
        324 => {
            // measureText(font, text, textAlign, textBaseline, direction)
            let Some(t) = text_ctx(p) else { return Ret::List(vec![arg(1).str().chars().count() as f64 * 6.0; 12]) };
            let rtl = arg(4).str() == "rtl";
            let sh = shape(t, arg(0).str(), arg(1).str(), rtl);
            Ret::List(metrics(&sh, arg(2).str(), arg(3).str(), rtl))
        }
        325 => {
            let (w, h) = size();
            let c = canvas(p, node, w, h);
            *c = Canvas::new(c.w, c.h);
            Ret::Undef
        }
        326 => {
            let (w, h) = size();
            let c = canvas(p, node, w, h);
            let pt = Point::new(arg(3).num(), arg(4).num());
            let wn = c.path.winding(pt);
            Ret::Bool(if arg(5).str() == "evenodd" { wn % 2 != 0 } else { wn != 0 })
        }
        327 => canvas_color(arg(0).str()).map_or(Ret::Null, Ret::Str),
        _ => Ret::Throw(format!("unknown canvas op {op}")),
    }
}

/// A color as fillStyle gives it back: the functions of CSS Color 4 keep their form.
fn canvas_color(s: &str) -> Option<String> {
    let name = s.trim_start().split('(').next().unwrap_or("").to_ascii_lowercase();
    if ["color", "lab", "lch", "oklab", "oklch"].contains(&name.as_str()) {
        return peniko::color::parse_color(s.trim()).ok().map(|c| c.to_string());
    }
    color(s).map(color_text)
}

/// The others (HTML "serialization of a color").
fn color_text(c: Color) -> String {
    let [r, g, b, a] = c.to_rgba8().to_u8_array();
    if a == 255 {
        return format!("#{r:02x}{g:02x}{b:02x}");
    }
    // Two decimals if they name the same byte, else three (CSS Color 4).
    let v = a as f64 / 255.0;
    let two = (v * 100.0).round() / 100.0;
    let v = if (two * 255.0).round() as u8 == a { two } else { (v * 1000.0).round() / 1000.0 };
    format!("rgba({r}, {g}, {b}, {v})")
}

#[test]
fn colors_as_text() {
    let t = |s: &str| color(s).map(color_text);
    assert_eq!(t("#0F0").as_deref(), Some("#00ff00"));
    assert_eq!(t("rgba(1, 2, 3, 0.5)").as_deref(), Some("rgba(1, 2, 3, 0.5)"));
    assert_eq!(t("transparent").as_deref(), Some("rgba(0, 0, 0, 0)"));
    assert_eq!(t("no color"), None);
    for (from, to) in [("color(srgb 1 0 1 / 1)", "color(srgb 1 0 1)"), ("color(srgb none -1 2 / 3)", "color(srgb none -1 2)"), ("lab(29% 39 20)", "lab(29 39 20)"), ("rgb(300 none 400)", "#ff00ff")] {
        assert_eq!(canvas_color(from).as_deref(), Some(to));
    }
}

fn png_data_url(w: u32, h: u32, rgba: &[u8]) -> String {
    use base64::Engine;
    let mut png_bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png_bytes, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        match enc.write_header() {
            Ok(mut wr) => {
                if wr.write_image_data(rgba).is_err() {
                    return "data:,".into();
                }
            }
            Err(_) => return "data:,".into(),
        }
    }
    format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png_bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_clip_to_the_bitmap() {
        // A 4x3 rectangle at (-1, 1) of a 2x2 bitmap: its pixels 1..3 of row 0 land on row 1.
        assert_eq!(rows((-1, 1), (4, 3), (2, 2)).collect::<Vec<_>>(), [(4, 8, 8)]);
        assert_eq!(rows((0, 0), (2, 2), (2, 2)).count(), 2);
        for at in [(2, 0), (-4, 0), (0, 2), (0, -3), (i32::MAX as i64, 0), (i32::MIN as i64, 0)] {
            assert_eq!(rows(at, (4, 3), (2, 2)).count(), 0, "{at:?}");
        }
    }

    /// 16x16 bitmap: a blue ground, then `f`'s draws.
    fn drawn(f: impl Fn(&mut Canvas)) -> Vec<u8> {
        let mut c = Canvas::new(16, 16);
        c.fill = Paint::Solid(Color::from_rgb8(0, 0, 200));
        let paint = c.fill.clone();
        c.record(Kind::Fill(c.full().to_path(0.1), Fill::NonZero), paint, Affine::IDENTITY);
        f(&mut c);
        raster(&mut c);
        c.bits.px.to_vec()
    }

    /// More than vello_cpu can hold at once is drawn in several rasters, in order.
    #[test]
    fn endless_draws_are_bounded() {
        let px = drawn(|c| {
            for i in 0..MAX_OPS * 2 + 3 {
                c.record(Kind::Fill(Rect::new(2.0, 2.0, 6.0, 6.0).to_path(0.1), Fill::NonZero), Paint::Solid(Color::from_rgb8((i % 251) as u8, 0, 0)), Affine::IDENTITY);
                assert!(c.ops.len() < MAX_OPS && c.cost <= MAX_COST);
            }
        });
        assert_eq!(px[(3 * 16 + 3) * 4..][..4], [((MAX_OPS * 2 + 2) % 251) as u8, 0, 0, 255]);
    }

    /// What a full, opaque draw hides is not drawn; anything less keeps it.
    #[test]
    fn hidden_draws_are_dropped() {
        let ops = |f: &dyn Fn(&mut Canvas)| {
            let mut c = Canvas::new(16, 16);
            c.record(Kind::Rect(Rect::new(1.0, 1.0, 5.0, 5.0)), Paint::Solid(Color::BLACK), Affine::IDENTITY);
            f(&mut c);
            c.ops.len()
        };
        let image = |alpha: u8| image_of(&Blob::new(Arc::new([1, 2, 3, alpha].repeat(64))), 8, 8);
        let full = Rect::new(0.0, 0.0, 16.0, 16.0);
        let draw = |c: &mut Canvas, a: u8| c.record(Kind::Image(image(a), full, Affine::scale(2.0)), Paint::Solid(Color::BLACK), Affine::IDENTITY);
        assert_eq!(ops(&|c| c.record(Kind::Rect(full), Paint::Solid(Color::WHITE), Affine::IDENTITY)), 1);
        assert_eq!(ops(&|c| c.record(Kind::Rect(full), Paint::Solid(Color::WHITE.with_alpha(0.9)), Affine::IDENTITY)), 2);
        assert_eq!(ops(&|c| c.record(Kind::Rect(full), Paint::Solid(Color::WHITE), Affine::translate((0.5, 0.0)))), 2);
        assert_eq!((ops(&|c| draw(c, 255)), ops(&|c| draw(c, 254))), (1, 2));
        assert_eq!(ops(&|c| { c.alpha = 0.5; draw(c, 255) }), 2);
        assert_eq!(ops(&|c| { c.blend = blend("multiply"); draw(c, 255) }), 2);
    }

    /// The pool, the box and the bands change nothing: a big canvas against the same draws in
    /// one piece.
    #[test]
    fn bands_match_one_piece() {
        let (w, h) = (700u32, 500u32);
        let mut c = Canvas::new(w, h);
        c.record(Kind::Rect(c.full()), Paint::Solid(Color::from_rgb8(9, 60, 120)), Affine::IDENTITY);
        raster(&mut c);
        let ground = c.bits.px.to_vec();
        for i in 0..300 {
            let at = Point::new(20.0 + (i * 37 % 600) as f64, 30.0 + (i * 53 % 420) as f64 + 0.3);
            c.blend = blend(if i % 7 == 0 { "multiply" } else { "source-over" });
            c.record(Kind::Fill(vello::kurbo::Circle::new(at, 31.7).to_path(0.1), Fill::NonZero), Paint::Solid(Color::from_rgba8(i as u8, 90, 200, 150)), Affine::IDENTITY);
        }
        let full = c.full();
        let (ops, boxes) = (&c.ops, vec![full; c.ops.len()]);
        let mut want = ground;
        raster_band(ops, &boxes, (0, 0), w as usize, &mut want, w as usize * 4);
        raster(&mut c);
        let far = c.bits.px.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max();
        assert!(far <= Some(2), "{far:?}");
    }

    /// `layer_box` and folded alphas change the cost, never the pixels: every composite mode
    /// under globalAlpha against the same draw through a layer over the whole canvas.
    #[test]
    fn cheap_layers_match_full_ones() {
        let modes = ["source-over", "source-in", "source-out", "source-atop", "destination-over", "destination-in", "destination-out", "destination-atop", "lighter", "copy", "xor", "multiply", "screen", "overlay", "hue"];
        for mode in modes {
            for alpha in [1.0f32, 0.4] {
                let red = Paint::Solid(Color::from_rgba8(200, 40, 0, 180));
                let shape = Rect::new(3.5, 4.25, 9.75, 11.0).to_path(0.1);
                let got = drawn(|c| {
                    (c.alpha, c.blend) = (alpha, blend(mode));
                    c.record(Kind::Fill(shape.clone(), Fill::NonZero), red.clone(), Affine::IDENTITY);
                });
                let ground = drawn(|_| ());
                let full = Rect::new(0.0, 0.0, 16.0, 16.0);
                let want = anyrender::render_to_buffer::<VelloCpuImageRenderer, _>(
                    |s| {
                        s.draw_image(ImageBrush { image: &image_of(&Blob::new(Arc::new(ground.clone())), 16, 16), sampler: ImageSampler::default() }, Affine::IDENTITY);
                        s.push_layer(Fill::NonZero, blend(mode), alpha, Affine::IDENTITY, &full, None, None);
                        s.fill(Fill::NonZero, Affine::IDENTITY, &red, None, &shape, AntiAliasing::Enabled);
                        s.pop_layer();
                    },
                    16,
                    16,
                );
                for (i, (g, w)) in got.chunks_exact(4).zip(want.chunks_exact(4)).enumerate() {
                    // `got` has straight alpha, `want` is premultiplied.
                    let near = (0..4).all(|k| { let g = if k < 3 { g[k] as u32 * g[3] as u32 / 255 } else { g[3] as u32 }; g.abs_diff(w[k] as u32) <= 3 });
                    assert!(near, "{mode} alpha {alpha} pixel {i}: {g:?} {w:?}");
                }
            }
        }
    }
}
