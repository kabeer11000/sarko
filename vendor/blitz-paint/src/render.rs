mod background;
mod border;
mod border_image;
mod box_shadow;
mod clip_path;
mod columns; // sarko patch
mod form_controls;
pub(crate) mod inline_box; // sarko patch
mod mask;
mod table_borders; // sarko patch

use blitz_dom::CopyStyleGetters;
use std::cell::RefCell;
use std::collections::HashMap;
// sarko patch: `std::sync::Arc` and `crate::filters::convert_filters` imports removed (layer
// filters are no longer passed to the backend; see effects.rs).

use super::kurbo_css::CssBox;
use crate::blend::convert_blend_mode;
use crate::color::{Color, ToColorColor};
use crate::debug_overlay::render_debug_overlay;
use crate::kurbo_css::NonUniformRoundedRectRadii;
use crate::layers::LayerManager;
use crate::sizing::compute_object_fit;
use crate::text::{DrawTextContext, TextPaintOptions};
use crate::{CustomWidgetSceneMap, SELECTION_COLOR};
use anyrender::{AntiAliasing, PaintScene, Scene};
use blitz_dom::node::{
    ListItemLayout, ListItemLayoutPosition, Marker, NodeData, TextInputData,
    TextNodeData,
};
use blitz_dom::{BaseDocument, ElementData, Node, NodeId, local_name};
use blitz_traits::devtools::DevtoolSettings;
use blitz_traits::events::Point as BlitzPoint;

use style::values::computed::{BorderCornerRadius, ColorOrAuto};
use style::{
    properties::{
        ComputedValues, generated::longhands::visibility::computed_value::T as StyloVisibility,
        style_structs::Font,
    },
    values::{
        computed::{CSSPixelLength, Contain, Overflow},
        specified::box_::{DisplayInside, DisplayOutside},
        specified::image::ImageRendering,
    },
};

use kurbo::{self, Affine, Insets, Point, Rect, Shape, Size, Stroke, Vec2};
use peniko::{self, BlendMode, Fill, ImageData, ImageSampler};
use style::computed_values::isolation::T as Isolation;
use style::values::generics::color::GenericColor;
use taffy::Layout;

/// An opacity just below 1.0, used to force the renderer to allocate an isolated
/// buffer for mask and text-clip isolation layers. Renderers (e.g. vello_cpu) may optimize
/// layers with `Mix::Normal`/`Compose::SrcOver` and an opacity of exactly 1.0 into
/// plain non-isolated clip layers, in which case the mask layer (or `Compose::DestIn`
/// text-clip layer) would erase the backdrop behind the element rather than just the
/// element's own content.
pub(super) const ALMOST_OPAQUE: f32 = 1.0 - f32::EPSILON;

/// A view of the track positions reported by taffy in physical (left-to-right /
/// top-to-bottom) order. Taffy reports tracks in logical order, which for RTL grid
/// containers is physically reversed.
#[derive(Clone, Copy)]
pub(crate) struct PhysicalTracks<'a> {
    positions: &'a [taffy::Line<f32>],
    reversed: bool,
}

impl<'a> PhysicalTracks<'a> {
    pub(crate) fn from_tracks<S: taffy::CheapCloneStr>(
        tracks: &'a taffy::DetailedGridTracksInfo<S>,
    ) -> Self {
        let positions = tracks.positions.as_slice();
        let reversed = positions
            .first()
            .zip(positions.last())
            .is_some_and(|(first, last)| first.start > last.start);
        Self {
            positions,
            reversed,
        }
    }

    fn get(self, index: usize) -> taffy::Line<f32> {
        if self.reversed {
            self.positions[self.positions.len() - 1 - index]
        } else {
            self.positions[index]
        }
    }

    /// Iterate track positions in physical order
    pub(crate) fn iter(self) -> impl ExactSizeIterator<Item = taffy::Line<f32>> + 'a {
        (0..self.positions.len()).map(move |index| self.get(index))
    }

    /// The physical start position of the first track
    pub(crate) fn origin(self) -> f32 {
        if self.positions.is_empty() {
            0.0
        } else {
            self.get(0).start
        }
    }

    /// Total distance from the start of the first track to the end of the last track
    pub(crate) fn span(self) -> f32 {
        if self.positions.is_empty() {
            0.0
        } else {
            self.get(self.positions.len() - 1).end - self.get(0).start
        }
    }
}

/// A short-lived struct which holds a bunch of parameters for rendering a scene so
/// that we don't have to pass them down as parameters
pub struct BlitzDomPainter<'dom, 'a> {
    /// Input parameters (read only) for generating the Scene
    pub(crate) dom: &'dom BaseDocument,
    pub(crate) scale: f64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) initial_x: f64,
    pub(crate) initial_y: f64,
    /// The id of the document's root element (cached to avoid re-resolving it for every element)
    pub(crate) root_element_id: Option<NodeId>,
    pub(crate) canvas_background_node_id: Option<NodeId>,
    /// Scrollbar hover/drag state, resolved once per scene like the root element
    #[cfg(feature = "scrollbars")]
    pub(crate) hovered_scrollbar: Option<blitz_dom::node::ScrollbarRef>,
    #[cfg(feature = "scrollbars")]
    pub(crate) scrollbar_drag_target: Option<blitz_dom::node::ScrollbarRef>,
    pub(crate) layer_manager: LayerManager,
    /// Reusable scratch allocations shared by all text layouts painted for this document.
    pub(crate) draw_text_context: RefCell<DrawTextContext>,
    /// Cached selection ranges for O(1) lookup: node_id -> (start_offset, end_offset)
    pub(crate) selection_ranges: HashMap<NodeId, (usize, usize)>,

    // Pre-computed `Scene`s for each CustomWidget
    pub(crate) custom_widget_scenes: &'a CustomWidgetSceneMap,

    // sarko patch: software filters (effects.rs).
    /// Offscreen filter pass: paint this element without its own filter, opacity, mask,
    /// clip-path, blend mode and `clip` (those are applied around the filtered image).
    pub(crate) raw_node: Option<NodeId>,
    /// Backdrop pass: stop painting when this element is reached (everything painted before
    /// it is its backdrop).
    pub(crate) stop_at: Option<NodeId>,
    pub(crate) stopped: std::cell::Cell<bool>,
    /// Offscreen passes do not run backdrop filters (bounds recursion; see effects.rs).
    pub(crate) nested: bool,
    /// Filtered images reused across frames (effects::EffectsCache), if the embedder keeps one.
    pub(crate) fx_cache: Option<&'a RefCell<crate::effects::EffectsCache>>,
    /// sarko patch: root scroll to paint at instead of the document's (a compositor painting a
    /// band of the page). Viewport-fixed boxes keep cancelling the document's scroll, so they
    /// come out shifted by the difference (the embedder moves them back).
    pub(crate) scroll_override: Option<blitz_dom::Point<f64>>,
    /// sarko patch: with `scroll_override`, where the viewport sits in the painted band
    /// (`background-attachment: fixed` is positioned against it).
    pub(crate) band_viewport: Option<kurbo::Rect>,
    /// sarko patch: paint only elements touching this rectangle (screen coordinates, device
    /// px) instead of the viewport: a partial repaint of the boxes CSS animations changed.
    pub(crate) cull: Option<Rect>,
}

impl<'dom, 'a> BlitzDomPainter<'dom, 'a> {
    /// Create a new BlitzDomPainter for the given document
    pub fn new(
        dom: &'dom BaseDocument,
        scale: f64,
        width: u32,
        height: u32,
        initial_x: f64,
        initial_y: f64,
        custom_widget_scenes: &'a CustomWidgetSceneMap,
    ) -> Self {
        let selection_ranges: HashMap<NodeId, (usize, usize)> = dom
            .get_text_selection_ranges()
            .into_iter()
            .map(|(node_id, start, end)| (node_id, (start, end)))
            .collect();

        let layer_manager = LayerManager::default();
        let root_element_id = dom.try_root_element().map(|el| el.id);
        // sarko patch: a root without a box propagates no background to the canvas
        let canvas_background_node_id = dom.try_root_element().filter(|root| root.primary_styles().is_none_or(|s| !s.clone_display().is_none())).and_then(|root| {
            let styles = root.primary_styles();
            let color = styles
                .as_ref()
                .map_or(&GenericColor::TRANSPARENT_BLACK, |s| {
                    s.get_background_color()
                });
            // sarko patch: a body does not propagate past containment (css-contain-2 section 2)
            let contained = |s: &style::properties::ComputedValues| !s.get_box().slow_clone_contain().is_empty();
            // sarko patch: a root with a background image keeps it
            let image = styles.as_deref().is_some_and(|s| {
                let images = &s.get_background().background_image.0;
                images.iter().any(|image| !matches!(image, style::values::computed::Image::None))
            });
            if *color == GenericColor::TRANSPARENT_BLACK && !image && !styles.as_deref().is_some_and(|s| contained(s)) {
                root.children.iter().find_map(|id| {
                    dom.get_node(*id)
                        .filter(|node| node.data.is_element_with_tag_name(&local_name!("body")))
                        .filter(|node| node.primary_styles().is_some_and(|s| !s.clone_display().is_none() && !s.clone_display().is_contents() && !contained(&s))) // sarko patch: a body without a box has no canvas background
                        .map(|body| body.id)
                })
            } else {
                Some(root.id)
            }
        });

        Self {
            dom,
            scale,
            width,
            height,
            initial_x,
            initial_y,
            root_element_id,
            canvas_background_node_id,
            #[cfg(feature = "scrollbars")]
            hovered_scrollbar: dom.hovered_scrollbar(),
            #[cfg(feature = "scrollbars")]
            scrollbar_drag_target: dom.scrollbar_drag_target(),
            layer_manager,
            draw_text_context: RefCell::new(DrawTextContext::default()),
            selection_ranges,
            custom_widget_scenes,
            raw_node: None,
            stop_at: None,
            stopped: std::cell::Cell::new(false),
            nested: false,
            fx_cache: None,
            scroll_override: None,
            band_viewport: None,
            cull: None,
        }
    }

    // sarko patch: a painter for an offscreen pass whose pixel (0, 0) is at (x0, y0) of this
    // painter's target.
    fn offscreen_painter(&self, x0: f64, y0: f64) -> BlitzDomPainter<'dom, 'a> {
        let mut p = BlitzDomPainter::new(
            self.dom,
            self.scale,
            self.width,
            self.height,
            self.initial_x - x0,
            self.initial_y - y0,
            self.custom_widget_scenes,
        );
        p.nested = true;
        p.fx_cache = self.fx_cache;
        p
    }

