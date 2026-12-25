//! Redraw only what changed in a retained item (render_layers.rs): a scrolled frame renders
//! the newly exposed rows and the rows whose commands differ; the rest of the texture stays.
//! The texture is a ring over document rows, so scrolling moves no pixels.
//!
//! Each command gets a signature in document space (its translation with the scroll added back)
//! and the rows it can touch. Rows are compared in tiles of `TILE`: a tile is kept only if the
//! sequence of commands touching it is the same as last frame, so sticky boxes, nested scrolls,
//! video frames and DOM changes redraw their rows. Solid rectangles and rectangle clips are
//! compared as cut to the tile, because the canvas background and the root clip follow the
//! viewport. Whatever cannot be compared (filters on a layer, custom paints, images whose
//! pixels change under one id) redraws the whole item.
//!
//! Hibernation: hashes and numbers only, on the system heap.

use anyrender::recording::RenderCommand;
use anyrender::{Paint, Scene as Recording};
use anyrender_vello::VelloScenePainter;
use std::hash::{BuildHasher, Hasher};
use vello::kurbo::{Affine, BezPath, Rect, Shape};

/// Tile height, device px.
const TILE: i64 = 64;
/// Dirty spans closer than this are rendered as one (a vello render has a fixed cost).
const JOIN: i64 = 64;

#[derive(Clone, Copy)]
enum Key {
    Hash(u64),
    /// A solid rectangle or rectangle clip (document space), compared cut to each tile.
    Rect { kind: u64, x: (f64, f64), y: (f64, f64) },
}

#[derive(Clone, Copy)]
pub(crate) struct Sig {
    /// Document rows [y0, y1) the command can touch, cut to its clips.
    y0: i64,
    y1: i64,
    key: Key,
}

fn rows(r: Rect, pad: f64) -> (i64, i64) {
    ((r.y0 - pad).floor() as i64, (r.y1 + pad).ceil() as i64)
}

/// Device bbox of `shape` under `t`, and whether it is exactly that rectangle.
fn bbox(t: Affine, shape: &BezPath) -> (Rect, bool) {
    let local = shape.bounding_box();
    let [_, b, c, _, _, _] = t.as_coeffs();
    let is_rect = b == 0.0 && c == 0.0 && shape.elements().len() <= 6 && (shape.area().abs() - local.area()).abs() < 1e-6;
    (t.transform_rect_bbox(local), is_rect)
}

/// How far a stroke or glyph reaches per local unit, vertically.
fn y_scale(t: Affine) -> f64 {
    let [_, b, _, d, _, _] = t.as_coeffs();
    b.abs() + d.abs()
}

