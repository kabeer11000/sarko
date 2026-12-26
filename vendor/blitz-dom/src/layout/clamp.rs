//! sarko patch: `line-clamp` over a container's block descendants (css-overflow-4). A container
//! with inline content only is clamped by its own inline layout (inline/layout.rs); this handles
//! the clamp point being inside a child or further down.
//!
//! The container is laid out unclamped, the line boxes of its block formatting context are
//! counted, the block with the last kept line is cut there and every box after it is flagged out
//! of layout and paint; then the root is laid out again. The flags stay while the container's
//! layout cache does, and are recomputed once a change or a new width invalidates it.
//!
//! ponytail: not done: `auto` with the clamp point between boxes or inside margins and padding,
//! absolute boxes that stay visible after the clamp point, balancing.
use blitz_traits::node_id::NodeId;
use style::values::computed::Overflow;

use crate::BaseDocument;
use crate::node::NodeFlags;

pub(crate) struct Clamp {
    container: NodeId,
    /// The width the clamp point was found at
    width: f32,
    hidden: Vec<NodeId>,
    cut: Option<NodeId>,
}

/// The line boxes of one inline root: their bottoms from the container's border box top
struct Block {
    node: NodeId,
    bottoms: Vec<f32>,
}

impl BaseDocument {
    /// Drop the clamps of containers about to be laid out again (all of them when `all`).
    pub(crate) fn sarko_drop_clamps(&mut self, all: impl Fn(&Self, &Clamp) -> bool) -> bool {
        let mut changed = false;
        let mut index = 0;
        while index < self.sarko_clamps.len() {
            let clamp = &self.sarko_clamps[index];
            let gone = self.nodes.get(clamp.container).is_none();
            if !gone && !all(self, clamp) {
                index += 1;
                continue;
            }
            let clamp = self.sarko_clamps.swap_remove(index);
            for &id in clamp.hidden.iter().chain(clamp.cut.iter()) {
                if let Some(node) = self.nodes.get_mut(id) {
                    node.flags.remove(NodeFlags::CLAMP_HIDDEN);
                    if let Some(inline) = node.element_data_mut().and_then(|e| e.inline_layout_data.as_mut()) {
                        inline.forced_clamp = None;
                    }
                    self.sarko_clamp_invalidate(id);
                    changed = true;
                }
            }
        }
        changed
    }

    pub(crate) fn sarko_clamp_is_dirty(&self, clamp: &Clamp) -> bool {
        self.nodes[clamp.container].try_layout_data().is_none_or(|data| data.cache.is_empty())
    }

    pub(crate) fn sarko_clamp_is_resized(&self, clamp: &Clamp) -> bool {
        self.nodes[clamp.container].unrounded_layout().size.width != clamp.width
    }

    /// Find the clamp points of the containers this pass laid out. True if boxes were flagged.
    pub(crate) fn sarko_apply_clamps(&mut self) -> bool {
        let mut changed = false;
        for container in std::mem::take(&mut self.sarko_clamp_seen) {
            if self.nodes.get(container).is_none() || self.sarko_clamps.iter().any(|c| c.container == container) {
                continue;
            }
            let (hidden, cut) = self.sarko_clamp_point(container);
            for &id in &hidden {
                self.nodes[id].flags.insert(NodeFlags::CLAMP_HIDDEN);
                self.sarko_clamp_invalidate(id);
                changed = true;
            }
            if let Some((id, keep)) = cut {
                if let Some(inline) = self.nodes[id].element_data_mut().and_then(|e| e.inline_layout_data.as_mut()) {
                    inline.forced_clamp = Some(keep);
                    self.sarko_clamp_invalidate(id);
                    changed = true;
                }
            }
            let width = self.nodes[container].unrounded_layout().size.width;
            self.sarko_clamps.push(Clamp { container, width, hidden, cut: cut.map(|cut| cut.0) });
        }
        changed
    }

