//! Enable the dom to lay itself out using taffy
//!
//! In servo, style and layout happen together during traversal
//! However, in Blitz, we do a style pass then a layout pass.
//! This is slower, yes, but happens fast enough that it's not a huge issue.

use crate::node::{ComputedStyleRef, ImageData, NodeData, SpecialElementData};
use crate::{document::BaseDocument, dom_node_id, node::Node, taffy_node_id};
use blitz_traits::node_id::NodeId as DomNodeId;
use markup5ever::{LocalName, local_name};
use std::cell::Ref;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use style::Atom;
use style::values::computed::CSSPixelLength;
use style::values::computed::length_percentage::CalcLengthPercentage;
use stylo_taffy::CopyStyleGetters;
use stylo_taffy::TaffyStyloStyle;
use taffy::{
    AxisStaticEdge, AxisStaticPosition, BlockContext, CalcHandle, CoreStyle as _,
    DetailedLayoutInfo, FlexDirection, LayoutContainingBlock, LayoutPartialTree, MaybeMath as _,
    NodeId, OofCandidate, ResolveOrZero, RoundTree, RunMode, TraversePartialTree, TraverseTree,
    compute_block_layout, compute_cached_layout, compute_flexbox_layout, compute_grid_layout,
    compute_leaf_layout, compute_oof_layout, prelude::*,
};

pub(crate) mod construct;
mod anchor; // sarko patch
pub(crate) mod clamp; // sarko patch
pub(crate) mod container_query; // sarko patch
pub(crate) mod containment; // sarko patch
pub(crate) mod counter_style; // sarko patch
pub(crate) mod counters; // sarko patch
pub(crate) mod damage;
pub(crate) mod first_letter; // sarko patch
pub(crate) mod inline;
pub(crate) mod list;
pub mod multicol; // sarko patch
pub(crate) mod paint_tree;
pub(crate) mod placeholder; // sarko patch
mod quotes; // sarko patch
pub(crate) mod replaced;
pub mod select; // sarko patch
pub(crate) mod sticky; // sarko patch
pub(crate) mod table;
pub(crate) mod table_borders; // sarko patch
mod table_caption;
#[cfg(test)]
mod table_tests; // sarko patch
pub(crate) mod table_fixup;
#[cfg(feature = "writing-mode")]
pub(crate) mod writing_mode;

use self::replaced::{
    IntrinsicSizes, ReplacedContext, compute_replaced_layout, is_replaced,
};
use self::table::TableTreeWrapper;

/// The default object size for replaced elements
/// (https://drafts.csswg.org/css-images/#default-object-size).
const DEFAULT_OBJECT_SIZE: taffy::Size<f32> = taffy::Size {
    width: 300.0,
    height: 150.0,
};

/// The intrinsic dimensions and default object size for a replaced element
/// whose intrinsic dimensions are determined by its tag: an image with no
/// loaded resource has no intrinsic dimensions and a zero default object size;
/// a canvas has an intrinsic size and aspect ratio given by its width/height
/// attributes (defaulting to 300x150); other replaced elements (video, iframe,
/// embed) have no intrinsic dimensions and the 300x150 default object size.
fn tag_intrinsic_sizes(
    tag_name: &LocalName,
    attr_size: taffy::Size<Option<f32>>,
) -> (IntrinsicSizes, taffy::Size<f32>) {
    if *tag_name == local_name!("img") || *tag_name == local_name!("svg") {
        // sarko patch: HTML maps an image's width/height attributes to
        // `aspect-ratio: auto w / h`, so `height: auto` reserves the box before the pixels
        // arrive (no reflow on reload). The loaded image's own ratio replaces it.
        let ratio = match (attr_size.width, attr_size.height) {
            (Some(w), Some(h)) if w > 0.0 && h > 0.0 && *tag_name == local_name!("img") => Some(w / h),
            _ => None,
        };
        return (IntrinsicSizes { ratio, ..IntrinsicSizes::default() }, taffy::Size::ZERO);
    }
    if *tag_name == local_name!("canvas") {
        let width = attr_size.width.unwrap_or(300.0);
        let height = attr_size.height.unwrap_or(150.0);
        return (
            IntrinsicSizes {
                width: Some(width),
                height: Some(height),
                ratio: Some(width / height),
            },
            DEFAULT_OBJECT_SIZE,
        );
    }
    (IntrinsicSizes::default(), DEFAULT_OBJECT_SIZE)
}

pub(crate) fn resolve_calc_value(calc: CalcHandle, parent_size: f32) -> f32 {
    let calc = unsafe { &*(calc.ptr() as *const CalcLengthPercentage) };
    let result = calc.resolve(CSSPixelLength::new(parent_size));
    result.px()
}

/// sarko patch: a block container with `column-count` or `column-width`.
fn is_multicol_box(node: &Node) -> bool {
    matches!(node.taffy_display(), Display::Block | Display::FlowRoot)
        && !node.flags.is_table_root()
        && node.element_data().is_some_and(|element| !is_replaced(element))
        && node.primary_styles().is_some_and(|s| s.get_column().is_multicol())
}