    // sarko patch: the viewport in target coordinates.
    fn target_viewport(&self) -> Rect {
        Rect::new(
            self.initial_x,
            self.initial_y,
            self.initial_x + self.width as f64,
            self.initial_y + self.height as f64,
        )
    }

    /// sarko patch: paints `node_id` (without its own effects) into an offscreen pixmap,
    /// runs the filter chain on it and draws the result into `scene`.
    fn draw_filtered(
        &self,
        scene: &mut impl PaintScene,
        node_id: NodeId,
        parent_style_transform: Affine,
        transform: Affine,
        local_bounds: Rect,
        ops: &[crate::effects::Op],
    ) {
        use crate::effects;
        let grow = effects::expansion(ops);
        let want = effects::expand(transform.transform_rect_bbox(local_bounds), grow);
        let limit = effects::expand(self.target_viewport(), grow);
        let Some(r) = effects::region(want, limit) else {
            return;
        };
        let t0 = std::time::Instant::now();
        // Large blurs run at 1/k resolution (effects::downscale): the region is recorded in
        // target pixels and replayed k times smaller, and the image is drawn k times larger.
        let k = effects::downscale(ops);
        let (w, h) = effects::scaled_size(r, k);
        let mut sub = self.offscreen_painter(r.x0, r.y0);
        sub.raw_node = Some(node_id);
        let clip = Rect::new(0.0, 0.0, r.width(), r.height()) + Vec2::new(-sub.initial_x, -sub.initial_y);
        let image = effects::filtered(self.fx_cache, w, h, k, &effects::scale_ops(ops, k), false, |s| {
            sub.render_element(s, node_id, Affine::translate((-r.x0, -r.y0)) * parent_style_transform, clip)
        });
        scene.fill(
            Fill::NonZero,
            Affine::translate((r.x0, r.y0)) * Affine::scale(k),
            effects::brush(image, k).as_ref(),
            None,
            &Rect::new(0.0, 0.0, w as f64, h as f64),
            AntiAliasing::Enabled,
        );
        if !self.nested {
            effects::add_effects_time(t0);
        }
    }

    /// sarko patch: `backdrop-filter`: repaints everything before `node_id` under its border
    /// box into an offscreen pixmap, filters it and fills the border box shape with it.
    fn draw_backdrop(
        &self,
        scene: &mut impl PaintScene,
        node_id: NodeId,
        transform: Affine,
        shape: &kurbo::BezPath,
        ops: &[crate::effects::Op],
    ) {
        use crate::effects;
        if transform.determinant().abs() < 1e-9 {
            return;
        }
        let grow = effects::expansion(ops);
        let want = effects::expand(transform.transform_rect_bbox(shape.bounding_box()), grow);
        let Some(r) = effects::region(want, self.target_viewport()) else {
            return;
        };
        let t0 = std::time::Instant::now();
        let k = effects::downscale(ops);
        let (w, h) = effects::scaled_size(r, k);
        let ops = effects::scale_ops(ops, k);
        // The embedder's compositor can filter the pixels already rendered under the element
        // (no second paint walk); else repaint everything before the element offscreen.
        let image = match effects::gpu_backdrop(r, w, h, k, &ops) {
            Some(image) => image,
            None => {
                let mut sub = self.offscreen_painter(r.x0, r.y0);
                sub.stop_at = Some(node_id);
                let clip = Rect::new(0.0, 0.0, r.width(), r.height()) + Vec2::new(-sub.initial_x, -sub.initial_y);
                effects::filtered(self.fx_cache, w, h, k, &ops, true, |s| sub.paint_root(s, clip))
            }
        };
        scene.fill(
            Fill::NonZero,
            transform,
            effects::brush(image, k).as_ref(),
            Some(transform.inverse() * Affine::translate((r.x0, r.y0)) * Affine::scale(k)),
            shape,
            AntiAliasing::Enabled,
        );
        effects::add_effects_time(t0);
    }

    /// Draw the current tree to current render surface
    /// Eventually we'll want the surface itself to be passed into the render function, along with things like the viewport
    ///
    /// This assumes styles are resolved and layout is complete.
    /// Make sure you do those before trying to render
    pub fn paint_scene(&self, scene: &mut impl PaintScene) {
        if self.dom.has_pending_critical_resources() {
            return;
        }

        // The root clip rectangle is the viewport (in screen coordinates, with the
        // initial offset already subtracted). Elements outside of this are culled, and
        // scrollports narrow this rectangle further for their descendants.
        let viewport_clip_rect = self.cull.unwrap_or(Rect::new(0.0, 0.0, self.width as f64, self.height as f64));
        self.paint_root(scene, viewport_clip_rect);

        // Render debug overlay
        if self.dom.devtools().highlight_hover {
            if let Some(node_id) = self.dom.as_ref().get_hover_node_id() {
                render_debug_overlay(
                    scene,
                    self.dom,
                    node_id,
                    self.scale,
                    self.initial_x,
                    self.initial_y,
                );
            }
        }
        if let Some(node_id) = self.dom.devtools().highlight_node {
            // Only nodes with element data have a layout to visualise
            if self
                .dom
                .as_ref()
                .get_node(node_id)
                .is_some_and(|node| node.element_data().is_some())
            {
                render_debug_overlay(
                    scene,
                    self.dom,
                    node_id,
                    self.scale,
                    self.initial_x,
                    self.initial_y,
                );
            }
        }
    }

    // sarko patch: split out of paint_scene so that backdrop passes can repaint a region.
    fn paint_root(&self, scene: &mut impl PaintScene, viewport_clip_rect: Rect) {
        // Simply render the document (the root element (note that this is not the same as the root node)))
        // scene.reset();
        // sarko patch: a compositor painting a band of the page passes its own scroll origin
        // (viewport-fixed boxes still use the document's: see `scroll_override`).
        let viewport_scroll = self.scroll_override.unwrap_or_else(|| self.dom.as_ref().viewport_scroll());

        // A document without a root element (e.g. an empty iframe sub-document) has
        // nothing to paint.
        let Some(root_element) = self.dom.as_ref().try_root_element() else {
            return;
        };
        let root_id = root_element.id;
        let bg_width = (self.width as f32).max(root_element.final_layout().size.width);
        let bg_height = (self.height as f32).max(root_element.final_layout().size.height);

        let background_color = self
            .canvas_background_node_id
            .and_then(|id| self.dom.get_node(id))
            .and_then(|node| node.primary_styles())
            .map(|style| {
                let current_color = style.clone_color();
                style
                    .get_background_color()
                    .resolve_to_absolute(&current_color)
            });

        if let Some(bg_color) = background_color {
            let bg_color = bg_color.as_srgb_color();
            let rect = Rect::from_origin_size(
                (self.initial_x, self.initial_y),
                (bg_width as f64, bg_height as f64),
            );
            scene.fill(
                Fill::NonZero,
                Affine::IDENTITY,
                bg_color,
                None,
                &rect,
                AntiAliasing::Enabled,
            );
        }

        self.render_element(
            scene,
            root_id,
            // sarko patch: scroll offsets move content by whole device pixels (layout is
            // rounded to device pixels too, blitz-dom `round_k`); a fractional offset would put
            // every edge and glyph between pixels.
            Affine::translate(Vec2 {
                x: self.initial_x - (viewport_scroll.x * self.scale).round(),
                y: self.initial_y - (viewport_scroll.y * self.scale).round(),
            }),
            viewport_clip_rect,
        );
    }

    /// sarko patch: the part of the scene painted now, in scene coordinates
    pub(crate) fn view_rect(&self) -> Rect {
        self.cull.unwrap_or(Rect::new(0.0, 0.0, self.width as f64, self.height as f64)) + Vec2::new(self.initial_x, self.initial_y)
    }

    fn node_transform(&self, node: &Node, parent: Affine) -> Affine {
        let location = node.final_layout().location;
        parent
            * Affine::translate(Vec2::new(location.x as f64, location.y as f64) * self.scale)
            * node.transform().as_deref().copied().unwrap_or_default()
    }

    fn scrolled_transform(&self, node: &Node, transform: Affine) -> Affine {
        // sarko patch: whole device pixels (see render_element's root transform).
        transform.then_translate(Vec2 {
            x: -(node.scroll_offset().x * self.scale).round(),
            y: -(node.scroll_offset().y * self.scale).round(),
        })
    }

    /// Paint an SVG image as its own isolated group, so blend modes inside the image
    /// composite with the image's own content rather than the page behind it.
    #[cfg(feature = "svg")]
    pub(crate) fn draw_svg_image(
        &self,
        scene: &mut impl PaintScene,
        tree: &anyrender_svg::usvg::Tree,
        transform: Affine,
    ) {
        // `1.0 - EPSILON` stops the layer from being demoted to a non-isolating clip layer.
        self.layer_manager.maybe_with_layer(
            scene,
            true,
            BlendMode::default(),
            1.0 - f32::EPSILON,
            Affine::IDENTITY,
            &Rect::new(
                self.initial_x,
                self.initial_y,
                self.initial_x + self.width as f64,
                self.initial_y + self.height as f64,
            ),
            None,
            None,
            |scene| anyrender_svg::render_svg_tree(scene, tree, transform),
        );
    }

    /// The axes in which a node clips its overflow.
    fn clipped_axes(&self, node: &Node, styles: &ComputedValues) -> BlitzPoint<bool> {
        if self.root_element_id == Some(node.id) {
            return BlitzPoint { x: false, y: false };
        }
        let box_style = styles.get_box();
        let contain_paint = box_style.slow_clone_contain().contains(Contain::PAINT) && {
            let display = styles.clone_display();
            let is_internal_table_box_other_than_cell = display.outside()
                == DisplayOutside::InternalTable
                && display.inside() != DisplayInside::TableCell;
            !display.is_inline_flow() && !is_internal_table_box_other_than_cell
        };
        let element = node.element_data();
        let clips_both_axes = element.and_then(|e| e.raster_image_data()).is_some()
            || element.and_then(|e| e.sub_doc_data()).is_some()
            || element.and_then(|e| e.text_input_data()).is_some()
            || contain_paint;
        if clips_both_axes {
            return BlitzPoint { x: true, y: true };
        }
        // Any axis whose overflow is not `visible` clips, which covers scroll containers
        // (hidden, scroll, auto) as well as `clip`. Scroll containers always clip both axes,
        // because those values force a `visible` partner axis to compute to `auto`. So only
        // `overflow: clip` can leave one axis clipped and the other visible.
        BlitzPoint {
            x: !matches!(box_style.overflow_x, Overflow::Visible),
            y: !matches!(box_style.overflow_y, Overflow::Visible),
        }
    }

