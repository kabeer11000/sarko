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

use super::{latin1, state, unlatin1};
use crate::arena;
use crate::engine::Root;
use crate::js::{Arg, Ret};
use anyrender::{AntiAliasing, Glyph, GlyphPixelSnap, Paint, PaintScene};
use anyrender_vello_cpu::VelloCpuImageRenderer;
use blitz_dom::node::{ImageData as DomImage, RasterImageData, SpecialElementData};
use blitz_dom::NodeId;
use std::sync::{Arc, Mutex};
use vello::kurbo::{Affine, BezPath, Cap, Join, Point, Rect, Shape, Stroke};
use vello::peniko::{self, color::palette, BlendMode, Blob, Color, Compose, Fill, FontData, ImageAlphaType, ImageBrush, ImageFormat, ImageQuality, ImageSampler, Mix};

/// Largest canvas side we rasterize (vello_cpu takes u16 sizes).
const MAX_SIDE: u32 = 8192;

enum Kind {
    Fill(BezPath, Fill),
    Stroke(BezPath, Stroke),
    Clear(Rect),
    /// Image drawn into `rect` (user space) with `map` from image to user space.
    Image(peniko::ImageData, Rect, Affine),
    Glyphs { font: FontData, size: f32, coords: Vec<i16>, glyphs: Vec<Glyph>, stroke: Option<Stroke> },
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
}

pub struct Canvas {
    w: u32,
    h: u32,
    /// Straight-alpha RGBA, shared with the element's raster image.
    blob: Blob<u8>,
    ops: Vec<Op>,
    path: BezPath,
    ctm: Affine,
    fill: Paint,
    stroke_paint: Paint,
    line: Stroke,
    alpha: f32,
    blend: BlendMode,
    clips: Vec<BezPath>,
    saved: Vec<usize>,
    font: String,
    align: String,
    baseline: String,
    /// Bitmap changed since it was handed to the element.
    fresh: bool,
}

fn blank(w: u32, h: u32) -> Blob<u8> {
    Blob::new(Arc::new(vec![0u8; (w * h * 4) as usize]))
}

impl Canvas {
    fn new(w: u32, h: u32) -> Canvas {
        Canvas {
            w,
            h,
            blob: blank(w, h),
            ops: Vec::new(),
            path: BezPath::new(),
            ctm: Affine::IDENTITY,
            fill: Paint::Solid(palette::css::BLACK),
            stroke_paint: Paint::Solid(palette::css::BLACK),
            line: Stroke::new(1.0),
            alpha: 1.0,
            blend: BlendMode::default(),
            clips: Vec::new(),
            saved: Vec::new(),
            font: "10px sans-serif".into(),
            align: "start".into(),
            baseline: "alphabetic".into(),
            fresh: true,
        }
    }

    fn record(&mut self, kind: Kind, paint: Paint, transform: Affine) {
        self.ops.push(Op { kind, paint, transform, paint_transform: self.ctm, alpha: self.alpha, blend: self.blend, clips: self.clips.clone() });
    }

    fn full(&self) -> Rect {
        Rect::new(0.0, 0.0, self.w as f64, self.h as f64)
    }
}

/// Text shaping state of a tab (font context over the pinned pack, built on first use).
pub struct Text {
    fonts: parley::FontContext,
    layout: parley::LayoutContext<()>,
}

/// The pinned font pack (process-global, set by `frame`).
static FILES: Mutex<Option<crate::engine::Files>> = Mutex::new(None);

pub(super) fn set_files(files: &crate::engine::Files) {
    arena::outside(|| {
        if let Ok(mut f) = FILES.lock() {
            if f.is_none() {
                *f = Some(files.clone());
            }
        }
    });
}

fn text_ctx(p: *mut Root) -> Option<&'static mut Text> {
    let s = state(p);
    if s.text.is_none() {
        let files = arena::outside(|| FILES.lock().ok().and_then(|f| f.clone()))?;
        s.text = Some(Text { fonts: crate::common::pack_font_ctx(&files), layout: parley::LayoutContext::new() });
        arena::outside(|| drop(files));
    }
    // SAFETY: WebState outlives this call (arena lifetime); no other borrow is live.
    s.text.as_mut().map(|t| unsafe { &mut *(t as *mut Text) })
}

