//! Construction of the paint tree (`Node::paint_children` and
//! `Node::stacking_context`) from the laid-out box tree.
//!
//! The pass runs once per frame after layout and builds *topology* only: which
//! node ids each node paints itself and which z-indexed descendants are hoisted
//! to the nearest stacking-context root. Geometry (a hoisted box's offset from
//! its stacking-context root) is derived at use time from `final_layout()` and
//! memoised per geometry generation, so replaying a cached list for a clean
//! subtree can never paint or hit-test a box where layout no longer puts it.

use markup5ever::local_name;
use blitz_traits::node_id::NodeId;
use std::cell::Cell;
use std::ops::Range;
use stylo_taffy::CopyStyleGetters;
use thin_vec::ThinVec;

use crate::layout::damage::ALL_DAMAGE;
use crate::tree::NodeTree;
use crate::{BaseDocument, Node};
use style::properties::generated::longhands::position::computed_value::T as Position;
use style::selector_parser::RestyleDamage;
use style::values::computed::Float;
use style::values::specified::box_::DisplayInside;
use taffy::{Point, Rect};

/// Offset of the hoisted child `child_id` from the border box of its
/// stacking-context root `sc_root_id`, excluding the child's own
/// `final_layout().location`: the sum of `location - scroll_offset` of every
/// box strictly between the two on the child's positioning chain.
///
/// Walks `Node::containing_block` (the out-of-flow containing block for boxes
/// hoisted by Taffy, otherwise `layout_parent`, which is set for every layout
/// child by `resolve_layout_children`, anonymous blocks included).
/// sarko patch: `map_root` also applies the column shift of `sc_root_id` itself when it is a
/// multi-column box; false for boxes painted inside its column slices (in-flow paint children),
/// which are already translated there.
pub fn hoisted_child_position(tree: &NodeTree, sc_root_id: NodeId, child_id: NodeId, map_root: bool) -> Point<f32> {
    let child = &tree[child_id];
    let mut position = Point::ZERO;
    let mut current = child.containing_block();

    // A fixed-position box whose containing block is the root element is
    // positioned against the viewport and does not scroll with it: cancel the
    // scroll the walk below (or the stacking-context root itself) applies.
    // A fixed box contained by a transformed ancestor scrolls with it.
    // sarko patch: is_fixed tests the cached out-of-flow flag first.
    if child.is_fixed()
        && let Some(cb) = current.and_then(|id| tree.get(id))
        && cb.is_root_element()
    {
        let scroll_offset = *cb.scroll_offset();
        let viewport_scroll = tree.viewport_scroll();
        position.x += scroll_offset.x as f32 + viewport_scroll.x as f32;
        position.y += scroll_offset.y as f32 + viewport_scroll.y as f32;
    }

    let mut reached = false;
    let mut below = child;
    while let Some(id) = current {
        let Some(node) = tree.get(id) else {
            break;
        };
        // sarko patch: `below` moves to its column of `node` (layout/multicol.rs).
        if (id != sc_root_id || map_root) && node.multicol().is_some() {
            let at = child.final_layout().location;
            let (x, y) = below.column_shifted(node, position.x + at.x, position.y + at.y);
            position = Point { x: x - at.x, y: y - at.y };
        }
        if id == sc_root_id {
            reached = true;
            break;
        }
        below = node;
        let location = node.final_layout().location;
        let scroll_offset = *node.scroll_offset();
        position.x += location.x - scroll_offset.x as f32;
        position.y += location.y - scroll_offset.y as f32;
        current = node.containing_block();
    }
    // sarko patch: a box painted by a stacking context below its containing block (see
    // `Node::stacks_below_containing_block`) has the painter off its chain: the walk above
    // went to the top, so take away the painter's own offset from the top.
    if !reached {
        let mut current = Some(sc_root_id);
        while let Some(node) = current.and_then(|id| tree.get(id)) {
            let location = node.final_layout().location;
            let scroll_offset = *node.scroll_offset();
            position.x -= location.x - scroll_offset.x as f32;
            position.y -= location.y - scroll_offset.y as f32;
            current = node.containing_block();
        }
    }
    position
}

