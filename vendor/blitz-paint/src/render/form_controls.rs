use super::ElementCx;
use crate::color::{Color, ToColorColor as _};
use anyrender::{AntiAliasing, PaintScene};
use blitz_dom::CopyStyleGetters;
use blitz_dom::local_name;
use kurbo::{Affine, BezPath, Cap, Circle, Join, Point, RoundedRect, Stroke, Vec2};
use peniko::Fill;

impl ElementCx<'_, '_> {
    pub(super) fn draw_input(&self, scene: &mut impl PaintScene) {
        if self.element.name.local != local_name!("input") {
            return;
        }
        let Some(checked) = self.element.checkbox_input_checked() else {
            return;
        };

        let type_attr = self.node.attr(local_name!("type"));
        let disabled = self.node.attr(local_name!("disabled")).is_some();

        // TODO this should be coming from css accent-color, but I couldn't find how to retrieve it
        let accent_color = if disabled {
            Color::from_rgba8(209, 209, 209, 255)
        } else {
            self.style.clone_color().as_srgb_color()
        };

        let width = self.frame.border_box.width();
        let height = self.frame.border_box.height();
        let min_dimension = width.min(height);
        let scale = (min_dimension - 4.0).max(0.0) / 16.0;

        let frame = self.frame.border_box.to_rounded_rect(scale * 2.0);

        match type_attr {
            Some("checkbox") => {
                draw_checkbox(scene, checked, frame, self.transform, accent_color, scale);
            }
            Some("radio") => {
                let center = frame.center();
                draw_radio_button(scene, checked, center, self.transform, accent_color, scale);
            }
            _ => {}
        }
    }
}

impl ElementCx<'_, '_> {
    /// sarko patch: a drop-down `<select>` (blitz-dom layout/select.rs): the selected option's
    /// label, vertically centred and clipped to the content box, and with native appearance an
    /// arrow at the end of the content box.
    pub(super) fn draw_select(&self, scene: &mut impl PaintScene) {
        let Some(layout) = self.element.select_label.as_deref() else {
            return;
        };
        let content = self.frame.content_box();
        let color = self.style.clone_color().as_srgb_color();
        let arrow = blitz_dom::select::has_arrow(&self.style);
        let (inset, arrow_w) = if arrow {
            (blitz_dom::select::TEXT_INSET as f64 * self.scale, blitz_dom::select::ARROW_WIDTH as f64 * self.scale)
        } else {
            (0.0, 0.0)
        };
        let clip = kurbo::Rect::new(content.x0, content.y0, (content.x1 - arrow_w).max(content.x0), content.y1);
        let y = content.y0 + ((content.height() - layout.height() as f64) / 2.0).max(0.0);
        scene.push_clip_layer(Fill::NonZero, self.transform, &clip);
        crate::text::stroke_text(
            scene,
            layout.lines(),
            self.context.dom,
            self.transform * Affine::translate((content.x0 + inset, y)),
            crate::text::TextPaintOptions { scale: self.scale, brush_override: Some(color), turned: false },
            self.node.id,
            &mut self.context.draw_text_context.borrow_mut(),
            None,
        );
        scene.pop_layer();
        if arrow {
            let (cx, cy, s) = (content.x1 - arrow_w / 2.0, content.center().y, self.scale);
            let mut path = BezPath::new();
            path.move_to((cx - 4.0 * s, cy - 2.0 * s));
            path.line_to((cx, cy + 2.0 * s));
            path.line_to((cx + 4.0 * s, cy - 2.0 * s));
            let stroke = Stroke::new(1.5 * s).with_caps(Cap::Round).with_join(Join::Round);
            scene.stroke(&stroke, self.transform, color, None, &path, AntiAliasing::Enabled);
        }
    }
}

fn draw_checkbox(
    scene: &mut impl PaintScene,
    checked: bool,
    frame: RoundedRect,
    transform: Affine,
    accent_color: Color,
    scale: f64,
) {
    if checked {
        scene.fill(
            Fill::NonZero,
            transform,
            accent_color,
            None,
            &frame,
            AntiAliasing::Enabled,
        );
        //Tick code derived from masonry
        let mut path = BezPath::new();
        path.move_to((2.0, 9.0));
        path.line_to((6.0, 13.0));
        path.line_to((14.0, 2.0));

        path.apply_affine(Affine::translate(Vec2 { x: 2.0, y: 1.0 }).then_scale(scale));

        let style = Stroke {
            width: 2.0 * scale,
            join: Join::Round,
            miter_limit: 10.0,
            start_cap: Cap::Round,
            end_cap: Cap::Round,
            dash_pattern: Default::default(),
            dash_offset: 0.0,
        };

        scene.stroke(
            &style,
            transform,
            Color::WHITE,
            None,
            &path,
            AntiAliasing::Enabled,
        );
    } else {
        scene.fill(
            Fill::NonZero,
            transform,
            Color::WHITE,
            None,
            &frame,
            AntiAliasing::Enabled,
        );
        scene.stroke(
            &Stroke::default(),
            transform,
            accent_color,
            None,
            &frame,
            AntiAliasing::Enabled,
        );
    }
}

fn draw_radio_button(
    scene: &mut impl PaintScene,
    checked: bool,
    center: Point,
    transform: Affine,
    accent_color: Color,
    scale: f64,
) {
    let outer_ring = Circle::new(center, 8.0 * scale);
    let gap = Circle::new(center, 6.0 * scale);
    let inner_circle = Circle::new(center, 4.0 * scale);
    if checked {
        scene.fill(
            Fill::NonZero,
            transform,
            accent_color,
            None,
            &outer_ring,
            AntiAliasing::Enabled,
        );
        scene.fill(
            Fill::NonZero,
            transform,
            Color::WHITE,
            None,
            &gap,
            AntiAliasing::Enabled,
        );
        scene.fill(
            Fill::NonZero,
            transform,
            accent_color,
            None,
            &inner_circle,
            AntiAliasing::Enabled,
        );
    } else {
        const GRAY: Color = color::palette::css::GRAY;
        scene.fill(
            Fill::NonZero,
            transform,
            GRAY,
            None,
            &outer_ring,
            AntiAliasing::Enabled,
        );
        scene.fill(
            Fill::NonZero,
            transform,
            Color::WHITE,
            None,
            &gap,
            AntiAliasing::Enabled,
        );
    }
}