/// Per-pass layout state: wraps the document for the duration of a layout pass and carries
/// the Taffy tree trait implementations. Derefs to [`BaseDocument`].
///
/// Public so that embedders can drive Taffy over a Blitz document themselves (e.g. a
/// custom `LayoutPartialTree` wrapper which intercepts some nodes — multi-column or
/// paginated layout — and delegates everything else to Blitz).
pub struct LayoutPassState<'doc> {
    doc: &'doc mut BaseDocument,
    /// The writing mode of the box whose layout algorithm is currently running (see
    /// `layout::writing_mode`). Child styles read during that algorithm are expressed in its axes.
    #[cfg(feature = "writing-mode")]
    pub(crate) layout_wm: stylo_taffy::WritingMode,
    /// The root element and the writing mode its algorithm runs in (see `BaseDocument::root_layout_wm`).
    #[cfg(feature = "writing-mode")]
    root_id: Option<crate::NodeId>,
    #[cfg(feature = "writing-mode")]
    root_wm: stylo_taffy::WritingMode,
    /// Whether the node whose layout algorithm is running aligns its children's `align-self` in its
    /// inline axis (a column flex container).
    #[cfg(feature = "writing-mode")]
    pub(crate) current_align_axis_is_inline: bool,
    /// The box currently being laid out in an orthogonal flow and its containing block's inline
    /// size, against which its percentage padding resolves (see `layout::writing_mode`).
    #[cfg(feature = "writing-mode")]
    pub(crate) orthogonal_percent_basis: Option<(crate::NodeId, f32)>,
    /// sarko patch: device pixels per CSS px while `taffy::round_layout` runs (1 otherwise).
    /// `RoundTree` hands Taffy layouts in device px, so edges round to whole device pixels: at
    /// 125%/150% a CSS-px grid puts every edge between device pixels (grey, blurry lines).
    pub(crate) round_k: f32,
    /// sarko patch: set when this pass computed a box (cache store) or changed a stored
    /// unrounded layout. Unset after `compute_root_layout`: nothing moved, rounding is skipped.
    pub(crate) touched: bool,
    /// sarko patch: round every box (the rounding scale changed).
    pub(crate) round_all: bool,
    /// sarko patch: CSS anchor positioning (layout/anchor.rs).
    anchor: anchor::AnchorPass,
}

impl<'doc> LayoutPassState<'doc> {
    /// The containing block's inline size when `dom_id` is the box currently laid out in an orthogonal
    /// flow: its percentage padding resolves against it (see `layout::writing_mode`).
    #[inline]
    fn orthogonal_percent_basis_of(&self, dom_id: crate::NodeId) -> Option<f32> {
        #[cfg(feature = "writing-mode")]
        {
            self.orthogonal_percent_basis
                .filter(|(node, _)| *node == dom_id)
                .map(|(_, basis)| basis)
        }
        #[cfg(not(feature = "writing-mode"))]
        {
            let _ = dom_id;
            None
        }
    }

    /// Start a layout pass over `doc`.
    pub fn new(doc: &'doc mut BaseDocument) -> Self {
        #[cfg(feature = "writing-mode")]
        let root_id = doc.try_root_element().map(|root| root.id);
        Self {
            #[cfg(feature = "writing-mode")]
            root_wm: root_id.map_or(stylo_taffy::WritingMode::empty(), |id| {
                doc.root_layout_wm(id)
            }),
            doc,
            #[cfg(feature = "writing-mode")]
            root_id,
            #[cfg(feature = "writing-mode")]
            layout_wm: stylo_taffy::WritingMode::empty(),
            #[cfg(feature = "writing-mode")]
            current_align_axis_is_inline: false,
            #[cfg(feature = "writing-mode")]
            orthogonal_percent_basis: None,
            round_k: 1.0,
            touched: false,
            round_all: false,
            anchor: Default::default(), // sarko patch
        }
    }
}

impl Deref for LayoutPassState<'_> {
    type Target = BaseDocument;
    fn deref(&self) -> &BaseDocument {
        self.doc
    }
}

impl DerefMut for LayoutPassState<'_> {
    fn deref_mut(&mut self) -> &mut BaseDocument {
        self.doc
    }
}

impl BaseDocument {
    /// Recursively clear hoisted child lists for this node and its subtree,
    /// including anonymous blocks and pseudo-elements.
    pub(crate) fn clear_subtree_hoisted_children(&self, node_id: DomNodeId) {
        let Some(node) = self.nodes.get(node_id) else {
            return;
        };
        self.clear_hoisted_children(node);
        for &child in &node.anonymous_blocks {
            self.clear_subtree_hoisted_children(child);
        }
        // Anonymous blocks borrow their children from the DOM tree.
        if !node.is_anonymous() {
            for child in node
                .children
                .iter()
                .copied()
                .chain(node.before())
                .chain(node.after())
            {
                self.clear_subtree_hoisted_children(child);
            }
        }
    }

    fn clear_hoisted_children(&self, containing_block: &Node) {
        let Some(extra) = containing_block.extra() else { return }; // sarko patch: boxed lists
        let mut hoisted = extra.hoisted_children.borrow_mut();
        for &hoisted_id in hoisted.iter() {
            // A box which has since been claimed by another containing block
            // must keep pointing at that one.
            if let Some(node) = self.nodes.get(hoisted_id) {
                if node.oof_containing_block() == Some(containing_block.id) {
                    node.set_oof_containing_block(None);
                }
            }
        }
        hoisted.clear();
    }
}