/// A child with a z_index that is hoisted up to it's containing Stacking Context for paint purposes
#[derive(Debug, Clone)]
pub struct HoistedPaintChild {
    pub node_id: NodeId,
    pub z_index: i32,
    /// `(geometry generation, offset from the stacking-context root)`, see
    /// [`Self::position`]. Generation `0` is never current.
    position: Cell<(u64, Point<f32>)>,
}

impl HoistedPaintChild {
    fn new(node_id: NodeId, z_index: i32) -> Self {
        Self {
            node_id,
            z_index,
            position: Cell::new((0, Point::ZERO)),
        }
    }

    /// The child's offset from the border box of its stacking-context root
    /// (`sc_root_id`), excluding the child's own `final_layout().location`.
    /// Computed at most once per geometry generation.
    pub fn position(&self, tree: &NodeTree, sc_root_id: NodeId) -> Point<f32> {
        let generation = tree.geometry_generation();
        let (stamp, cached) = self.position.get();
        if stamp == generation {
            return cached;
        }
        let position = hoisted_child_position(tree, sc_root_id, self.node_id, true);
        self.position.set((generation, position));
        position
    }

    /// Whether [`Self::position`] is memoised for the current geometry generation.
    pub fn position_is_cached(&self, tree: &NodeTree) -> bool {
        self.position.get().0 == tree.geometry_generation()
    }
}

#[derive(Debug)]
pub struct StackingContext {
    pub children: ThinVec<HoistedPaintChild>,
    /// The number of hoisted point children with negative z_index
    pub negative_z_count: u32,
    /// `(geometry generation, bounding box of the hoisted children)`, see
    /// [`Self::hoisted_content_bbox`].
    hoisted_content_bbox: Cell<(u64, Rect<f32>)>,
}

impl StackingContext {
    /// Build a sorted stacking context from the hoisted entries collected for it.
    fn from_children(children: ThinVec<HoistedPaintChild>) -> Self {
        let mut sc = Self {
            children,
            negative_z_count: 0,
            hoisted_content_bbox: Cell::new((0, Rect::ZERO)),
        };
        sc.sort();
        sc
    }

    /// Bounding box (in CSS pixels relative to the stacking-context root
    /// `sc_root_id`, unscrolled) of the scrollable overflow of all hoisted
    /// children, including their transforms. `scale` is the device pixel
    /// ratio `scrollable_overflow` is stored in. Computed at most once per
    /// geometry generation.
    pub fn hoisted_content_bbox(
        &self,
        tree: &NodeTree,
        sc_root_id: NodeId,
        scale: f64,
    ) -> Rect<f32> {
        let generation = tree.geometry_generation();
        let (stamp, cached) = self.hoisted_content_bbox.get();
        if stamp == generation {
            return cached;
        }

        let child_rect = |child: &HoistedPaintChild| -> Option<Rect<f32>> {
            let node = tree.get(child.node_id)?;
            let position = child.position(tree, sc_root_id);
            let location = node.final_layout().location;
            let mut overflow = *node.scrollable_overflow();
            if let Some(transform) = node.transform().as_deref() {
                overflow = transform.transform_rect_bbox(overflow);
            }
            let left = position.x + location.x;
            let top = position.y + location.y;
            let mut rect = Rect {
                left: left + (overflow.x0 / scale) as f32,
                top: top + (overflow.y0 / scale) as f32,
                right: left + (overflow.x1 / scale) as f32,
                bottom: top + (overflow.y1 / scale) as f32,
            };
            // sarko patch: the child's own hoisted boxes (in its scrolled content coordinates)
            // can reach past its overflow: a fixed box stacked in it covers the viewport.
            if let Some(sc) = node.stacking_context.as_deref().filter(|sc| !sc.children.is_empty()) {
                let inner = sc.hoisted_content_bbox(tree, child.node_id, scale);
                let scroll = node.scroll_offset();
                let (dx, dy) = (left - scroll.x as f32, top - scroll.y as f32);
                rect.left = rect.left.min(inner.left + dx);
                rect.top = rect.top.min(inner.top + dy);
                rect.right = rect.right.max(inner.right + dx);
                rect.bottom = rect.bottom.max(inner.bottom + dy);
            }
            Some(rect)
        };

        // Children dropped by a DOM mutation since the last `resolve` yield
        // `None` and are left out, like hit testing skips them.
        let mut rects = self.children.iter().filter_map(child_rect);
        let mut area = rects.next().unwrap_or(Rect::ZERO);
        for pos in rects {
            area.left = area.left.min(pos.left);
            area.top = area.top.min(pos.top);
            area.right = area.right.max(pos.right);
            area.bottom = area.bottom.max(pos.bottom);
        }
        self.hoisted_content_bbox.set((generation, area));
        area
    }

