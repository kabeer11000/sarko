//! CPU fast path for axis-aligned `drawImage`, `clearRect` and plain `fillRect` (a map's tiles): straight-alpha
//! source-over with bilinear sampling, row by row, on the canvas bitmap. Running a map's tiles
//! through vello cost 36 ms per frame on a 2304x1536 canvas.
//!
//! ponytail: a tile-sized draw with fractional edges snaps them to whole pixels (no
//! anti-aliased border, and an unscaled one is not resampled); small draws stay exact.

use vello::kurbo::{Affine, Rect};

/// Draws of at least this many device pixels may be snapped to whole pixels.
const TILE: f64 = 16384.0;

/// Where an image lands: image pixel (u, v) covers device (e + a*u, f + d*v).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    pub a: f64,
    pub d: f64,
    pub e: f64,
    pub f: f64,
    /// Device pixels written: x0, y0, x1, y1.
    pub area: [i64; 4],
    /// Image pixels drawn, x0, y0, x1, y1: those next to them (another sprite) do not bleed in.
    pub from: [usize; 4],
    /// imageSmoothingEnabled
    pub smooth: bool,
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-4
}

/// The device pixels of `rect` under `transform`, if it stays an upright rectangle that needs
/// no anti-aliasing (or is large enough to snap).
pub fn device_area(transform: Affine, rect: Rect) -> Option<[i64; 4]> {
    let t = transform.as_coeffs();
    if !(near(t[1], 0.0) && near(t[2], 0.0)) {
        return None;
    }
    let dev = transform.transform_rect_bbox(rect);
    let v = [dev.x0, dev.y0, dev.x1, dev.y1];
    if v.iter().any(|v| !(v.abs() < 1e9)) || (dev.area() < TILE && dev.area() != 0.0 && v.iter().any(|v| !near(*v, v.round()))) {
        return None;
    }
    Some(v.map(|v| (v + 0.5).floor() as i64))
}

/// The blit equivalent of filling `rect` (user space) under `transform` with an `iw` x `ih`
/// image placed by `map` (image to user space). None when it rotates, flips, needs
/// anti-aliased edges or reaches outside the image.
pub fn place(transform: Affine, map: Affine, rect: Rect, iw: u32, ih: u32) -> Option<Place> {
    if rect.area() == 0.0 {
        return Some(Place { a: 1.0, d: 1.0, e: 0.0, f: 0.0, area: [0; 4], from: [0, 0, 1, 1], smooth: true });
    }
    let area = device_area(transform, rect)?;
    let [mut a, b, c, mut d, mut e, mut f] = (transform * map).as_coeffs();
    if !(near(b, 0.0) && near(c, 0.0) && a > 1e-3 && d > 1e-3 && e.abs() < 1e9 && f.abs() < 1e9) {
        return None;
    }
    let dev = transform.transform_rect_bbox(rect);
    let inside = |lo: f64, hi: f64, n: u32| lo > -1e-3 && hi < n as f64 + 1e-3;
    if !inside((dev.x0 - e) / a, (dev.x1 - e) / a, iw) || !inside((dev.y0 - f) / d, (dev.y1 - f) / d, ih) {
        return None;
    }
    let from = part([(dev.x0 - e) / a, (dev.y0 - f) / d, (dev.x1 - e) / a, (dev.y1 - f) / d], iw, ih);
    if near(a, 1.0) && near(d, 1.0) {
        (a, d) = (1.0, 1.0);
        if dev.area() >= TILE || (near(e, e.round()) && near(f, f.round())) {
            (e, f) = ((e + 0.5).floor(), (f + 0.5).floor());
        }
    }
    Some(Place { a, d, e, f, area, from, smooth: true })
}

/// The whole pixels of an `iw` x `ih` image that the rectangle `r` (x0, y0, x1, y1) touches.
pub fn part(r: [f64; 4], iw: u32, ih: u32) -> [usize; 4] {
    let lo = |v: f64, n: u32| ((v + 1e-3).floor().max(0.0) as usize).min(n.max(1) as usize - 1);
    let hi = |v: f64, n: u32, lo: usize| ((v - 1e-3).ceil().max(0.0) as usize).clamp(lo + 1, n.max(1) as usize);
    let (x0, y0) = (lo(r[0], iw), lo(r[1], ih));
    [x0, y0, hi(r[2], iw, x0), hi(r[3], ih, y0)]
}