    fn draw_text_mask(
        &self,
        scene: &mut impl PaintScene,
        node_id: NodeId,
        transform: Affine,
        root: bool,
    ) {
        let node = &self.dom.as_ref().tree()[node_id];
        let Some(styles) = node.primary_styles() else {
            return;
        };
        if styles.clone_display().outside() == DisplayOutside::None
            || (!root && node.is_out_of_flow())
            || styles.get_inherited_box().visibility != StyloVisibility::Visible
            || node.element_data().is_none()
        {
            return;
        }
        let cx = self.element_cx(node, *node.final_layout(), transform, None);
        let clipped_axes = self.clipped_axes(node, &styles);
        let clip = if cx.text_input.is_some() {
            cx.frame.text_input_clip_shape()
        } else {
            overflow_clip_shape(&cx.frame, &cx.style, cx.scale, clipped_axes)
        };
        let pushed = self.layer_manager.maybe_push_layer(
            scene,
            clipped_axes.x || clipped_axes.y,
            BlendMode::default(),
            1.0,
            transform,
            &clip,
            None,
            None,
        );
        let transform = self.scrolled_transform(node, transform);
        if node.flags.is_inline_root() {
            if let Some(layout) = &cx.element.inline_layout_data {
                let layout_box = node.final_layout();
                let x = (layout_box.padding.left + layout_box.border.left) as f64
                    - node.scroll_offset().x;
                let y = (layout_box.padding.top + layout_box.border.top) as f64
                    - node.scroll_offset().y;
                let base = transform * Affine::translate((x * self.scale, y * self.scale));
                // sarko patch: the mask follows the painted text (line-clamp, text-overflow)
                let kept_lines = layout.clamped_lines.unwrap_or(usize::MAX).min(layout.layout.len());
                for (lines, turn) in line_groups(node, layout, kept_lines, self.scale as f32) {
                    crate::text::stroke_text(
                        scene,
                        layout.layout.lines().skip(lines.start).take(lines.len()),
                        self.dom,
                        base * turn,
                        TextPaintOptions {
                            scale: self.scale,
                            brush_override: Some(Color::BLACK),
                            turned: node.vertical_lines().is_some(),
                        },
                        node.id,
                        &mut self.draw_text_context.borrow_mut(),
                        cx.line_markers(layout, lines.start),
                    );
                }
            }
        }
        if let Some(children) = &*node.layout_children.borrow() {
            for &child_id in children {
                // sarko patch: skip a gone node (see render_node).
                let Some(child) = self.dom.as_ref().tree().get(child_id) else { continue };
                self.draw_text_mask(
                    scene,
                    child_id,
                    self.node_transform(child, transform),
                    false,
                );
            }
        }
        self.layer_manager.maybe_pop_layer(scene, pushed);
    }