    pub fn sort(&mut self) {
        self.children.sort_by_key(|c| c.z_index);
        self.negative_z_count = self.children.iter().take_while(|c| c.z_index < 0).count() as u32;
    }

    pub fn neg_z_range(&self) -> Range<usize> {
        0..(self.negative_z_count as usize)
    }

    pub fn pos_z_range(&self) -> Range<usize> {
        (self.negative_z_count as usize)..self.children.len()
    }

    pub fn neg_z_hoisted_children(
        &self,
    ) -> impl ExactSizeIterator<Item = &HoistedPaintChild> + DoubleEndedIterator {
        self.children[self.neg_z_range()].iter()
    }

    pub fn pos_z_hoisted_children(
        &self,
    ) -> impl ExactSizeIterator<Item = &HoistedPaintChild> + DoubleEndedIterator {
        self.children[self.pos_z_range()].iter()
    }
}

impl BaseDocument {
    /// Rebuild `paint_children` and `stacking_context` for the tree rooted at
    /// `root_id` from the laid-out box tree.
    ///
    /// Each node's layout children are placed either in its `paint_children`
    /// (sorted by paint order) or, when they have a non-zero `z-index` and are
    /// positioned or flex/grid items, in the nearest ancestor stacking context.
    ///
    /// Subtrees whose stored damage lacks `REBUILD_STACKING_CONTEXT` are skipped: their
    /// own lists are still valid and the entries they contributed to the
    /// enclosing stacking context are replayed from `Node::sc_contribution_cache`.
    pub(crate) fn build_paint_tree(&mut self, root_id: NodeId) {
        self.scratch.hoisted_through.clear();
        self.build_paint_tree_impl(root_id, None);
    }

