use anyrender::{AntiAliasing, GlyphPixelSnap, PaintScene};
use blitz_dom::CopyStyleGetters;
use blitz_dom::{BaseDocument, NodeId, node::TextBrush};
use kurbo::{Affine, Rect};
use parley::{Affinity, Cursor, GlyphRun, Layout, Line, PositionedLayoutItem, Selection};
use peniko::Fill;
use std::sync::Arc;

use crate::color::{Color, ToColorColor as _};
use crate::text_decorations::{
    DecorationRunGeometry, DecorationStackEntry, LineDecoration, ResolvedDecoration,
    ResolvedTextShadow, WinAscentCache, draw_line_text_shadows, flush_line_decorations,
    resolve_decoration_entry,
};
use crate::{FONT_EMBOLDEN_ENABLED, SELECTION_COLOR};

/// Draw the backgrounds of inline elements (e.g. `<span style="background: ...">`).
///
/// sarko patch: kept for inline formatting contexts that need bidi reordering, which are built
/// without inline box edges (layout/inline/build.rs); render/inline_box.rs paints the others.
///
/// Each glyph run carries the node id of the innermost inline element it belongs to
/// (via its brush). We look up that node's `background-color` and, if non-transparent,
/// fill a rectangle covering the run's advance and its font's ascent/descent so that the
/// background sits behind the text.
///
/// The inline root's own background is painted separately (as a normal block box), so
/// runs belonging to the root are skipped to avoid drawing it twice.
pub(crate) fn draw_inline_backgrounds<'a>(
    scene: &mut impl PaintScene,
    lines: impl Iterator<Item = Line<'a, TextBrush>>,
    doc: &BaseDocument,
    transform: Affine,
    inline_root_id: NodeId,
) {
    for line in lines {
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(glyph_run) = item else {
                continue;
            };

            let node_id = glyph_run.style().brush.id;
            if node_id == inline_root_id {
                continue;
            }

            let Some(styles) = doc.get_node(node_id).and_then(|node| node.primary_styles()) else {
                continue;
            };

            let current_color = styles.clone_color();
            let bg_color = styles
                .get_background()
                .background_color
                .resolve_to_absolute(&current_color)
                .as_srgb_color();
            if bg_color == Color::TRANSPARENT {
                continue;
            }

            let metrics = glyph_run.run().font_metrics();
            let x = glyph_run.offset() as f64;
            let w = glyph_run.advance() as f64;
            let baseline = glyph_run.baseline() as f64;
            let y0 = baseline - metrics.ascent as f64;
            let y1 = baseline + metrics.descent as f64;
            // sarko patch: snapped like render/inline_box.rs, so a document does not paint
            // differently when it falls back to this painter.
            let offset = transform.translation();
            let snap = crate::render::inline_box::snap_to_device;
            let rect = Rect::new(
                snap(x, offset.x),
                snap(y0, offset.y),
                snap(x + w, offset.x),
                snap(y1, offset.y),
            );

            scene.fill(
                Fill::NonZero,
                transform,
                bg_color,
                None,
                &rect,
                AntiAliasing::Enabled,
            );
        }
    }
}

/// Per glyph run values recorded while walking a line, so the line can be painted in
/// passes (shadows beneath, then glyphs) without re-resolving styles.
pub(crate) struct RunRecord {
    pub(crate) fill_color: Color,
    pub(crate) shadows: Option<Arc<[ResolvedTextShadow]>>,
}

/// Reusable scratch storage for drawing text across all inline formatting contexts in a
/// document. The vectors are cleared between uses without releasing their allocations.
#[derive(Default)]
pub(crate) struct DrawTextContext {
    stack: Vec<DecorationStackEntry>,
    path_scratch: Vec<NodeId>,
    deco_boxes: Vec<LineDecoration>,
    run_records: Vec<RunRecord>,
    win_ascent_ratios: WinAscentCache,
}

#[derive(Clone, Copy)]
pub(crate) struct TextPaintOptions {
    pub scale: f64,
    pub brush_override: Option<Color>,
    /// sarko patch: the lines are turned a quarter (a vertical writing mode)
    pub turned: bool,
}