    /// Renders a node, but is guaranteed that the node is an element
    /// This is because the font_size is calculated from layout resolution and all text is rendered directly here, instead
    /// of a separate text stroking phase.
    ///
    /// In Blitz, text styling gets its attributes from its container element/resolved styles
    /// In other libraries, text gets its attributes from a `text` element - this is not how HTML works.
    ///
    /// Approaching rendering this way guarantees we have all the styles we need when rendering text with not having
    /// to traverse back to the parent for its styles, or needing to pass down styles
    fn render_element(
        &self,
        scene: &mut impl PaintScene,
        node_id: NodeId,
        parent_style_transform: Affine,
        clip_rect: Rect,
    ) {
        // sarko patch: backdrop passes paint only what comes before their element.
        if self.stopped.get() {
            return;
        }
        if self.stop_at == Some(node_id) {
            self.stopped.set(true);
            return;
        }
        let node = &self.dom.as_ref().tree()[node_id];

        // Only draw elements with a style
        let Some(styles) = node.primary_styles() else {
            return;
        };

        // Neither display: none nor display: contents paints a box.
        if styles.clone_display().outside() == DisplayOutside::None {
            return;
        }

        // Hide inputs with type=hidden
        // Implemented here rather than using the style engine for performance reasons
        if node.data.is_element_with_tag_name(&local_name!("input"))
            && node.attr(local_name!("type")) == Some("hidden")
        {
            return;
        }

        // Hide elements with a visibility style other than visible
        if styles.get_inherited_box().visibility != StyloVisibility::Visible {
            return;
        }

        // sarko patch: the back of a flip card.
        if blitz_dom::backface_hidden(node) {
            return;
        }

        let effects = styles.get_effects();
        // sarko patch: software filters (effects.rs). `raw`: this is the offscreen pass of
        // the element's own filter, so its effects are applied by the caller. A filter list of
        // only opacity() folds into the layer alpha; anything else is painted offscreen.
        let raw = self.raw_node == Some(node_id);
        let filter_alpha = crate::effects::opacity_only(&effects.filter.0);
        let soft_filter = !raw && filter_alpha.is_none();
        let opacity = if raw { 1.0 } else { effects.opacity * filter_alpha.unwrap_or(1.0) };
        // sarko patch: composited by the embedder (GpuFilters::detach).
        let detached = !raw
            && !soft_filter
            && convert_blend_mode(effects.mix_blend_mode) == BlendMode::default()
            && crate::effects::gpu_detaches(node_id);
        let (opacity, alpha) = if detached { (1.0, opacity) } else { (opacity, 1.0) };
        if opacity == 0.0 {
            return;
        }
        let has_opacity = opacity < 1.0;

        let clipped_axes = self.clipped_axes(node, &styles);
        let should_clip = clipped_axes.x || clipped_axes.y;
        let is_text_input = node
            .element_data()
            .and_then(|el| el.text_input_data())
            .is_some();

        // Apply padding/border offset to inline root
        let taffy::Layout {
            size,
            border,
            padding,
            ..
        } = *node.final_layout();
        let box_size = Size::new(
            size.width as f64 * self.scale,
            size.height as f64 * self.scale,
        );
        let border_box = Rect::from_origin_size(Point::ORIGIN, box_size);
        let scaled_pb = (padding + border).map(f64::from);
        let content_position = kurbo::Point {
            x: scaled_pb.left,
            y: scaled_pb.top,
        };
        let content_box_size = kurbo::Size {
            width: (size.width as f64 - scaled_pb.left - scaled_pb.right) * self.scale,
            height: (size.height as f64 - scaled_pb.top - scaled_pb.bottom) * self.scale,
        };

        // Don't render things that are out of view
        let overflow = *node.scrollable_overflow();
        // sarko patch: a detached element is painted whole, without its own transform.
        let location = node.final_layout().location;
        let (transform, clip_rect) = if detached {
            let at = parent_style_transform * Affine::translate(Vec2::new(location.x as f64, location.y as f64) * self.scale);
            (at, Rect::new(-1e9, -1e9, 1e9, 1e9))
        } else {
            (self.node_transform(node, parent_style_transform), clip_rect)
        };
        let screen_transform = Affine::translate(Vec2 {
            x: -self.initial_x,
            y: -self.initial_y,
        }) * transform;
        let screen_bbox = screen_transform.transform_rect_bbox(overflow.union(border_box));

        // Cull elements that fall entirely outside the current clip rectangle. In addition to
        // the viewport, `clip_rect` is narrowed by any ancestor scrollport (see below), so this
        // also culls elements scrolled out of view inside a clipping/scrolling container.
        if screen_bbox.x1 < clip_rect.x0
            || screen_bbox.x0 > clip_rect.x1
            || screen_bbox.y1 < clip_rect.y0
            || screen_bbox.y0 > clip_rect.y1
        {
            return;
        }

        // Cull elements whose transformed geometry is not representable in f32 (e.g.
        // `transform: scale(99e99)`): the renderer works in f32 and flattening such paths
        // can attempt to allocate an unbounded number of line segments.
        let f32_max = f64::from(f32::MAX);
        if !screen_bbox.is_finite()
            || [
                screen_bbox.x0,
                screen_bbox.y0,
                screen_bbox.x1,
                screen_bbox.y1,
            ]
            .iter()
            .any(|c| c.abs() > f32_max)
        {
            return;
        }

        // Optimise zero-area (/very small area) clips by not rendering at all
        let clip_area = content_box_size.width * content_box_size.height;
        let overflow_area =
            node.scrollable_overflow().width() * node.scrollable_overflow().height();
        if should_clip && clip_area < 0.01 && overflow_area < 0.01 {
            return;
        }

        #[cfg(feature = "custom-widget")]
        let custom_widget_scene = self.custom_widget_scenes.get(&(self.dom.id(), node_id));
        #[cfg(not(feature = "custom-widget"))]
        let custom_widget_scene = None;

        // Apply CSS transform property (where transforms are 2d)
        let mut cx = self.element_cx(node, *node.final_layout(), transform, custom_widget_scene);

        // If this element clips its overflow it establishes a scrollport: narrow the clip
        // rectangle passed to descendants to the visible (clipped) region so that content
        // scrolled out of view is culled rather than drawn and clipped away. The box used
        // here matches the clip applied to the content below.
        let child_clip_rect = if should_clip {
            let clip_box = if is_text_input {
                cx.frame.text_input_clip_shape()
            } else {
                overflow_clip_shape(&cx.frame, &cx.style, cx.scale, clipped_axes)
            };
            clip_rect.intersect(screen_transform.transform_rect_bbox(clip_box.bounding_box()))
        } else {
            clip_rect
        };

        // Compute clip-path (if any) and wrap all rendering in a clip layer
        let clip_path_shape = cx.clip_path_shape();
        let has_clip_path = clip_path_shape.is_some();
        let default_clip = cx.frame.border_box_path();
        let mut clip_path_for_layer = clip_path_shape.unwrap_or(default_clip);
        clip_path_for_layer.apply_affine(Affine::scale(self.scale));

        // CSS 2 `clip` property (absolutely positioned elements only). Applies to the whole of
        // the element's rendering (including outlines and shadows), so it is the outermost layer.
        let css_clip_rect = cx.css_clip_rect().filter(|_| !raw); // sarko patch
        if css_clip_rect.is_some_and(|rect| rect.is_zero_area()) {
            return;
        }
        if detached {
            let own = node.transform().as_deref().copied().unwrap_or_default();
            crate::effects::gpu_detach(Some(crate::Detached {
                matrix: transform * own * transform.inverse(),
                alpha,
                bounds: transform.transform_rect_bbox(overflow.union(border_box)),
            }));
        }

        let css_clip_layer_pushed = self.layer_manager.maybe_push_layer(
            scene,
            css_clip_rect.is_some(),
            BlendMode::default(),
            1.0,
            cx.transform,
            &css_clip_rect.unwrap_or(Rect::ZERO),
            None,
            None,
        );

        // Use the viewport in scene coordinates so outlines, shadows and overflowing
        // descendants are not clipped to the element's border box.
        // sarko patch: `raw` passes leave blending to the filtered image.
        let blend = if raw { BlendMode::default() } else { convert_blend_mode(effects.mix_blend_mode) };
        let isolate = !raw && styles.get_box().isolation == Isolation::Isolate;
        let blend_layer_pushed = self.layer_manager.maybe_push_layer(
            scene,
            isolate || blend != BlendMode::default(),
            blend,
            if isolate { 1.0 - f32::EPSILON } else { 1.0 },
            Affine::IDENTITY,
            &Rect::new(
                self.initial_x,
                self.initial_y,
                self.initial_x + self.width as f64,
                self.initial_y + self.height as f64,
            ),
            None,
            None,
        );

        let paints_own_box = !node.is_split_inline() && !node.is_inline_with_only_block_children();

        // sarko patch: with a software filter these are part of the filtered image.
        if !soft_filter {
            // sarko patch: one with a negative offset is inside the box, over its background.
            if !cx.outline_is_inside() {
                cx.draw_outline(scene);
            }
            if paints_own_box {
                cx.draw_outset_box_shadow(scene);
            }
        }

        // clip-path clip ayer
        self.layer_manager.maybe_with_layer(
            scene,
            has_clip_path && !raw, // sarko patch
            BlendMode::default(),
            1.0,
            cx.transform,
            &clip_path_for_layer,
            None,
            None,
            |scene| {
                // If the element has a CSS `mask`, then push an isolation layer for the
                // masked content. The mask is applied when the layer is popped below.
                let mask_layer_pushed = !raw && cx.maybe_push_css_mask_layer(scene); // sarko patch
                // `cx.transform` is mutated to apply scroll offsets while drawing content.
                // Save it so that the mask can be drawn untransformed by scroll offsets.
                let unscrolled_transform = cx.transform;

                // sarko patch: filters run in software (effects.rs); the layer only clips and
                // applies opacity. Bounds of the filtered image: the border box plus overflow.
                let border_box = cx.frame.border_box_path().bounding_box();
                let soft_ops = soft_filter.then(|| {
                    let linear = cx.transform.with_translation(Vec2::ZERO);
                    crate::effects::ops(&effects.filter.0, linear, &styles.clone_color())
                });
                let backdrop_ops = (!self.nested && !effects.backdrop_filter.0.is_empty()).then(|| {
                    let linear = cx.transform.with_translation(Vec2::ZERO);
                    crate::effects::ops(&effects.backdrop_filter.0, linear, &styles.clone_color())
                });
                let effect_layer_clip = if soft_filter {
                    // The image is drawn in target space; clip to its whole extent.
                    Rect::new(-1e9, -1e9, 1e9, 1e9)
                } else {
                    // Including overflow: an opacity group contains overflowing descendants.
                    border_box.union(*node.scrollable_overflow())
                };
                let effect_layer_transform = if soft_filter { Affine::IDENTITY } else { cx.transform };

                // Opacity layer if box has opacity. Clipped to border-box as it needs to
                // include the background and borders.
                self.layer_manager.maybe_with_layer(
                    scene,
                    has_opacity || backdrop_ops.is_some(),
                    BlendMode::default(),
                    opacity,
                    effect_layer_transform,
                    &effect_layer_clip,
                    None,
                    None,
                    |scene| {
                        // sarko patch: backdrop under the element, then the element; with a
                        // software filter the element is one filtered image.
                        if let Some(ops) = &backdrop_ops {
                            let shape = cx.frame.border_box_path();
                            self.draw_backdrop(scene, node_id, cx.transform, &shape, ops);
                        }
                        if let Some(ops) = &soft_ops {
                            let bounds = border_box.union(*node.scrollable_overflow());
                            self.draw_filtered(scene, node_id, parent_style_transform, cx.transform, bounds, ops);
                            return;
                        }
                        // sarko patch: a table's decorations go around its grid, not its
                        // captions
                        let whole = match &cx.element.special_data {
                            blitz_dom::node::SpecialElementData::TableRoot(table) => {
                                let (top, bottom) = *table.caption_inset.borrow();
                                (top + bottom > 0.0).then(|| {
                                    let mut grid = *node.final_layout();
                                    grid.size.height -= top + bottom;
                                    let frame = create_css_rect(&cx.style, &grid, cx.scale);
                                    let whole = (cx.frame.clone(), cx.transform);
                                    cx.frame = frame;
                                    cx.transform = cx.transform
                                        * Affine::translate((0.0, top as f64 * cx.scale));
                                    whole
                                })
                            }
                            _ => None,
                        };
                        if paints_own_box {
                            cx.draw_positioned_row_background(scene);
                            cx.draw_background_and_shadow(scene);
                        }
                        cx.draw_table_row_backgrounds(scene);
                        if cx.node.flags.is_table_root() {
                            let table_transform = whole.as_ref().map_or(cx.transform, |w| w.1);
                            cx.draw_collapsed_borders(scene, table_transform, clip_rect);
                        }
                        if paints_own_box {
                            cx.draw_border(scene);
                        }
                        if cx.outline_is_inside() {
                            cx.draw_outline(scene);
                        }
                        if let Some((frame, transform)) = whole {
                            cx.frame = frame;
                            cx.transform = transform;
                        }
                        cx.stroke_devtools(scene);

                        // TODO: allow layers with opacity to be unclipped (overflow: visible)
                        let clip = if is_text_input {
                            &cx.frame.text_input_clip_shape()
                        } else {
                            &overflow_clip_shape(&cx.frame, &cx.style, cx.scale, clipped_axes)
                        };

                        // Clip layer if box requires clipping. Opacity set to 1.0
                        self.layer_manager.maybe_with_layer(
                            scene,
                            should_clip,
                            BlendMode::default(),
                            1.0, // opacity
                            cx.transform,
                            clip,
                            None,
                            None,
                            |scene| {
                                // Now that background has been drawn, offset pos and cx in order to draw our contents scrolled
                                let content_position = Point {
                                    x: content_position.x - node.scroll_offset().x,
                                    y: content_position.y - node.scroll_offset().y,
                                };

                                cx.transform = self.scrolled_transform(node, cx.transform);
                                cx.draw_image(scene);
                                cx.draw_external_content(scene); // sarko patch
                                #[cfg(feature = "svg")]
                                cx.draw_svg(scene);
                                #[cfg(feature = "custom-widget")]
                                cx.draw_custom_widget(scene);
                                cx.draw_sub_document(scene);
                                cx.draw_input(scene);
                                cx.draw_text_input_text(scene, content_position);
                                cx.draw_select(scene); // sarko patch: layout/select.rs
                                // sarko patch: multi-column boxes (render/columns.rs).
                                if let Some(columns) = node.multicol() {
                                    cx.draw_multicol(scene, columns, content_position, child_clip_rect);
                                } else {
                                    cx.draw_inline_layout(scene, content_position);
                                    cx.draw_marker(scene, content_position);
                                    cx.draw_children(scene, cx.transform, child_clip_rect);
                                }
                            },
                        );

                        // Overlay scrollbars, drawn unscrolled above the
                        // clipped content.
                        #[cfg(feature = "scrollbars")]
                        {
                            cx.transform = unscrolled_transform;
                            cx.draw_scrollbars(scene);
                        }
                    },
                );

                // Apply the CSS `mask` (if any) to the content drawn above
                cx.transform = unscrolled_transform;
                cx.maybe_pop_css_mask_layer(scene, mask_layer_pushed);
            },
        );

        self.layer_manager
            .maybe_pop_layer(scene, blend_layer_pushed);
        self.layer_manager
            .maybe_pop_layer(scene, css_clip_layer_pushed);
        if detached {
            crate::effects::gpu_detach(None); // sarko patch
        }
    }

    fn render_node(
        &self,
        scene: &mut impl PaintScene,
        node_id: NodeId,
        parent_style_transform: Affine,
        clip_rect: Rect,
    ) {
        // sarko patch: a paint list can name a node that is gone; skip it, do not panic.
        let Some(node) = self.dom.as_ref().tree().get(node_id) else { return };
        // sarko patch: the embedder's compositor keeps viewport-fixed subtrees apart from
        // scrolled content (the predicate of `hoisted_child_position`).
        let tree = self.dom.as_ref().tree();
        // ponytail (sarko): a fixed box stacked inside a z-indexed container
        // (Node::stacks_below_containing_block) is a viewport run too; if that container has an
        // opacity/clip layer open, the layer painter reopens it in viewport space, so its clip
        // can be off while scrolling. Not marking it cost bing-images 2x render time (re-raster).
        // A stuck sticky box stays put like a fixed one (blitz-dom layout/sticky.rs).
        let fixed = !self.nested
            && (node.is_fixed() && node.containing_block().and_then(|id| tree.get(id)).is_some_and(|cb| cb.is_root_element())
                || self.dom.as_ref().sarko_sticky_follows(node_id));
        if fixed {
            crate::effects::gpu_fixed(true);
        }

        match &node.data {
            NodeData::Element(_) | NodeData::AnonymousBlock(_) => {
                self.render_element(scene, node_id, parent_style_transform, clip_rect)
            }
            NodeData::Text(TextNodeData { .. }) => {
                // Text nodes should never be rendered directly
                // (they should always be rendered as part of an inline layout)
                // unreachable!()
            }
            NodeData::Document(_) => {}
            // NodeData::Doctype => {}
            NodeData::Comment { .. } => {} // NodeData::ProcessingInstruction { .. } => {}
        }
        if fixed {
            crate::effects::gpu_fixed(false);
        }
    }

