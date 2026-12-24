//! Paint a [`blitz_dom::BaseDocument`] by pushing [`anyrender`] drawing commands into
//! an impl [`anyrender::PaintScene`].

#![allow(clippy::collapsible_if)]

mod blend;
mod color;
mod debug_overlay;
// sarko patch: filters.rs (anyrender layer filters, which no backend sarko uses applies)
// is replaced by effects.rs (software filters).
mod effects;
mod gradient;
mod kurbo_css;
mod layers;
mod render;
mod sizing;
mod text;
mod text_decorations;

use std::collections::HashMap;

use anyrender::{PaintScene, Scene};
use blitz_dom::{BaseDocument, NodeId, util::Color};
use render::BlitzDomPainter;
// sarko patch: time spent in software filters, for frame statistics.
pub use effects::{Detached, EffectsCache, GpuFilters, Kernel as BlurKernel, Op as FilterOp, apply as apply_filters, effects_time, with_gpu_filters};

const FONT_EMBOLDEN_ENABLED: bool = cfg!(any(
    feature = "font-embolden",
    all(feature = "apple-font-embolden", target_os = "macos"),
    all(feature = "apple-font-embolden", target_os = "ios"),
));

/// The default color for text selection highlights
const SELECTION_COLOR: Color = Color::from_rgb8(180, 213, 255);

/// Pre-computed `Scene`s for each CustomWidget, keyed by `(document id, node id)`
type CustomWidgetSceneMap = HashMap<(usize, NodeId), Scene>;

/// Content the embedder paints for a `<video>`/`<audio>` element: called with the document, the
/// element and its content-box size, returns a scene in content-box coordinates.
pub type ExternalContent = fn(&BaseDocument, NodeId, f64, f64) -> Option<Scene>;

// sarko patch: media frames used to be composited after the whole page, above everything (fixed
// headers included) and outside every clip. The embedder registers its painter once at start-up;
// it is drawn in the element's place in paint order, under its transform and clips.
// A fn pointer into the exe image (built without ASLR), never referenced from an arena.
pub static EXTERNAL_CONTENT: std::sync::OnceLock<ExternalContent> = std::sync::OnceLock::new();

/// sarko patch: caret blink phase, set by the embedder's blink timer (sarko src/caret.rs).
/// While true, text inputs and editing hosts paint no caret. A plain flag, not arena data.
pub static SARKO_CARET_HIDDEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Paint a [`blitz_dom::BaseDocument`] by pushing drawing commands into
/// an impl [`anyrender::PaintScene`].
///
/// This function assumes that the styles and layout in the [`BaseDocument`] are already
/// resolved. Please ensure that this is the case before trying to paint.
///
/// The implementation of [`PaintScene`] is responsible for handling the commands that are pushed into it.
/// Generally this will involve executing them to draw a rasterized image/texture. But in some cases it may choose to
/// transform them to a vector format (e.g. SVG/PDF) or serialize them in raw form for later use.
pub fn paint_scene(
    scene: &mut impl PaintScene,
    doc: &mut BaseDocument,
    scale: f64,
    width: u32,
    height: u32,
    x_offset: u32,
    y_offset: u32,
) {
    // Run `.paint()` on every custom widget in the document (and all subdocuments) ahead of time.
    // This helps us avoid borrow-checker issues as we recurse down the tree (`.paint()` require `&mut self`).
    //
    // TODO: Take widget and sub-document visibility into account
    #[allow(unused_mut)]
    let mut custom_widget_scenes: CustomWidgetSceneMap = HashMap::new();
    #[cfg(feature = "custom-widget")]
    build_custom_widget_scenes(&mut custom_widget_scenes, doc, scene, scale);

    let generator = BlitzDomPainter::new(
        doc,
        scale,
        width,
        height,
        x_offset as f64,
        y_offset as f64,
        &custom_widget_scenes,
    );
    generator.paint_scene(scene);
}

/// sarko patch: [`paint_scene`] reusing filtered images (CSS `filter` / `backdrop-filter`)
/// from `cache` where a region draws the same commands as in a recent frame. The caller calls
/// [`EffectsCache::end_frame`] once per presented frame. (No custom-widget scenes.)
#[allow(clippy::too_many_arguments)]
pub fn paint_scene_cached(
    scene: &mut impl PaintScene,
    doc: &BaseDocument,
    scale: f64,
    width: u32,
    height: u32,
    x_offset: u32,
    y_offset: u32,
    cache: &std::cell::RefCell<EffectsCache>,
) {
    paint_scene_scrolled(scene, doc, scale, width, height, x_offset, y_offset, cache, None, height);
}