impl LayoutPassState<'_> {
    fn node_from_id(&self, node_id: taffy::prelude::NodeId) -> &Node {
        &self.nodes[dom_node_id(node_id)]
    }
    fn node_from_id_mut(&mut self, node_id: taffy::prelude::NodeId) -> &mut Node {
        &mut self.nodes[dom_node_id(node_id)]
    }

    /// Run the node's layout algorithm, then lay out the out-of-flow (absolute/fixed)
    /// boxes for which it is the containing block. Must be called inside the layout
    /// cache wrapper so that cache hits do not re-run the out-of-flow pass.
    fn compute_child_layout_internal(
        &mut self,
        node_id: NodeId,
        inputs: taffy::tree::LayoutInput,
        block_ctx: Option<&mut BlockContext<'_>>,
    ) -> taffy::tree::LayoutOutput {
        #[cfg(feature = "writing-mode")]
        {
            self.compute_child_layout_in_own_wm(node_id, inputs, block_ctx)
        }
        #[cfg(not(feature = "writing-mode"))]
        {
            self.compute_child_layout_in_current_wm(node_id, inputs, block_ctx)
        }
    }

    /// Lay out `node_id` in the writing mode of the currently running algorithm (its parent's)
    pub(crate) fn compute_child_layout_in_current_wm(
        &mut self,
        node_id: NodeId,
        inputs: taffy::tree::LayoutInput,
        block_ctx: Option<&mut BlockContext<'_>>,
    ) -> taffy::tree::LayoutOutput {
        let mut output = self.dispatch_child_layout(node_id, inputs, block_ctx);
        if inputs.run_mode == RunMode::PerformLayout {
            compute_oof_layout(self, node_id, &mut output);
        }
        output
    }

    /// The style of a node being laid out *by* the node whose algorithm is currently running,
    /// expressed in that node's writing mode (see `layout::writing_mode`).
    #[inline]
    pub(crate) fn child_layout_style<'a>(
        &self,
        node: &'a Node,
    ) -> stylo_taffy::TaffyStyloStyle<ComputedStyleRef<'a>> {
        #[cfg(feature = "writing-mode")]
        {
            let mut style = node.layout_style_in(self.layout_wm);
            style.align_axis_is_inline = self.current_align_axis_is_inline;
            style
        }
        #[cfg(not(feature = "writing-mode"))]
        {
            node.layout_style()
        }
    }

    fn dispatch_child_layout(
        &mut self,
        node_id: NodeId,
        inputs: taffy::tree::LayoutInput,
        block_ctx: Option<&mut BlockContext<'_>>,
    ) -> taffy::tree::LayoutOutput {
        // sarko patch: size containment (containment.rs): the box is sized as if it were empty
        let mut inputs = inputs;
        // sarko patch: a multi-column box applies it itself (its columns and gaps remain).
        if let Some(containment::Contained { size: intrinsic, skipped, inline_only }) =
            containment::size_containment(&self.nodes[dom_node_id(node_id)])
                .filter(|c| c.skipped || !is_multicol_box(&self.nodes[dom_node_id(node_id)]))
        {
            let node = &self.nodes[dom_node_id(node_id)];
            let output = compute_leaf_layout(
                inputs,
                &self.child_layout_style(node),
                resolve_calc_value,
                |_, _| intrinsic,
            );
            if skipped {
                return output;
            }
            inputs.known_dimensions.width = Some(output.size.width);
            if !inline_only {
                inputs.known_dimensions.height = Some(output.size.height);
            }
        }

        let orthogonal_percent_basis = self.orthogonal_percent_basis_of(dom_node_id(node_id));
        // sarko patch: natural size in CSS px (srcset density).
        let density = self.doc.sarko_image_density(dom_node_id(node_id));
        let node = &mut self.nodes[dom_node_id(node_id)];

        let font_styles = node.primary_styles().map(|style| {
            use style::values::computed::font::LineHeight;

            let font_size = style.slow_clone_font_size().used_size().px();
            let line_height = match style.clone_line_height() {
                LineHeight::Normal => font_size * 1.2,
                LineHeight::Number(num) => font_size * num.0,
                LineHeight::Length(value) => value.0.px(),
            };

            (font_size, line_height)
        });
        let font_size = font_styles.map(|s| s.0);
        let resolved_line_height = font_styles.map(|s| s.1);

        // sarko patch: a display:none element can still be a layout child (collected next to
        // anonymous blocks) and keep the inline layout data of when it was displayed; its
        // descendants lost their styles, so laying that out panicked in layout_style().
        if matches!(node.data, NodeData::Element(_)) && node.taffy_display() == Display::None {
            return taffy::LayoutOutput::HIDDEN;
        }

        // sarko patch: a box which stopped being multi-column (or changed display) drops its
        // column slices.
        if node.try_layout_data().is_some_and(|d| d.multicol.is_some()) && !is_multicol_box(node) {
            node.layout_data_mut().multicol = None;
        }

        // sarko patch: drop-down <select> boxes show their selected option (layout/select.rs).
        if node.element_data().is_some_and(select::is_dropdown) && node.taffy_display() != Display::None {
            return select::compute(&mut *self.doc, dom_node_id(node_id), inputs, resolved_line_height);
        }

        match &mut node.data {
            NodeData::Text(data) => {
                // With the new "inline context" architecture all text nodes should be wrapped in an "inline layout context"
                // and should therefore never be measured individually.
                #[cfg(feature = "tracing")]
                tracing::error!(
                    node_id = ?dom_node_id(node_id),
                    data = ?data,
                    "Tried to lay out text node individually",
                );

                #[cfg(not(feature = "tracing"))]
                let _ = data;

                taffy::LayoutOutput::HIDDEN
                // unreachable!();

                // compute_leaf_layout(inputs, &node.style, |known_dimensions, available_space| {
                //     let context = TextContext {
                //         text_content: &data.content.trim(),
                //         writing_mode: WritingMode::Horizontal,
                //     };
                //     let font_metrics = FontMetrics {
                //         char_width: 8.0,
                //         char_height: 16.0,
                //     };
                //     text_measure_function(
                //         known_dimensions,
                //         available_space,
                //         &context,
                //         &font_metrics,
                //     )
                // })
            }
            NodeData::Element(element_data) | NodeData::AnonymousBlock(element_data) => {
                // TODO: deduplicate with single-line text input
                if *element_data.name.local == *"textarea" {
                    let rows = element_data
                        .attr(local_name!("rows"))
                        .and_then(|val| val.parse::<f32>().ok())
                        .unwrap_or(2.0);

                    let cols = element_data
                        .attr(local_name!("cols"))
                        .and_then(|val| val.parse::<f32>().ok());

                    let output = compute_leaf_layout(
                        inputs,
                        &node.layout_style(),
                        resolve_calc_value,
                        |_known_size, _available_space| taffy::Size {
                            width: cols
                                .map(|cols| cols * font_size.unwrap_or(16.0) * 0.6)
                                .unwrap_or(300.0),
                            height: resolved_line_height.unwrap_or(16.0) * rows,
                        },
                    );
                    if inputs.run_mode == RunMode::PerformLayout {
                        let pb = {
                            let style = node.layout_style();
                            style
                                .padding()
                                .resolve_or_zero(inputs.parent_size.width, resolve_calc_value)
                                + style
                                    .border()
                                    .resolve_or_zero(inputs.parent_size.width, resolve_calc_value)
                        };
                        let content_width = (output.size.width - pb.horizontal_axis_sum()).max(0.0);
                        let doc = &mut *self.doc;
                        let node = &mut doc.nodes[dom_node_id(node_id)];
                        if let Some(input) = node
                            .data
                            .downcast_element_mut()
                            .and_then(|el| el.text_input_data_mut())
                        {
                            input.set_wrap_width(Some(content_width));
                            input.editor.refresh_layout(
                                &mut doc.font_ctx.lock().unwrap(),
                                &mut doc.layout_ctx,
                            );
                        }
                    }
                    return output;
                }

                if *element_data.name.local == *"input" {
                    match element_data.attr(local_name!("type")) {
                        // if the input type is hidden, hide it
                        Some("hidden") => {
                            return taffy::LayoutOutput::HIDDEN;
                        }
                        Some("checkbox") => {
                            return compute_leaf_layout(
                                inputs,
                                &node.layout_style(),
                                resolve_calc_value,
                                |_known_size, _available_space| {
                                    let size = node.layout_style().size();
                                    let width = size.width.resolve_or_zero(
                                        inputs.parent_size.width,
                                        resolve_calc_value,
                                    );
                                    let height = size.height.resolve_or_zero(
                                        inputs.parent_size.height,
                                        resolve_calc_value,
                                    );
                                    let min_size = width.min(height);
                                    taffy::Size {
                                        width: min_size,
                                        height: min_size,
                                    }
                                },
                            );
                        }
                        None | Some("text" | "password" | "email" | "tel" | "url" | "search") => {
                            return compute_leaf_layout(
                                inputs,
                                &node.layout_style(),
                                resolve_calc_value,
                                |_known_size, _available_space| taffy::Size {
                                    width: match inputs.available_space.width {
                                        AvailableSpace::Definite(limit) => limit.min(300.0),
                                        AvailableSpace::MinContent => 0.0,
                                        AvailableSpace::MaxContent => 300.0,
                                    },
                                    height: resolved_line_height.unwrap_or(16.0),
                                },
                            );
                        }
                        _ => {}
                    }
                }

                if is_replaced(element_data) {
                    // Width/height attributes are presentational hints mapped to the CSS
                    // width/height properties by
                    // `synthesize_presentational_hints_for_legacy_attributes`, so they
                    // are already part of the style. They are only read here for the
                    // elements whose attributes determine their *intrinsic* size
                    // (canvas, and custom widgets on canvas tags).
                    let attr_size = taffy::Size {
                        width: element_data
                            .attr(local_name!("width"))
                            .and_then(|val| val.parse::<f32>().ok()),
                        height: element_data
                            .attr(local_name!("height"))
                            .and_then(|val| val.parse::<f32>().ok()),
                    };

                    // Get the element's intrinsic dimensions and default object size
                    let (intrinsic_sizes, default_object_size) = match &element_data.special_data {
                        SpecialElementData::Image(image_data) => match &**image_data {
                            ImageData::Raster(image) => {
                                let (width, height) = (image.width as f32 / density, image.height as f32 / density);
                                (
                                    IntrinsicSizes {
                                        width: Some(width),
                                        height: Some(height),
                                        ratio: Some(width / height),
                                    },
                                    DEFAULT_OBJECT_SIZE,
                                )
                            }
                            #[cfg(feature = "svg")]
                            ImageData::Svg(svg) => {
                                let mut width = svg.intrinsic_width();
                                let mut height = svg.intrinsic_height();
                                // An inline `<svg>` with no declared dimensions and no viewBox
                                // is sized by usvg's resolved size, which its paint stretches to
                                // the box. sarko patch: an image has no natural size then and
                                // takes the default object size.
                                if *element_data.name.local == local_name!("svg")
                                    && width.is_none()
                                    && height.is_none()
                                    && svg.viewbox_aspect_ratio().is_none()
                                {
                                    let size = svg.tree.size();
                                    width = Some(size.width());
                                    height = Some(size.height());
                                }
                                (
                                    IntrinsicSizes {
                                        width: width.map(|w| w / density),
                                        height: height.map(|h| h / density),
                                        // sarko patch: one dimension without a `viewBox` has no ratio
                                        ratio: match (width, height) {
                                            (Some(width), Some(height)) => Some(width / height),
                                            _ => svg.viewbox_aspect_ratio(),
                                        },
                                    },
                                    DEFAULT_OBJECT_SIZE,
                                )
                            }
                            ImageData::None => tag_intrinsic_sizes(&element_data.name.local, attr_size),
                        },
                        SpecialElementData::Canvas(_)
                        | SpecialElementData::SubDocument(_)
                        | SpecialElementData::None => {
                            tag_intrinsic_sizes(&element_data.name.local, attr_size)
                        }
                        #[cfg(feature = "custom-widget")]
                        SpecialElementData::CustomWidget(widget_data) => {
                            let (fallback, default_object_size) =
                                tag_intrinsic_sizes(&element_data.name.local, attr_size);
                            // A canvas's content attributes determine its intrinsic size,
                            // overriding the widget-reported one; the widget-reported size
                            // in turn overrides the tag's fallback.
                            let attr_intrinsic =
                                if *element_data.name.local == local_name!("canvas") {
                                    attr_size
                                } else {
                                    taffy::Size::NONE
                                };
                            let attr_ratio = match (attr_intrinsic.width, attr_intrinsic.height) {
                                (Some(w), Some(h)) => Some(w / h),
                                _ => None,
                            };
                            let widget_sizes = widget_data.widget.intrinsic_sizes();
                            (
                                IntrinsicSizes {
                                    width: attr_intrinsic
                                        .width
                                        .or(widget_sizes.width)
                                        .or(fallback.width),
                                    height: attr_intrinsic
                                        .height
                                        .or(widget_sizes.height)
                                        .or(fallback.height),
                                    ratio: attr_ratio.or(widget_sizes.ratio).or(fallback.ratio),
                                },
                                default_object_size,
                            )
                        }
                        _ => unreachable!(),
                    };

                    #[cfg(feature = "writing-mode")]
                    let (intrinsic_sizes, default_object_size) =
                        if node.writing_mode().is_vertical() {
                            // Intrinsic sizes are physical; the element's algorithm runs in its own writing mode
                            (
                                crate::layout::replaced::IntrinsicSizes {
                                    width: intrinsic_sizes.height,
                                    height: intrinsic_sizes.width,
                                    ratio: intrinsic_sizes.ratio.map(|ratio| 1.0 / ratio),
                                },
                                default_object_size.transpose(),
                            )
                        } else {
                            (intrinsic_sizes, default_object_size)
                        };

                    let replaced_context = ReplacedContext {
                        intrinsic_sizes,
                        default_object_size,
                    };

                    let mut style = node.layout_style();
                    style.set_percent_basis(orthogonal_percent_basis);
                    return compute_replaced_layout(
                        inputs,
                        &style,
                        resolve_calc_value,
                        &replaced_context,
                    );
                }

                if node.flags.is_table_root() {
                    // The space available to an absolutely positioned table never exceeds
                    // the size of its containing block (less the table's margins), even
                    // when negative insets would otherwise add to it
                    // (https://drafts.csswg.org/css-tables-3/#abspos).
                    let mut inputs = inputs;
                    if self.nodes[dom_node_id(node_id)].is_out_of_flow() {
                        let margin = self.nodes[dom_node_id(node_id)]
                            .layout_style()
                            .margin()
                            .resolve_or_zero(inputs.parent_size.width, resolve_calc_value);
                        let max_available_space = inputs
                            .parent_size
                            .maybe_sub(margin.sum_axes())
                            .maybe_max(taffy::Size::ZERO);
                        inputs.available_space =
                            inputs.available_space.maybe_min(max_available_space);
                    }

                    let SpecialElementData::TableRoot(context) = &self.nodes[dom_node_id(node_id)]
                        .data
                        .downcast_element()
                        .unwrap()
                        .special_data
                    else {
                        panic!("Node marked as table root but doesn't have TableContext");
                    };
                    let context = Arc::clone(context);

                    let mut table_wrapper = TableTreeWrapper {
                        doc: self,
                        ctx: context,
                    };
                    // sarko patch: a table is never narrower than its min-content width, whatever
                    // its `width` and `max-width` or the parent say (CSS 2.2 section 17.5.2.2)
                    let mut inputs = inputs;
                    let style = &table_wrapper.ctx.style;
                    let constrained = inputs.known_dimensions.width.is_some()
                        || !style.size.width.is_auto()
                        || !style.max_size.width.is_auto();
                    let mut output = compute_grid_layout(&mut table_wrapper, node_id, inputs);
                    if constrained && !table_wrapper.ctx.is_fixed {
                        let measure = taffy::LayoutInput {
                            run_mode: RunMode::ComputeSize,
                            axis: taffy::RequestedAxis::Horizontal,
                            sizing_mode: taffy::SizingMode::ContentSize,
                            known_dimensions: taffy::Size::NONE,
                            available_space: taffy::Size {
                                width: taffy::AvailableSpace::MinContent,
                                height: inputs.available_space.height,
                            },
                            ..inputs
                        };
                        let floor = compute_grid_layout(&mut table_wrapper, node_id, measure).size.width;
                        if floor > output.size.width + 0.01 {
                            inputs.known_dimensions.width = Some(floor);
                            output = compute_grid_layout(&mut table_wrapper, node_id, inputs);
                        }
                    }

                    if !table_wrapper.ctx.captions.is_empty() {
                        let context = Arc::clone(&table_wrapper.ctx);
                        let min_width = table_caption::captions_min_width(
                            table_wrapper.doc,
                            &context,
                            inputs,
                        );
                        if min_width > output.size.width {
                            let mut widened = inputs;
                            widened.known_dimensions.width = Some(min_width);
                            output = compute_grid_layout(&mut table_wrapper, node_id, widened);
                        }
                        table_caption::layout_captions(
                            table_wrapper.doc,
                            &context,
                            inputs,
                            &mut output,
                        );
                    }

                    // Absolutely positioned children take no part in the table grid. Their
                    // static position is the top-left of the table's content box.
                    let context = table_wrapper.ctx;
                    if inputs.run_mode == RunMode::PerformLayout && !context.oof_children.is_empty()
                    {
                        let style = &context.style;
                        let parent_width = inputs.parent_size.width;
                        let padding = style
                            .padding
                            .resolve_or_zero(parent_width, resolve_calc_value);
                        let border = style
                            .border
                            .resolve_or_zero(parent_width, resolve_calc_value);
                        let static_position = taffy::Point {
                            x: padding.left + border.left,
                            y: padding.top + border.top,
                        }
                        .map(|pos| AxisStaticPosition::from_edge(pos, AxisStaticEdge::Start));
                        let in_flow_count = context.cells.len();
                        for (idx, (child_id, position)) in context.oof_children.iter().enumerate() {
                            output.oof_candidates.push(OofCandidate {
                                node: taffy_node_id(*child_id),
                                order: (in_flow_count + idx) as u32,
                                position: *position,
                                static_position,
                            });
                        }
                    }

                    // HACK: Cap scrollable overflow at node size to prevent scrolling
                    let overflow = output.scrollable_overflow_rect;
                    output.scrollable_overflow_rect = taffy::ScrollableOverflow::new(
                        taffy::Rect {
                            left: 0.0,
                            top: 0.0,
                            right: overflow.right().min(output.size.width),
                            bottom: overflow.bottom().min(output.size.height),
                        },
                        output.scrollable_overflow_rect.is_reversed(),
                    );

                    return output;
                }

                // sarko patch: multi-column layout (multicol.rs).
                if is_multicol_box(node) {
                    return self.compute_multicol_layout(dom_node_id(node_id), inputs);
                }

                // sarko patch: line-clamp over block children (clamp.rs)
                if !node.flags.is_inline_root()
                    && matches!(node.taffy_display(), Display::Block | Display::FlowRoot)
                    // as in inline layout, a fieldset is left unclamped
                    && !node.data.is_element_with_tag_name(&local_name!("fieldset"))
                    && node.primary_styles().is_some_and(|s| inline::line_clamp(&s).is_some())
                {
                    let id = node.id;
                    if !self.doc.sarko_clamp_seen.contains(&id) {
                        self.doc.sarko_clamp_seen.push(id);
                    }
                }
                let node = self.node_from_id(node_id);
                if node.flags.is_inline_root() {
                    return self.compute_inline_layout(dom_node_id(node_id), inputs, block_ctx);
                }

                // The default CSS file will set
                match node.taffy_display() {
                    Display::Block => compute_block_layout(self, node_id, inputs, block_ctx),
                    Display::FlowRoot => compute_block_layout(self, node_id, inputs, None),
                    Display::Flex => {
                        #[cfg(feature = "writing-mode")]
                        {
                            self.current_align_axis_is_inline = node.is_column_flex_container();
                        }
                        compute_flexbox_layout(self, node_id, inputs)
                    }
                    Display::Grid => compute_grid_layout(self, node_id, inputs),
                    Display::None => taffy::LayoutOutput::HIDDEN,
                }
            }
            NodeData::Document(_) => compute_block_layout(self, node_id, inputs, None),

            _ => taffy::LayoutOutput::HIDDEN,
        }
    }
}