    fn element_cx(
        &'dom self,
        node: &'dom Node,
        layout: Layout,
        transform: Affine,
        custom_widget_scene: Option<&'a Scene>,
    ) -> ElementCx<'dom, 'a> {
        let style = node
            .stylo_element_data()
            .primary_styles()
            .as_ref()
            .map(|styles| (*styles).clone())
            .unwrap_or_else(|| {
                ComputedValues::initial_values_with_font_override(Font::initial_values()).to_arc()
            });

        let scale = self.scale;

        // todo: maybe cache this so we don't need to constantly be figuring it out
        // It is quite a bit of math to calculate during render/traverse
        // Also! we can cache the bezpaths themselves, saving us a bunch of work
        let frame = create_css_rect(&style, &layout, scale);

        let element = node.element_data().unwrap();

        ElementCx {
            context: self,
            frame,
            scale,
            style,
            node,
            element,
            transform,
            #[cfg(feature = "svg")]
            svg: match element.image_data() {
                Some(blitz_dom::node::ImageData::Svg(svg)) => Some(svg),
                _ => None,
            },
            text_input: element.text_input_data(),
            list_item: element.list_item_data.as_deref(),
            devtools: self.dom.devtools(),
            custom_widget_scene,
        }
    }
}

/// sarko patch: the first `kept` lines of an inline root in groups that share a transform to its
/// content box (device px): all of them, except in `vertical-lr`, where each line has its own.
fn line_groups(
    node: &Node,
    text: &blitz_dom::node::TextLayout,
    kept: usize,
    scale: f32,
) -> smallvec::SmallVec<[(std::ops::Range<usize>, Affine); 1]> {
    let Some(vertical) = node.vertical_lines() else {
        let offset = Affine::translate((0.0, text.block_offset as f64 * scale as f64));
        return smallvec::smallvec![(0..kept, offset)];
    };
    if !vertical.per_line {
        return smallvec::smallvec![(0..kept, vertical.transform(0.0, 0.0, text.block_offset, scale))];
    }
    let lines = text.layout.lines().take(kept).enumerate();
    lines
        .map(|(index, line)| {
            let m = line.metrics();
            let turn = vertical.transform(m.block_min_coord, m.block_max_coord, text.block_offset, scale);
            (index..index + 1, turn)
        })
        .collect()
}

fn to_image_quality(image_rendering: ImageRendering) -> peniko::ImageQuality {
    match image_rendering {
        ImageRendering::Auto => peniko::ImageQuality::Medium,
        ImageRendering::CrispEdges => peniko::ImageQuality::Low,
        ImageRendering::Pixelated => peniko::ImageQuality::Low,
    }
}

/// The transform from an SVG's rendered tree to a viewport of the given size.
#[cfg(feature = "svg")]
fn svg_viewport_affine(svg: &blitz_dom::node::SvgImageData, width: f32, height: f32) -> Affine {
    let t = svg.viewport_transform(width, height);
    Affine::new([t.sx, t.ky, t.kx, t.sy, t.tx, t.ty].map(f64::from))
}

/// sarko patch: the root background of an SVG image, over its `viewport`.
#[cfg(feature = "svg")]
fn fill_svg_background(scene: &mut impl PaintScene, svg: &blitz_dom::node::SvgImageData, transform: Affine, viewport: &Rect) {
    if let Some([r, g, b, a]) = svg.background {
        scene.fill(Fill::NonZero, transform, Color::from_rgba8(r, g, b, a), None, viewport, AntiAliasing::Enabled);
    }
}

/// sarko patch: a brush from `RasterImageData::pixels` (blob, width, height, premultiplied).
fn to_peniko_image((data, width, height, premul): (peniko::Blob<u8>, u32, u32, bool), quality: peniko::ImageQuality) -> peniko::ImageBrush {
    peniko::ImageBrush {
        image: ImageData {
            data,
            format: peniko::ImageFormat::Rgba8,
            width,
            height,
            alpha_type: if premul { peniko::ImageAlphaType::AlphaPremultiplied } else { peniko::ImageAlphaType::Alpha },
        },
        sampler: ImageSampler {
            x_extend: peniko::Extend::Repeat,
            y_extend: peniko::Extend::Repeat,
            quality,
            alpha: 1.0,
        },
    }
}

/// A context of loaded and hot data to draw the element from
/// sarko patch: which children to paint. A multi-column box paints the in-flow ones once per
/// column slice, everything else once.
#[derive(Clone, Copy)]
enum ChildPart {
    All,
    Below,
    Sliced,
    Above,
}

struct ElementCx<'dom, 'a> {
    context: &'dom BlitzDomPainter<'dom, 'a>,
    frame: CssBox,
    style: style::servo_arc::Arc<ComputedValues>,
    scale: f64,
    node: &'dom Node,
    element: &'dom ElementData,
    transform: Affine,
    #[cfg(feature = "svg")]
    svg: Option<&'dom blitz_dom::node::SvgImageData>,
    text_input: Option<&'dom TextInputData>,
    list_item: Option<&'dom ListItemLayout>,
    devtools: &'dom DevtoolSettings,
    #[cfg_attr(not(feature = "custom-widget"), expect(unused))]
    custom_widget_scene: Option<&'a Scene>,
}

/// Converts parley BoundingBox into peniko Rect
fn convert_rect(rect: &parley::BoundingBox) -> kurbo::Rect {
    peniko::kurbo::Rect::new(rect.x0, rect.y0, rect.x1, rect.y1)
}

impl ElementCx<'_, '_> {
    /// Paint overlay scrollbar thumbs for scroll containers: `overflow:
    /// scroll`, or `auto` when the content overflows (never `hidden`/`clip`,
    /// which scroll only programmatically). Thumbs appear on scroll and fade
    /// out after a delay ([`BaseDocument::scrollbar_opacity`]); never-scrolled
    /// containers paint nothing, keeping thumbs out of static reftest
    /// screenshots.
    ///
    /// Geometry comes from [`Node::scrollbar_thumb`], shared with the
    /// thumb-drag hit testing in blitz-dom.
    #[cfg(feature = "scrollbars")]
    fn draw_scrollbars(&self, scene: &mut impl PaintScene) {
        // css-scrollbars-1 scrollbar-color: author thumb/track colors
        use blitz_dom::node::{ScrollbarColor, ScrollbarRef};
        use taffy::AbsoluteAxis;
        let (custom_thumb, custom_track) = match self.node.scrollbar_color() {
            ScrollbarColor::Auto => (None, None),
            ScrollbarColor::Colors { thumb, track } => {
                (Some(thumb.as_srgb_color()), Some(track.as_srgb_color()))
            }
        };

        let drag_target = self.context.scrollbar_drag_target;
        let hovered_thumb = self.context.hovered_scrollbar;

        // scrollbar-color doesn't affect overlay visibility: persistence is
        // UA policy, not author styling.
        let node_id = self.node.id;
        let opacity = self.context.dom.scrollbar_opacity(node_id);
        if opacity == 0.0 {
            return;
        }

        // Default thumb palette for the used color scheme; thumbs paint as
        // fill plus a thin contrast stroke so they read over same-colored
        // content.
        let dark_scheme =
            self.context.dom.viewport().color_scheme == blitz_traits::shell::ColorScheme::Dark;
        let (thumb_rest, thumb_hover, thumb_active, stroke_color) = if dark_scheme {
            (
                Color::from_rgba8(214, 214, 214, 178),
                Color::from_rgba8(190, 190, 190, 222),
                Color::from_rgba8(172, 172, 172, 255),
                Color::from_rgba8(0, 0, 0, 102),
            )
        } else {
            (
                Color::from_rgba8(128, 128, 128, 178),
                Color::from_rgba8(152, 152, 152, 222),
                Color::from_rgba8(170, 170, 170, 255),
                Color::from_rgba8(255, 255, 255, 102),
            )
        };

        // Chromium's hovered/pressed scrollbar contrast ratios.
        const HOVER_CONTRAST: f32 = 1.8;
        const ACTIVE_CONTRAST: f32 = 1.3;

        for axis in [AbsoluteAxis::Vertical, AbsoluteAxis::Horizontal] {
            if !self.node.wants_scrollbar(axis) {
                continue;
            }
            let Some(thumb) = self.node.scrollbar_thumb(axis) else {
                continue;
            };

            let rect = thumb.scale_from_origin(self.scale);

            // Track (only when the author specified a track color)
            if let Some(track_color) = custom_track {
                let padding_box = self.frame.padding_box();
                let track_rect = match axis {
                    AbsoluteAxis::Horizontal => {
                        Rect::new(padding_box.x0, rect.y0, padding_box.x1, rect.y1)
                    }
                    AbsoluteAxis::Vertical => {
                        Rect::new(rect.x0, padding_box.y0, rect.x1, padding_box.y1)
                    }
                };
                scene.fill(
                    Fill::NonZero,
                    self.transform,
                    track_color.multiply_alpha(opacity),
                    None,
                    &track_rect,
                    AntiAliasing::Enabled,
                );
            }

            let this = ScrollbarRef { node_id, axis };
            let is_active = drag_target == Some(this);
            let is_hovered = hovered_thumb == Some(this);
            let color = match custom_thumb {
                Some(base) if is_active => crate::color::blend_for_contrast(base, ACTIVE_CONTRAST),
                Some(base) if is_hovered => crate::color::blend_for_contrast(base, HOVER_CONTRAST),
                Some(base) => base,
                None if is_active => thumb_active,
                None if is_hovered => thumb_hover,
                None => thumb_rest,
            };
            let radius = match axis {
                AbsoluteAxis::Horizontal => rect.height() / 2.0,
                AbsoluteAxis::Vertical => rect.width() / 2.0,
            };
            scene.fill(
                Fill::NonZero,
                self.transform,
                color.multiply_alpha(opacity),
                None,
                &rect.to_rounded_rect(radius),
                AntiAliasing::Enabled,
            );
            // Contrast stroke, default thumbs only: an author-specified
            // scrollbar-color is rendered exactly as given.
            if custom_thumb.is_none() {
                let stroke_width = self.scale;
                let stroke_rect = rect.inset(-stroke_width / 2.0);
                scene.stroke(
                    &Stroke::new(stroke_width),
                    self.transform,
                    stroke_color.multiply_alpha(opacity),
                    None,
                    &stroke_rect.to_rounded_rect(radius - stroke_width / 2.0),
                    AntiAliasing::Enabled,
                );
            }
        }
    }