/// One fast-path op, resolved to pixels.
pub enum Draw<'a> {
    Image { src: &'a [u8], size: (u32, u32), at: Place, alpha: u8 },
    Clear([i64; 4]),
    /// Device rectangle x0, y0, x1, y1 in one color (straight alpha), its edges antialiased.
    Fill([f64; 4], [u8; 4]),
}

/// The whole pixels `r` touches.
fn touched(r: &[f64; 4]) -> [i64; 4] {
    [r[0].floor() as i64, r[1].floor() as i64, r[2].ceil() as i64, r[3].ceil() as i64]
}

/// Full redraws of a big canvas are split into row bands, one thread each.
const PARALLEL_PIXELS: i64 = 1 << 20;

/// Run `draws` in order on a `w` x `h` bitmap. Call outside the tab arena: threads are spawned.
pub fn run(dst: &mut [u8], (w, h): (u32, u32), draws: &[Draw]) {
    let pixels: i64 = draws.iter().map(|d| {
        let a = match d { Draw::Image { at, .. } => at.area, Draw::Clear(a) => *a, Draw::Fill(r, _) => touched(r) };
        (a[2].min(w as i64) - a[0].max(0)).max(0) * (a[3].min(h as i64) - a[1].max(0)).max(0)
    }).sum();
    let threads = if pixels < PARALLEL_PIXELS { 1 } else { std::thread::available_parallelism().map_or(1, |n| n.get().min(8)) };
    let rows = (h as usize).div_ceil(threads).max(1);
    let band = |top: usize, dst: &mut [u8]| {
        for d in draws {
            match d {
                Draw::Image { src, size, at, alpha } => blit(dst, w, top, src, *size, *at, *alpha),
                Draw::Clear(area) => clear(dst, w, top, *area),
                Draw::Fill(r, color) => fill(dst, w, top, r, *color),
            }
        }
    };
    if threads == 1 {
        return band(0, dst);
    }
    let band = &band;
    std::thread::scope(|s| {
        for (i, chunk) in dst.chunks_mut(rows * w as usize * 4).enumerate() {
            s.spawn(move || band(i * rows, chunk));
        }
    });
}

/// `area` limited to the bitmap rows `dst` holds, which start at row `top`.
fn clip(area: [i64; 4], w: u32, top: usize, dst: usize) -> Option<[usize; 4]> {
    let (x0, y0) = (area[0].max(0), area[1].max(top as i64));
    let (x1, y1) = (area[2].min(w as i64), area[3].min((top + dst / (w as usize * 4)) as i64));
    (x0 < x1 && y0 < y1).then_some([x0 as usize, y0 as usize, x1 as usize, y1 as usize])
}

/// `clearRect`: transparent black over `area`.
fn clear(dst: &mut [u8], w: u32, top: usize, area: [i64; 4]) {
    let Some([x0, y0, x1, y1]) = clip(area, w, top, dst.len()) else { return };
    for y in y0..y1 {
        let row = (y - top) * w as usize;
        dst[(row + x0) * 4..(row + x1) * 4].fill(0);
    }
}

/// `fillRect`, source-over: an edge pixel gets the part of it that is covered.
fn fill(dst: &mut [u8], w: u32, top: usize, r: &[f64; 4], color: [u8; 4]) {
    let Some([x0, y0, x1, y1]) = clip(touched(r), w, top, dst.len()) else { return };
    let part = |i: usize, lo: f64, hi: f64| ((i as f64 + 1.0).min(hi) - (i as f64).max(lo)).clamp(0.0, 1.0);
    let (first, last) = (part(x0, r[0], r[2]), part(x1 - 1, r[0], r[2]));
    // Pixels in between are covered from side to side.
    let (a, b) = (x0 + (first < 1.0) as usize, x1 - (last < 1.0 && x1 - x0 > 1) as usize);
    for y in y0..y1 {
        let rows = part(y, r[1], r[3]);
        let row = &mut dst[(y - top) * w as usize * 4..][..w as usize * 4];
        let share = |cols: f64| (cols * rows * 255.0).round() as u8;
        if a > x0 {
            over(&mut row[x0 * 4..x0 * 4 + 4], color, share(first));
        }
        if b < x1 {
            over(&mut row[b * 4..b * 4 + 4], color, share(last));
        }
        let mid = &mut row[a * 4..b.max(a) * 4];
        let sa = (color[3] as u32 * share(1.0) as u32 + 127) / 255;
        if sa == 255 {
            mid.chunks_exact_mut(4).for_each(|d| d.copy_from_slice(&color));
        } else if sa > 0 {
            for d in mid.chunks_exact_mut(4) {
                over(d, color, share(1.0));
            }
        }
    }
}