impl TraversePartialTree for LayoutPassState<'_> {
    type ChildIter<'a>
        = RefCellChildIter<'a>
    where
        Self: 'a;

    fn child_ids(&self, node_id: NodeId) -> Self::ChildIter<'_> {
        let layout_children = self.node_from_id(node_id).layout_children.borrow(); //.unwrap().as_ref();
        RefCellChildIter::new(Ref::map(layout_children, |children| {
            children.as_ref().map(|c| c.as_slice()).unwrap_or(&[])
        }))
    }

    fn child_count(&self, node_id: NodeId) -> usize {
        self.node_from_id(node_id)
            .layout_children
            .borrow()
            .as_ref()
            .map(|c| c.len())
            .unwrap_or(0)
    }

    fn get_child_id(&self, node_id: NodeId, index: usize) -> NodeId {
        taffy_node_id(
            self.node_from_id(node_id)
                .layout_children
                .borrow()
                .as_ref()
                .unwrap()[index],
        )
    }
}
impl TraverseTree for LayoutPassState<'_> {}

impl LayoutPartialTree for LayoutPassState<'_> {
    type CoreContainerStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    type CustomIdent = Atom;

    fn get_core_container_style(&self, node_id: NodeId) -> Self::CoreContainerStyle<'_> {
        #[cfg(feature = "writing-mode")]
        {
            // Container styles are read by the node's own algorithm (or, for the containing block
            // of an out-of-flow box, by that box's algorithm) and are expressed in the node's writing mode.
            let dom_id = dom_node_id(node_id);
            let mut style = self.nodes[dom_id].layout_style_in(self.layout_wm_of(dom_id));
            style.set_percent_basis(self.orthogonal_percent_basis_of(dom_id));
            style
        }
        #[cfg(not(feature = "writing-mode"))]
        {
            self.node_from_id(node_id).layout_style()
        }
    }

    fn set_unrounded_layout(&mut self, node_id: NodeId, layout: &Layout) {
        let data = self.node_from_id_mut(node_id).layout_data_mut();
        let changed = data.unrounded_layout != *layout;
        data.unrounded_layout = *layout;
        data.round_dirty |= changed; // sarko patch: see `LayoutData::round_dirty`
        self.touched |= changed; // sarko patch: see `touched`
    }

    fn resolve_calc_value(&self, calc: CalcHandle, parent_size: f32) -> f32 {
        resolve_calc_value(calc, parent_size)
    }

    #[inline(always)]
    fn compute_child_layout(
        &mut self,
        node_id: NodeId,
        inputs: taffy::LayoutInput,
    ) -> taffy::LayoutOutput {
        compute_cached_layout(self, node_id, inputs, |tree, node_id, inputs| {
            tree.compute_child_layout_internal(node_id, inputs, None)
        })
    }
}

