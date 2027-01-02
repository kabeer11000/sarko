//! Resolve style and layout

use blitz_traits::node_id::NodeId;
use blitz_traits::time::Timestamp;
use std::cell::RefCell;

use debug_timer::debug_timer;
use kurbo::{Affine, Rect};
use parley::LayoutContext;

#[cfg(feature = "parallel-construct")]
use rayon::prelude::*;

// FIXME: static thread_local FontCtx isn't necessarily correct in multi-document context.
// Should use thread_local crate with ThreadLocal value store in the Document.
thread_local! {
    pub(crate) static LAYOUT_CTX: RefCell<Option<Box<LayoutContext<TextBrush>>>> = const { RefCell::new(None) };
    #[cfg(feature = "parallel-construct")]
    static INLINE_SCRATCH: RefCell<Option<Box<parley_web::InlineBuilderScratch>>> = const { RefCell::new(None) };
}

use taffy::AvailableSpace;

use crate::{
    BaseDocument,
    document::DocumentFlags,
    layout::{
        LayoutPassState,
        construct::{
            ConstructionTask, ConstructionTaskData, ConstructionTaskResult,
            ConstructionTaskResultData, LayoutChildren, collect_layout_children,
        },
        damage::{ALL_DAMAGE, CONSTRUCT_BOX, CONSTRUCT_DESCENDENT, CONSTRUCT_FC},
        inline::build_inline_layout_into,
    },
    node::TextBrush,
};

impl BaseDocument {
    /// Start a new frame at `now` (on the same clock as the document's
    /// [`time_origin`](Self::time_origin)), then restyle and relayout the tree with
    /// animations (including smooth scrolls and flings) sampled at `now`.
    ///
    /// Embedders should call this once per frame, before painting it.
    pub fn resolve_frame(&mut self, now: Timestamp) {
        self.set_frame_time(now);
        self.resolve_at_frame_time();
    }

    /// Resolve the document's first frame, at its [`time_origin`](Self::time_origin).
    ///
    /// For embedders without a running clock (e.g. rendering a single screenshot). Must not
    /// be called after a later frame has been resolved, as that would rewind animations.
    pub fn resolve_at_time_origin(&mut self) {
        debug_assert!(
            self.frame_time == self.time_origin,
            "resolve_at_time_origin called after a later frame was resolved"
        );
        self.resolve_frame(self.time_origin);
    }