/// Parsed CSS font shorthand: (italic, weight, px size, family list).
fn parse_font(font: &str) -> (bool, f32, f32, String) {
    let (mut italic, mut weight, mut size) = (false, 400.0, 10.0);
    let mut family = String::from("sans-serif");
    let toks: Vec<&str> = font.split_whitespace().collect();
    for (i, t) in toks.iter().enumerate() {
        let lt = t.to_ascii_lowercase();
        match lt.as_str() {
            "italic" | "oblique" => italic = true,
            "bold" | "bolder" => weight = 700.0,
            "lighter" => weight = 300.0,
            "normal" | "small-caps" => {}
            _ if lt.chars().all(|c| c.is_ascii_digit()) && lt.len() == 3 => weight = lt.parse().unwrap_or(400.0),
            _ if lt.chars().next().is_some_and(|c| c.is_ascii_digit() || c == '.') => {
                let s = lt.split('/').next().unwrap_or("");
                let num: String = s.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
                let v: f32 = num.parse().unwrap_or(10.0);
                size = match &s[num.len()..] {
                    "pt" => v * 4.0 / 3.0,
                    "em" | "rem" => v * 16.0,
                    "%" => v * 0.16,
                    _ => v,
                };
                let rest = toks[i + 1..].join(" ");
                if !rest.trim().is_empty() {
                    family = rest;
                }
                break;
            }
            _ => {}
        }
    }
    (italic, weight, size, family)
}

