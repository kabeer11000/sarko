//! Recorded runs into hashed tiles (render_layers.rs, tasks/compositor.md).
//!
//! A run of the page's paint commands becomes **strips**: full-width rows `STRIP` device px tall
//! on a grid fixed to the page (scrolled content) or to the viewport (fixed content). A strip is
//! the commands whose bounds touch it; its hash combines their fingerprints (each command
//! encoded alone in the item's space), so finding what changed costs one encode of the run, and
//! only strips the render side does not hold are built as vello scenes. The render side keeps
//! textures by hash, so:
//! - scrolling reuses every strip still in the band and renders only newly exposed ones (the grid
//!   does not move with the band);
//! - a change (hover, an animated box, a video frame, a script editing the DOM) re-renders only
//!   the strips its commands touch.
//!
//! A self-repainting box (`GpuFilters::own`: animation, video, canvas) is one tile of its bounds
//! instead, on a coarse grid so a moving or growing box keeps its texture size.

use anyrender::recording::RenderCommand;
use anyrender::{Paint, Scene as Recording};
use anyrender_vello::VelloScenePainter;
use std::collections::HashSet;
use std::hash::{BuildHasher, Hasher};
use vello::kurbo::{Affine, Rect, Shape};

/// Strip height (device px). Each rendered strip costs a vello render (~0.3-0.7 ms fixed on the
/// render thread); smaller strips re-render less area when one box changes.
pub(crate) const STRIP: u32 = 256;

/// One tile: its hash, and its scene unless the render side holds that hash.
pub(crate) struct Tile {
    pub hash: u64,
    pub scene: Option<vello::Scene>,
    /// Texture size and where its pixel (0, 0) sits in the item's space (device px).
    pub size: (u32, u32),
    pub origin: (i32, i32),
    /// Images the scene draws (blob ids), to send their filter jobs along (with a scene only).
    pub images: Vec<u64>,
}

/// Bounds of one draw command (None for layer commands).
fn draw_bounds(c: &RenderCommand, t: Affine) -> Option<Rect> {
    let b = match c {
        RenderCommand::Fill(f) => (t * f.transform).transform_rect_bbox(f.shape.bounding_box()),
        RenderCommand::Stroke(s) => (t * s.transform).transform_rect_bbox(s.shape.bounding_box().inflate(s.style.width * 2.0, s.style.width * 2.0)),
        RenderCommand::BoxShadow(b) => {
            let e = b.spread.abs() + 3.0 * b.std_dev + b.offset.x.abs().max(b.offset.y.abs());
            (t * b.transform).transform_rect_bbox(b.box_shape.rect.inflate(e, e))
        }
        RenderCommand::GlyphRun(g) => {
            // Glyph outlines stay within a font size of their origin, plus ascenders above.
            let s = g.font_size as f64;
            let mut r: Option<Rect> = None;
            for gl in &g.glyphs {
                let p = Rect::new(gl.x as f64 - s, gl.y as f64 - 2.0 * s, gl.x as f64 + 2.0 * s, gl.y as f64 + s);
                r = Some(r.map_or(p, |r| r.union(p)));
            }
            (t * g.transform).transform_rect_bbox(r?)
        }
        _ => return None,
    };
    Some(b.inflate(2.0, 2.0))
}

/// Per command: its bounds (draws) or clip bounds (layers), and whether it opens a layer whose
/// filter spreads content beyond what it draws.
fn extents(cmds: &[RenderCommand], t: Affine) -> Vec<(Option<Rect>, bool)> {
    cmds.iter()
        .map(|c| match c {
            RenderCommand::PushLayer(l) => (Some((t * l.transform).transform_rect_bbox(l.clip.bounding_box())), l.filter.is_some() || l.backdrop_filter.is_some()),
            RenderCommand::PushClipLayer(l) => (Some((t * l.transform).transform_rect_bbox(l.clip.bounding_box())), false),
            RenderCommand::PushMaskLayer(l) => (Some((t * l.transform).transform_rect_bbox(l.clip.bounding_box())), false),
            c => (draw_bounds(c, t), false),
        })
        .collect()
}

fn is_push(c: &RenderCommand) -> bool {
    matches!(c, RenderCommand::PushLayer(_) | RenderCommand::PushClipLayer(_) | RenderCommand::PushMaskLayer(_))
}

fn is_draw(c: &RenderCommand) -> bool {
    matches!(c, RenderCommand::Fill(_) | RenderCommand::Stroke(_) | RenderCommand::GlyphRun(_) | RenderCommand::BoxShadow(_))
}

/// Indices of the commands that can draw inside `rect`: draws whose bounds touch it, inside the
/// layers whose clips do (a layer with a filter is kept whole).
fn select(cmds: &[RenderCommand], ext: &[(Option<Rect>, bool)], rect: Rect) -> Vec<usize> {
    let mut out = Vec::new();
    // Open layers kept; depth of a skipped layer subtree, and of a filtered one kept whole.
    let (mut open, mut skip, mut whole) = (0usize, 0usize, 0usize);
    let touches = |b: Option<Rect>| b.is_none_or(|b| !b.intersect(rect).is_zero_area());
    for (i, c) in cmds.iter().enumerate() {
        let (push, pop) = (is_push(c), matches!(c, RenderCommand::PopLayer));
        if skip > 0 {
            skip = if push { skip + 1 } else if pop { skip - 1 } else { skip };
        } else if whole > 0 {
            whole = if push { whole + 1 } else if pop { whole - 1 } else { whole };
            out.push(i);
            if whole == 0 {
                open -= 1;
            }
        } else if push {
            if !touches(ext[i].0) {
                skip = 1;
                continue;
            }
            whole = ext[i].1 as usize;
            open += 1;
            out.push(i);
        } else if pop {
            if open > 0 {
                open -= 1;
                out.push(i);
            }
        } else if touches(ext[i].0) {
            out.push(i);
        }
    }
    out
}