    /// Restyle and relayout the tree without advancing time: animations are sampled at the
    /// time of the current frame (as set by [`set_frame_time`](Self::set_frame_time)), so that
    /// style and layout queries made between frames see the same animation state as the
    /// frame's paint.
    pub fn resolve_at_frame_time(&mut self) {
        let current_time_for_animations = self.animation_time();
        if self.root_node().first_element_child().is_none() {
            #[cfg(feature = "tracing")]
            tracing::warn!("No DOM - not resolving");
            return;
        }

        // Process messages that have been sent to our message channel (e.g. loaded resource)
        self.handle_messages();

        // While render-blocking resources (e.g. stylesheets linked from the `<head>`) are
        // still loading, don't resolve styles or layout (matching how browsers block
        // rendering). Resolving styles before the document's stylesheets have loaded would
        // give elements computed styles based on an incomplete cascade, and a later restyle
        // (once the stylesheet loads) would treat those as genuine "before-change styles",
        // spuriously starting CSS transitions from unstyled values. See issue #689.
        //
        // `handle_messages` above must still run so that loaded resources are ingested and
        // this state can clear.
        if self.has_pending_critical_resources() {
            return;
        }

        self.resolve_scroll_animation();
        self.wheel_gesture.resolve_end(self.frame_time);

        // Resolve overlay scrollbar opacities for this frame, dropping entries whose
        // fade-out has finished (which also sheds entries for removed nodes).
        let now = self.frame_time();
        self.scrollbar_activity.retain(|_, fade| fade.advance(now));

        let root_node_id = self.root_element().id;
        debug_timer!(timer, feature = "log-phase-times");

        // Apply any device changes (viewport resize, zoom, color-scheme, etc)
        // accumulated since the last resolve as a single device rebuild.
        self.flush_pending_device_changes();

        self.sarko_style_and_construct(root_node_id, current_time_for_animations);
        timer.record_time("style+construct");

        // Next we resolve layout with the data resolved by stlist
        self.remove_position_offsets(); // sarko patch: layout/sticky.rs
        self.resolve_layout();
        // sarko patch: container queries. Each pass settles one more level of nested containers.
        // ponytail: deeper nesting settles in the next frames.
        for _ in 0..16 {
            if !self.restyle_resized_containers() {
                break;
            }
            self.sarko_style_and_construct(root_node_id, current_time_for_animations);
            self.resolve_layout();
        }
        self.clamp_viewport_scroll();
        self.clamp_scroll_animation();
        self.apply_position_offsets(); // sarko patch: after the scroll clamp
        self.queue_scrollend_events();
        self.check_resize_observers();
        timer.record_time("layout");
        self.nodes.bump_geometry_generation();

        // Resolve transforms
        let resolve_all = self.flags.contains(DocumentFlags::RESOLVE_ALL_TRANSFORMS);
        self.flags.remove(DocumentFlags::RESOLVE_ALL_TRANSFORMS);
        self.resolve_transforms(root_node_id, resolve_all);
        timer.record_time("transform");

        // Build paint children / stacking contexts for damaged subtrees. Runs
        // after layout and transforms so that stacking-context roots created by
        // this frame's transforms are picked up, and before damage is cleared.
        self.build_paint_tree(root_node_id);
        timer.record_time("paint_tree");

        // Clear all damage and dirty flags, walking only subtrees which are
        // marked as (potentially) containing damage.
        let doc_node_id = self.root_node().id;
        self.clear_damage_and_dirty_flags(doc_node_id);
        timer.record_time("c_damage");

        // Re-resolve the hover node from the pointer position against the fresh
        // layout. This must run *after* the damage/dirty flags are cleared
        // above, so that the restyle hint and ancestor `dirty_descendants`
        // flags set by any resulting hover change survive into the next resolve
        // pass (the clearing loop would otherwise wipe them). Any resulting
        // restyle is picked up on the next resolve pass; a redraw is requested
        // if the hovered node actually changes.
        self.refresh_hover();

        let mut subdoc_is_animating = false;
        for &node_id in &self.sub_document_nodes {
            let node = &mut self.nodes[node_id];
            // sarko patch: the frame's viewport is its content box, where it is painted; with
            // the border box `100vw` in a bordered iframe was 4px too wide.
            let layout = node.final_layout();
            let size = taffy::Size { width: layout.content_box_width().max(0.0), height: layout.content_box_height().max(0.0) };
            if let Some(mut sub_doc) = node.subdoc_mut().map(|doc| doc.inner_mut()) {
                // Set viewport
                // viewport_mut handles change detection. So we just unconditionally set the values;
                let mut sub_viewport = sub_doc.viewport_mut();
                sub_viewport.hidpi_scale = self.viewport.hidpi_scale;
                sub_viewport.zoom = self.viewport.zoom;
                sub_viewport.color_scheme = self.viewport.color_scheme;

                let viewport_scale = self.viewport.scale();
                sub_viewport.window_size = (
                    (size.width * viewport_scale) as u32,
                    (size.height * viewport_scale) as u32,
                );
                drop(sub_viewport);

                // Sub-documents share the embedder's clock
                sub_doc.resolve_frame(self.frame_time);

                subdoc_is_animating |= sub_doc.is_animating();
            }
        }
        self.subdoc_is_animating = subdoc_is_animating;
        timer.record_time("subdocs");

        timer.print_times(&format!("Resolve({}): ", self.id()));
    }