    /// sarko patch: the `text-overflow` and `line-clamp` markers of an inline root's lines.
    /// `text-overflow` applies when the block container (an anonymous block's parent) clips in
    /// the inline axis, and not while its text is being edited.
    /// `first` is the index of the first line painted with them.
    fn line_markers<'b>(&self, text_layout: &'b blitz_dom::node::TextLayout, first: usize) -> Option<crate::text::LineMarkers<'b>> {
        let block_ellipsis = text_layout
            .block_ellipsis_marker
            .as_deref()
            .zip(text_layout.clamped_lines.and_then(|lines| (lines - 1).checked_sub(first)));
        let text_overflow = text_layout.text_overflow_marker.as_deref();
        if block_ellipsis.is_none() && text_overflow.is_none() {
            return None;
        }
        let container = match self.node.is_anonymous() {
            true => {
                let parent = self.node.parent.and_then(|id| self.context.dom.get_node(id))?;
                let styles = parent.primary_styles()?;
                (*styles).clone()
            }
            false => self.style.clone(),
        };
        let editing = self.context.dom.caret.is_some_and(|(id, _)| id == self.node.id)
            || (self.context.dom.get_focussed_node_id() == Some(self.node.id)
                && self.node.attr(local_name!("contenteditable")).is_some_and(|v| !v.eq_ignore_ascii_case("false")));
        let vertical = self.node.vertical_lines();
        let overflow = match vertical {
            Some(_) => container.get_box().overflow_y,
            None => container.get_box().overflow_x,
        };
        let clips = !matches!(overflow, Overflow::Visible);
        let layout = self.node.unrounded_layout();
        Some(crate::text::LineMarkers {
            text_overflow: text_overflow.filter(|_| clips && !editing),
            block_ellipsis,
            // The end of the scrollport: scrolling reveals the clipped content. The width is the
            // unrounded one the lines were broken in: snapping the box to pixels can narrow it by
            // up to a pixel, which is not an overflow (a shrink-to-fit button label).
            edge: vertical.map(|v| ((v.size.height as f64 + self.node.scroll_offset().y) * self.scale) as f32).unwrap_or((((layout.size.width
                - layout.border.left
                - layout.border.right
                - layout.padding.left
                - layout.padding.right
                - layout.scrollbar_size.width) as f64
                + self.node.scroll_offset().x)
                * self.scale) as f32),
            color: container.get_inherited_text().color.as_srgb_color(),
        })
    }

    fn draw_inline_layout(&self, scene: &mut impl PaintScene, pos: Point) {
        if self.node.flags.is_inline_root() {
            let text_layout = self.element
                .inline_layout_data
                .as_ref()
                .unwrap_or_else(|| {
                    panic!("Tried to render node marked as inline root that does not have an inline layout: {:?}", self.node);
                });

            let kept_lines = text_layout.clamped_lines.unwrap_or(usize::MAX).min(text_layout.layout.len());
            // sarko patch: cells start at fractional positions in their table (column widths come
            // from text) and layout snaps boxes to whole pixels. Text keeps the column's fraction.
            // Sticky cells stay snapped (their backgrounds must meet their text).
            let mut pos = pos;
            let mut x = 0.0;
            let mut fraction = 0.0;
            let mut n = Some(self.node);
            while let Some(c) = n {
                x += c.unrounded_layout().location.x;
                n = c.layout_parent.get().and_then(|p| self.context.dom.get_node(p));
                // Cells (anonymous ones too) are the layout children of the table's grid.
                // Nested tables: the outermost cell's sum wins.
                if n.and_then(|p| p.element_data()).is_some_and(|e| matches!(e.special_data, blitz_dom::node::SpecialElementData::TableRoot(_))) {
                    let sticky = c.primary_styles().is_some_and(|s| s.clone_position() == style::computed_values::position::T::Sticky);
                    fraction = if sticky { 0.0 } else { x - x.round() };
                }
            }
            pos.x += fraction as f64;
            let base = self.transform * Affine::translate((pos.x * self.scale, pos.y * self.scale));
            // sarko patch: vertical writing modes turn the lines (blitz-dom layout/writing_mode.rs).
            for (lines, turn) in line_groups(self.node, text_layout, kept_lines, self.scale as f32) {
                self.draw_lines(scene, text_layout, lines, base, turn);
            }
        }
    }

    /// sarko patch: the lines `lines` of this inline root. `base` maps the content box (device px)
    /// to the scene, `turn` the lines to the content box.
    fn draw_lines(
        &self,
        scene: &mut impl PaintScene,
        text_layout: &blitz_dom::node::TextLayout,
        lines: std::ops::Range<usize>,
        base: Affine,
        turn: Affine,
    ) {
        let transform = base * turn;
        let layout_lines = || text_layout.layout.lines().skip(lines.start).take(lines.len());

        // Render inline box backgrounds and borders (e.g. `<span style="background: ...">`)
        // behind the text and selection highlight (sarko patch: render/inline_box.rs).
        if text_layout.has_inline_edges {
            self.draw_inline_boxes(scene, layout_lines(), base, turn);
        } else {
            crate::text::draw_inline_backgrounds(scene, layout_lines(), self.context.dom, transform, self.node.id);
        }

        // Render text selection highlight (if any) using cached selection ranges
        if let Some(&(sel_start, sel_end)) = self.context.selection_ranges.get(&self.node.id) {
            crate::text::draw_text_selection(scene, &text_layout.layout, transform, sel_start, sel_end, &lines);
        }

        // Render text
        let mut draw_text_context = self.context.draw_text_context.borrow_mut();
        crate::text::stroke_text(
            scene,
            layout_lines(),
            self.context.dom,
            transform,
            TextPaintOptions {
                scale: self.scale,
                brush_override: None,
                turned: self.node.vertical_lines().is_some(),
            },
            self.node.id,
            &mut draw_text_context,
            self.line_markers(text_layout, lines.start),
        );

        // sarko patch: the caret of an editing host (contenteditable).
        if let Some((id, index)) = self.context.dom.caret
            && id == self.node.id
            && !crate::SARKO_CARET_HIDDEN.load(std::sync::atomic::Ordering::Relaxed)
        {
            let color = self.style.get_inherited_text().color;
            let caret = match &self.style.get_inherited_ui().caret_color.0 {
                ColorOrAuto::Auto => color,
                ColorOrAuto::Color(c) => c.resolve_to_absolute(&color),
            };
            crate::text::draw_caret(scene, &text_layout.layout, transform, index, caret.as_srgb_color(), &lines);
        }
    }

    fn draw_text_input_text(&self, scene: &mut impl PaintScene, pos: Point) {
        // Render the text in text inputs
        if let Some(input_data) = self.text_input {
            // For single-line inputs, add an offset to vertically center the text input layout
            // within the content box of it's node.
            let y_offset = self.node.text_input_v_centering_offset();
            let subpixel_offset = input_data.content_box_subpixel_offset;
            let pos = Point {
                x: pos.x + subpixel_offset.x as f64,
                y: pos.y + subpixel_offset.y as f64 + y_offset,
            };

            // Apply the scroll offset (stored in CSS pixels, scaled here to device pixels) so
            // that the caret stays visible. Single-line inputs scroll horizontally; multi-line
            // inputs scroll vertically.
            let scroll_offset = input_data.scroll_offset as f64 * self.scale;
            let (scroll_x, scroll_y) = if input_data.is_multiline {
                (0.0, scroll_offset)
            } else {
                (scroll_offset, 0.0)
            };

            let transform = self.transform
                * Affine::translate((pos.x * self.scale - scroll_x, pos.y * self.scale - scroll_y));

            if self.node.is_focussed() {
                // Render selection/caret
                for (rect, _line_idx) in input_data.editor.selection_geometry().iter() {
                    scene.fill(
                        Fill::NonZero,
                        transform,
                        SELECTION_COLOR,
                        None,
                        &convert_rect(rect),
                        AntiAliasing::Enabled,
                    );
                }
                // sarko patch: the caret blinks (crate::SARKO_CARET_HIDDEN).
                if let Some(cursor) = input_data.editor.cursor_geometry(1.5).filter(|_| !crate::SARKO_CARET_HIDDEN.load(std::sync::atomic::Ordering::Relaxed)) {
                    let color = self.style.get_inherited_text().color;
                    let caret_color = match &self.style.get_inherited_ui().caret_color.0 {
                        ColorOrAuto::Auto => color,
                        ColorOrAuto::Color(caret_color) => caret_color.resolve_to_absolute(&color),
                    };

                    scene.fill(
                        Fill::NonZero,
                        transform,
                        caret_color.as_srgb_color(),
                        None,
                        &convert_rect(&cursor),
                        AntiAliasing::Enabled,
                    );
                };
            }

            // sarko patch: placeholder while the input is empty
            if let Some((layout, color)) = &input_data.placeholder
                && input_data.editor.raw_text().is_empty()
            {
                let mut draw_text_context = self.context.draw_text_context.borrow_mut();
                crate::text::stroke_text(
                    scene,
                    layout.lines(),
                    self.context.dom,
                    transform,
                    TextPaintOptions {
                        scale: self.scale,
                        brush_override: Some(color.as_srgb_color()),
                        turned: false,
                    },
                    self.node.id,
                    &mut draw_text_context,
                    None,
                );
            }

            // Render text
            // sarko patch: a multi-line control strokes only the lines that can show through its
            // box (one box height of margin each way for glyphs overflowing their line box). It
            // stroked every line of its text each frame: a long textarea cost a full repaint of
            // all its text per keystroke. The control clips to its box, so the pixels are equal.
            let span = self.frame.padding_box().height();
            let (top, bottom) = (scroll_y - span, scroll_y + 2.0 * span);
            let visible = |line: &parley::Line<'_, blitz_dom::node::TextBrush>| {
                let m = line.metrics();
                !input_data.is_multiline || ((m.block_max_coord as f64) >= top && (m.block_min_coord as f64) <= bottom)
            };
            let mut draw_text_context = self.context.draw_text_context.borrow_mut();
            crate::text::stroke_text(
                scene,
                // No layout: the value changed in a box layout has not reached since.
                input_data.editor.try_layout().into_iter().flat_map(|layout| layout.lines()).filter(visible),
                self.context.dom,
                transform,
                TextPaintOptions {
                    scale: self.scale,
                    brush_override: None,
                    turned: false,
                },
                self.node.id,
                &mut draw_text_context,
                None,
            );
        }
    }

    fn draw_marker(&self, scene: &mut impl PaintScene, pos: Point) {
        if let Some(ListItemLayout {
            marker,
            position: ListItemLayoutPosition::Outside(layout),
            content_box_subpixel_offset,
            strut_baseline,
            ..
        }) = self.list_item
        {
            // Right align and pad the bullet when rendering outside
            let x_padding = match marker {
                Marker::Char(_) => 8.0,
                Marker::String(_) => 0.0,
            };
            // Outside markers are placed outside the list item's border box
            // (`pos` is the origin of its content box)
            let item_layout = self.node.final_layout();
            let x_offset = -(layout.full_width() / layout.scale()
                + x_padding
                + item_layout.padding.left
                + item_layout.border.left);

            // Align the marker with the baseline of the first line of text in the list item
            // sarko patch: a marker whose content shapes to no line (`content: ""`) panicked.
            let Some(marker_line) = layout.lines().next() else { return };
            let y_offset = if let Some((text_layout, first_text_line)) = &self
                .element
                .inline_layout_data
                .as_ref()
                .and_then(|text_layout| Some((text_layout, text_layout.layout.lines().next()?)))
            {
                (first_text_line.metrics().baseline - marker_line.metrics().baseline)
                    / layout.scale()
                    + text_layout.block_offset
            } else {
                (strut_baseline - marker_line.metrics().baseline) / layout.scale()
            };

            let pos = Point {
                x: pos.x + (content_box_subpixel_offset.x + x_offset) as f64,
                y: pos.y + (content_box_subpixel_offset.y + y_offset) as f64,
            };

            let transform =
                self.transform * Affine::translate((pos.x * self.scale, pos.y * self.scale));

            let mut draw_text_context = self.context.draw_text_context.borrow_mut();
            crate::text::stroke_text(
                scene,
                layout.lines(),
                self.context.dom,
                transform,
                TextPaintOptions {
                    scale: self.scale,
                    brush_override: None,
                    turned: false,
                },
                self.node.id,
                &mut draw_text_context,
                None,
            );
        }
    }

    /// sarko patch: the offset of a hoisted or lifted child in device pixels. A box fixed to the
    /// viewport has the unrounded viewport scroll in `position`, while the root is painted at the
    /// rounded one (`paint_root`): round it alike, or the box sits at another fraction of a
    /// pixel (and is redrawn) in every frame of a scroll.
    fn lifted_offset(&self, child: NodeId, position: taffy::Point<f32>) -> kurbo::Vec2 {
        let pos = kurbo::Vec2::new(position.x as f64, position.y as f64) * self.scale;
        let dom = self.context.dom.as_ref();
        let to_viewport = dom.tree().get(child).is_some_and(|c| {
            c.is_fixed() && c.containing_block().is_some() && c.containing_block() == self.context.root_element_id
        });
        if !to_viewport {
            return pos;
        }
        let scroll = dom.viewport_scroll();
        let scroll = kurbo::Vec2::new(scroll.x, scroll.y) * self.scale;
        // Layout is on whole device pixels; rounding the rest drops the f32 error of the sum.
        (pos - scroll).round() + scroll.round()
    }

    fn draw_children(
        &self,
        scene: &mut impl PaintScene,
        parent_style_transform: Affine,
        clip_rect: Rect,
    ) {
        self.draw_children_part(scene, parent_style_transform, clip_rect, ChildPart::All);
    }

    fn draw_children_part(
        &self,
        scene: &mut impl PaintScene,
        parent_style_transform: Affine,
        clip_rect: Rect,
        part: ChildPart,
    ) {
        // Negative z_index hoisted nodes

        if let Some(hoisted) = &self.node.stacking_context
            && matches!(part, ChildPart::All | ChildPart::Below)
        {
            for hoisted_child in hoisted.neg_z_hoisted_children() {
                // sarko patch: `position` indexes the node; skip a gone one.
                if self.context.dom.as_ref().tree().get(hoisted_child.node_id).is_none() {
                    continue;
                }
                let position = hoisted_child.position(self.node.tree(), self.node.id);
                let pos = self.lifted_offset(hoisted_child.node_id, position);
                self.render_node(
                    scene,
                    hoisted_child.node_id,
                    parent_style_transform.pre_translate(pos),
                    clip_rect,
                );
            }
        }

        // Regular children
        if let Some(children) = &*self.node.paint_children.borrow() {
            for child_id in children {
                // Fixed-position children of the root element are positioned against
                // the viewport and do not scroll with it, so cancel out the viewport
                // scroll (applied in `paint_scene`). A fixed box contained by a
                // transformed ancestor scrolls with it like any out-of-flow box.
                // sarko patch: skip a gone node (see render_node).
                let Some(child) = self.context.dom.as_ref().tree().get(*child_id) else { continue };
                // sarko patch: see `ChildPart`.
                match part {
                    ChildPart::All => {}
                    ChildPart::Below => continue,
                    ChildPart::Sliced if child.is_out_of_flow() => continue,
                    ChildPart::Above if !child.is_out_of_flow() => continue,
                    ChildPart::Sliced | ChildPart::Above => {}
                }
                // sarko patch: is_fixed tests the cached out-of-flow flag first.
                let child_transform = if child.is_fixed()
                    && Some(self.node.id) == self.context.root_element_id
                {
                    // sarko patch: rounded like the root's scroll (render_element), so fixed
                    // boxes stay on whole device pixels and exactly cancel it.
                    let scroll = self.context.dom.as_ref().viewport_scroll();
                    parent_style_transform.pre_translate(kurbo::Vec2 {
                        x: (scroll.x * self.scale).round(),
                        y: (scroll.y * self.scale).round(),
                    })
                } else if let Some(offset) = child.lifted_paint_offset(self.node.id) {
                    parent_style_transform.pre_translate(self.lifted_offset(*child_id, offset))

                } else {
                    parent_style_transform
                };
                self.render_node(scene, *child_id, child_transform, clip_rect);
            }
        }

        // Positive z_index hoisted nodes
        if let Some(hoisted) = &self.node.stacking_context
            && matches!(part, ChildPart::All | ChildPart::Above)
        {
            for hoisted_child in hoisted.pos_z_hoisted_children() {
                // sarko patch: `position` indexes the node; skip a gone one.
                if self.context.dom.as_ref().tree().get(hoisted_child.node_id).is_none() {
                    continue;
                }
                let position = hoisted_child.position(self.node.tree(), self.node.id);
                let pos = self.lifted_offset(hoisted_child.node_id, position);
                self.render_node(
                    scene,
                    hoisted_child.node_id,
                    parent_style_transform.pre_translate(pos),
                    clip_rect,
                );
            }
        }
    }

    #[cfg(feature = "svg")]
    fn draw_svg(&self, scene: &mut impl PaintScene) {
        use style::properties::generated::longhands::object_fit::computed_value::T as ObjectFit;

        let Some(svg) = self.svg else {
            return;
        };

        let content_box = self.frame.content_box();
        let width = content_box.width() as f32;
        let height = content_box.height() as f32;
        let svg_size = svg.tree.size();

        let x = content_box.origin().x;
        let y = content_box.origin().y;

        // An SVG with an aspect ratio but no natural size is sized by the default sizing
        // algorithm, which for `none` and `scale-down` contains it within the content box.
        // sarko patch: an image with no natural size at all has no ratio for `object-fit` to keep,
        // and is painted below in CSS px.
        let sizeless = !self.node.data.is_element_with_tag_name(&local_name!("svg"))
            && svg.viewbox_aspect_ratio().is_none()
            && svg.intrinsic_width().is_none()
            && svg.intrinsic_height().is_none();
        let object_fit = match self.style.clone_object_fit() {
            _ if sizeless => ObjectFit::Fill,
            ObjectFit::None | ObjectFit::ScaleDown
                if svg.intrinsic_width().is_none()
                    && svg.intrinsic_height().is_none()
                    && svg.viewbox_aspect_ratio().is_some() =>
            {
                ObjectFit::Contain
            }
            object_fit => object_fit,
        };
        let object_position = self.style.get_object_position();

        // Apply object-fit algorithm
        let container_size = taffy::Size { width, height };
        let object_size = taffy::Size {
            width: svg_size.width(),
            height: svg_size.height(),
        };
        let paint_size = compute_object_fit(container_size, Some(object_size), object_fit);

        // Compute object-position
        let x_offset = object_position.horizontal.resolve(
            CSSPixelLength::new(container_size.width - paint_size.width) / self.scale as f32,
        ) * self.scale as f32;
        let y_offset = object_position.vertical.resolve(
            CSSPixelLength::new(container_size.height - paint_size.height) / self.scale as f32,
        ) * self.scale as f32;
        let x = x + x_offset.px() as f64;
        let y = y + y_offset.px() as f64;

        // sarko patch: without a `viewBox` user units are CSS pixels whatever size CSS gives the
        // viewport; only an image that declares both dimensions is stretched as if they were its
        // `viewBox`. ponytail: so is an inline one that declares neither, whose percentages usvg
        // resolves against its own default size; an image's `%` content follows the default object
        // size (300x150, `sarko_resized`) even when CSS sizes it otherwise.
        let inline = self.node.data.is_element_with_tag_name(&local_name!("svg"));
        let declared = svg.intrinsic_width().is_some() as u8 + svg.intrinsic_height().is_some() as u8;
        let unscaled = sizeless || svg.viewbox_aspect_ratio().is_none() && (declared == 1 || declared == 2 && inline);
        let viewport = match unscaled {
            true => Affine::scale(self.scale * self.style.effective_zoom.value() as f64),
            false => svg_viewport_affine(svg, paint_size.width, paint_size.height),
        };
        let transform = (self.transform * viewport).then_translate(Vec2 { x, y });

        // An inline `<svg>`'s `transform` attribute is applied inside the tree, so its
        // viewport clip is left to `overflow`.
        if inline {
            self.with_replaced_content_clip(
                scene,
                container_size,
                paint_size,
                x_offset.px(),
                y_offset.px(),
                |scene| {
                    self.draw_svg_image(scene, &svg.tree, transform);
                },
            );
            return;
        }

        // An SVG image's root viewport clips its content, as does the content box when
        // the object-fit rect overflows it. The viewport is rounded out to whole pixels
        // so its clip doesn't anti-alias the content's own edges a second time.
        let viewport_rect = Rect::new(
            x,
            y,
            x + paint_size.width as f64,
            y + paint_size.height as f64,
        )
        .expand();
        self.context.layer_manager.maybe_with_layer(
            scene,
            true,
            BlendMode::default(),
            1.0,
            self.transform,
            &viewport_rect.intersect(content_box),
            None,
            None,
            |scene| {
                let viewport = Rect::from_origin_size((x, y), (paint_size.width as f64, paint_size.height as f64));
                fill_svg_background(scene, svg, self.transform, &viewport);
                self.draw_svg_image(scene, &svg.tree, transform);
            },
        );
    }

    /// Clip replaced content to the content box when its object-fit/object-position
    /// rect overflows it.
    fn with_replaced_content_clip<S: PaintScene>(
        &self,
        scene: &mut S,
        container_size: taffy::Size<f32>,
        paint_size: taffy::Size<f32>,
        x_offset: f32,
        y_offset: f32,
        paint: impl FnOnce(&mut S),
    ) {
        let overflows = x_offset < 0.0
            || y_offset < 0.0
            || x_offset + paint_size.width > container_size.width
            || y_offset + paint_size.height > container_size.height;
        self.context.layer_manager.maybe_with_layer(
            scene,
            overflows,
            BlendMode::default(),
            1.0,
            self.transform,
            &self.frame.content_box_path(),
            None,
            None,
            paint,
        );
    }

    fn draw_image(&self, scene: &mut impl PaintScene) {
        if let Some(image) = self.element.raster_image_data() {
            let content_box = self.frame.content_box();
            let width = content_box.width() as u32;
            let height = content_box.height() as u32;
            let x = content_box.origin().x;
            let y = content_box.origin().y;

            let object_fit = self.style.clone_object_fit();
            let object_position = self.style.get_object_position();
            let image_rendering = self.style.clone_image_rendering();
            let quality = to_image_quality(image_rendering);

            // Apply object-fit algorithm
            let container_size = taffy::Size {
                width: width as f32,
                height: height as f32,
            };
            let object_size = taffy::Size {
                width: image.width as f32,
                height: image.height as f32,
            };
            let paint_size = compute_object_fit(container_size, Some(object_size), object_fit);

            // Compute object-position
            let x_offset = object_position.horizontal.resolve(
                CSSPixelLength::new(container_size.width - paint_size.width) / self.scale as f32,
            ) * self.scale as f32;
            let y_offset = object_position.vertical.resolve(
                CSSPixelLength::new(container_size.height - paint_size.height) / self.scale as f32,
            ) * self.scale as f32;
            let x = x + x_offset.px() as f64;
            let y = y + y_offset.px() as f64;

            let x_scale = paint_size.width as f64 / object_size.width as f64;
            let y_scale = paint_size.height as f64 / object_size.height as f64;
            let transform = self
                .transform
                .pre_translate(Vec2 { x, y })
                .pre_scale_non_uniform(x_scale, y_scale);

            self.with_replaced_content_clip(
                scene,
                container_size,
                paint_size,
                x_offset.px(),
                y_offset.px(),
                |scene| {
                    // sarko patch: pixels at the mip level this draw shrinks the image to (the
                    // level the renderer would sample: render_mirror.rs Mirror::mip), so an
                    // image drawn small is decoded small (RasterImageData::pixels).
                    let [a, b, c, d, _, _] = transform.as_coeffs();
                    let s = a.hypot(b).max(c.hypot(d));
                    let level = if s > 0.0 && s <= 0.5 && image.width >= 2 && image.height >= 2 { ((1.0 / s).log2().floor() as u32).min(12) } else { 0 };
                    if let Some(px) = image.pixels(level) {
                        let t = transform.pre_scale_non_uniform(image.width as f64 / px.1.max(1) as f64, image.height as f64 / px.2.max(1) as f64);
                        scene.draw_image(to_peniko_image(px, quality).as_ref(), t);
                    }
                },
            );
        }
    }

    /// sarko patch: `<video>`/`<audio>` content from the embedder (see `crate::EXTERNAL_CONTENT`).
    fn draw_external_content(&self, scene: &mut impl PaintScene) {
        if !matches!(self.element.name.local.as_ref(), "video" | "audio") {
            return;
        }
        let Some(paint) = crate::EXTERNAL_CONTENT.get() else {
            return;
        };
        let content_box = self.frame.content_box();
        if let Some(content) = paint(
            self.context.dom,
            self.node.id,
            content_box.width(),
            content_box.height(),
        ) {
            let transform = self.transform.pre_translate(content_box.origin().to_vec2());
            scene.append_scene(content, transform);
        }
    }

    #[cfg(feature = "custom-widget")]
    fn draw_custom_widget(&self, scene: &mut impl PaintScene) {
        if let Some(widget_scene) = self.custom_widget_scene {
            let Point { x, y } = self.frame.content_box().origin();
            let transform = self.transform.then_translate(Vec2 { x, y });

            // TODO: eliminate clone
            scene.append_scene(widget_scene.clone(), transform);
        }
    }

    fn draw_sub_document(&self, scene: &mut impl PaintScene) {
        if let Some(sub_doc) = self.element.sub_doc_data().map(|doc| doc.inner()) {
            let scale = self.scale;
            let content_box = self.frame.content_box();
            let width = content_box.width() as u32;
            let height = content_box.height() as u32;

            // TODO: Support arbitrary transforms of subdocuments
            let translation = self.transform.translation();
            let initial_x = translation.x + content_box.origin().x;
            let initial_y = translation.y + content_box.origin().y;
            // let transform = self.transform.then_translate(Vec2 { x, y });

            let painter = BlitzDomPainter::new(
                &sub_doc,
                scale,
                width,
                height,
                initial_x,
                initial_y,
                self.custom_widget_scenes,
            );
            painter.paint_scene(scene);
        }
    }

    fn stroke_devtools(&self, scene: &mut impl PaintScene) {
        if self.devtools.show_layout {
            let shape = &self.frame.border_box;
            let stroke = Stroke::new(self.scale);

            let display_inside = self
                .node
                .display_style()
                .map_or(DisplayInside::Flow, |display| display.inside());
            let stroke_color = match display_inside {
                DisplayInside::Flow | DisplayInside::FlowRoot | DisplayInside::TableCell => {
                    Color::new([1.0, 0.0, 0.0, 1.0])
                }
                DisplayInside::Grid
                | DisplayInside::Table
                | DisplayInside::None
                | DisplayInside::Contents => Color::new([0.0, 0.0, 1.0, 1.0]),
                // Unmapped display types fall back to flex layout.
                _ => Color::new([0.0, 1.0, 0.0, 1.0]),
            };

            scene.stroke(
                &stroke,
                self.transform,
                stroke_color,
                None,
                &shape,
                AntiAliasing::Enabled,
            );
        }
    }
}
impl<'dom, 'a> std::ops::Deref for ElementCx<'dom, 'a> {
    type Target = BlitzDomPainter<'dom, 'a>;
    fn deref(&self) -> &Self::Target {
        self.context
    }
}