/// Shape `text` with the canvas font: (glyph runs, width, ascent, descent).
type Runs = Vec<(FontData, f32, Vec<i16>, Vec<Glyph>)>;
fn shape(t: &mut Text, font: &str, text: &str) -> (Runs, f32, f32, f32) {
    use parley::style::{FontFamily, FontStyle, FontWeight, StyleProperty};
    let (italic, weight, size, family) = parse_font(font);
    let mut b = t.layout.ranged_builder(&mut t.fonts, text, 1.0, true);
    b.push_default(StyleProperty::FontSize(size));
    b.push_default(StyleProperty::FontFamily(FontFamily::Source(family.into())));
    b.push_default(StyleProperty::FontWeight(FontWeight::new(weight)));
    if italic {
        b.push_default(StyleProperty::FontStyle(FontStyle::Italic));
    }
    let mut layout = b.build(text);
    layout.break_all_lines(None);
    let mut runs = Vec::new();
    if let Some(line) = layout.lines().next() {
        let baseline = line.metrics().baseline;
        for item in line.items() {
            if let parley::PositionedLayoutItem::GlyphRun(gr) = item {
                let run = gr.run();
                let glyphs = gr.positioned_glyphs().map(|g| Glyph { id: g.id as u32, x: g.x, y: g.y - baseline }).collect();
                runs.push((run.font().clone(), run.font_size(), run.normalized_coords().iter().map(|c| c.to_bits()).collect(), glyphs));
            }
        }
    }
    let (ascent, descent) = layout.root_span_metrics().map_or((size * 0.8, size * 0.2), |m| (m.ascent, m.descent));
    (runs, layout.width(), ascent, descent)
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
            if let Some(pt) = paint(p, f[1]) {
                c.fill = pt;
            }
        }
        "ss" => {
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
        "font" => c.font = f[1].to_string(),
        "ta" => c.align = f[1].to_string(),
        "tb" => c.baseline = f[1].to_string(),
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
            c.record(Kind::Fill(rect.to_path(0.1), Fill::NonZero), paint, t);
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
                c.blob = blank(c.w, c.h);
                c.fresh = true;
            } else {
                c.record(Kind::Clear(rect), Paint::Solid(palette::css::BLACK), t);
            }
        }
        "ft" | "stt" => {
            let v = nums(&f[2..]);
            let Some(tc) = text_ctx(p) else { return };
            let (runs, width, ascent, descent) = shape(tc, &c.font, f[1]);
            let max_w = v.get(2).copied().filter(|m| *m > 0.0 && (*m as f32) < width);
            let sx = max_w.map_or(1.0, |m| m / width as f64);
            let w = width as f64 * sx;
            let dx = match c.align.as_str() {
                "center" => -w / 2.0,
                "right" | "end" => -w,
                _ => 0.0,
            };
            let (a, d) = (ascent as f64, descent as f64);
            let dy = match c.baseline.as_str() {
                "top" | "hanging" => a,
                "middle" => (a - d) / 2.0,
                "bottom" | "ideographic" => -d,
                _ => 0.0,
            };
            let at = t * Affine::translate((v[0] + dx, v[1] + dy)) * Affine::scale_non_uniform(sx, 1.0);
            let stroke = (f[0] == "stt").then(|| c.line.clone());
            let paint = if stroke.is_some() { c.stroke_paint.clone() } else { c.fill.clone() };
            for (font, size, coords, glyphs) in runs {
                c.record(Kind::Glyphs { font, size, coords, glyphs, stroke: stroke.clone() }, paint.clone(), at);
            }
        }
        "di" => {
            // drawImage(node, sx, sy, sw, sh, dx, dy, dw, dh); negative sw = whole image.
            let v = nums(&f[1..]);
            let Some((img, _)) = source_image(p, v[0] as u64) else { return };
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

/// Pixels of an <img> or <canvas> element as an image (straight alpha) and whether it is a
/// canvas.
fn source_image(p: *mut Root, node: u64) -> Option<(peniko::ImageData, bool)> {
    let s = state(p);
    if let Some(c) = s.canvases.get_mut(&node) {
        if !c.ops.is_empty() {
            raster(c);
        }
        return Some((image_of(&c.blob, c.w, c.h), true));
    }
    let r = unsafe { &mut *p };
    let n = r.doc.get_node(NodeId::from_u64(node))?;
    let img = n.element_data()?.raster_image_data()?;
    Some((image_of(&img.data, img.width, img.height), false))
}

fn image_of(blob: &Blob<u8>, w: u32, h: u32) -> peniko::ImageData {
    peniko::ImageData { data: blob.clone(), format: ImageFormat::Rgba8, alpha_type: ImageAlphaType::Alpha, width: w, height: h }
}

/// Rasterize pending ops over the current bitmap (outside the arena), then store the result
/// as the new bitmap (inside).
fn raster(c: &mut Canvas) {
    let (w, h) = (c.w, c.h);
    let full = c.full();
    let prev = image_of(&c.blob, w, h);
    let ops = std::mem::take(&mut c.ops);
    let out = arena::outside(|| {
        anyrender::render_to_buffer::<VelloCpuImageRenderer, _>(
            |s| {
                s.draw_image(ImageBrush { image: &prev, sampler: ImageSampler::default() }, Affine::IDENTITY);
                for op in &ops {
                    for clip in &op.clips {
                        s.push_clip_layer(Fill::NonZero, Affine::IDENTITY, clip);
                    }
                    let layer = op.alpha < 1.0 || op.blend != BlendMode::default();
                    if layer {
                        s.push_layer(Fill::NonZero, op.blend, op.alpha, Affine::IDENTITY, &full, None, None);
                    }
                    let pt = Some(op.paint_transform);
                    match &op.kind {
                        Kind::Fill(path, rule) => {
                            // Device-space paths carry identity; user-space shapes the CTM.
                            let brush_t = if op.transform == Affine::IDENTITY { pt } else { None };
                            s.fill(*rule, op.transform, &op.paint, brush_t, path, AntiAliasing::Enabled);
                        }
                        Kind::Stroke(path, stroke) => s.stroke(stroke, op.transform, &op.paint, None, path, AntiAliasing::Enabled),
                        Kind::Clear(rect) => {
                            s.push_layer(Fill::NonZero, BlendMode::new(Mix::Normal, Compose::DestOut), 1.0, op.transform, rect, None, None);
                            s.fill(Fill::NonZero, op.transform, Paint::Solid(palette::css::BLACK).as_ref(), None, rect, AntiAliasing::Enabled);
                            s.pop_layer();
                        }
                        Kind::Image(img, rect, map) => {
                            let brush = ImageBrush { image: img, sampler: ImageSampler::default() };
                            s.fill(Fill::NonZero, op.transform, brush, Some(*map), rect, AntiAliasing::Enabled);
                        }
                        Kind::Glyphs { font, size, coords, glyphs, stroke } => {
                            let style: vello::peniko::StyleRef = match stroke {
                                Some(st) => st.into(),
                                None => Fill::NonZero.into(),
                            };
                            s.draw_glyphs(font, *size, GlyphPixelSnap::None, coords, Default::default(), style, &op.paint, 1.0, op.transform, None, glyphs.iter().copied(), AntiAliasing::Enabled);
                        }
                    }
                    if layer {
                        s.pop_layer();
                    }
                    for _ in &op.clips {
                        s.pop_layer();
                    }
                }
            },
            w,
            h,
        )
    });
    // Back inside the arena: unpremultiply into a fresh arena buffer.
    let mut px = vec![0u8; out.len()];
    for (d, s) in px.chunks_exact_mut(4).zip(out.chunks_exact(4)) {
        let a = s[3] as u32;
        if a == 0 {
            continue;
        }
        for i in 0..3 {
            d[i] = ((s[i] as u32 * 255 + a / 2) / a).min(255) as u8;
        }
        d[3] = s[3];
    }
    arena::outside(|| drop(out));
    drop(ops);
    c.blob = Blob::new(Arc::new(px));
    c.fresh = true;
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
        if c.fresh {
            c.fresh = false;
            changed = true;
            if let Some(el) = r.doc.get_node_mut(NodeId::from_u64(id)).and_then(|n| n.element_data_mut()) {
                el.special_data = SpecialElementData::Image(Box::new(DomImage::Raster(RasterImageData { width: c.w, height: c.h, data: c.blob.clone() })));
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
            if !c.ops.is_empty() {
                raster(c);
            }
            let (x, y, rw, rh) = (arg(3).num() as i64, arg(4).num() as i64, arg(5).num().max(0.0) as i64, arg(6).num().max(0.0) as i64);
            let data = c.blob.data();
            let mut out = vec![0u8; (rw * rh * 4) as usize];
            for j in 0..rh {
                let sy = y + j;
                if sy < 0 || sy >= c.h as i64 {
                    continue;
                }
                for i in 0..rw {
                    let sx = x + i;
                    if sx < 0 || sx >= c.w as i64 {
                        continue;
                    }
                    let (s, d) = (((sy * c.w as i64 + sx) * 4) as usize, ((j * rw + i) * 4) as usize);
                    out[d..d + 4].copy_from_slice(&data[s..s + 4]);
                }
            }
            Ret::Str(latin1(&out))
        }
        322 => {
            // putImageData(node, w, h, dx, dy, iw, ih, data): replaces pixels, no compositing.
            let (w, h) = size();
            let c = canvas(p, node, w, h);
            if !c.ops.is_empty() {
                raster(c);
            }
            let (dx, dy, iw, ih) = (arg(3).num() as i64, arg(4).num() as i64, arg(5).num().max(0.0) as i64, arg(6).num().max(0.0) as i64);
            let src = unlatin1(arg(7).str());
            let mut px = c.blob.data().to_vec();
            for j in 0..ih {
                let ty = dy + j;
                if ty < 0 || ty >= c.h as i64 {
                    continue;
                }
                for i in 0..iw {
                    let tx = dx + i;
                    let s = ((j * iw + i) * 4) as usize;
                    if tx < 0 || tx >= c.w as i64 || s + 4 > src.len() {
                        continue;
                    }
                    let d = ((ty * c.w as i64 + tx) * 4) as usize;
                    px[d..d + 4].copy_from_slice(&src[s..s + 4]);
                }
            }
            c.blob = Blob::new(Arc::new(px));
            c.fresh = true;
            Ret::Undef
        }
        323 => {
            let (w, h) = size();
            let c = canvas(p, node, w, h);
            if !c.ops.is_empty() {
                raster(c);
            }
            let (cw, ch, data) = (c.w, c.h, c.blob.clone());
            Ret::Str(arena::outside(|| png_data_url(cw, ch, data.data())))
        }
        324 => {
            let Some(t) = text_ctx(p) else { return Ret::List(vec![arg(1).str().chars().count() as f64 * 6.0, 8.0, 2.0]) };
            let (_, w, a, d) = shape(t, arg(0).str(), arg(1).str());
            Ret::List(vec![w as f64, a as f64, d as f64])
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
        _ => Ret::Throw(format!("unknown canvas op {op}")),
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

#[test]
fn fonts_parse() {
    assert_eq!(parse_font("bold 16px Arial"), (false, 700.0, 16.0, "Arial".into()));
    assert_eq!(parse_font("italic 12pt serif").2, 16.0);
    assert_eq!(parse_font("10px sans-serif").3, "sans-serif");
}