    /// Style, damage and box construction: everything a layout needs (sarko patch: split from
    /// `resolve_at_frame_time`, which repeats it for container queries).
    fn sarko_style_and_construct(&mut self, root_node_id: NodeId, now: f64) {
        debug_timer!(timer, feature = "log-phase-times");

        // we need to resolve stylist first since it will need to drive our layout bits
        self.resolve_stylist(now);
        timer.record_time("style");

        // Non-incremental mode is "every node is damaged every frame": mark the
        // whole tree and let the same damage pipeline reconstruct and relayout
        // everything.
        if !self.incremental_layout {
            self.mark_all_damaged();
            timer.record_time("mark_all");
        }

        // Propagate damage flags (from mutation and restyles) up and down the tree
        self.propagate_damage_flags(root_node_id);
        // sarko patch: counters and list markers; nodes whose generated text changed are
        // damaged, which the second (flag-gated, so short) propagation spreads.
        if crate::layout::counters::resolve_counters(self, root_node_id) {
            self.propagate_damage_flags(root_node_id);
        }
        timer.record_time("damage");

        // Fix up tree for layout (insert anonymous blocks as necessary, etc)
        self.resolve_layout_children();
        #[cfg(feature = "svg")]
        if !self.sarko_forced {
            self.sarko_parse_svgs(); // sarko patch
        }
        #[cfg(debug_assertions)]
        self.assert_layout_parents_consistent();
        timer.record_time("construct");

        self.resolve_deferred_tasks();
        // Flush background/mask images from style to dedicated storage on the
        // nodes whose style changed (queued by the style traversal and by
        // pseudo-element box construction), fetching any not-yet-loaded images.
        self.flush_pending_style_images();
        timer.record_time("pconstruct");
        timer.print_times("  style and construct: ");
    }

    fn resolve_transforms(&mut self, node_id: NodeId, resolve_all: bool) -> Rect {
        if !self.nodes.contains_key(node_id) {
            return Rect::ZERO;
        }

        let scale = self.viewport.scale_f64();

        // Anonymous boxes are never skipped: damage marking walks the DOM
        // parent chain, which bypasses them, so a damaged descendant may be
        // reachable only through an undamaged anonymous box.
        if !resolve_all
            && !self.nodes[node_id].is_anonymous()
            && !self.nodes[node_id]
                .damage()
                .map(|d| d.contains(style::selector_parser::RestyleDamage::RECALCULATE_OVERFLOW))
                .unwrap_or(false)
        {
            let node = &self.nodes[node_id];
            let location = node.final_layout().location.map(|v| v as f64 * scale);

            let mut transform = Affine::translate((location.x, location.y));
            if let Some(t) = node.transform().as_deref() {
                transform *= *t
            }

            let overflow = *node.scrollable_overflow();
            return transform.transform_rect_bbox(overflow);
        }

        let transform = self.nodes[node_id].set_transform(scale as f32);

        let w = self.nodes[node_id].final_layout().size.width as f64 * scale;
        let h = self.nodes[node_id].final_layout().size.height as f64 * scale;
        let mut overflow = Rect::new(0.0, 0.0, w, h);

        let layout_children = std::mem::take(self.nodes[node_id].layout_children.get_mut());
        // sarko patch: the children of a multi-column box are where their flow is, not where
        // they are painted: its columns' extent stands for them.
        let columns = self.nodes[node_id].multicol().map(|columns| columns.extent);
        if let Some(extent) = columns {
            overflow = overflow.union(Rect::new(0.0, 0.0, extent.width as f64 * scale, extent.height as f64 * scale));
        }

        if let Some(ref children) = layout_children {
            for &child_id in children {
                // Out-of-flow children are laid out relative to their containing
                // block, not their DOM parent: they are visited (and their overflow
                // accounted for) via the containing block's hoisted list below.
                if self.nodes[child_id].is_out_of_flow() {
                    continue;
                }
                let child_rect_in_self = self.resolve_transforms(child_id, resolve_all);
                if columns.is_none() {
                    overflow = overflow.union(child_rect_in_self);
                }
            }
        }
        // sarko patch: boxed lists (Node::extra).
        let hoisted_children = self.nodes[node_id].extra().map(|e| std::mem::take(&mut *e.hoisted_children.borrow_mut())).unwrap_or_default();
        for &child_id in &hoisted_children {
            if !self.nodes.contains_key(child_id) {
                continue;
            }
            let child_rect_in_self = self.resolve_transforms(child_id, resolve_all);
            overflow = overflow.union(child_rect_in_self);
        }
        if let Some(e) = self.nodes[node_id].extra() {
            *e.hoisted_children.borrow_mut() = hoisted_children;
        }
        for pseudo in [self.nodes[node_id].before(), self.nodes[node_id].after()] {
            let Some(pseudo) = pseudo else { continue };
            if self.nodes[pseudo].is_out_of_flow() {
                continue;
            }
            let child_rect_in_self = self.resolve_transforms(pseudo, resolve_all);
            overflow = overflow.union(child_rect_in_self);
        }

        *self.nodes[node_id].scrollable_overflow_mut() = overflow;
        *self.nodes[node_id].layout_children.get_mut() = layout_children;

        let scaled_x = self.nodes[node_id].final_layout().location.x as f64 * scale;
        let scaled_y = self.nodes[node_id].final_layout().location.y as f64 * scale;

        let full = if let Some(t) = transform {
            Affine::translate((scaled_x, scaled_y)) * t
        } else {
            Affine::translate((scaled_x, scaled_y))
        };

        full.transform_rect_bbox(overflow)
    }