impl LayoutContainingBlock for LayoutPassState<'_> {
    type OofItemStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    fn get_oof_item_style(&self, node_id: NodeId) -> Self::OofItemStyle<'_> {
        let mut style = self.child_layout_style(self.node_from_id(node_id));
        // sarko patch: anchor positioning (layout/anchor.rs)
        if let Some((id, anchored)) = &self.anchor.current
            && *id == dom_node_id(node_id)
        {
            style.anchored = Some(*anchored);
        }
        style
    }

    // sarko patch: anchor positioning (layout/anchor.rs)
    fn anchor_position(
        &mut self,
        containing_block: NodeId,
        node_id: NodeId,
        area_size: taffy::Size<f32>,
        area_offset: taffy::Point<f32>,
        attempt: usize,
    ) -> Option<taffy::AnchorPosition> {
        self.resolve_anchor_position(dom_node_id(containing_block), dom_node_id(node_id), area_size, area_offset, attempt)
    }

    fn clear_hoisted_children(&mut self, node_id: NodeId) {
        self.doc.clear_hoisted_children(self.node_from_id(node_id));
    }

    fn add_hoisted_children(&mut self, node_id: NodeId, hoisted: &[NodeId]) {
        let containing_block = dom_node_id(node_id);
        if hoisted.is_empty() {
            return; // sarko patch: boxed lists, never allocate for nothing
        }
        let node = self.node_from_id(node_id);
        node.extra_or_init()
            .hoisted_children
            .borrow_mut()
            .extend(hoisted.iter().copied().map(dom_node_id));
        for &hoisted_id in hoisted {
            let id = dom_node_id(hoisted_id);
            // A box moving to another containing block leaves the old one's list, so it is in
            // at most one: the one a removal looks at.
            if let Some(old) = self.node_from_id(hoisted_id).oof_containing_block().filter(|old| *old != containing_block) {
                self.doc.unhoist(old, id);
            }
            self.node_from_id(hoisted_id)
                .set_oof_containing_block(Some(containing_block));
        }
    }

    fn get_detailed_layout_info(&self, node_id: NodeId) -> &DetailedLayoutInfo<Atom> {
        self.node_from_id(node_id)
            .element_data()
            .map(|element| &element.detailed_layout_info)
            .unwrap_or(&DetailedLayoutInfo::None)
    }
}