/// The signatures of `cmds`, painted with document row `top` at y = 0. None: the item cannot
/// be compared and must be redrawn.
pub(crate) fn signatures(cmds: &[RenderCommand], top: i64) -> Option<Vec<Sig>> {
    let down = Affine::translate((0.0, top as f64));
    let state = foldhash::fast::FixedState::default();
    let mut scratch = vello::Scene::new();
    // A command as vello encodes it, moved to document space.
    let mut encoded = |c: &RenderCommand| {
        scratch.reset();
        Recording { tolerance: 0.1, commands: vec![c.clone()] }.replay(&mut VelloScenePainter::new(&mut scratch), down);
        let stand_in = scratch.encoding().resources.patches.iter().any(|p| matches!(p, vello::low_level::vello_encoding::Patch::Image { image, .. } if crate::gpu::is_stand_in(image.data.id())));
        let mut h = state.build_hasher();
        crate::render_layers::scene_hash(&mut h, &scratch);
        (!stand_in).then(|| Key::Hash(h.finish()))
    };
    let mut clips: Vec<(i64, i64)> = vec![(i64::MIN / 2, i64::MAX / 2)];
    let mut out = Vec::with_capacity(cmds.len());
    for c in cmds {
        let clip = *clips.last()?;
        let cut = |(a, b): (i64, i64)| (a.max(clip.0), b.min(clip.1));
        let (span, key) = match c {
            RenderCommand::PushLayer(l) => {
                if l.filter.is_some() || l.backdrop_filter.is_some() {
                    return None;
                }
                let span = cut(rows(bbox(down * l.transform, &l.clip).0, 1.0));
                clips.push(span);
                (span, encoded(c)?)
            }
            RenderCommand::PushMaskLayer(l) => {
                let span = cut(rows(bbox(down * l.transform, &l.clip).0, 1.0));
                clips.push(span);
                (span, encoded(c)?)
            }
            RenderCommand::PushClipLayer(l) => {
                let (r, is_rect) = bbox(down * l.transform, &l.clip);
                let span = cut(rows(r, 1.0));
                clips.push(span);
                (span, if is_rect { Key::Rect { kind: 0, x: (r.x0, r.x1), y: (r.y0, r.y1) } } else { encoded(c)? })
            }
            RenderCommand::PopLayer => {
                clips.pop();
                (clip, Key::Hash(1))
            }
            RenderCommand::Fill(f) => {
                let (r, is_rect) = bbox(down * f.transform, &f.shape);
                let key = match &f.brush {
                    Paint::Solid(color) if is_rect => {
                        let mut h = state.build_hasher();
                        color.components.iter().for_each(|v| h.write_u32(v.to_bits()));
                        h.write_u8(f.anti_aliasing.is_enabled() as u8);
                        Key::Rect { kind: h.finish() | 1, x: (r.x0, r.x1), y: (r.y0, r.y1) }
                    }
                    Paint::Resource(_) | Paint::Custom(_) => return None,
                    _ => encoded(c)?,
                };
                (cut(rows(r, 2.0)), key)
            }
            RenderCommand::Stroke(s) => {
                if matches!(s.brush, Paint::Resource(_) | Paint::Custom(_)) {
                    return None;
                }
                let t = down * s.transform;
                let pad = s.style.width * s.style.miter_limit.max(1.5) * y_scale(t) + 2.0;
                (cut(rows(bbox(t, &s.shape).0, pad)), encoded(c)?)
            }
            RenderCommand::GlyphRun(g) => {
                if matches!(g.brush, Paint::Resource(_) | Paint::Custom(_)) {
                    return None;
                }
                let t = down * g.transform;
                let (lo, hi) = g.glyphs.iter().fold((f64::MAX, f64::MIN), |(lo, hi), p| {
                    let y = (t * vello::kurbo::Point::new(p.x as f64, p.y as f64)).y;
                    (lo.min(y), hi.max(y))
                });
                // ponytail: glyph ink taken to stay within two ems of its origin (no font
                // metrics here); a font that paints further would leave a stale sliver.
                let pad = (g.font_size as f64 * 2.0 + g.embolden.y.abs()) * y_scale(t) + 2.0;
                let span = if lo <= hi { ((lo - pad).floor() as i64, (hi + pad).ceil() as i64) } else { (0, 0) };
                (cut(span), encoded(c)?)
            }
            RenderCommand::BoxShadow(s) => {
                let grow = s.spread.abs() + 3.0 * s.std_dev.abs() + s.offset.x.abs() + s.offset.y.abs();
                let r = (down * s.transform).transform_rect_bbox(s.box_shape.rect.inflate(grow, grow));
                (cut(rows(r, 2.0)), encoded(c)?)
            }
        };
        out.push(Sig { y0: span.0, y1: span.1, key });
    }
    Some(out)
}

/// The hash of each tile's commands within document rows [lo, hi).
fn tiles(sigs: &[Sig], lo: i64, hi: i64) -> Vec<u64> {
    let first = lo.div_euclid(TILE);
    let state = foldhash::fast::FixedState::default();
    let mut hs: Vec<_> = (first..=(hi - 1).div_euclid(TILE)).map(|_| state.build_hasher()).collect();
    for s in sigs {
        let (a, b) = (s.y0.max(lo), s.y1.min(hi));
        if a >= b {
            continue;
        }
        for t in a.div_euclid(TILE)..=(b - 1).div_euclid(TILE) {
            let h = &mut hs[(t - first) as usize];
            match s.key {
                Key::Hash(v) => h.write_u64(v),
                Key::Rect { kind, x, y } => {
                    let (top, bottom) = ((t * TILE).max(lo) as f64, ((t + 1) * TILE).min(hi) as f64);
                    h.write_u64(kind);
                    for v in [x.0, x.1, y.0.clamp(top, bottom), y.1.clamp(top, bottom)] {
                        // Rounded: the scroll added back leaves float noise.
                        h.write_i64((v * 512.0).round() as i64);
                    }
                }
            }
        }
    }
    hs.into_iter().map(|h| h.finish()).collect()
}