/// sarko patch: end-of-line markers, laid out in the container's style. `text-overflow` (CSS
/// Overflow 3 section 4): a line whose content passes `edge` (the end of the scrollport, in layout
/// units) hides the glyphs that do not fit before the marker and paints the marker after the last
/// one kept. `line-clamp` (CSS Overflow 4): the block ellipsis always ends the last kept line,
/// hiding glyphs the same way if it does not fit.
/// ponytail: LTR only, per glyph rather than per grapheme cluster; shadows, decorations and atomic
/// inlines past the marker are not hidden.
#[derive(Clone, Copy)]
pub(crate) struct LineMarkers<'b> {
    pub text_overflow: Option<&'b Layout<TextBrush>>,
    /// The block ellipsis and the index of the line it ends
    pub block_ellipsis: Option<(&'b Layout<TextBrush>, usize)>,
    pub edge: f32,
    pub color: Color,
}

pub(crate) fn stroke_text<'a>(
    scene: &mut impl PaintScene,
    lines: impl Iterator<Item = Line<'a, TextBrush>>,
    doc: &BaseDocument,
    transform: Affine,
    options: TextPaintOptions,
    inline_root_id: NodeId,
    context: &mut DrawTextContext,
    markers: Option<LineMarkers<'_>>,
) {
    let TextPaintOptions {
        scale,
        brush_override,
        turned,
    } = options;
    let DrawTextContext {
        stack,
        path_scratch,
        deco_boxes,
        run_records,
        win_ascent_ratios,
    } = context;
    stack.clear();
    path_scratch.clear();
    deco_boxes.clear();
    run_records.clear();

    // sarko patch: anonymous blocks take the walk up to their block container
    let inline_root_id = doc
        .get_node(inline_root_id)
        .map_or(inline_root_id, |node| node.inline_ancestry_stop());

    // Persistent stack mirroring the ancestor path (inline root -> current run's
    // node) as we walk the runs. The `text-decoration-*` properties are *not*
    // inherited; instead a decoration set on an ancestor is propagated to the
    // descendant text it wraps. Rather than re-resolving styles for the whole
    // ancestor chain on every run, we cache each node's resolved values here and,
    // for each run, only resolve styles for the nodes newly descended into (popping
    // as we ascend). `path_scratch` is a reusable buffer for the run's node path.
    for (line_index, line) in lines.enumerate() {
        // Decorations accumulated for this line, keyed by decorating box, so each box is
        // painted once (spanning all its runs) using its own font — matching Firefox, which
        // draws one decoration per box rather than one stepped segment per differently-sized
        // run. Clearing preserves the allocation for the next line and inline context.
        deco_boxes.clear();
        run_records.clear();
        let mut line_has_shadows = false;
        // The underline of the text an input method is composing on this line, spanning its runs.
        let mut composing: Option<LineDecoration> = None;

        // Pass 1: resolve styles for every glyph run on the line (recording the values
        // needed to paint it) and accumulate decorations. Painting is deferred so text
        // shadows can be drawn beneath *all* of the line's text and decorations.
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(glyph_run) = item else {
                continue;
            };
            let run = glyph_run.run();
            let font = run.font();
            let font_size = run.font_size();
            let metrics = run.font_metrics();
            let style = glyph_run.style();

            let css_font_size = font_size as f64 / scale;

            // Reconcile the stack with this run's ancestor path. Build the path
            // (inline root -> run node), keep the shared prefix already on the stack,
            // pop the rest, and resolve styles only for the newly-descended nodes.
            path_scratch.clear();
            let mut walk_id = Some(style.brush.id);
            while let Some(node_id) = walk_id {
                path_scratch.push(node_id);
                if node_id == inline_root_id {
                    break;
                }
                walk_id = doc.get_node(node_id).and_then(|node| node.parent);
            }
            path_scratch.reverse();

            let shared = stack
                .iter()
                .zip(path_scratch.iter())
                .take_while(|(entry, node_id)| entry.node_id == **node_id)
                .count();
            stack.truncate(shared);
            for &node_id in &path_scratch[shared..] {
                let entry = resolve_decoration_entry(doc, node_id, stack.last(), scale);
                stack.push(entry);
            }

            // The glyph colour and `text-shadow` come from the run's own node (the stack
            // top): both inherit, so the innermost inline element already carries the
            // right values. Shadows are not part of a `background-clip: text` mask, so
            // they are dropped when the brush is overridden.
            let (fill_color, shadows) = stack
                .last()
                .map(|e| (e.fill_color, e.text_shadows.clone()))
                .unwrap_or((Color::BLACK, None));
            let fill_color = brush_override.unwrap_or(fill_color);
            let shadows = shadows.filter(|_| brush_override.is_none());
            line_has_shadows |= shadows.is_some();
            run_records.push(RunRecord {
                fill_color,
                shadows,
            });

            // Accumulate this run's contribution to each decorating box on its ancestor
            // path. The decoration is drawn once per box after the whole line has been
            // walked (see `flush_line_decorations`), so mixed font sizes within a box
            // produce a single straight line rather than one stepped segment per run.
            let geometry = DecorationRunGeometry {
                baseline: glyph_run.baseline(),
                ascent: metrics.ascent,
                descent: metrics.descent,
                underline_offset: metrics.underline_offset,
                underline_size: metrics.underline_size,
                strikethrough_size: metrics.strikethrough_size,
                font: font.clone(),
                font_size,
                css_font_size,
            };
            let run_node_id = style.brush.id;
            let run_x0 = glyph_run.offset() as f64;
            let run_x1 = run_x0 + glyph_run.advance() as f64;

            for entry in stack.iter() {
                if entry.decoration.is_none() {
                    continue;
                }
                let idx = match deco_boxes.iter().position(|d| d.node_id == entry.node_id) {
                    Some(idx) => idx,
                    None => {
                        deco_boxes.push(LineDecoration {
                            node_id: entry.node_id,
                            deco: entry.decoration.clone().unwrap(),
                            min_x: f64::INFINITY,
                            max_x: f64::NEG_INFINITY,
                            own: None,
                            first: None,
                        });
                        deco_boxes.len() - 1
                    }
                };
                let acc = &mut deco_boxes[idx];
                acc.min_x = acc.min_x.min(run_x0);
                acc.max_x = acc.max_x.max(run_x1);
                if acc.first.is_none() {
                    acc.first = Some(geometry.clone());
                }
                // A run whose innermost node is the box itself is the box's own text, so
                // its font is the one Firefox positions and sizes the decoration with.
                if entry.node_id == run_node_id {
                    acc.own = Some(geometry.clone());
                }
            }

            // A text input's editor underlines the text an input method is composing.
            if style.underline.is_some() {
                let acc = composing.get_or_insert_with(|| LineDecoration {
                    node_id: run_node_id,
                    deco: ResolvedDecoration::composition_underline(fill_color),
                    min_x: f64::INFINITY,
                    max_x: f64::NEG_INFINITY,
                    own: None,
                    first: None,
                });
                acc.min_x = acc.min_x.min(run_x0);
                acc.max_x = acc.max_x.max(run_x1);
                acc.first.get_or_insert(geometry);
            }
        }

        // Pass 2: text shadows, beneath all of the line's text and decorations.
        if line_has_shadows {
            draw_line_text_shadows(
                scene,
                &line,
                run_records,
                deco_boxes,
                win_ascent_ratios,
                transform,
                options,
                inline_root_id,
            );
        }

        // Pass 3: the glyphs themselves (up to the `text-overflow` marker, if the line overflows).
        let metrics = line.metrics();
        let line_end = metrics.offset + metrics.advance - metrics.hanging_advance;
        let overflow = markers.and_then(|markers| match markers.block_ellipsis {
            Some((marker, index)) if index == line_index => Some((marker, markers)),
            _ => markers.text_overflow.filter(|_| line_end > markers.edge + 0.5).map(|marker| (marker, markers)),
        });
        // The first glyph of a line is always kept (clipped rather than ellipsed); atomic inlines
        // are not hidden, so the marker follows those that start before the cut.
        let limit = overflow.map_or(f32::INFINITY, |(marker, markers)| {
            let first_glyph_end = match line.items().next() {
                Some(PositionedLayoutItem::GlyphRun(run)) => {
                    run.positioned_glyphs().next().map_or(f32::NEG_INFINITY, |glyph| glyph.x + glyph.advance)
                }
                _ => f32::NEG_INFINITY,
            };
            (markers.edge - marker.full_width()).max(first_glyph_end)
        });
        let mut kept_end = metrics.offset;
        if overflow.is_some() {
            for item in line.items() {
                if let PositionedLayoutItem::InlineBox(inline_box) = item
                    && inline_box.x < limit
                {
                    kept_end = kept_end.max(inline_box.x + inline_box.width);
                }
            }
        }
        for (glyph_run, record) in glyph_runs(&line).zip(run_records.iter()) {
            // sarko patch: horizontal glyphs snap to the pixel grid, turned ones do not: centre them
            // in their content area of whole pixels.
            let transform = match turned {
                true => {
                    let m = glyph_run.run().font_metrics();
                    let shift = (m.ascent.round() - m.descent.round()) - (m.ascent - m.descent);
                    transform * Affine::translate((0.0, shift as f64 / 2.0))
                }
                false => transform,
            };
            kept_end = kept_end.max(draw_glyph_run_until(scene, &glyph_run, record.fill_color, transform, limit));
        }
        if let Some((marker, markers)) = overflow {
            let x = kept_end.min(line_end);
            let color = brush_override.unwrap_or(markers.color);
            draw_line_marker(scene, marker, color, x, metrics.baseline, transform);
        }

        // Pass 4: decorations, on top of the glyphs.
        flush_line_decorations(
            scene,
            transform,
            options,
            deco_boxes,
            win_ascent_ratios,
            inline_root_id,
            line.metrics().baseline,
            None,
        );
        if let Some(composing) = composing {
            flush_line_decorations(
                scene,
                transform,
                options,
                std::slice::from_ref(&composing),
                win_ascent_ratios,
                inline_root_id,
                line.metrics().baseline,
                None,
            );
        }
    }
}