impl taffy::CacheTree for LayoutPassState<'_> {
    #[inline]
    fn cache_get(
        &self,
        node_id: NodeId,
        inputs: &taffy::LayoutInput,
    ) -> Option<taffy::LayoutOutput> {
        self.node_from_id(node_id)
            .try_layout_data()?
            .cache
            .get(inputs)
    }

    #[inline]
    fn cache_store(
        &mut self,
        node_id: NodeId,
        inputs: &taffy::LayoutInput,
        layout_output: taffy::LayoutOutput,
    ) {
        self.touched = true; // sarko patch: a box was laid out (inline layout writes go with it)
        let data = self.node_from_id_mut(node_id).layout_data_mut();
        data.round_dirty = true; // sarko patch: see `LayoutData::round_dirty`
        data.cache.store(inputs, layout_output);
    }

    #[inline]
    fn cache_clear(&mut self, node_id: NodeId) {
        let node = self.node_from_id_mut(node_id);
        if let Some(data) = node.try_layout_data_mut() {
            data.round_dirty = true;
        }
        node.clear_layout_cache();
    }
}

impl taffy::LayoutBlockContainer for LayoutPassState<'_> {
    type BlockContainerStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    type BlockItemStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    fn get_block_container_style(&self, node_id: NodeId) -> Self::BlockContainerStyle<'_> {
        self.get_core_container_style(node_id)
    }

    fn get_block_child_style(&self, child_node_id: NodeId) -> Self::BlockItemStyle<'_> {
        self.child_layout_style(self.node_from_id(child_node_id))
    }

    #[inline(always)]
    fn compute_block_child_layout(
        &mut self,
        node_id: NodeId,
        inputs: taffy::LayoutInput,
        block_ctx: Option<&mut BlockContext<'_>>,
    ) -> taffy::LayoutOutput {
        compute_cached_layout(self, node_id, inputs, |tree, node_id, inputs| {
            tree.compute_child_layout_internal(node_id, inputs, block_ctx)
        })
    }
}