/// Draw `src` (`sw` x `sh`) onto `dst` (rows of `w` pixels from row `top`) as `at` says,
/// scaled by `alpha`.
fn blit(dst: &mut [u8], w: u32, top: usize, src: &[u8], (sw, sh): (u32, u32), at: Place, alpha: u8) {
    let Some([x0, y0, x1, y1]) = clip(at.area, w, top, dst.len()) else { return };
    let (dw, sw, sh) = (w as usize, sw as usize, sh as usize);
    let len = (x1 - x0) * 4;
    // Whole-pixel copy.
    let (ox, oy) = (at.e as i64, at.f as i64);
    if at.a == 1.0 && at.d == 1.0 && at.e.fract() == 0.0 && at.f.fract() == 0.0 && x0 as i64 >= ox && y0 as i64 >= oy && x1 as i64 <= ox + sw as i64 && y1 as i64 <= oy + sh as i64 {
        for y in y0..y1 {
            let s = ((y as i64 - oy) as usize * sw + (x0 as i64 - ox) as usize) * 4;
            let d = ((y - top) * dw + x0) * 4;
            let (d, s) = (&mut dst[d..d + len], &src[s..s + len]);
            if alpha == 255 && s.chunks_exact(4).all(|p| p[3] == 255) {
                d.copy_from_slice(s);
                continue;
            }
            for (d, s) in d.chunks_exact_mut(4).zip(s.chunks_exact(4)) {
                over(d, [s[0], s[1], s[2], s[3]], alpha);
            }
        }
        return;
    }
    // Bilinear: sample positions per column, then one horizontal pass per source row (kept
    // while upscaling reuses it) and one vertical blend per device row.
    let sample = |dev: usize, scale: f64, origin: f64, first: usize, end: usize| {
        let u = (dev as f64 + 0.5 - origin) / scale;
        if !at.smooth {
            let i = (u.max(0.0) as usize).clamp(first, end - 1);
            return (i, i, 0);
        }
        let u = (u - 0.5).clamp(first as f64, (end - 1) as f64);
        let i = u as usize;
        (i, (i + 1).min(end - 1), ((u - i as f64) * 256.0) as u32)
    };
    let cols: Vec<_> = (x0..x1).map(|x| sample(x, at.a, at.e, at.from[0], at.from[2])).collect();
    let mut rows = [Row::new(cols.len()), Row::new(cols.len())];
    for y in y0..y1 {
        let (j0, j1, wy) = sample(y, at.d, at.f, at.from[1], at.from[3]);
        // Source rows j0 and j0 + 1 live in slots of their parity, so stepping down reuses one.
        for j in [j0, j1] {
            rows[j & 1].load(src, sw, j, &cols);
        }
        let (above, below) = (&rows[j0 & 1], &rows[j1 & 1]);
        let d = ((y - top) * dw + x0) * 4;
        let out = dst[d..d + len].chunks_exact_mut(4);
        let px = above.px.iter().zip(&below.px);
        if alpha == 255 && above.opaque && below.opaque {
            for (d, (&p, &q)) in out.zip(px) {
                d.copy_from_slice(&lerp(p, q, wy).to_le_bytes());
            }
        } else {
            for (d, (&p, &q)) in out.zip(px) {
                let mut s = lerp(p, q, wy).to_le_bytes();
                if s[3] != 0 && s[3] != 255 {
                    for i in 0..3 {
                        s[i] = ((s[i] as u32 * 255 + s[3] as u32 / 2) / s[3] as u32).min(255) as u8;
                    }
                }
                over(d, s, alpha);
            }
        }
    }
}