    /// `stacking_context` is the entry list of the nearest ancestor stacking
    /// context, or `None` when `node_id` is itself a stacking-context root.
    fn build_paint_tree_impl(
        &mut self,
        node_id: NodeId,
        stacking_context: Option<&mut ThinVec<HoistedPaintChild>>,
    ) {
        {
            let node = &self.nodes[node_id];
            // `propagate_damage_flags` stores the union of a node's own and
            // its descendants' damage on the node, so the absence of
            // `REBUILD_STACKING_CONTEXT` (which every heavier level implies)
            // means nothing in the subtree can have changed a paint list.
            // Anonymous boxes are never skipped: damage marking walks the DOM
            // parent chain, which bypasses them.
            //
            // Whether a node is a stacking-context root also depends on its
            // parent (z-indexed flex/grid items), which does not damage the
            // node itself, so the role the caller resolved must match the one
            // this node was last built with.
            let role_unchanged = node.stacking_context.is_some() == stacking_context.is_none();
            let clean = role_unchanged
                && !node
                    .damage()
                    .unwrap_or(ALL_DAMAGE)
                    .contains(RestyleDamage::REBUILD_STACKING_CONTEXT)
                && !node.is_anonymous();
            if clean {
                if let (Some(stacking_context), Some(extra)) = (stacking_context, node.extra()) {
                    stacking_context.extend(extra.sc_contribution_cache.borrow().iter().cloned());
                }
                return;
            }
        }

        let Some(display) = self.nodes[node_id].display_style() else {
            return;
        };

        // Entries hoisted out of this subtree are collected directly into the
        // storage that will hold them afterwards: the node's own stacking
        // context for a root, otherwise its contribution cache (from which
        // they are copied into the enclosing stacking context below).
        let mut entries = {
            let node = &mut self.nodes[node_id];
            let mut entries = match stacking_context {
                None => node
                    .stacking_context
                    .take()
                    .map(|sc| sc.children)
                    .unwrap_or_default(),
                Some(_) => node.extra().map(|e| std::mem::take(&mut *e.sc_contribution_cache.borrow_mut())).unwrap_or_default(),
            };
            entries.clear();
            entries
        };

        let children = self.nodes[node_id].layout_children.borrow_mut().take();
        if let Some(children) = children {
            let is_flex_or_grid =
                matches!(display.inside(), DisplayInside::Flex | DisplayInside::Grid | DisplayInside::GridLanes); // sarko patch: grid lanes

            // Out-of-flow boxes are laid out (and painted) relative to their
            // containing block, as recorded by Taffy's out-of-flow pass in the
            // containing block's `hoisted_children`. A box whose containing
            // block is not its layout parent is owned by the containing block;
            // its layout parent neither visits nor lists it.
            // sarko patch: unless the box stacks in a stacking context below its containing
            // block, which lists it in tree order (`Node::stacks_below_containing_block`).
            let owned_here = |doc: &Self, child_id: NodeId| -> bool {
                let child = &doc.nodes[child_id];
                // sarko patch: boxes after a line-clamp point are not painted (clamp.rs)
                !child.flags.contains(crate::node::NodeFlags::CLAMP_HIDDEN)
                    && (child.oof_containing_block().is_none_or(|cb| cb == node_id)
                        || child.stacks_below_containing_block())
            };
            // Boxes hoisted to this node from further down the tree, keyed by
            // the index of the layout child they descend from: they are visited
            // and listed in tree order, directly after that child (CSS 2.1
            // Appendix E). Boxes whose layout-parent chain does not lead through
            // a layout child of this node come after all of them.
            let mut hoisted_past_parent: Vec<(usize, NodeId)> = self.nodes[node_id]
                .extra()
                .map(|e| e.hoisted_children.borrow())
                .iter()
                .flat_map(|h| h.iter())
                .copied()
                .filter(|&id| {
                    self.nodes.get(id).is_some_and(|n| {
                        n.layout_parent.get() != Some(node_id) && !n.stacks_below_containing_block()
                    })
                })
                .map(|id| {
                    let anchor = self
                        .layout_child_containing(node_id, id)
                        .and_then(|anchor| children.iter().position(|&c| c == anchor))
                        .unwrap_or(children.len());
                    (anchor, id)
                })
                .collect();
            hoisted_past_parent.sort_by_key(|&(anchor, _)| anchor);
            // sarko patch: a `z-index: auto` positioned box between such a box and this one is
            // no stacking context, so its positioned descendants belong to this level: it must
            // not keep them, or they paint below the hoisted box though they come after it
            // (Gmail: a fixed theme layer covered the whole app).
            for &(_, id) in &hoisted_past_parent {
                let mut current = self.nodes[id].layout_parent.get();
                while let Some(ancestor) = current.filter(|&a| a != node_id) {
                    self.scratch.hoisted_through.insert(ancestor);
                    current = self.nodes.get(ancestor).and_then(|n| n.layout_parent.get());
                }
            }
            let mut next_hoisted = 0;

            let is_layer_root = stacking_context.is_none() || {
                let node = &self.nodes[node_id];
                node.is_paint_layer_root()
                    && (!self.scratch.hoisted_through.contains(&node_id)
                        || (node.clips_or_keeps_descendants()
                            && !node.is_unscrolled_body()
                            && !self.clips_whole_page(node_id)))
            };
            let keyed_base = self.scratch.keyed_children.len();

            for (index, &child_id) in children.iter().enumerate() {
                let (keyed_start, hoisted_start) = (self.scratch.keyed_children.len(), next_hoisted);
                if owned_here(self, child_id) {
                    let is_sc_root = self.nodes[child_id].is_stacking_context_root(is_flex_or_grid);
                    let first_entry = entries.len();
                    self.build_paint_tree_impl(
                        child_id,
                        match is_sc_root {
                            true => None,
                            false => Some(&mut entries),
                        },
                    );

                    // Only stacking contexts with a non-zero z-index are lifted
                    // out of tree order into the enclosing stacking context's
                    // z-sorted list (CSS 2.1 Appendix E).
                    let child = &self.nodes[child_id];
                    let z_index = child.z_index();
                    let paint_order = node_to_paint_order(child, is_flex_or_grid);
                    if is_sc_root && z_index != 0 {
                        entries.push(HoistedPaintChild::new(child_id, z_index))
                    } else if !is_layer_root
                        && (child.is_in_flow_positioned()
                            || child.in_positioned_row() // sarko patch
                            // sarko patch: also one contained here: a containing block that is no
                            // layer root is in `hoisted_through` (Discord's login box stayed below
                            // the fixed background before it).
                            || child.oof_containing_block().is_some())
                    {
                        // Positioned boxes paint above all in-flow content of
                        // the nearest positioned (or clipping) ancestor, not just
                        // of their parent: lift them out of this static box.
                        // sarko patch: before what its subtree lifted (a box in `hoisted_through`
                        // keeps none of it), or its background covers its own contents (Google's
                        // sign-in card).
                        entries.insert(first_entry, HoistedPaintChild::new(child_id, 0))
                    } else {
                        self.scratch.keyed_children.push((paint_order, child_id));
                    }

                    // Positioned descendants lifted out of the static boxes of
                    // this child's subtree join this node's positioned paint
                    // level, in tree order after the child.
                    if is_layer_root && entries.len() > first_entry {
                        let subtree_entries: ThinVec<_> = entries.drain(first_entry..).collect();
                        for entry in subtree_entries {
                            if entry.z_index == 0 {
                                self.scratch
                                    .keyed_children
                                    .push(((2, paint_order.1), entry.node_id));
                            } else {
                                entries.push(entry);
                            }
                        }
                    }
                }

                while let Some(&(anchor, hoisted_id)) = hoisted_past_parent.get(next_hoisted)
                    && anchor == index
                {
                    self.attach_hoisted_past_parent(hoisted_id, is_flex_or_grid, &mut entries);
                    next_hoisted += 1;
                }
                // sarko patch: a hoisted box and the positioned boxes lifted out of the same
                // child paint in tree order: the hoisted one went in last, though it may come
                // first (an absolute box before a table with relative rows).
                if next_hoisted > hoisted_start && is_layer_root {
                    let mut keyed = std::mem::take(&mut self.scratch.keyed_children);
                    keyed[keyed_start..].sort_by(|a, b| a.0.cmp(&b.0).then_with(|| self.compare_document_order(a.1, b.1)));
                    self.scratch.keyed_children = keyed;
                }
            }
            for &(_, hoisted_id) in &hoisted_past_parent[next_hoisted..] {
                self.attach_hoisted_past_parent(hoisted_id, is_flex_or_grid, &mut entries);
            }

            self.scratch.keyed_children[keyed_base..].sort_by_key(|&(paint_order, _)| paint_order);

            let mut paint_children = self.nodes[node_id]
                .paint_children
                .borrow_mut()
                .take()
                .unwrap_or_default();
            paint_children.clear();
            paint_children.extend(
                self.scratch
                    .keyed_children
                    .drain(keyed_base..)
                    .map(|(_, id)| id),
            );

            let node = &self.nodes[node_id];
            *node.paint_children.borrow_mut() = Some(paint_children);
            *node.layout_children.borrow_mut() = Some(children);
        }

        let node = &mut self.nodes[node_id];
        if let Some(stacking_context) = stacking_context {
            node.stacking_context = None;
            stacking_context.extend(entries.iter().cloned());
            // sarko patch: boxed lists; an empty contribution needs no box.
            if !entries.is_empty() {
                *node.extra_or_init().sc_contribution_cache.borrow_mut() = entries;
            } else if let Some(extra) = node.extra() {
                extra.sc_contribution_cache.borrow_mut().clear();
            }
        } else {
            if let Some(extra) = node.extra() {
                extra.sc_contribution_cache.borrow_mut().clear();
            }
            node.stacking_context = Some(Box::new(StackingContext::from_children(entries)));
        }
    }

