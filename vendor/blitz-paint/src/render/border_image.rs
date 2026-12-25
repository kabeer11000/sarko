//! sarko patch: `border-image` (css-backgrounds-3 section 6). The source is cut in nine by
//! `border-image-slice` and each piece is mapped onto the matching piece of the border image
//! area, stretched or tiled. Partial tiles are drawn by filling only part of the source piece,
//! so no clip layers are needed.

use super::{ElementCx, to_image_quality, to_peniko_image};
use crate::gradient::to_peniko_gradient;
use anyrender::{AntiAliasing, PaintScene};
use blitz_dom::CopyStyleGetters;
use blitz_dom::node::{ImageData, Status};
use kurbo::{Affine, Rect};
use peniko::{Blob, Extend, Fill};
use style::values::computed::{CSSPixelLength, NumberOrPercentage};
use style::values::generics::border::GenericBorderImageSideWidth as SideWidth;
use style::values::generics::image::GenericImage;
use style::values::generics::length::GenericLengthOrNumber as LengthOrNumber;
use style::values::specified::border::BorderImageRepeatKeyword as Repeat;

/// Most tiles along one edge (a tiny tile on a huge box).
const MAX_TILES: usize = 1000;

/// One tile along an axis: destination start and length, and the fraction of the source piece
/// it shows (start, length).
type Tile = (f64, f64, f64, f64);

/// The tiles covering `start .. start + len`, with tiles of natural length `tile`.
fn tiles(mode: Repeat, start: f64, len: f64, tile: f64) -> Vec<Tile> {
    if !(len > 0.0 && tile > 0.0) {
        return Vec::new();
    }
    match mode {
        Repeat::Stretch => vec![(start, len, 0.0, 1.0)],
        Repeat::Round => {
            let n = ((len / tile).round().max(1.0) as usize).min(MAX_TILES);
            let t = len / n as f64;
            (0..n).map(|i| (start + i as f64 * t, t, 0.0, 1.0)).collect()
        }
        Repeat::Space => {
            let n = (((len / tile) + 1e-6).floor() as usize).min(MAX_TILES);
            let gap = (len - n as f64 * tile) / (n + 1) as f64;
            (0..n).map(|i| (start + gap + i as f64 * (tile + gap), tile, 0.0, 1.0)).collect()
        }
        // One tile is centred and the others follow on both sides, cut at the ends.
        Repeat::Repeat => {
            let n = ((len / tile).ceil() as usize + 2).min(MAX_TILES);
            let mid = (len - tile) / 2.0;
            let first = mid - (mid / tile).ceil() * tile;
            (0..n)
                .filter_map(|i| {
                    let a = first + i as f64 * tile;
                    let (from, to) = (a.max(0.0), (a + tile).min(len));
                    (to - from > 1e-6)
                        .then(|| (start + from, to - from, (from - a) / tile, (to - from) / tile))
                })
                .collect()
        }
    }
}

/// The part `src` of a `width` x `height` RGBA8 image as an image of its own, so that sampling
/// at its edges does not bleed into the neighbouring pieces.
// ponytail: copied on every paint; cache by (blob id, rect) if a page animates border images.
fn crop(data: &Blob<u8>, width: u32, src: Rect) -> Option<(Blob<u8>, u32, u32)> {
    let (x, y) = (src.x0.round() as usize, src.y0.round() as usize);
    let w = (src.x1.round() as usize).saturating_sub(x).max(1);
    let h = (src.y1.round() as usize).saturating_sub(y).max(1);
    let mut out = Vec::with_capacity(w * h * 4);
    for row in y..y + h {
        let at = (row * width as usize + x) * 4;
        out.extend_from_slice(data.data().get(at..at + w * 4)?);
    }
    Some((Blob::from(out), w as u32, h as u32))
}