/// One source row resampled to the device columns, premultiplied.
struct Row {
    j: usize,
    px: Vec<u32>,
    opaque: bool,
}

impl Row {
    fn new(n: usize) -> Row {
        Row { j: usize::MAX, px: vec![0; n], opaque: true }
    }

    fn load(&mut self, src: &[u8], sw: usize, j: usize, cols: &[(usize, usize, u32)]) {
        if self.j == j {
            return;
        }
        self.j = j;
        let row = &src[j * sw * 4..(j + 1) * sw * 4];
        self.opaque = row.chunks_exact(4).all(|p| p[3] == 255);
        let read = |i: usize| {
            let p = &row[i * 4..i * 4 + 4];
            let a = p[3] as u32;
            if a == 255 {
                return u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
            }
            let m = |c: u8| ((c as u32 * a + 127) / 255) as u8;
            u32::from_le_bytes([m(p[0]), m(p[1]), m(p[2]), p[3]])
        };
        for (out, &(i0, i1, w)) in self.px.iter_mut().zip(cols) {
            *out = lerp(read(i0), read(i1), w);
        }
    }
}

/// Four bytes at once: `p` to `q` by `w`/256.
fn lerp(p: u32, q: u32, w: u32) -> u32 {
    const M: u32 = 0x00ff_00ff;
    let lo = ((p & M) * (256 - w) + (q & M) * w + 0x0080_0080) >> 8;
    let hi = ((p >> 8) & M) * (256 - w) + ((q >> 8) & M) * w + 0x0080_0080;
    (lo & M) | (hi & !M)
}

