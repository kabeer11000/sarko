use super::ElementCx;
use super::background::get_cyclic;
use crate::color::{Color, ToColorColor as _};
use anyrender::{BoxShadowKind, NonUniformRoundedRect, PaintScene};
use blitz_dom::CopyStyleGetters;
use crate::kurbo_css::{CornerShapes, CssBoxKind};
use kurbo::{Affine, Shape as _, Vec2};
use peniko::Fill;
use style::properties::generated::longhands::background_clip::single_value::computed_value::T as StyloBackgroundClip;
use style::values::computed::BoxShadow;

impl ElementCx<'_, '_> {
    pub(super) fn draw_outset_box_shadow(&self, scene: &mut impl PaintScene) {
        let box_shadow = &self.style.get_effects().box_shadow.0;
        if !box_shadow.iter().any(|s| !s.inset) {
            return;
        }

        let current_color = self.style.clone_color();
        let opacity = self.style.get_effects().opacity;
        let bg_styles = self.style.get_background();
        let bg_color = bg_styles
            .background_color
            .resolve_to_absolute(&current_color)
            .as_srgb_color();
        // The background color is clipped by the clip of the last background layer
        let layer_count = bg_styles.background_image.0.len();
        let bg_clip = *get_cyclic(&bg_styles.background_clip.0, layer_count - 1);
        let bg_covers_border_box = bg_clip == StyloBackgroundClip::BorderBox;
        // Only paint the shadow outside of the border box if it could otherwise be seen
        // through the element
        let bg_is_opaque = bg_color.components[3] >= 1.0;
        let clip_to_box = opacity < 1.0
            || !bg_is_opaque
            || !bg_covers_border_box
            || self.context.canvas_background_node_id == Some(self.node.id);

        let border_box = self.frame.rounded_box_shape(CssBoxKind::BorderBox);
        for shadow in box_shadow.iter().filter(|s| !s.inset).rev() {
            self.draw_box_shadow(
                scene,
                shadow,
                &border_box,
                if clip_to_box {
                    BoxShadowKind::Outset
                } else {
                    BoxShadowKind::OutsetUnclipped
                },
            );
        }
    }

    pub(super) fn draw_inset_box_shadow(&self, scene: &mut impl PaintScene) {
        let box_shadow = &self.style.get_effects().box_shadow.0;
        if !box_shadow.iter().any(|s| s.inset) {
            return;
        }

        let padding_box = self.frame.rounded_box_shape(CssBoxKind::PaddingBox);
        for shadow in box_shadow.iter().filter(|s| s.inset).rev() {
            self.draw_box_shadow(scene, shadow, &padding_box, BoxShadowKind::Inset);
        }
    }

    fn draw_box_shadow(
        &self,
        scene: &mut impl PaintScene,
        shadow: &BoxShadow,
        box_shape: &NonUniformRoundedRect,
        kind: BoxShadowKind,
    ) {
        let shadow_color = shadow
            .base
            .color
            .resolve_to_absolute(&self.style.clone_color())
            .as_srgb_color();
        if shadow_color.components[3] == 0.0 {
            return;
        }
        let shadow_color: Color = shadow_color;

        let offset = Vec2::new(
            shadow.base.horizontal.px() as f64,
            shadow.base.vertical.px() as f64,
        ) * self.scale;
        let spread = shadow.spread.px() as f64 * self.scale;
        // The standard deviation of a CSS shadow's blur is half of its blur radius
        let std_dev = shadow.base.blur.px() as f64 * self.scale / 2.0;

        // sarko patch: with corner-shape the shadow is the border contour path at the spread.
        // ponytail: blurred shaped shadows fall back to the rounded-rect shadow; blur the
        // contour (a filter layer) when sites need it.
        if let Some(shapes) = self.frame.corner_shapes.filter(|_| std_dev == 0.0) {
            return self.draw_shaped_box_shadow(scene, &shapes, offset, spread, shadow_color, kind);
        }

        scene.draw_box_shadow(
            self.transform,
            box_shape,
            offset,
            spread,
            std_dev,
            shadow_color,
            kind,
        );
    }
}

impl ElementCx<'_, '_> {
    /// An unblurred `box-shadow` of a box with shaped corners (css-borders-4 3.9.4: the border
    /// contour path at the inset between the border edge and the shadow's edge).
    fn draw_shaped_box_shadow(
        &self,
        scene: &mut impl PaintScene,
        shapes: &CornerShapes,
        offset: Vec2,
        spread: f64,
        color: Color,
        kind: BoxShadowKind,
    ) {
        let shift = Affine::translate(offset);
        let frame = &self.frame;
        let (clip, paint) = match kind {
            BoxShadowKind::Outset | BoxShadowKind::OutsetUnclipped => {
                let mut shadow = shapes.contour(frame.border_box.inflate(spread, spread));
                shadow.apply_affine(shift);
                let clip = (kind == BoxShadowKind::Outset).then(|| {
                    // Everything but the box itself.
                    let reach = shadow.bounding_box().union(frame.border_box).inflate(1.0, 1.0);
                    let mut clip = reach.to_path(0.1);
                    clip.extend(shapes.contour(frame.border_box).reverse_subpaths());
                    clip
                });
                (clip, shadow)
            }
            BoxShadowKind::Inset => {
                let padding_box = frame.padding_box();
                let mut hole = shapes.contour(padding_box.inflate(-spread, -spread));
                hole.apply_affine(shift);
                let reach = offset.hypot() + spread.abs() + 1.0;
                let mut paint = padding_box.inflate(reach, reach).to_path(0.1);
                paint.extend(hole.reverse_subpaths());
                (Some(shapes.contour(padding_box)), paint)
            }
        };
        if paint.elements().is_empty() {
            return;
        }
        if let Some(clip) = &clip {
            scene.push_clip_layer(Fill::NonZero, self.transform, clip);
        }
        scene.fill(Fill::NonZero, self.transform, color, None, &paint, anyrender::AntiAliasing::Enabled);
        if clip.is_some() {
            scene.pop_layer();
        }
    }
}