/// The glyph runs of a line, in order (matching the order of the recorded `RunRecord`s).
pub(crate) fn glyph_runs<'a, 'b>(
    line: &'b Line<'a, TextBrush>,
) -> impl Iterator<Item = GlyphRun<'a, TextBrush>> + 'b {
    line.items().filter_map(|item| match item {
        PositionedLayoutItem::GlyphRun(glyph_run) => Some(glyph_run),
        PositionedLayoutItem::InlineBox(_) => None,
    })
}

/// Draw a glyph run's glyphs in a single colour.
pub(crate) fn draw_glyph_run(
    scene: &mut impl PaintScene,
    glyph_run: &GlyphRun<'_, TextBrush>,
    color: Color,
    transform: Affine,
) {
    draw_glyph_run_until(scene, glyph_run, color, transform, f32::INFINITY);
}

/// sarko patch: paint a line marker's line with its baseline on `baseline`, starting at `x`
fn draw_line_marker(
    scene: &mut impl PaintScene,
    marker: &Layout<TextBrush>,
    color: Color,
    x: f32,
    baseline: f32,
    transform: Affine,
) {
    let Some(line) = marker.lines().next() else {
        return;
    };
    let shift = Affine::translate(((x - line.metrics().offset) as f64, (baseline - line.metrics().baseline) as f64));
    for glyph_run in glyph_runs(&line) {
        draw_glyph_run(scene, &glyph_run, color, transform * shift);
    }
}