    /// sarko patch: an `overflow: hidden` box over the whole viewport and page: its clip hides
    /// nothing, so its positioned descendants can take their place among the boxes hoisted past it
    /// (Discord's app root: the login box stayed below the fixed background before it).
    fn clips_whole_page(&self, node_id: NodeId) -> bool {
        use style::values::computed::{Contain, Overflow};

        let node = &self.nodes[node_id];
        let root = self.root_element();
        let Some(style) = node.primary_styles() else {
            return false;
        };
        let style_box = style.get_box();
        let hidden = |o: Overflow| matches!(o, Overflow::Hidden | Overflow::Clip);
        if !hidden(style_box.overflow_x)
            || !hidden(style_box.overflow_y)
            || style.get_column().is_multicol()
            || style_box.slow_clone_contain().contains(Contain::PAINT)
        {
            return false;
        }
        let at = hoisted_child_position(&self.nodes, root.id, node_id, true);
        let (layout, page) = (node.final_layout(), root.final_layout());
        let (left, top) = (at.x + layout.location.x, at.y + layout.location.y);
        let view = self.stylist.device().au_viewport_size();
        let width = view.width.to_f32_px().max(page.scrollable_overflow_rect.right());
        let height = view.height.to_f32_px().max(page.scrollable_overflow_rect.bottom());
        // One pixel for rounding.
        left < 1.0
            && top < 1.0
            && left + layout.size.width > width - 1.0
            && top + layout.size.height > height - 1.0
    }