fn over(d: &mut [u8], s: [u8; 4], alpha: u8) {
    let sa = (s[3] as u32 * alpha as u32 + 127) / 255;
    if sa == 255 {
        d.copy_from_slice(&s);
    } else if d[3] == 255 {
        // Onto an opaque pixel, the usual case: no division by the resulting alpha.
        for i in 0..3 {
            d[i] = ((s[i] as u32 * sa + d[i] as u32 * (255 - sa) + 127) / 255) as u8;
        }
    } else if sa != 0 {
        let da = (d[3] as u32 * (255 - sa) + 127) / 255;
        let a = sa + da;
        for i in 0..3 {
            d[i] = ((s[i] as u32 * sa + d[i] as u32 * da + a / 2) / a) as u8;
        }
        d[3] = a as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(a: f64, e: f64, area: [i64; 4]) -> Place {
        Place { a, d: a, e, f: 0.0, area, from: [0, 0, 2, 2], smooth: true }
    }

    #[test]
    fn banded_run_matches_one_band() {
        // Big enough to be split across threads; a scaled, offset draw crosses every band seam.
        let src: Vec<u8> = (0..256 * 256).flat_map(|i| [(i % 251) as u8, (i / 256) as u8, 7, 255]).collect();
        let (w, h) = (1280u32, 1024u32);
        let place = Place { a: 5.0, d: 4.0, e: -3.0, f: -1.0, area: [0, 0, 1277, 1023], from: [0, 0, 256, 256], smooth: true };
        let draws = [Draw::Image { src: &src, size: (256, 256), at: place, alpha: 200 }, Draw::Clear([10, 500, 20, 800])];
        let mut banded = vec![9u8; (w * h * 4) as usize];
        let mut single = banded.clone();
        run(&mut banded, (w, h), &draws);
        blit(&mut single, w, 0, &src, (256, 256), place, 200);
        clear(&mut single, w, 0, [10, 500, 20, 800]);
        assert!(banded == single);
    }

    #[test]
    fn fills_cover_edges_in_part() {
        let mut dst = [0, 0, 0, 255].repeat(4 * 3);
        let red = |dst: &[u8], x: usize, y: usize| dst[(y * 4 + x) * 4];
        run(&mut dst, (4, 3), &[Draw::Fill([0.5, 1.0, 2.25, 2.5], [255, 0, 0, 255])]);
        assert_eq!([0, 1, 2, 3].map(|x| red(&dst, x, 1)), [128, 255, 64, 0]);
        assert_eq!([0, 1, 2, 3].map(|x| red(&dst, x, 2)), [64, 128, 32, 0]);
        assert_eq!([0, 1, 2, 3].map(|x| red(&dst, x, 0)), [0; 4]);
        // Inside one pixel, off the bitmap, and half transparent onto nothing.
        run(&mut dst, (4, 3), &[Draw::Fill([3.25, 0.0, 3.5, 1.0], [255, 0, 0, 255]), Draw::Fill([-9.0, -9.0, 0.0, 99.0], [255; 4])]);
        assert_eq!((red(&dst, 3, 0), red(&dst, 0, 1)), (64, 128));
        let mut dst = vec![0; 4];
        run(&mut dst, (1, 1), &[Draw::Fill([0.0, 0.0, 1.0, 1.0], [9, 8, 7, 128])]);
        assert_eq!(dst, [9, 8, 7, 128]);
    }

    #[test]
    fn blit_copies_clips_scales_and_blends() {
        let src = [10, 20, 30, 255, 40, 50, 60, 255, 200, 0, 0, 128, 0, 0, 0, 0];
        let mut dst = vec![0u8; 2 * 2 * 4];
        dst[8..12].copy_from_slice(&[0, 0, 200, 255]);
        // 2x2 image at (-1, 0): only its right column lands, the rest is clipped.
        blit(&mut dst, 2, 0, &src, (2, 2), at(1.0, -1.0, [-1, 0, 1, 2]), 255);
        assert_eq!(dst[0..4], [40, 50, 60, 255]);
        assert_eq!(dst[4..8], [0, 0, 0, 0]);
        assert_eq!(dst[8..12], [0, 0, 200, 255]);
        blit(&mut dst, 2, 0, &src, (2, 2), at(1.0, 0.0, [0, 0, 2, 2]), 255);
        assert_eq!(dst[8..12], [100, 0, 100, 255]);
        clear(&mut dst, 2, 0, [1, 0, 9, 9]);
        assert_eq!((&dst[4..8], dst[3]), (&[0u8; 4][..], 255));

        // A 2x1 black/white image stretched to four pixels: clamped ends, blends between.
        let src = [0, 0, 0, 255, 255, 255, 255, 255];
        let mut dst = vec![0u8; 4 * 4];
        blit(&mut dst, 4, 0, &src, (2, 1), Place { from: [0, 0, 2, 1], ..at(2.0, 0.0, [0, 0, 4, 1]) }, 255);
        assert_eq!(dst.chunks(4).map(|p| (p[0], p[3])).collect::<Vec<_>>(), [(0, 255), (64, 255), (191, 255), (255, 255)]);

        // Its left half only, and without smoothing.
        blit(&mut dst, 4, 0, &src, (2, 1), Place { from: [0, 0, 1, 1], ..at(4.0, 0.0, [0, 0, 4, 1]) }, 255);
        assert!(dst.chunks(4).all(|p| p == [0, 0, 0, 255]));
        blit(&mut dst, 4, 0, &src, (2, 1), Place { smooth: false, from: [0, 0, 2, 1], ..at(2.0, 0.0, [0, 0, 4, 1]) }, 255);
        assert_eq!(dst.chunks(4).map(|p| p[0]).collect::<Vec<_>>(), [0, 0, 255, 255]);

        let r = Rect::new(5.0, 6.0, 7.0, 8.0);
        let map = Affine::translate((5.0, 6.0));
        assert_eq!(place(Affine::IDENTITY, map, r, 2, 2).map(|p| p.area), Some([5, 6, 7, 8]));
        assert_eq!(place(Affine::translate((0.5, 0.0)), map, r, 2, 2), None);
        assert_eq!(place(Affine::rotate(1.0), map, r, 2, 2), None);
        assert_eq!(place(Affine::IDENTITY, map, r, 1, 2), None);
        let tile = Rect::new(0.0, 0.0, 384.0, 384.0);
        let area = |x| place(Affine::translate((x, -1.5)), Affine::IDENTITY, tile, 384, 384).map(|p| p.area);
        assert_eq!(area(-0.5), Some([0, -1, 384, 383]));
        assert_eq!(area(383.5), Some([384, -1, 768, 383]));
    }
}