/// Images the commands draw.
fn images(cmds: &[RenderCommand], idx: &[usize]) -> Vec<u64> {
    let id = |p: &Paint| if let Paint::Image(b) = p { Some(b.image.data.id()) } else { None };
    idx.iter()
        .filter_map(|&i| match &cmds[i] {
            RenderCommand::Fill(f) => id(&f.brush),
            RenderCommand::Stroke(s) => id(&s.brush),
            _ => None,
        })
        .collect()
}

/// Replay `cmds[idx]` in order with `t` into `scene`, without copying them: each command moves
/// into a one-command recording and back.
fn replay(cmds: &mut [RenderCommand], idx: &[usize], t: Affine, scene: &mut vello::Scene) {
    let mut p = VelloScenePainter::new(scene);
    let mut one = Recording { tolerance: 0.1, commands: Vec::with_capacity(1) };
    for &i in idx {
        one.commands.push(std::mem::replace(&mut cmds[i], RenderCommand::PopLayer));
        one.replay(&mut p, t);
        cmds[i] = one.commands.pop().expect("the command just pushed");
    }
}

/// Tiles of one run: `t` maps its recorded commands into the item's space, where the visible
/// part is rows `y0..y1` (device px) of width `w`. `own`: one tile of its bounds. `salt` goes into
/// every hash (the item's space and body); tiles whose hash is in `held` come without a scene.
pub(crate) fn tiles(mut cmds: Vec<RenderCommand>, t: Affine, w: u32, (y0, y1): (f64, f64), own: bool, salt: u64, held: &HashSet<u64>) -> Vec<Tile> {
    let ext = extents(&cmds, t);
    let visible = Rect::new(0.0, y0, w as f64, y1);
    // Unknown bounds (a filter layer spreads content): the visible rows.
    let span = if ext.iter().any(|e| e.1) {
        visible
    } else {
        cmds.iter().zip(&ext).filter(|(c, _)| is_draw(c)).filter_map(|(_, e)| e.0).reduce(|a, b| a.union(b)).map_or(Rect::ZERO, |b| b.intersect(visible))
    };
    if span.is_zero_area() {
        return Vec::new();
    }
    // Each command's fingerprint: its encoding alone, in the item's space.
    let hasher = foldhash::fast::FixedState::default();
    let mut scratch = vello::Scene::new();
    let fps: Vec<u64> = (0..cmds.len())
        .map(|i| {
            scratch.reset();
            replay(&mut cmds, &[i], t, &mut scratch);
            let mut hs = hasher.build_hasher();
            scene_hash(&mut hs, &scratch);
            hs.finish()
        })
        .collect();
    let tile = |cmds: &mut [RenderCommand], idx: Vec<usize>, size: (u32, u32), origin: (i32, i32)| {
        let mut hs = hasher.build_hasher();
        hs.write_u64(salt);
        hs.write_u32(size.0);
        hs.write_u32(size.1);
        hs.write_i32(origin.0);
        hs.write_i32(origin.1);
        idx.iter().for_each(|&i| hs.write_u64(fps[i]));
        let hash = hs.finish();
        let (scene, images) = if held.contains(&hash) {
            (None, Vec::new())
        } else {
            let mut scene = vello::Scene::new();
            replay(cmds, &idx, Affine::translate((-origin.0 as f64, -origin.1 as f64)) * t, &mut scene);
            (Some(scene), images(cmds, &idx))
        };
        Tile { hash, scene, size, origin, images }
    };
    if own {
        // A coarse grid: a box that grows or moves (an animated transform) keeps its texture
        // while it stays in the cell.
        let (x0, y0) = ((span.x0 / 16.0).floor() as i32 * 16, (span.y0 / 16.0).floor() as i32 * 16);
        let size = (((span.x1 - x0 as f64).max(1.0) / 128.0).ceil() as u32 * 128, ((span.y1 - y0 as f64).max(1.0) / 128.0).ceil() as u32 * 128);
        let all = (0..fps.len()).collect();
        return vec![tile(&mut cmds, all, size, (x0, y0))];
    }
    let s = STRIP as f64;
    let first = (span.y0 / s).floor() as i64;
    let last = ((span.y1 / s).ceil() as i64).max(first + 1);
    let mut out = Vec::new();
    for k in first..last {
        let top = k as f64 * s;
        let idx = select(&cmds, &ext, Rect::new(0.0, top, w as f64, top + s));
        if idx.iter().any(|&i| is_draw(&cmds[i])) {
            out.push(tile(&mut cmds, idx, (w, STRIP), (0, top as i32)));
        }
    }
    out
}

/// Bytes of a slice of plain-data values.
fn bytes<T: Copy>(v: &[T]) -> &[u8] {
    // SAFETY: called only on vello's `Pod` encoding types (no padding, no pointers) and u32.
    unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, std::mem::size_of_val(v)) }
}

/// What a vello scene draws, as a hash: the encoding streams, and fonts and images by blob id.
fn scene_hash(h: &mut impl Hasher, s: &vello::Scene) {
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