    /// The layout child of `node_id` whose subtree contains `id`, following
    /// `layout_parent`.
    fn layout_child_containing(&self, node_id: NodeId, id: NodeId) -> Option<NodeId> {
        let mut current = id;
        loop {
            let parent = self.nodes.get(current)?.layout_parent.get()?;
            if parent == node_id {
                return Some(current);
            }
            current = parent;
        }
    }

    /// Visit an out-of-flow box hoisted to its containing block past its
    /// layout parent and place it in the paint lists: z-indexed boxes go to
    /// the enclosing stacking context like any other z-indexed positioned
    /// child, the rest join `paint_children` at the same paint level as other
    /// positioned boxes (the caller's stable sort keeps tree order).
    fn attach_hoisted_past_parent(
        &mut self,
        child_id: NodeId,
        is_flex_or_grid: bool,
        entries: &mut ThinVec<HoistedPaintChild>,
    ) {
        self.build_paint_tree_impl(
            child_id,
            match self.nodes[child_id].is_stacking_context_root(false) {
                true => None,
                false => Some(entries),
            },
        );

        let z_index = self.nodes[child_id].z_index();
        if z_index != 0 {
            entries.push(HoistedPaintChild::new(child_id, z_index));
        } else {
            let paint_order = node_to_paint_order(&self.nodes[child_id], is_flex_or_grid);
            self.scratch.keyed_children.push((paint_order, child_id));
        }
    }
}