fn insets_from_taffy_rect(input: taffy::Rect<f64>) -> Insets {
    Insets {
        x0: input.left,
        y0: input.top,
        x1: input.right,
        y1: input.bottom,
    }
}

/// Convert Stylo and Taffy types into Kurbo types
fn create_css_rect(style: &ComputedValues, layout: &Layout, scale: f64) -> CssBox {
    // Resolve and rescale
    // We have to scale since document pixels are not same same as rendered pixels
    let width: f64 = layout.size.width as f64;
    let height: f64 = layout.size.height as f64;
    let border_box = Rect::new(0.0, 0.0, width * scale, height * scale);
    let border = insets_from_taffy_rect(layout.border.map(|p| p as f64 * scale));
    let padding = insets_from_taffy_rect(layout.padding.map(|p| p as f64 * scale));

    // Resolve the radii to a length. need to downscale since the radii are in document pixels
    let resolve_w = CSSPixelLength::new(width as _);
    let resolve_h = CSSPixelLength::new(height as _);
    let resolve_radii = |radius: &BorderCornerRadius| -> Vec2 {
        Vec2 {
            x: scale * radius.0.width.0.resolve(resolve_w).px() as f64,
            y: scale * radius.0.height.0.resolve(resolve_h).px() as f64,
        }
    };
    let s_border = style.get_border();
    let border_radii = NonUniformRoundedRectRadii {
        top_left: resolve_radii(&s_border.border_top_left_radius),
        top_right: resolve_radii(&s_border.border_top_right_radius),
        bottom_right: resolve_radii(&s_border.border_bottom_right_radius),
        bottom_left: resolve_radii(&s_border.border_bottom_left_radius),
    };

    // sarko patch: corner-shape (css-borders-4), top-left, top-right, bottom-right, bottom-left.
    let k = [
        s_border.corner_top_left_shape.k,
        s_border.corner_top_right_shape.k,
        s_border.corner_bottom_right_shape.k,
        s_border.corner_bottom_left_shape.k,
    ];
    CssBox::new(border_box, border, padding, border_radii).with_corner_shapes(k.map(f64::from))
}