    /// Forget the layout of `id` and of everything containing it.
    fn sarko_clamp_invalidate(&mut self, id: NodeId) {
        let mut next = Some(id);
        while let Some(id) = next {
            let Some(node) = self.nodes.get_mut(id) else { break };
            node.invalidate_layout_cache();
            node.insert_damage(crate::layout::damage::ALL_DAMAGE);
            next = node.layout_parent.get();
        }
    }

    /// The boxes after the clamp point, and the block cut inside with the lines it keeps.
    fn sarko_clamp_point(&self, container: NodeId) -> (Vec<NodeId>, Option<(NodeId, usize)>) {
        let nothing = (Vec::new(), None);
        let node = &self.nodes[container];
        let Some(style) = node.primary_styles() else { return nothing };
        let Some((max_lines, auto)) = crate::layout::inline::line_clamp(&style) else { return nothing };
        let mut blocks = Vec::new();
        self.sarko_clamp_lines(container, 0.0, &mut blocks);

        let total: usize = blocks.iter().map(|block| block.bottoms.len()).sum();
        let mut keep = max_lines.unwrap_or(usize::MAX);
        let position = style.get_position();
        if auto && (!position.height.is_auto() || !matches!(position.max_height, style::values::computed::MaxSize::None)) {
            let layout = node.unrounded_layout();
            let limit = layout.size.height - layout.padding.bottom - layout.border.bottom + 0.5;
            let fitting = blocks.iter().flat_map(|block| &block.bottoms).take_while(|&&bottom| bottom <= limit).count();
            keep = keep.min(fitting.max(1));
        }
        if keep > total || keep == 0 {
            return nothing;
        }

        let mut before = 0;
        let Some(block) = blocks.iter().find(|block| {
            before += block.bottoms.len();
            before >= keep
        }) else {
            return nothing;
        };
        let kept_here = block.bottoms.len() - (before - keep);

        // Everything after the block, at each level up to the container
        let mut hidden = Vec::new();
        let mut child = block.node;
        while child != container {
            let Some(parent) = self.nodes[child].layout_parent.get() else { return nothing };
            if let Some(children) = self.nodes[parent].layout_children.borrow().as_ref() {
                if let Some(index) = children.iter().position(|&id| id == child) {
                    // An absolute box here has its containing block outside the hidden boxes,
                    // so it stays
                    hidden.extend(children[index + 1..].iter().copied().filter(|&id| {
                        !self.nodes[id].primary_styles().is_some_and(|s| s.slow_clone_position().is_absolutely_positioned())
                    }));
                }
            }
            child = parent;
        }
        if hidden.is_empty() && kept_here == block.bottoms.len() {
            return nothing;
        }
        (hidden, Some((block.node, kept_here)))
    }

    /// The line boxes in the block formatting context below `id`, in order.
    fn sarko_clamp_lines(&self, id: NodeId, top: f32, blocks: &mut Vec<Block>) {
        let Some(children) = self.nodes[id].layout_children.borrow().clone() else { return };
        for child_id in children {
            let child = &self.nodes[child_id];
            let Some(style) = child.primary_styles() else { continue };
            let (display, position) = (style.slow_clone_display(), style.slow_clone_position());
            let independent = style.slow_clone_float().is_floating()
                || position.is_absolutely_positioned()
                || style.get_box().overflow_x != Overflow::Visible
                || style.get_column().is_multicol()
                || !child.is_anonymous() && !matches!(child.taffy_display(), taffy::Display::Block);
            if independent || matches!(display.inside(), style::values::specified::box_::DisplayInside::None) {
                continue;
            }
            let layout = child.unrounded_layout();
            let top = top + layout.location.y;
            if !child.flags.is_inline_root() {
                self.sarko_clamp_lines(child_id, top, blocks);
                continue;
            }
            let Some(inline) = child.element_data().and_then(|e| e.inline_layout_data.as_deref()) else { continue };
            let scale = self.viewport.scale();
            let content_top = top + layout.padding.top + layout.border.top;
            let bottoms = inline
                .layout
                .lines()
                .filter(|line| !line.text_range().is_empty() || line.items().next().is_some())
                .map(|line| content_top + line.metrics().block_max_coord / scale)
                .collect();
            blocks.push(Block { node: child_id, bottoms });
        }
    }
}