impl ElementCx<'_, '_> {
    /// Draws the border image in place of the border. `false` (draw the border) when there is
    /// none or it cannot be shown.
    pub(super) fn draw_border_image(&self, scene: &mut impl PaintScene) -> bool {
        let border = self.style.get_border();
        let source = &border.border_image_source;
        if matches!(source, GenericImage::None) {
            return false;
        }
        let scale = self.scale;
        let widths = self.frame.border_width;
        let edge_widths = [widths.y0, widths.x1, widths.y1, widths.x0]; // top right bottom left

        // The border image area: the border box grown by border-image-outset.
        let o = &border.border_image_outset;
        let outset: [f64; 4] = [&o.0, &o.1, &o.2, &o.3]
            .into_iter()
            .zip(edge_widths)
            .map(|(v, w)| match v {
                LengthOrNumber::Number(n) => n.0 as f64 * w,
                LengthOrNumber::Length(l) => l.0.px() as f64 * scale,
            })
            .collect::<Vec<_>>()
            .try_into()
            .unwrap_or_default();
        let b = self.frame.border_box;
        let area = Rect::new(b.x0 - outset[3], b.y0 - outset[0], b.x1 + outset[1], b.y1 + outset[2]);
        if area.width() <= 0.0 || area.height() <= 0.0 {
            return false;
        }

        // The source's size, in its own units, and device pixels per unit (for `auto` widths).
        let raster = self.element.border_images.first().and_then(Option::as_ref);
        let mut pixels = None;
        let (sw, sh, unit) = match source {
            GenericImage::Gradient(_) => (area.width(), area.height(), 1.0),
            GenericImage::Url(_) => {
                let Some(res) = raster.filter(|res| res.status == Status::Ok) else {
                    return false;
                };
                match &res.image {
                    ImageData::Raster(image) => {
                        let Some(px) = image.pixels(0) else { return false };
                        pixels = Some(px);
                        (image.width as f64, image.height as f64, scale)
                    }
                    #[cfg(feature = "svg")]
                    ImageData::Svg(svg) => {
                        let (aw, ah) = (area.width() / scale, area.height() / scale);
                        let ratio = svg.viewbox_aspect_ratio().map(f64::from);
                        let iw = svg.intrinsic_width().map(f64::from);
                        let ih = svg.intrinsic_height().map(f64::from);
                        let (w, h) = match (iw, ih, ratio) {
                            (Some(w), Some(h), _) => (w, h),
                            (Some(w), None, r) => (w, r.map_or(ah, |r| w / r)),
                            (None, Some(h), r) => (r.map_or(aw, |r| h * r), h),
                            (None, None, Some(r)) if aw / ah > r => (ah * r, ah),
                            (None, None, Some(r)) => (aw, aw / r),
                            (None, None, None) => (aw, ah),
                        };
                        (w, h, scale)
                    }
                    ImageData::None => return false,
                }
            }
            _ => return false,
        };
        if !(sw > 0.0 && sh > 0.0) {
            return false;
        }

        // Slice offsets in source units. Numbers are image pixels (CSS px for a gradient).
        let number_unit = if matches!(source, GenericImage::Gradient(_)) { scale } else { 1.0 };
        let s = &border.border_image_slice;
        let slice = |v: &NumberOrPercentage, size: f64| match v {
            NumberOrPercentage::Number(n) => (*n as f64 * number_unit).min(size),
            NumberOrPercentage::Percentage(p) => (p.0 as f64 * size).min(size),
        };
        let st = slice(&s.offsets.0.0, sh);
        let sr = slice(&s.offsets.1.0, sw);
        let sb = slice(&s.offsets.2.0, sh);
        let sl = slice(&s.offsets.3.0, sw);

        // Widths of the four edges of the area.
        let w = &border.border_image_width;
        let mut wd: [f64; 4] = [
            (&w.0, edge_widths[0], area.height(), st),
            (&w.1, edge_widths[1], area.width(), sr),
            (&w.2, edge_widths[2], area.height(), sb),
            (&w.3, edge_widths[3], area.width(), sl),
        ]
        .map(|(v, border_width, basis, slice)| match v {
            SideWidth::Number(n) => n.0 as f64 * border_width,
            SideWidth::LengthPercentage(lp) => {
                let basis = CSSPixelLength::new((basis / scale) as f32);
                lp.0.resolve(basis).px() as f64 * scale
            }
            SideWidth::Auto => slice * unit,
        });
        // Opposite edges that overlap are all shrunk by the same factor.
        let fit = (area.width() / (wd[1] + wd[3])).min(area.height() / (wd[0] + wd[2]));
        if fit < 1.0 {
            wd = wd.map(|v| v * fit);
        }
        let [wt, wr, wb, wl] = wd;

        // Scale of the tiles of the edges and middle: the edge's thickness over its slice.
        let ratio = |w: f64, s: f64| (w > 0.0 && s > 0.0).then(|| w / s);
        let (kt, kr, kb, kl) = (ratio(wt, st), ratio(wr, sr), ratio(wb, sb), ratio(wl, sl));
        let mid_h = kt.or(kb).unwrap_or(unit);
        let mid_v = kl.or(kr).unwrap_or(unit);

        // Grid lines on whole pixels, so the pieces meet without seams.
        let dx = [area.x0, area.x0 + wl, area.x1 - wr, area.x1].map(f64::round);
        let dy = [area.y0, area.y0 + wt, area.y1 - wb, area.y1].map(f64::round);
        let sx = [(0.0, sl), (sl, sw - sr), (sw - sr, sw)];
        let sy = [(0.0, st), (st, sh - sb), (sh - sb, sh)];
        let repeat = &border.border_image_repeat;

        let current_color = self.style.clone_color();
        let gradient = match source {
            GenericImage::Gradient(g) => Some(to_peniko_gradient(
                g,
                Rect::new(0.0, 0.0, sw, sh),
                self.frame.border_box,
                scale,
                &current_color,
            )),
            _ => None,
        };
        let quality = to_image_quality(self.style.clone_image_rendering());

        for row in 0..3 {
            for col in 0..3 {
                if row == 1 && col == 1 && !s.fill {
                    continue;
                }
                let src = Rect::new(sx[col].0, sy[row].0, sx[col].1, sy[row].1);
                let dst = Rect::new(dx[col], dy[row], dx[col + 1], dy[row + 1]);
                if src.width() <= 0.0 || src.height() <= 0.0 || dst.width() <= 0.0 || dst.height() <= 0.0 {
                    continue;
                }
                let tile_w = match (row, col) {
                    (0, 1) => src.width() * kt.unwrap_or(unit),
                    (2, 1) => src.width() * kb.unwrap_or(unit),
                    (1, 1) => src.width() * mid_h,
                    _ => dst.width(),
                };
                let tile_h = match (row, col) {
                    (1, 0) => src.height() * kl.unwrap_or(unit),
                    (1, 2) => src.height() * kr.unwrap_or(unit),
                    (1, 1) => src.height() * mid_v,
                    _ => dst.height(),
                };
                let xmode = if col == 1 { repeat.0 } else { Repeat::Stretch };
                let ymode = if row == 1 { repeat.1 } else { Repeat::Stretch };
                let xs = tiles(xmode, dst.x0, dst.width(), tile_w);
                let ys = tiles(ymode, dst.y0, dst.height(), tile_h);

                let piece = match &pixels {
                    Some((data, width, ..)) => match crop(data, *width, src) {
                        Some(piece) => Some(piece),
                        None => continue,
                    },
                    None => None,
                };
                // The piece's size in the space it is drawn from.
                let (pw, ph) = piece
                    .as_ref()
                    .map_or((src.width(), src.height()), |p| (p.1 as f64, p.2 as f64));
                let brush = piece.map(|(data, w, h)| {
                    let premul = pixels.as_ref().is_some_and(|p| p.3);
                    let mut brush = to_peniko_image((data, w, h, premul), quality);
                    brush.sampler.x_extend = Extend::Pad;
                    brush.sampler.y_extend = Extend::Pad;
                    brush
                });

                for &(x, width, fx, fw) in &xs {
                    for &(y, height, fy, fh) in &ys {
                        // Destination size of the whole piece at this tile's scale.
                        let (full_w, full_h) = (width / fw, height / fh);
                        let place = Affine::translate((x - fx * full_w, y - fy * full_h))
                            * Affine::scale_non_uniform(full_w / pw, full_h / ph);
                        let part = Rect::new(fx * pw, fy * ph, (fx + fw) * pw, (fy + fh) * ph);
                        if let Some(brush) = &brush {
                            scene.fill(
                                Fill::NonZero,
                                self.transform * place,
                                brush.as_ref(),
                                None,
                                &part,
                                AntiAliasing::Enabled,
                            );
                        } else if let Some((gradient, brush_transform)) = &gradient {
                            // The gradient is defined over the whole source image.
                            scene.fill(
                                Fill::NonZero,
                                self.transform * place * Affine::translate((-src.x0, -src.y0)),
                                anyrender::Paint::Gradient(gradient),
                                *brush_transform,
                                &(part + src.origin().to_vec2()),
                                AntiAliasing::Enabled,
                            );
                        } else {
                            #[cfg(feature = "svg")]
                            if let Some(ImageData::Svg(svg)) = raster.map(|res| &res.image) {
                                let clip = Rect::new(x, y, x + width, y + height);
                                scene.push_layer(
                                    Fill::NonZero,
                                    peniko::Mix::Normal,
                                    1.0,
                                    self.transform,
                                    &clip,
                                    None,
                                    None,
                                );
                                let viewport = super::svg_viewport_affine(svg, sw as f32, sh as f32);
                                let transform = self.transform
                                    * place
                                    * Affine::translate((-src.x0, -src.y0))
                                    * viewport;
                                self.context.draw_svg_image(scene, &svg.tree, transform);
                                scene.pop_layer();
                            }
                        }
                    }
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{Repeat, tiles};

    #[test]
    fn border_image_tiles() {
        // Centred, cut evenly at both ends.
        let t = tiles(Repeat::Repeat, 10.0, 25.0, 10.0);
        assert_eq!(t.len(), 3);
        assert_eq!(t[0], (10.0, 7.5, 0.25, 0.75));
        assert_eq!(t[1], (17.5, 10.0, 0.0, 1.0));
        assert_eq!(tiles(Repeat::Round, 0.0, 26.0, 10.0).len(), 3);
        assert_eq!(tiles(Repeat::Space, 0.0, 26.0, 10.0), [(2.0, 10.0, 0.0, 1.0), (14.0, 10.0, 0.0, 1.0)]);
        assert!(tiles(Repeat::Space, 0.0, 6.0, 10.0).is_empty());
    }
}