/// Far enough past any viewport that an unclipped axis never clips, and small enough
/// that f32 path coordinates keep the clipped edges exact.
const UNCLIPPED_REACH: f64 = 1.0e6;

/// The overflow clip shape of a frame: its padding box, or what `overflow-clip-margin` makes of
/// it, opened out along any axis that does not clip. (sarko patch: a `CssShape`, the padding
/// contour when shaped.)
fn overflow_clip_shape(
    frame: &CssBox,
    style: &ComputedValues,
    scale: f64,
    clipped_axes: BlitzPoint<bool>,
) -> crate::kurbo_css::CssShape {
    use style::values::generics::box_::OverflowClipMarginBox as VisualBox;
    let margin = &style.get_margin().overflow_clip_margin;
    let offset = margin.offset.0.px() as f64;
    // The margin does not apply to scroll containers.
    let clips = |overflow| matches!(overflow, Overflow::Visible | Overflow::Clip);
    let has_margin = (offset != 0.0 || margin.visual_box != VisualBox::PaddingBox)
        && clips(style.clone_overflow_x())
        && clips(style.clone_overflow_y());
    let shape = if has_margin {
        let shape = match margin.visual_box {
            VisualBox::ContentBox => frame.content_box_shape(),
            VisualBox::PaddingBox => frame.padding_box_shape(),
            VisualBox::BorderBox => frame.border_box_shape(),
        };
        // ponytail: a shaped corner (`corner-shape`) does not follow the offset.
        match shape {
            crate::kurbo_css::CssShape::Rounded(rounded) => rounded.spread(offset * scale).into(),
            shaped => shaped,
        }
    } else {
        frame.padding_box_shape()
    };
    if clipped_axes.x && clipped_axes.y {
        return shape;
    }
    let mut rect = shape.bounding_box();
    if !clipped_axes.x {
        rect = rect.inflate(UNCLIPPED_REACH, 0.0);
    }
    if !clipped_axes.y {
        rect = rect.inflate(0.0, UNCLIPPED_REACH);
    }
    rect.into()
}