impl taffy::LayoutFlexboxContainer for LayoutPassState<'_> {
    type FlexboxContainerStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    type FlexboxItemStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    fn get_flexbox_container_style(&self, node_id: NodeId) -> Self::FlexboxContainerStyle<'_> {
        self.get_core_container_style(node_id)
    }

    fn get_flexbox_child_style(&self, child_node_id: NodeId) -> Self::FlexboxItemStyle<'_> {
        self.child_layout_style(self.node_from_id(child_node_id))
    }
}

impl taffy::LayoutGridContainer for LayoutPassState<'_> {
    type GridContainerStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    type GridItemStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    fn get_grid_container_style(&self, node_id: NodeId) -> Self::GridContainerStyle<'_> {
        self.get_core_container_style(node_id)
    }

    fn get_grid_child_style(&self, child_node_id: NodeId) -> Self::GridItemStyle<'_> {
        self.child_layout_style(self.node_from_id(child_node_id))
    }

    fn set_detailed_grid_info(
        &mut self,
        node_id: NodeId,
        detailed_grid_info: taffy::DetailedGridInfo<Atom>,
    ) {
        let node = self.node_from_id_mut(node_id);
        if let Some(element) = node.element_data_mut() {
            element.detailed_layout_info = DetailedLayoutInfo::Grid(Box::new(detailed_grid_info));
        }
    }

    // sarko patch: subgrid layout depends on the parent grid's tracks (taffy grid/subgrid.rs)
    fn clear_subgrid_cache(&mut self, node_id: NodeId) {
        taffy::CacheTree::cache_clear(self, node_id);
    }
}

