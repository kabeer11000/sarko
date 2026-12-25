//! sarko patch: painting of multi-column boxes (blitz-dom layout/multicol.rs): the column
//! rules, then the content once per column slice, clipped to the slice and moved to it.

use super::{ChildPart, ElementCx};
use crate::color::ToColorColor as _;
use anyrender::{AntiAliasing, PaintScene};
use blitz_dom::Multicol;
use kurbo::{Affine, Point, Rect, Vec2};
use peniko::{BlendMode, Fill};
use style::values::specified::BorderStyle;

impl ElementCx<'_, '_> {
    /// `self.transform` is the box's (scrolled) content transform.
    pub(super) fn draw_multicol(
        &mut self,
        scene: &mut impl PaintScene,
        columns: &Multicol,
        content_position: Point,
        clip_rect: Rect,
    ) {
        let base = self.transform;
        self.draw_children_part(scene, base, clip_rect, ChildPart::Below);
        self.draw_column_rules(scene, columns);
        let scale = self.scale;
        for fragment in &columns.frags {
            // Whole device pixels, as layout rounding is (see render_element).
            let offset = Vec2::new(
                (fragment.dx as f64 * scale).round(),
                (fragment.dy as f64 * scale).round(),
            );
            let transform = base * Affine::translate(offset);
            // The first and last slices are unbounded: cut to the target, so the clip path
            // keeps its precision.
            let target = Rect::new(
                self.context.initial_x,
                self.context.initial_y,
                self.context.initial_x + self.context.width as f64,
                self.context.initial_y + self.context.height as f64,
            );
            let bounds = transform.inverse().transform_rect_bbox(target);
            let slice = bounds.intersect(Rect::new(
                bounds.x0,
                (fragment.start as f64 * scale).round(),
                bounds.x1,
                (fragment.end as f64 * scale).round(),
            ));
            let screen = Affine::translate((-self.context.initial_x, -self.context.initial_y)) * transform;
            let visible = clip_rect.intersect(screen.transform_rect_bbox(slice));
            if visible.width() <= 0.0 || visible.height() <= 0.0 {
                continue;
            }
            self.transform = transform;
            self.context.layer_manager.maybe_with_layer(
                scene,
                columns.frags.len() > 1,
                BlendMode::default(),
                1.0,
                transform,
                &slice,
                None,
                None,
                |scene| {
                    self.draw_inline_layout(scene, content_position);
                    self.draw_children_part(scene, transform, visible, ChildPart::Sliced);
                },
            );
        }
        self.transform = base;
        self.draw_marker(scene, content_position);
        self.draw_children_part(scene, base, clip_rect, ChildPart::Above);
    }

    fn draw_column_rules(&self, scene: &mut impl PaintScene, columns: &Multicol) {
        let rule = self.style.get_column();
        let style = rule.column_rule_style;
        let width = rule.column_rule_width.0.to_f64_px();
        if matches!(style, BorderStyle::None | BorderStyle::Hidden) || width <= 0.0 {
            return;
        }
        let color = rule
            .column_rule_color
            .resolve_to_absolute(&self.style.get_inherited_text().color)
            .as_srgb_color();
        let k = self.scale;
        let w = (width * k).round().max(1.0);
        for &(x, top, bottom) in &columns.rules {
            let left = (x as f64 * k - w / 2.0).round();
            let (top, bottom) = ((top as f64 * k).round(), (bottom as f64 * k).round());
            let mut fill = |x: f64, width: f64, y0: f64, y1: f64| {
                let rect = Rect::new(x, y0, x + width, y1);
                scene.fill(Fill::NonZero, self.transform, color, None, &rect, AntiAliasing::Enabled);
            };
            match style {
                BorderStyle::Double if w >= 3.0 => {
                    let third = (w / 3.0).round();
                    fill(left, third, top, bottom);
                    fill(left + w - third, third, top, bottom);
                }
                BorderStyle::Dashed | BorderStyle::Dotted => {
                    let dash = if style == BorderStyle::Dashed { 3.0 * w } else { w };
                    let mut y = top;
                    while y < bottom {
                        fill(left, w, y, (y + dash).min(bottom));
                        y += 2.0 * dash;
                    }
                }
                _ => fill(left, w, top, bottom),
            }
        }
    }
}