    /// Ensure that the layout_children field is populated for all nodes
    pub fn resolve_layout_children(&mut self) {
        resolve_layout_children_recursive(self, self.root_node().id);

        fn resolve_layout_children_recursive(doc: &mut BaseDocument, node_id: NodeId) {
            // Anonymous blocks and pseudo-elements can be removed from the slab
            // between render passes. Bail out rather than panicking on a stale key.
            if doc.nodes.get(node_id).is_none() {
                return;
            }

            // sarko patch: a subtree with no damage keeps its layout children (the same predicate
            // `propagate_damage_flags` and `clear_damage_and_dirty_flags` skip by). This walk
            // used to visit every box on every resolve.
            {
                let node = &doc.nodes[node_id];
                if !node.is_anonymous()
                    && !node.has_damaged_descendants()
                    && node.damage().is_some_and(|d| d.is_empty())
                {
                    return;
                }
            }
            let mut damage = doc.nodes[node_id].damage().unwrap_or(ALL_DAMAGE);
            let _flags = doc.nodes[node_id].flags;

            if damage.intersects(CONSTRUCT_FC | CONSTRUCT_BOX) {
                //} || flags.contains(NodeFlags::IS_INLINE_ROOT) {

                // Deallocate the anonymous blocks created for this node in the
                // previous construction round. They live only in the slab, so
                // reconstructing without freeing them would leak a slab entry per
                // anonymous block per reconstruction.
                let old_anonymous_blocks = std::mem::take(&mut doc.nodes[node_id].anonymous_blocks);
                for anon_id in old_anonymous_blocks {
                    doc.deallocate_anonymous_block(anon_id);
                }
                // sarko patch: children this round leaves out of layout (collapsed
                // whitespace, the whitespace in a dropped whitespace-only anonymous block)
                // are never re-parented below, so they kept pointing at the anonymous
                // block just freed; inline_root_ancestor then panicked on the stale key.
                // Collection sets it again for every child it keeps.
                for i in 0..doc.nodes[node_id].children.len() {
                    let child_id = doc.nodes[node_id].children[i];
                    doc.nodes[child_id].layout_parent.set(None);
                }

                let mut collected = LayoutChildren::default();
                collect_layout_children(doc, node_id, &mut collected);
                let layout_children = collected.children;
                doc.nodes[node_id].anonymous_blocks = collected.anonymous_blocks;

                // sarko patch: contents that had no boxes until now (`content-visibility: hidden`
                // taken away) lost their damage while they were skipped, and the walk below
                // passes undamaged subtrees: Instagram's page stayed mostly empty.
                let had_none = doc.nodes[node_id].layout_children.borrow().as_ref().is_some_and(|c| c.is_empty());
                if had_none && !layout_children.is_empty() {
                    doc.iter_subtree_mut(node_id, |id, doc| {
                        if id != node_id {
                            doc.nodes[id].insert_damage(ALL_DAMAGE);
                            doc.nodes[id].invalidate_layout_cache();
                        }
                    });
                }

                // Recurse into newly collected layout children
                for child_id in layout_children.iter().copied() {
                    resolve_layout_children_recursive(doc, child_id);
                    doc.nodes[child_id].layout_parent.set(Some(node_id));
                    if let Some(mut data) = doc.nodes[child_id]
                        .try_stylo_element_data_mut()
                        .and_then(|s| s.get_mut())
                    {
                        data.damage
                            .remove(CONSTRUCT_DESCENDENT | CONSTRUCT_FC | CONSTRUCT_BOX);
                    }
                }

                *doc.nodes[node_id].layout_children.borrow_mut() = Some(layout_children.clone());
                // *doc.nodes[node_id].paint_children.borrow_mut() = Some(layout_children);

                damage.remove(CONSTRUCT_DESCENDENT | CONSTRUCT_FC | CONSTRUCT_BOX);
                // damage.insert(RestyleDamage::RELAYOUT | RestyleDamage::REPAINT);
            } else {
                //if damage.contains(CONSTRUCT_DESCENDENT) {
                let layout_children = doc.nodes[node_id].layout_children.borrow_mut().take();
                if let Some(layout_children) = layout_children {
                    for child_id in layout_children.iter().copied() {
                        // Anonymous blocks and pseudo-elements can be removed from the
                        // slab between render passes; skip stale IDs.
                        if !doc.nodes.contains_key(child_id) {
                            continue;
                        }
                        resolve_layout_children_recursive(doc, child_id);
                        doc.nodes[child_id].layout_parent.set(Some(node_id));
                    }

                    *doc.nodes[node_id].layout_children.borrow_mut() = Some(layout_children);
                }

                // damage.remove(CONSTRUCT_DESCENDENT);
                // damage.insert(RestyleDamage::RELAYOUT | RestyleDamage::REPAINT);
            }

            doc.nodes[node_id].set_damage(damage);
        }
    }