/// sarko patch: [`paint_scene_cached`] with the root scrolled to `scroll` (CSS px) instead of
/// the document's own offset: a compositor paints a band of the page around the viewport once
/// and moves it while scrolling. Viewport-fixed boxes still cancel the document's scroll, so
/// they come out shifted by `document scroll - scroll` (see [`GpuFilters::fixed`]).
#[allow(clippy::too_many_arguments)]
pub fn paint_scene_scrolled(
    scene: &mut impl PaintScene,
    doc: &BaseDocument,
    scale: f64,
    width: u32,
    height: u32,
    x_offset: u32,
    y_offset: u32,
    cache: &std::cell::RefCell<EffectsCache>,
    scroll: Option<blitz_dom::Point<f64>>,
    viewport_height: u32,
) {
    let custom_widget_scenes: CustomWidgetSceneMap = HashMap::new();
    let mut generator = BlitzDomPainter::new(
        doc,
        scale,
        width,
        height,
        x_offset as f64,
        y_offset as f64,
        &custom_widget_scenes,
    );
    generator.fx_cache = Some(cache);
    generator.scroll_override = scroll;
    // The real viewport within the band (`viewport_height` device px tall), shifted by how far
    // the document's scroll is past the band's.
    generator.band_viewport = scroll.map(|s| {
        // sarko patch: whole device pixels, as the root scroll (render.rs render_element).
        let y = (doc.viewport_scroll().y * scale).round() - (s.y * scale).round();
        kurbo::Rect::new(x_offset as f64, y_offset as f64 + y, (x_offset + width) as f64, y_offset as f64 + y + viewport_height as f64)
    });
    generator.paint_scene(scene);

    // println!(
    //     "Rendered using {} clips (depth: {}) (wanted: {})",
    //     CLIPS_USED.load(atomic::Ordering::SeqCst),
    //     CLIP_DEPTH_USED.load(atomic::Ordering::SeqCst),
    //     CLIPS_WANTED.load(atomic::Ordering::SeqCst)
    // );
}

/// sarko patch: [`paint_scene_cached`] painting only the elements that touch `cull` (screen
/// coordinates in device px, i.e. relative to `x_offset`/`y_offset`): what a partial repaint of
/// that rectangle needs. Everything else in the scene is left out, so only `cull` is valid.
#[allow(clippy::too_many_arguments)]
pub fn paint_scene_culled(
    scene: &mut impl PaintScene,
    doc: &BaseDocument,
    scale: f64,
    width: u32,
    height: u32,
    x_offset: u32,
    y_offset: u32,
    cache: &std::cell::RefCell<EffectsCache>,
    cull: kurbo::Rect,
) {
    let custom_widget_scenes: CustomWidgetSceneMap = HashMap::new();
    let mut generator = BlitzDomPainter::new(doc, scale, width, height, x_offset as f64, y_offset as f64, &custom_widget_scenes);
    generator.fx_cache = Some(cache);
    generator.cull = Some(cull);
    generator.paint_scene(scene);
}

#[cfg(feature = "custom-widget")]
fn build_custom_widget_scenes(
    custom_widget_scenes: &mut CustomWidgetSceneMap,
    doc: &mut BaseDocument,
    render_ctx: &mut impl anyrender::RenderContext,
    scale: f64,
) {
    let doc_id = doc.id();

    // Process scenes for every custom widget in the document
    let custom_widget_node_ids = doc.custom_widget_node_ids();
    for node_id in custom_widget_node_ids.into_iter() {
        if let Some(scene) = process_custom_widget_node(doc, render_ctx, node_id, scale) {
            custom_widget_scenes.insert((doc_id, node_id), scene);
        }
    }

    // Recurse into sub documents
    let sub_document_node_ids = doc.sub_document_node_ids();
    for node_id in sub_document_node_ids.into_iter() {
        if let Some(sub_doc) = doc.get_node_mut(node_id).and_then(|node| node.subdoc_mut()) {
            let mut inner = sub_doc.inner_mut();
            build_custom_widget_scenes(custom_widget_scenes, &mut inner, render_ctx, scale);
        }
    }
}

#[cfg(feature = "custom-widget")]
fn process_custom_widget_node(
    doc: &mut BaseDocument,
    render_ctx: &mut impl anyrender::RenderContext,
    node_id: NodeId,
    scale: f64,
) -> Option<Scene> {
    use blitz_dom::node::{CustomWidgetStatus, ProxyRenderContext};

    let node = doc.get_node_mut(node_id)?;
    let width = (node.final_layout().size.width as f64 * scale) as u32;
    let height = (node.final_layout().size.height as f64 * scale) as u32;

    if width == 0 || height == 0 {
        return None;
    }

    let style = (*node.stylo_element_data().primary_styles()?).clone();
    let element = node.data.downcast_element_mut()?;
    let widget_data = element.custom_widget_data_mut()?;

    let mut render_ctx = ProxyRenderContext {
        inner: render_ctx,
        resource_ids: &mut widget_data.active_resource_ids,
    };

    if widget_data.status == CustomWidgetStatus::Suspended {
        widget_data.widget.can_create_surfaces(&mut render_ctx);
        widget_data.status = CustomWidgetStatus::Active;
    }

    let widget_scene = widget_data
        .widget
        .paint(&mut render_ctx, &style, width, height, scale);

    Some(widget_scene)
}