impl Node {
    /// Whether this node paints its positioned descendants itself (CSS 2.1
    /// Appendix E step 8) rather than leaving them to an ancestor: positioned
    /// boxes, and boxes that clip their contents. Stacking-context roots are
    /// handled by the caller.
    fn is_paint_layer_root(&self) -> bool {
        let Some(style) = self.primary_styles() else {
            return true;
        };
        style.clone_position() != Position::Static || self.clips_or_keeps_descendants()
    }

    /// sarko patch: a `body` whose overflow is the viewport's (propagated) or cannot be scrolled
    /// by the user: keeping its positioned descendants only for that clip would break their
    /// order with the boxes hoisted past it (Gmail: `html, body { overflow: hidden }`).
    // ponytail: any other clipping box smaller than the page (`clips_whole_page`) still keeps them;
    // the upgrade is clip chains, so that lifted boxes carry their clip with them.
    fn is_unscrolled_body(&self) -> bool {
        use style::values::computed::Overflow;

        let tree = self.tree();
        let Some(html) = self.parent.and_then(|id| tree.get(id)) else {
            return false;
        };
        let is_body = self.data.is_element_with_tag_name(&local_name!("body"))
            && html.data.is_element_with_tag_name(&local_name!("html"));
        let (Some(style), Some(root)) = (self.primary_styles(), html.primary_styles()) else {
            return false;
        };
        let visible = |o: Overflow| matches!(o, Overflow::Visible);
        let fixed = |o: Overflow| !matches!(o, Overflow::Auto | Overflow::Scroll);
        let (own, root) = (style.get_box(), root.get_box());
        is_body
            && !style.get_column().is_multicol()
            && ((visible(root.overflow_x) && visible(root.overflow_y))
                || (fixed(own.overflow_x) && fixed(own.overflow_y)))
    }

    /// Whether this box's positioned descendants must paint inside it for a reason other than
    /// its own position.
    fn clips_or_keeps_descendants(&self) -> bool {
        use style::values::computed::{Contain, Overflow};

        let Some(style) = self.primary_styles() else {
            return true;
        };
        let box_style = style.get_box();
        // sarko patch: a multi-column box keeps its positioned descendants in its slices.
        style.get_column().is_multicol()
            || !matches!(box_style.overflow_x, Overflow::Visible)
            || !matches!(box_style.overflow_y, Overflow::Visible)
            || box_style.slow_clone_contain().contains(Contain::PAINT)
            || self.element_data().is_some_and(|e| {
                e.raster_image_data().is_some()
                    || e.sub_doc_data().is_some()
                    || e.text_input_data().is_some()
            })
    }

    /// Whether this is a `position: relative` or `sticky` box.
    pub(crate) fn is_in_flow_positioned(&self) -> bool {
        self.primary_styles().is_some_and(|style| {
            matches!(
                style.clone_position(),
                Position::Relative | Position::Sticky
            )
        })
    }

    /// sarko patch: a table cell of a sticky or relative row or row group. Rows have no box
    /// here, so their cells carry the positioning: they paint with the positioned boxes, and
    /// paint the row backgrounds themselves.
    pub fn in_positioned_row(&self) -> bool {
        if !self.display_style().is_some_and(|d| d.inside() == DisplayInside::TableCell) {
            return false;
        }
        let tree = self.tree();
        let row = self.parent.and_then(|id| tree.get(id));
        let group = row.and_then(|r| r.parent).and_then(|id| tree.get(id));
        [row, group].into_iter().flatten().any(|part| {
            part.is_in_flow_positioned()
                && part.display_style().is_some_and(|d| {
                    matches!(
                        d.inside(),
                        DisplayInside::TableRow
                            | DisplayInside::TableRowGroup
                            | DisplayInside::TableHeaderGroup
                            | DisplayInside::TableFooterGroup
                    )
                })
        })
    }

