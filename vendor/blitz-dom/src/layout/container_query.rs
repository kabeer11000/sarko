//! sarko patch: container queries (CSS Conditional 5): `@container` size features and the
//! `cqw`... units. Stylo evaluates them during the cascade with the container's size from the
//! last layout (`query_size`). When a layout gives a container another size than its contents
//! were styled for, they are styled and laid out again before the frame goes on
//! (`BaseDocument::resolve_at_frame_time`).

use app_units::Au;
use blitz_traits::node_id::NodeId;
use euclid::default::Size2D;
use style::invalidation::element::restyle_hints::RestyleHint;
use style::values::computed::{ContainerType, Display};

use super::containment::takes_containment;
use crate::{BaseDocument, Node};

/// The size a query container had in the last layout: what its contents are styled for.
pub(crate) type ContainerSize = Size2D<Option<Au>>;

/// The content box of `node` in the last layout, or nothing when it has no box that can be
/// size-contained. Called by the style traversal for ancestors whose style data may be borrowed:
/// it must not read it.
pub(crate) fn query_size(node: &Node, display: Display) -> ContainerSize {
    if display.is_none() || display.is_contents() || !takes_containment(display) {
        return ContainerSize::default();
    }
    let Some(data) = node.try_layout_data() else {
        return ContainerSize::default();
    };
    // Unrounded, or the size would depend on where the box is. In vertical writing modes the
    // unrounded layout is in logical axes: there the final one counts.
    let (exact, rounded) = (&data.unrounded_layout, &data.final_layout);
    let same_axes = (exact.size.width - rounded.size.width).abs() <= 1.0
        && (exact.size.height - rounded.size.height).abs() <= 1.0;
    let layout = if same_axes { exact } else { rounded };
    Size2D::new(
        Some(Au::from_f32_px(layout.content_box_width().max(0.0))),
        Some(Au::from_f32_px(layout.content_box_height().max(0.0))),
    )
}

impl BaseDocument {
    /// After a layout: marks the contents of every container whose size is not the one they were
    /// styled for, and returns whether there are any.
    pub(crate) fn restyle_resized_containers(&mut self) -> bool {
        if self.scratch.containers.is_empty() {
            return false;
        }
        let mut containers = std::mem::take(&mut self.scratch.containers);
        let mut resized: Vec<NodeId> = Vec::new();
        containers.retain(|&id, styled_for| {
            let Some(node) = self.nodes.get(id).filter(|node| node.flags.is_in_document()) else {
                return false;
            };
            let Some(style) = node.primary_styles() else {
                return false;
            };
            let box_style = style.get_box();
            if !box_style.container_type.is_size_container_type() || box_style.display.is_none() {
                return false;
            }
            let mut size = query_size(node, box_style.display);
            if box_style.container_type.contains(ContainerType::INLINE_SIZE) {
                match style.writing_mode.is_vertical() {
                    true => size.width = None,
                    false => size.height = None,
                }
            }
            if *styled_for != Some(size) {
                self.scratch.first_container_size |= styled_for.is_none();
                *styled_for = Some(size);
                resized.push(id);
            }
            true
        });
        self.scratch.containers = containers;
        for &id in &resized {
            // Itself too: its `::before` and `::after` query it.
            self.nodes[id].set_restyle_hint(RestyleHint::restyle_subtree());
        }
        self.scratch.container_resized = !resized.is_empty();
        self.scratch.container_resized
    }
}