/// Draw the glyphs of a run that end at or before `limit` (all of them for an infinite limit) and
/// return the end of the last glyph kept (negative infinity if none is).
fn draw_glyph_run_until(
    scene: &mut impl PaintScene,
    glyph_run: &GlyphRun<'_, TextBrush>,
    color: Color,
    transform: Affine,
    limit: f32,
) -> f32 {
    let kept_end = if limit.is_finite() {
        glyph_run
            .positioned_glyphs()
            .take_while(|glyph| glyph.x + glyph.advance <= limit + 0.01)
            .last()
            .map_or(f32::NEG_INFINITY, |glyph| glyph.x + glyph.advance)
    } else {
        glyph_run.offset() + glyph_run.advance()
    };
    let run = glyph_run.run();
    let font_size = run.font_size();
    // Zero-size text is invisible, but hinting can give its glyphs ink. Fully
    // transparent text is skipped too: backends draw color (emoji) glyphs opaque.
    if font_size <= 0.0 || color.components[3] <= 0.0 {
        return kept_end;
    }
    let glyph_xform = run
        .synthesis()
        .skew()
        .map(|angle| Affine::skew(-angle.to_radians().tan() as f64, 0.0));

    let embolden = if FONT_EMBOLDEN_ENABLED {
        font_embolden(font_size as f64, color, transform)
    } else {
        kurbo::Vec2::default()
    };

    let normalized_coords: &[i16] = bytemuck::cast_slice(run.normalized_coords());
    scene.draw_glyphs(
        run.font(),
        font_size,
        if FONT_EMBOLDEN_ENABLED {
            GlyphPixelSnap::Baseline
        } else {
            GlyphPixelSnap::Hinted
        },
        normalized_coords,
        embolden,
        Fill::NonZero,
        &anyrender::Paint::from(color),
        1.0,
        transform,
        glyph_xform,
        glyph_run
            .positioned_glyphs()
            .take_while(|glyph| !limit.is_finite() || glyph.x + glyph.advance <= limit + 0.01)
            .map(|glyph| anyrender::Glyph {
                id: glyph.id as _,
                x: glyph.x,
                y: glyph.y,
            }),
        AntiAliasing::Enabled,
    );
    kept_end
}