    /// sarko patch: whether this out-of-flow box has its containing block outside its nearest
    /// ancestor stacking context (a fixed box inside a z-indexed container). CSS stacks a box in the
    /// stacking context of its nearest ancestor that forms one, whatever its containing block
    /// (CSS 2.1 Appendix E), so its layout parent lists it in tree order instead of its
    /// containing block. reCAPTCHA's challenge: a fixed backdrop and the challenge iframe share
    /// a z-indexed container; hoisted to the root, the backdrop covered the challenge and took
    /// its clicks.
    pub fn stacks_below_containing_block(&self) -> bool {
        let Some(cb) = self.oof_containing_block() else {
            return false;
        };
        let tree = self.tree();
        let mut current = self.layout_parent.get();
        while let Some(id) = current {
            if id == cb {
                return false;
            }
            let Some(node) = tree.get(id) else {
                return false;
            };
            let parent = node.layout_parent.get().and_then(|p| tree.get(p));
            let in_flex_or_grid = parent.and_then(|p| p.display_style()).is_some_and(|d| {
                matches!(d.inside(), DisplayInside::Flex | DisplayInside::Grid | DisplayInside::GridLanes)
            });
            if node.is_stacking_context_root(in_flex_or_grid) {
                // ponytail: only a z-sorted context (z-index != 0) takes the box: hit testing
                // reaches it from the root through the hoisted chain (`hoisted_content_bbox`).
                // A z-index:auto one (opacity, filter) is reached only through its ancestors'
                // boxes, which do not cover a viewport-fixed box, so such a box stays with its
                // containing block (painted outside that opacity/filter group) until hit
                // testing can find boxes outside their ancestors' boxes.
                return node.z_index() != 0;
            }
            current = node.layout_parent.get();
        }
        false
    }

    /// The offset from the border box of `painter_id` at which this node is
    /// painted, excluding its own `final_layout().location`, when it is in the
    /// paint list of `painter_id` without being laid out relative to it (a
    /// positioned box lifted past static ancestors).
    pub fn lifted_paint_offset(&self, painter_id: NodeId) -> Option<Point<f32>> {
        match self.containing_block() {
            Some(id) if id == painter_id => None,
            None => None,
            Some(_) => Some(hoisted_child_position(self.tree(), painter_id, self.id, self.is_out_of_flow())),
        }
    }
}

#[inline(always)]
fn position_to_order(pos: Position) -> i32 {
    match pos {
        Position::Static => 0,
        // All positioned descendants with z-index: auto share one paint
        // level (CSS 2.1 Appendix E step 8); the stable sort keeps them in
        // tree order among themselves, above in-flow content and floats.
        Position::Relative | Position::Sticky | Position::Absolute | Position::Fixed => 2,
    }
}
#[inline(always)]
fn float_to_order(pos: Float) -> i32 {
    match pos {
        Float::None => 0,
        _ => 1,
    }
}

/// Paint sort key: (paint level, order-modified position). Positioned
/// (z-index: auto) descendants paint above in-flow content (CSS 2.1
/// Appendix E step 8); within a level the stable sort preserves
/// (order-modified) document order.
#[inline(always)]
fn node_to_paint_order(node: &Node, is_flex_or_grid: bool) -> (i32, i32) {
    let Some(style) = node.primary_styles() else {
        return (0, 0);
    };
    let position = style.clone_position();
    if is_flex_or_grid {
        match position {
            Position::Static => (0, style.clone_order()),
            Position::Relative | Position::Sticky => (2, style.clone_order()),
            // Out-of-flow children are not flex/grid items: `order` does
            // not apply; tree order does.
            Position::Absolute | Position::Fixed => (2, 0),
        }
    } else {
        let row = if position == Position::Static && node.in_positioned_row() { 2 } else { 0 };
        (
            position_to_order(position) + float_to_order(style.clone_float()) + row,
            0,
        )
    }
}