    /// Every layout child must point back at its container via
    /// `layout_parent`, which `propagate_damage_flags` relies on to reach
    /// anonymous boxes.
    #[cfg(debug_assertions)]
    fn assert_layout_parents_consistent(&self) {
        use crate::node::NodeFlags;

        for (parent_id, node) in self.nodes.iter() {
            if !node.flags.contains(NodeFlags::IS_IN_DOCUMENT) {
                continue;
            }
            let Some(children) = node.layout_children.borrow().clone() else {
                continue;
            };
            for child_id in children {
                let Some(child) = self.nodes.get(child_id) else {
                    panic!("layout child {child_id:?} of {parent_id:?} is not in the slab");
                };
                debug_assert_eq!(
                    child.layout_parent.get(),
                    Some(parent_id),
                    "layout_parent of {child_id:?} does not point at its layout container {parent_id:?}"
                );
            }
        }
    }

    pub fn resolve_deferred_tasks(&mut self) {
        let mut deferred_construction_nodes = std::mem::take(&mut self.deferred_construction_nodes);

        // Deduplicate deferred tasks by node_id to avoid redundant work
        deferred_construction_nodes.sort_unstable_by_key(|task| task.node_id);
        deferred_construction_nodes.dedup_by_key(|task| task.node_id);

        // sarko patch: inline box edges are laid out only while the document has no inline
        // formatting context where bidi reordering would move them (see below).
        let inline_edges = !self.sarko_bidi_seen;

        #[cfg(feature = "parallel-construct")]
        let iter = deferred_construction_nodes.into_par_iter();
        #[cfg(not(feature = "parallel-construct"))]
        let iter = deferred_construction_nodes.into_iter();

        let results: Vec<ConstructionTaskResult> = iter
            .map(|task: ConstructionTask| match task.data {
                ConstructionTaskData::InlineLayout(mut layout) => {
                    #[cfg(feature = "parallel-construct")]
                    let mut layout_ctx = LAYOUT_CTX
                        .take()
                        .unwrap_or_else(|| Box::new(LayoutContext::new()));
                    #[cfg(feature = "parallel-construct")]
                    let layout_ctx_mut = &mut layout_ctx;
                    #[cfg(feature = "parallel-construct")]
                    let mut inline_scratch = INLINE_SCRATCH.take().unwrap_or_default();
                    #[cfg(feature = "parallel-construct")]
                    let inline_scratch_mut = &mut *inline_scratch;

                    #[cfg(feature = "parallel-construct")]
                    let mut font_ctx = self
                        .thread_font_contexts
                        .get_or(|| RefCell::new(Box::new(self.font_ctx.lock().unwrap().clone())))
                        .borrow_mut();
                    #[cfg(feature = "parallel-construct")]
                    let font_ctx_mut = &mut *font_ctx;

                    #[cfg(not(feature = "parallel-construct"))]
                    let layout_ctx_mut = &mut self.layout_ctx;
                    #[cfg(not(feature = "parallel-construct"))]
                    let inline_scratch_mut = &mut self.inline_scratch;
                    #[cfg(not(feature = "parallel-construct"))]
                    let font_ctx_mut = &mut *self.font_ctx.lock().unwrap();

                    layout.content_widths = None;
                    build_inline_layout_into(
                        &self.nodes,
                        layout_ctx_mut,
                        font_ctx_mut,
                        inline_scratch_mut,
                        &mut layout,
                        self.viewport.scale(),
                        task.node_id,
                        inline_edges,
                    );
                    // sarko patch: edges are characters in the text, so bidi reordering moves
                    // them with it, while CSS places them by each box's direction after
                    // reordering. Once any context of the document reorders text, the document
                    // stops using edges and builds this one again without them (per document,
                    // as the CSS2 bidi tests expect of engines that cannot place edges after
                    // reordering).
                    // ponytail: the upgrade is placing edges after reordering (CSS 2.1 9.10).
                    if inline_edges && layout.layout.has_mixed_bidi_levels() {
                        build_inline_layout_into(
                            &self.nodes,
                            layout_ctx_mut,
                            font_ctx_mut,
                            inline_scratch_mut,
                            &mut layout,
                            self.viewport.scale(),
                            task.node_id,
                            false,
                        );
                    }

                    #[cfg(feature = "parallel-construct")]
                    {
                        LAYOUT_CTX.set(Some(layout_ctx));
                        INLINE_SCRATCH.set(Some(inline_scratch));
                    }

                    // If layout doesn't contain any inline boxes, then it is safe to populate the content_widths
                    // cache during this parallelized stage.
                    // if layout.layout.inline_boxes().is_empty() {
                    //     layout.content_widths();
                    // }

                    ConstructionTaskResult {
                        node_id: task.node_id,
                        data: ConstructionTaskResultData::InlineLayout(layout),
                    }
                }
            })
            .collect();

        // sarko patch: a context of this batch was built without edges (see above)
        let bidi_seen = inline_edges
            && results.iter().any(|result| match &result.data {
                ConstructionTaskResultData::InlineLayout(layout) => !layout.has_inline_edges,
            });

        let mut new_chars = false;
        for result in results {
            match result.data {
                ConstructionTaskResultData::InlineLayout(layout) => {
                    new_chars |= self.sarko_seen_chars.add(&layout.text);
                    self.nodes[result.node_id].clear_layout_cache();
                    self.nodes[result.node_id]
                        .element_data_mut()
                        .unwrap()
                        .inline_layout_data = Some(layout);
                }
            }
        }

        // sarko patch: `@font-face` rules held back until this text
        if new_chars && !self.sarko_deferred_fonts.is_empty() {
            self.sarko_fetch_needed_fonts();
        }

        // sarko patch: the contexts built with edges before the document's first bidi one are
        // built again without them (see above), and their boxes lay out again.
        if bidi_seen {
            self.sarko_bidi_seen = true;
            let with_edges: Vec<NodeId> = self
                .nodes
                .iter()
                .filter(|(_, node)| {
                    node.element_data()
                        .and_then(|el| el.inline_layout_data.as_ref())
                        .is_some_and(|layout| layout.has_inline_edges)
                })
                .map(|(id, _)| id)
                .collect();
            let scale = self.viewport.scale();
            for id in with_edges {
                let Some(mut layout) = self.nodes[id]
                    .element_data_mut()
                    .and_then(|el| el.inline_layout_data.take())
                else {
                    continue;
                };
                layout.content_widths = None;
                build_inline_layout_into(
                    &self.nodes,
                    &mut self.layout_ctx,
                    &mut self.font_ctx.lock().unwrap(),
                    &mut self.inline_scratch,
                    &mut layout,
                    scale,
                    id,
                    false,
                );
                self.nodes[id].element_data_mut().unwrap().inline_layout_data = Some(layout);
                let mut current = Some(id);
                while let Some(node_id) = current {
                    self.nodes[node_id].clear_layout_cache();
                    current = self.nodes[node_id].layout_parent.get();
                }
            }
        }

        self.deferred_construction_nodes.clear();
    }