/// The rows of a texture of height `h`, now showing document rows from `new_top`, that must be
/// drawn again, as [start, end) spans relative to `new_top`. None: most of it, draw it whole.
pub(crate) fn dirty(old: &[Sig], old_top: i64, new: &[Sig], new_top: i64, h: u32) -> Option<Vec<(u32, u32)>> {
    let h = h as i64;
    let (lo, hi) = (old_top.max(new_top), old_top.min(new_top) + h);
    if lo >= hi {
        return None;
    }
    let mut spans: Vec<(i64, i64)> = Vec::new();
    let mut add = |a: i64, b: i64| {
        if a < b {
            match spans.last_mut() {
                Some(last) if a - last.1 < JOIN => last.1 = last.1.max(b),
                _ => spans.push((a, b)),
            }
        }
    };
    add(new_top, lo);
    let first = lo.div_euclid(TILE);
    for (i, (a, b)) in tiles(old, lo, hi).into_iter().zip(tiles(new, lo, hi)).enumerate() {
        if a != b {
            let t = first + i as i64;
            add((t * TILE).max(lo), ((t + 1) * TILE).min(hi));
        }
    }
    add(hi, new_top + h);
    let total: i64 = spans.iter().map(|(a, b)| b - a).sum();
    // A second render is not worth saving less than a third of the rows.
    (total * 3 <= h * 2).then(|| spans.into_iter().map(|(a, b)| ((a - new_top) as u32, (b - new_top) as u32)).collect())
}

/// The commands that draw rows [a, b) of the item: draws that touch them, and the layers around
/// them. A clip or blend layer whose clip misses the rows goes with all it holds (mask layers
/// stay: what they do not cover is hidden).
pub(crate) fn cull(cmds: &[RenderCommand], sigs: &[Sig], top: i64, (a, b): (u32, u32)) -> Vec<RenderCommand> {
    let (a, b) = (top + a as i64, top + b as i64);
    let mut out = Vec::new();
    // Open layers inside a dropped one (0 = keeping).
    let mut skip = 0;
    for (c, s) in cmds.iter().zip(sigs) {
        let touches = s.y0 < b && s.y1 > a;
        let push = matches!(c, RenderCommand::PushLayer(_) | RenderCommand::PushClipLayer(_) | RenderCommand::PushMaskLayer(_));
        let pop = matches!(c, RenderCommand::PopLayer);
        if skip > 0 {
            skip += usize::from(push);
            skip -= usize::from(pop);
        } else if push && !touches && !matches!(c, RenderCommand::PushMaskLayer(_)) {
            skip = 1;
        } else if push || pop || touches {
            out.push(c.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyrender::{AntiAliasing, PaintScene};
    use vello::peniko::{Color, Fill};

    /// A canvas background covering the viewport, and boxes at document rows, seen from `top`.
    fn page(top: i64, boxes: &[(i64, Color)]) -> Vec<Sig> {
        let mut r = Recording::new();
        r.fill(Fill::NonZero, Affine::IDENTITY, Color::WHITE, None, &Rect::new(0.0, 0.0, 100.0, 640.0), AntiAliasing::Enabled);
        for &(y, color) in boxes {
            let at = Affine::translate((0.0, (y - top) as f64));
            r.fill(Fill::NonZero, at, color, None, &Rect::new(10.0, 0.0, 50.0, 20.0), AntiAliasing::Enabled);
        }
        signatures(&r.commands, top).expect("comparable")
    }

    #[test]
    fn scroll_draws_the_exposed_rows() {
        let boxes = [(100, Color::BLACK), (300, Color::BLACK), (660, Color::BLACK)];
        let d = |a: i64, b: i64| dirty(&page(a, &boxes), a, &page(b, &boxes), b, 640);
        assert_eq!(d(0, 0), Some(vec![]));
        assert_eq!(d(0, 40), Some(vec![(600, 640)]));
        assert_eq!(d(40, 0), Some(vec![(0, 40)]));
        assert_eq!(d(0, 1000), None);
    }

    #[test]
    fn culled_rows_drop_layers_that_miss_them() {
        let mut r = Recording::new();
        for y in [0.0, 300.0] {
            r.push_clip_layer(Fill::NonZero, Affine::IDENTITY, &Rect::new(0.0, y, 100.0, y + 100.0));
            r.fill(Fill::NonZero, Affine::IDENTITY, Color::BLACK, None, &Rect::new(0.0, y, 10.0, y + 10.0), AntiAliasing::Enabled);
            r.pop_layer();
        }
        let sigs = signatures(&r.commands, 0).expect("comparable");
        assert_eq!(cull(&r.commands, &sigs, 0, (300, 340)), r.commands[3..]);
    }

    #[test]
    fn a_change_or_a_box_that_follows_the_viewport_redraws_its_tiles() {
        let a = page(0, &[(100, Color::BLACK)]);
        let b = page(0, &[(100, Color::WHITE)]);
        assert_eq!(dirty(&a, 0, &b, 0, 640), Some(vec![(64, 128)]));
        // Sticky: the box stays at viewport row 10 while the document scrolls by 40.
        let a = page(0, &[(10, Color::BLACK)]);
        let b = page(40, &[(50, Color::BLACK)]);
        assert_eq!(dirty(&a, 0, &b, 40, 640), Some(vec![(0, 88), (600, 640)]));
    }
}