/// sarko patch: every length of a layout times `k` (see `LayoutPassState::round_k`).
/// Results within 0.06 of a whole device pixel become that pixel: Stylo snaps border widths
/// to device pixels, but stored in app units (1/60 CSS px, rounded up) times k they come back
/// as 2.025 at 225%, and taffy's edge rounding then drew a 1px border one device px on one
/// side and two on the other, and a 0.5px border not at all (tasks/render-quality.md). One
/// app unit is 0.05 device px at k = 3.
/// `to_device`: the scale into device pixels (snapped), else back to CSS px.
fn scale_layout(l: &Layout, factor: f32, to_device: bool) -> Layout {
    if factor == 1.0 {
        return *l;
    }
    let k = |v: f32| {
        let v = v * factor;
        let r = v.round();
        if to_device && (v - r).abs() < 0.06 { r } else { v }
    };
    let rect = |r: taffy::Rect<f32>| r.map(k);
    let overflow = l.scrollable_overflow_rect;
    Layout {
        location: taffy::Point { x: k(l.location.x), y: k(l.location.y) },
        size: l.size.map(k),
        scrollable_overflow_rect: taffy::ScrollableOverflow::new(rect(overflow.rect()), overflow.is_reversed()),
        scrollbar_size: l.scrollbar_size.map(k),
        border: rect(l.border),
        padding: rect(l.padding),
        margin: rect(l.margin),
        ..*l
    }
}

impl RoundTree for LayoutPassState<'_> {
    fn get_unrounded_layout(&self, node_id: NodeId) -> Layout {
        scale_layout(self.node_from_id(node_id).unrounded_layout(), self.round_k, true)
    }

    fn set_final_layout(&mut self, node_id: NodeId, layout: &Layout) {
        let layout = &scale_layout(layout, 1.0 / self.round_k, false);
        *self.node_from_id_mut(node_id).final_layout_mut() = *layout;
        self.clamp_node_scroll_offset(dom_node_id(node_id));
    }

    fn sarko_rounded_already(&mut self, node_id: NodeId, x: f32, y: f32) -> bool {
        let all = self.round_all;
        let data = self.node_from_id_mut(node_id).layout_data_mut();
        if !all && !data.round_dirty && data.round_at == (x, y) {
            return true;
        }
        data.round_dirty = false;
        data.round_at = (x, y);
        false
    }

    fn is_out_of_flow(&self, node_id: NodeId) -> bool {
        self.node_from_id(node_id)
            .out_of_flow
            .load(core::sync::atomic::Ordering::Relaxed)
    }

    fn hoisted_child_count(&self, node_id: NodeId) -> usize {
        self.node_from_id(node_id).hoisted_child_count()
    }

    fn get_hoisted_child_id(&self, node_id: NodeId, index: usize) -> NodeId {
        let extra = self.node_from_id(node_id).extra().expect("index below hoisted_child_count");
        taffy_node_id(extra.hoisted_children.borrow()[index])
    }
}

pub(crate) struct TaffyDebugTree<'doc>(pub(crate) &'doc BaseDocument);

impl TaffyDebugTree<'_> {
    fn node_from_id(&self, node_id: NodeId) -> &Node {
        &self.0.nodes[dom_node_id(node_id)]
    }
}

impl TraversePartialTree for TaffyDebugTree<'_> {
    type ChildIter<'a>
        = RefCellChildIter<'a>
    where
        Self: 'a;

    fn child_ids(&self, node_id: NodeId) -> Self::ChildIter<'_> {
        let layout_children = self.node_from_id(node_id).layout_children.borrow();
        RefCellChildIter::new(Ref::map(layout_children, |children| {
            children.as_ref().map(|c| c.as_slice()).unwrap_or(&[])
        }))
    }

    fn child_count(&self, node_id: NodeId) -> usize {
        self.node_from_id(node_id)
            .layout_children
            .borrow()
            .as_ref()
            .map(|c| c.len())
            .unwrap_or(0)
    }

    fn get_child_id(&self, node_id: NodeId, index: usize) -> NodeId {
        taffy_node_id(
            self.node_from_id(node_id)
                .layout_children
                .borrow()
                .as_ref()
                .unwrap()[index],
        )
    }
}

impl TraverseTree for TaffyDebugTree<'_> {}

impl PrintTree for TaffyDebugTree<'_> {
    fn get_debug_label(&self, node_id: NodeId) -> &'static str {
        let node = &self.node_from_id(node_id);

        match node.data {
            NodeData::Document(_) => "DOCUMENT",
            // NodeData::Doctype { .. } => return "DOCTYPE",
            NodeData::Text { .. } => node.node_debug_str().leak(),
            NodeData::Comment { .. } => "COMMENT",
            NodeData::AnonymousBlock(_) => "ANONYMOUS BLOCK",
            NodeData::Element(_) => {
                let style = node.layout_style();
                let display = match node.taffy_display() {
                    Display::Flex => match taffy::FlexboxContainerStyle::flex_direction(&style) {
                        FlexDirection::Row | FlexDirection::RowReverse => "FLEX ROW",
                        FlexDirection::Column | FlexDirection::ColumnReverse => "FLEX COL",
                    },
                    Display::Grid => "GRID",
                    Display::Block => "BLOCK",
                    Display::FlowRoot => "FLOW ROOT",
                    Display::None => "NONE",
                };
                format!("{} ({})", node.node_debug_str(), display).leak()
            } // NodeData::ProcessingInstruction { .. } => return "PROCESSING INSTRUCTION",
        }
    }

    fn get_final_layout(&self, node_id: NodeId) -> Layout {
        *self.node_from_id(node_id).final_layout()
    }
}

// pub struct ChildIter<'a>(std::slice::Iter<'a, usize>);
// impl<'a> Iterator for ChildIter<'a> {
//     type Item = NodeId;
//     fn next(&mut self) -> Option<Self::Item> {
//         self.0.next().copied().map(NodeId::from)
//     }
// }

pub struct RefCellChildIter<'a> {
    items: Ref<'a, [crate::NodeId]>,
    idx: usize,
}
impl<'a> RefCellChildIter<'a> {
    fn new(items: Ref<'a, [crate::NodeId]>) -> RefCellChildIter<'a> {
        RefCellChildIter { items, idx: 0 }
    }
}

impl Iterator for RefCellChildIter<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<Self::Item> {
        self.items.get(self.idx).map(|id| {
            self.idx += 1;
            taffy_node_id(*id)
        })
    }
}