    /// Walk the nodes now that they're properly styled and transfer their styles to the taffy style system
    ///
    /// TODO: update taffy to use an associated type instead of slab key
    /// TODO: update taffy to support traited styles so we don't even need to rely on taffy for storage
    pub fn resolve_layout(&mut self) {
        let size = self.stylist.device().au_viewport_size();

        let available_space = taffy::Size {
            width: AvailableSpace::Definite(size.width.to_f32_px()),
            height: AvailableSpace::Definite(size.height.to_f32_px()),
        };

        let root_element_id = crate::taffy_node_id(self.root_element().id);

        // println!("\n\nRESOLVE LAYOUT\n===========\n");

        let rounded_k = self.sarko_rounded_k;
        // sarko patch: line-clamp points are found after layout (layout/clamp.rs)
        self.sarko_drop_clamps(Self::sarko_clamp_is_dirty);
        let mut state = LayoutPassState::new(self);
        #[cfg(feature = "writing-mode")]
        let available_space = {
            state.layout_wm = state.layout_wm_of(crate::dom_node_id(root_element_id));
            if state.layout_wm.is_vertical() {
                available_space.transpose()
            } else {
                available_space
            }
        };
        taffy::compute_root_layout(&mut state, root_element_id, available_space);
        // sarko patch: line-clamp (layout/clamp.rs); bounded in case a clamp changes its own width
        for _ in 0..3 {
            let resized = state.sarko_drop_clamps(BaseDocument::sarko_clamp_is_resized);
            if !resized && !state.sarko_apply_clamps() {
                break;
            }
            taffy::compute_root_layout(&mut state, root_element_id, available_space);
        }
        {
            // sarko patch: round to device pixels, not CSS px (see `LayoutPassState::round_k`).
            let k = state.stylist.device().device_pixel_ratio().get();
            let k = if k.is_finite() && k > 0.0 { k } else { 1.0 };
            // sarko patch: rounding walks every box. When the pass laid nothing out (a cache hit
            // at the root: repaint-only restyles such as opacity/transform/colour animations and
            // most hovers) at the same scale, every final layout is what the last rounding made.
            if state.touched || k != rounded_k {
                state.round_k = k;
                state.round_all = k != rounded_k || state.sarko_round_all;
                #[cfg(feature = "writing-mode")]
                if state.sarko_vertical {
                    state.physicalise_and_round_layout(root_element_id);
                } else {
                    taffy::round_layout(&mut state, root_element_id);
                }
                #[cfg(not(feature = "writing-mode"))]
                taffy::round_layout(&mut state, root_element_id);
                state.round_k = 1.0;
                state.sarko_rounded_k = k;
                // The vertical pass writes final layouts its own way: the next one rounds all.
                #[cfg(feature = "writing-mode")]
                {
                    state.sarko_round_all = state.sarko_vertical;
                }
            }
        }

        // sarko patch: a pass that laid something out may have added or removed sticky boxes.
        if state.touched {
            state.collect_positioned();
        }

        // println!("\n\n");
        // taffy::print_tree(self, root_node_id)
    }
}