/// The layout-space box covered by a glyph run: its advance horizontally and the font's
/// ascent/descent vertically.
pub(crate) fn glyph_run_rect(glyph_run: &GlyphRun<'_, TextBrush>) -> Rect {
    let metrics = glyph_run.run().font_metrics();
    let x0 = glyph_run.offset() as f64;
    let x1 = x0 + glyph_run.advance() as f64;
    let baseline = glyph_run.baseline() as f64;
    let y0 = baseline - metrics.ascent as f64;
    let y1 = baseline + metrics.descent as f64;
    Rect::new(x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1))
}

/// Draw selection highlight rectangles for the given byte range in a layout.
/// Uses Parley's Selection type for accurate geometry calculation.
pub(crate) fn draw_text_selection(
    scene: &mut impl PaintScene,
    layout: &Layout<TextBrush>,
    transform: Affine,
    selection_start: usize,
    selection_end: usize,
    lines: &std::ops::Range<usize>,
) {
    let anchor = Cursor::from_byte_index(layout, selection_start, Affinity::Downstream);
    let focus = Cursor::from_byte_index(layout, selection_end, Affinity::Downstream);
    let selection = Selection::new(anchor, focus);

    selection.geometry_with(layout, |rect, line_idx| {
        if !lines.contains(&line_idx) {
            return;
        }
        let rect = kurbo::Rect::new(rect.x0, rect.y0, rect.x1, rect.y1);
        scene.fill(
            Fill::NonZero,
            transform,
            SELECTION_COLOR,
            None,
            &rect,
            AntiAliasing::Enabled,
        );
    });
}

/// sarko patch: the caret of an editing host (BaseDocument::caret) at byte `index`.
pub(crate) fn draw_caret(scene: &mut impl PaintScene, layout: &Layout<TextBrush>, transform: Affine, index: usize, color: Color, lines: &std::ops::Range<usize>) {
    let b = Cursor::from_byte_index(layout, index, Affinity::Downstream).geometry(layout, 1.5);
    let rect = kurbo::Rect::new(b.x0, b.y0, b.x1, b.y1);
    // Lines painted one at a time (`vertical-lr`): only with the caret's own line
    let on_line = |line: Line<'_, TextBrush>| {
        let m = line.metrics();
        rect.center().y >= m.block_min_coord as f64 && rect.center().y < m.block_max_coord as f64
    };
    if lines.len() < layout.len() && !layout.lines().skip(lines.start).take(lines.len()).any(on_line) {
        return;
    }
    scene.fill(Fill::NonZero, transform, color, None, &rect, AntiAliasing::Enabled);
}

/// Approximates macOS font smoothing (stem dilation). CoreGraphics dilates each side by an amount
/// in device pixels that grows with the device ppem up to 0.3px (fitted to Safari's ink at 9-72px
/// and 1x-3x scale), and keeps dilating at large sizes, so there is no ppem cutoff. glifo applies
/// the embolden in user units, so the device amounts are divided by the transform's scale.
fn font_embolden(font_size: f64, color: Color, transform: Affine) -> kurbo::Vec2 {
    const MAX_DEVICE_EMBOLDEN: f64 = 0.3;
    let [a, b, c, d, _, _] = transform.as_coeffs();
    let (scale_x, scale_y) = (a.hypot(b), c.hypot(d));
    let device_ppem = font_size * (a * d - b * c).abs().sqrt();
    if scale_x == 0.0 || scale_y == 0.0 || !device_ppem.is_finite() {
        return kurbo::Vec2::default();
    }
    let fs = device_ppem * embolden_scale(color);
    kurbo::Vec2::new(
        (0.0121 * fs).min(MAX_DEVICE_EMBOLDEN) / scale_x,
        (0.015125 * fs).min(MAX_DEVICE_EMBOLDEN) / scale_y,
    )
}

/// Scales Pathfinder's stem-darkening factors by the text's relative luminance. CoreText
/// dilates light text more than dark text; the points are fitted to Safari's ink for text
/// colours from black to white on black and white backgrounds.
fn embolden_scale(color: Color) -> f64 {
    const POINTS: [(f64, f64); 4] = [(0.1, 0.5), (0.125, 0.72), (0.35, 0.72), (1.0, 1.3)];
    let lum = color.discard_alpha().relative_luminance() as f64;
    let mut prev = POINTS[0];
    if lum <= prev.0 {
        return prev.1;
    }
    for point in &POINTS[1..] {
        if lum <= point.0 {
            return prev.1 + (point.1 - prev.1) * (lum - prev.0) / (point.0 - prev.0);
        }
        prev = *point;
    }
    prev.1
}
