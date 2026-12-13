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
//! Cost: one CPU raster of the filtered region per frame (nothing is cached: painting keeps no
//! state across frames). Pages without filters pay nothing.

use anyrender::ImageRenderer;
use anyrender_vello_cpu::{VelloCpuImageRenderer, VelloCpuScenePainter};
use blitz_dom::util::ToColorColor as _;
use kurbo::{Affine, Rect};
use peniko::{Blob, ImageAlphaType, ImageBrush, ImageData, ImageFormat, ImageQuality};
use style::color::AbsoluteColor;

pub(crate) use style::computed_values::filter::single_value::T as StyloFilter;

/// Largest offscreen side in pixels; bigger regions are clipped (very large filtered elements
/// are clipped to the viewport plus the filter margin anyway).
const MAX_SIDE: u32 = 4096;

/// One filter function in device pixels.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Op {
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

/// An image brush over a premultiplied RGBA8 pixmap.
pub(crate) fn brush(px: Vec<u8>, w: u32, h: u32) -> ImageBrush {
    ImageBrush::new(ImageData {
        data: Blob::from(px),
        format: ImageFormat::Rgba8,
        alpha_type: ImageAlphaType::AlphaPremultiplied,
        width: w,
        height: h,
    })
    .with_quality(ImageQuality::Low)
}

/// Runs the filter chain on a premultiplied RGBA8 pixmap in place. `clamp_edges` extends the
/// edge pixels outwards for blurs (backdrop filters) instead of treating outside as transparent.
pub(crate) fn apply(px: &mut [u8], w: usize, h: usize, ops: &[Op], clamp_edges: bool) {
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
    let (mut padded, mut tmp) = (Vec::new(), Vec::new());
    // Rows are blurred in place (contiguous); columns as rows of the transposed image.
    let mut img: Vec<[f32; N]> = px.chunks_exact(N).map(|p| std::array::from_fn(|c| p[c] as f32)).collect();
    let mut t = vec![[0.0f32; N]; img.len()];
    for row in img.chunks_exact_mut(w) {
        kernel.run(row, &mut padded, &mut tmp, clamp_edges);
    }
    transpose(&img, &mut t, w, h);
    for col in t.chunks_exact_mut(h) {
        kernel.run(col, &mut padded, &mut tmp, clamp_edges);
    }
    transpose(&t, &mut img, h, w);
    for (p, v) in px.chunks_exact_mut(N).zip(&img) {
        for c in 0..N {
            p[c] = (v[c] + 0.5).clamp(0.0, 255.0) as u8;
        }
    }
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
enum Kernel {
    Exact(Vec<f32>),
    Boxes([(usize, usize); 3]),
}

fn add<const N: usize>(a: [f32; N], b: [f32; N]) -> [f32; N] {
    std::array::from_fn(|c| a[c] + b[c])
}

impl Kernel {
    fn new(s: f32) -> Kernel {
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
    fn shadow_goes_under_and_offsets() {
        let (w, h) = (10, 10);
        let mut px = vec![0u8; w * h * 4];
        px[(2 * w + 2) * 4..][..4].copy_from_slice(&[255, 0, 0, 255]);
        shadow(&mut px, w, h, 3.0, 4.0, 0.0, [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(&px[(2 * w + 2) * 4..][..4], &[255, 0, 0, 255]);
        assert_eq!(&px[(6 * w + 5) * 4..][..4], &[0, 0, 0, 255]);
    }
}
