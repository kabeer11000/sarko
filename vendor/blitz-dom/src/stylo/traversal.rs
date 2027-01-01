//! Running Stylo's style traversal over a document.

use blitz_traits::node_id::NodeId;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::StyleThreading;
use crate::node::Node;
use style::animation::AnimationState;
use style::global_style_data::STYLE_THREAD_POOL;
use style::invalidation::element::restyle_hints::RestyleHint;
use style::data::ElementStyles;
use style::properties::{ComputedValues, StyleBuilder};
use style::selector_parser::{PseudoElement, RestyleDamage};
use style::{
    Atom,
    context::{
        RegisteredSpeculativePainter, RegisteredSpeculativePainters, SharedStyleContext,
        StyleContext, ThreadLocalStyleContext,
    },
    dom::{TElement, TNode},
    global_style_data::GLOBAL_STYLE_DATA,
    servo_arc::Arc,
    shared_lock::StylesheetGuards,
    stylist::RuleInclusion,
    thread_state::ThreadState,
    traversal::{DomTraversal, recalc_style_at, resolve_style},
    traversal_flags::TraversalFlags,
};

use super::dom::BlitzNode;

/// Serialises `Parallel` style traversals across documents. Stylo's per-worker
/// caches (`StyleSharingCache`, `StyleBloom`) live in native thread-locals that
/// a traversal borrows mutably for its whole duration, so two traversals in
/// flight on the shared pool at once panic with `already mutably borrowed`
/// (<https://github.com/DioxusLabs/blitz/issues/430>).
static PARALLEL_TRAVERSAL_LOCK: Mutex<()> = Mutex::new(());

/// sarko patch: how the embedder's per-document allocator follows a parallel traversal. The
/// traversal as a whole runs `outside` (the pool's job queues are process-wide and must not
/// land in the document's memory); each element's work runs `inside` what `current` returned
/// on the calling thread.
pub struct StyleArena {
    pub current: fn() -> usize,
    pub inside: fn(usize, &mut dyn FnMut()),
    pub outside: fn(&mut dyn FnMut()),
    /// Run on every thread that took part, before the traversal returns.
    pub flush: fn(),
}

pub static SARKO_STYLE_ARENA: std::sync::OnceLock<StyleArena> = std::sync::OnceLock::new();

/// sarko patch: run `jobs` (made outside every arena) on the style pool, each inside the calling
/// thread's arena, and wait for all. In order on this thread where there is no pool.
pub fn sarko_run_parallel(jobs: Vec<Box<dyn FnOnce() + Send>>) {
    let guard = STYLE_THREAD_POOL.pool();
    let (Some(pool), Some(a)) = (guard.as_ref(), SARKO_STYLE_ARENA.get()) else {
        return jobs.into_iter().for_each(|job| job());
    };
    let _one = PARALLEL_TRAVERSAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let slot = (a.current)();
    let mut jobs = Some(jobs);
    (a.outside)(&mut || {
        // A drop guard, so a panicking job flushes too.
        struct Flush<'a>(&'a rayon::ThreadPool, fn());
        impl Drop for Flush<'_> {
            fn drop(&mut self) {
                let flush = self.1;
                self.0.broadcast(|_| flush());
                flush();
            }
        }
        let _flush = Flush(pool, a.flush);
        pool.scope(|s| {
            for job in jobs.take().into_iter().flatten() {
                s.spawn(move |_| {
                    let mut job = Some(job);
                    (a.inside)(slot, &mut || job.take().into_iter().for_each(|job| job()));
                });
            }
        });
    });
}

impl crate::document::BaseDocument {
    pub fn resolve_stylist(&mut self, now: f64) {
        self.flush_pending_styles(); // sarko patch: lazily parsed <style> sheets
        style::thread_state::enter(ThreadState::LAYOUT);

        let guard = &self.guard;
        let guards = StylesheetGuards {
            author: &guard.read(),
            ua_or_user: &guard.read(),
        };

        let root = BlitzNode(self.nodes[self.root_node_id].first_element_child().unwrap());

        // sarko patch: after a stylesheet change, restyled elements re-check their CSS
        // animations (Gecko's ForCSSRuleChanges): an @keyframes added or changed for a name an
        // element already uses otherwise never started or updated the animation.
        let rules_changed = self.stylist.stylesheets_have_changed();
        let invalidations = self.stylist.flush(&guards);
        invalidations.process_style(root, Some(&self.snapshots));
        self.scratch.counter_styles_changed |= invalidations.sarko_counter_styles_changed;

        // Mark actively animating nodes as dirty
        let mut sets = self.animations.sets.write();
        for (key, set) in sets.iter_mut() {
            let node_id = NodeId::from_u64(key.node.id() as u64);

            // Drop animations belonging to nodes that are no longer in the
            // document. A removed element is never restyled, so it would never
            // get a chance to cancel its own animations; an infinite animation
            // would then keep `has_active_animations` set forever and force a
            // redraw every frame. Emptying the set here lets the `retain` below
            // discard it so the flag can clear on this same pass.
            let in_document = self
                .nodes
                .get(node_id)
                .is_some_and(|node| node.flags.is_in_document());
            if !in_document {
                set.animations.clear();
                set.transitions.clear();
                continue;
            }

            // Finished `animation-fill-mode: forwards` animations stay in the set
            // but their values no longer change, so they don't need restyling.
            if set.needs_animation_ticks() {
                self.nodes[node_id].set_restyle_hint(RestyleHint::RESTYLE_SELF);
            }

            for animation in set.animations.iter_mut() {
                if animation.state == AnimationState::Pending && animation.started_at <= now {
                    animation.state = AnimationState::Running;
                }
                animation.iterate_if_necessary(now);

                if animation.state == AnimationState::Running && animation.has_ended(now) {
                    animation.state = AnimationState::Finished;
                }
            }

            for transition in set.transitions.iter_mut() {
                if transition.state == AnimationState::Pending && transition.start_time <= now {
                    transition.state = AnimationState::Running;
                }
                if transition.state == AnimationState::Running && transition.has_ended(now) {
                    transition.state = AnimationState::Finished;
                }
            }
        }
        drop(sets);

        // Build the style context used by the style traversal
        let context = SharedStyleContext {
            traversal_flags: {
                let mut flags = TraversalFlags::empty();
                let resized = std::mem::take(&mut self.scratch.container_resized);
                flags.set(TraversalFlags::ForCSSRuleChanges, rules_changed || resized);
                flags.set(TraversalFlags::FirstContainerSize, std::mem::take(&mut self.scratch.first_container_size));
                flags
            },
            stylist: &self.stylist,
            options: GLOBAL_STYLE_DATA.options.clone(),
            guards,
            visited_styles_enabled: false,
            animations: self.animations.clone(),
            current_time_for_animations: now,
            snapshot_map: &self.snapshots,
            registered_speculative_painters: &RegisteredPaintersImpl,
        };

        // components/layout_2020/lib.rs:983
        let root = BlitzNode(self.root_element());
        // dbg!(root);
        let token = RecalcStyle::pre_traverse(root, &context);

        let mut nodes_needing_style_image_flush = Vec::new();
        if token.should_traverse() {
            // Style the elements, resolving their data
            let mut traverser = RecalcStyle::new(context);
            // `Sequential` bypasses Stylo's global pool. See `StyleThreading`.
            // sarko patch: handing a small restyle to the pool costs a wake and a wait (~150 us
            // for a class toggle on one card, the work itself being ~15 us).
            let parallel = matches!(self.style_threading, StyleThreading::Parallel) && (rules_changed || !self.sarko_small_restyle(self.root_element().id, &mut 64));
            let _traversal_lock = parallel.then(|| {
                PARALLEL_TRAVERSAL_LOCK
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
            });
            let pool_guard = parallel.then(|| STYLE_THREAD_POOL.pool());
            let rayon_pool = pool_guard.as_ref().and_then(|g| g.as_ref());
            // sarko patch: see `StyleArena`.
            match SARKO_STYLE_ARENA.get().filter(|_| rayon_pool.is_some()) {
                Some(a) => {
                    // Only this arm flushes, so only its elements may use `inside`.
                    traverser.arena = Some((a.current)());
                    let mut token = Some(token);
                    (a.outside)(&mut || {
                        // A drop guard, so a panicking traversal flushes too.
                        // Workers are woken only if one took part: most restyles (an
                        // animation frame) stay on this thread, and waking the pool for
                        // them costs CPU on every worker at every frame.
                        struct Flush<'a>(Option<&'a rayon::ThreadPool>, &'a AtomicBool, fn());
                        impl Drop for Flush<'_> {
                            fn drop(&mut self) {
                                let flush = self.2;
                                if let Some(pool) = self.0.filter(|_| self.1.load(Ordering::Relaxed)) {
                                    pool.broadcast(|_| flush());
                                }
                                flush();
                            }
                        }
                        let _flush = Flush(rayon_pool, &traverser.shared_out, a.flush);
                        if let Some(token) = token.take() {
                            style::driver::traverse_dom(&traverser, token, rayon_pool);
                        }
                    });
                }
                None => {
                    style::driver::traverse_dom(&traverser, token, rayon_pool);
                }
            }
            nodes_needing_style_image_flush =
                std::mem::take(traverser.nodes_needing_style_image_flush.get_mut().unwrap());
            for id in std::mem::take(traverser.size_containers.get_mut().unwrap()) {
                self.scratch.containers.entry(id).or_insert(None);
            }
            let scroll_boxes = std::mem::take(traverser.scroll_boxes.get_mut().unwrap());
            if !scroll_boxes.is_empty() {
                self.scratch.scroll_boxes.extend(scroll_boxes);
                if self.scratch.scroll_boxes.len() > 1024 {
                    self.scratch.scroll_boxes.retain(|id| self.nodes.contains_key(*id));
                }
            }
            // A subtree that becomes `display: none` skips the out-of-flow pass.
            // Clear its hoisted lists so rounding won't visit boxes from the
            // last visible layout that have lost their styles or been removed.
            for node_id in traverser.newly_hidden_nodes.into_inner().unwrap() {
                self.clear_subtree_hoisted_children(node_id);
            }
        }
        self.pending_style_image_nodes
            .extend(nodes_needing_style_image_flush);

        for opaque in self.snapshots.keys() {
            let id = NodeId::from_u64(opaque.id() as u64);
            if let Some(node) = self.nodes.get_mut(id) {
                node.set_has_snapshot(false);
            }
        }
        self.snapshots.clear();

        // sarko patch: layout, not the cascade, applies @position-try rules, so a box with
        // fallbacks is laid out again after any stylesheet change. (Stylo's list of changed
        // rule names misses removals that hit its cascade data cache.)
        if rules_changed {
            for (_, node) in self.nodes.iter_mut() {
                let falls_back = node
                    .primary_styles()
                    .is_some_and(|s| !s.get_position().position_try_fallbacks.value.0.is_empty());
                if falls_back {
                    node.clear_layout_cache();
                    node.insert_damage(crate::layout::damage::ALL_DAMAGE);
                }
            }
        }

        let mut sets = self.animations.sets.write();
        // sarko patch: an element without style data is not rendered: it left the document or
        // sits in a `display: none` subtree (the traversal drops those styles; CSS Animations:
        // such elements' animations end). Their sets were never cancelled, so
        // has_active_animations stayed set and every frame repainted: Reddit's spinners,
        // hidden or moved into hidden containers after load, kept the page at 60 fps.
        for (key, set) in sets.iter_mut() {
            let id = NodeId::from_u64(key.node.id() as u64);
            if !self.nodes.get(id).is_some_and(|n| n.flags.is_in_document() && n.primary_styles().is_some()) {
                set.cancel_all_animations();
            }
        }
        for set in sets.values_mut() {
            set.clear_canceled_animations();
            for animation in set.animations.iter_mut() {
                animation.is_new = false;
            }
            for transition in set.transitions.iter_mut() {
                transition.is_new = false;
            }
        }
        let mut finished = Vec::new();
        sets.retain(|key, state| {
            let keep = !state.is_empty();
            if !keep {
                finished.push(key.node);
            }
            keep
        });
        // Clear `may_have_animations` on elements whose last set (including
        // their pseudo-elements' sets) was just removed.
        for node in finished {
            if sets.keys().any(|key| key.node == node) {
                continue;
            }
            let node_id = NodeId::from_u64(node.id() as u64);
            if let Some(data) = self.nodes.get(node_id).and_then(|node| node.element_data()) {
                data.may_have_animations.store(false, Ordering::Relaxed);
            }
        }
        self.has_active_animations = sets.values().any(|state| state.needs_animation_ticks());

        // Maybe run garbage collection. Stylo has internal to determine whether to run or not.
        self.stylist.rule_tree().maybe_gc();

        style::thread_state::exit(ThreadState::LAYOUT);
    }

    /// sarko patch: whether the pending restyle is likely to visit fewer than `budget`
    /// elements: new elements, and everything below a restyle hint or a snapshot (their
    /// invalidation may reach all of it), count.
    fn sarko_small_restyle(&self, id: NodeId, budget: &mut u32) -> bool {
        let node = &self.nodes[id];
        let data = node.try_stylo_element_data().and_then(|d| d.get());
        let all = node.has_snapshot() || data.as_ref().is_none_or(|d| !d.has_styles() || !d.hint.is_empty());
        drop(data);
        if all {
            return self.sarko_count_elements(id, budget);
        }
        if node.has_dirty_descendants() {
            for &child in &node.children {
                if self.nodes[child].is_element() && !self.sarko_small_restyle(child, budget) {
                    return false;
                }
            }
        }
        true
    }

    fn sarko_count_elements(&self, id: NodeId, budget: &mut u32) -> bool {
        match budget.checked_sub(1) {
            Some(left) => *budget = left,
            None => return false,
        }
        self.nodes[id].children.iter().all(|&child| !self.nodes[child].is_element() || self.sarko_count_elements(child, budget))
    }

    /// sarko patch: the elements and pseudo-elements that may scroll by themselves or keep a
    /// scroll from just moving the picture (fixed backgrounds), and some that no longer do: the
    /// caller checks. Kept by the style pass, so asking on every frame walks no tree.
    pub fn sarko_scroll_boxes(&self) -> impl Iterator<Item = &Node> {
        self.scratch.scroll_boxes.iter().filter_map(|id| self.nodes.get(*id)).flat_map(|node| {
            let pseudos = [node.before(), node.after()].into_iter().flatten();
            std::iter::once(node).chain(pseudos.filter_map(|id| self.nodes.get(id)))
        })
    }

    /// Compute the style of an element which the regular style traversal
    /// skipped because it lives inside a `display: none` subtree.
    ///
    /// The style traversal culls `display: none` subtrees, so such elements
    /// never have styles stored on them, but `getComputedStyle()` must still
    /// return their computed values. This resolves the style on demand
    /// (styling any unstyled ancestors along the way) without storing it on the
    /// node. Returns `None` for non-elements and elements outside the document.
    pub fn resolve_undisplayed_style(&self, node_id: NodeId) -> Option<Arc<ComputedValues>> {
        Some(self.resolve_style_now(node_id, None)?.primary().clone())
    }

    /// sarko patch: the computed style of a pseudo-element, whether or not it has a box: what
    /// `getComputedStyle(element, "::before")` reads. Without rules of its own it inherits.
    pub fn sarko_pseudo_style(&self, node_id: NodeId, pseudo: &PseudoElement) -> Option<Arc<ComputedValues>> {
        let node = self.nodes.get(node_id).filter(|node| node.is_element() && node.flags.is_in_document())?;
        let parent = match node.primary_styles() {
            Some(style) => style.clone(),
            None => self.resolve_undisplayed_style(node_id)?,
        };
        let own = if pseudo.is_before_or_after() {
            // Forced: the cascade keeps no style for one without `content`
            self.resolve_style_now(node_id, Some(pseudo))?.pseudos.get(pseudo).cloned()
        } else if pseudo.is_eager() {
            node.try_stylo_element_data()
                .and_then(|data| data.get()?.styles.pseudos.get(pseudo).cloned())
        } else {
            let guard = self.guard.read();
            self.stylist.lazily_compute_pseudo_element_style(
                &StylesheetGuards::same(&guard),
                BlitzNode(node),
                pseudo,
                RuleInclusion::All,
                &parent,
                false,
                None,
            )
        };
        Some(own.unwrap_or_else(|| {
            let device = self.stylist.device();
            StyleBuilder::for_inheritance(device, Some(&self.stylist), Some(&parent), Some(pseudo)).build()
        }))
    }

    fn resolve_style_now(&self, node_id: NodeId, pseudo: Option<&PseudoElement>) -> Option<ElementStyles> {
        let node = self.nodes.get(node_id)?;
        if !node.is_element() || !node.flags.is_in_document() {
            return None;
        }

        style::thread_state::enter(ThreadState::LAYOUT);

        let guard = &self.guard;
        let guards = StylesheetGuards {
            author: &guard.read(),
            ua_or_user: &guard.read(),
        };
        let shared = SharedStyleContext {
            traversal_flags: TraversalFlags::empty(),
            stylist: &self.stylist,
            options: GLOBAL_STYLE_DATA.options.clone(),
            guards,
            visited_styles_enabled: false,
            animations: self.animations.clone(),
            current_time_for_animations: self.animation_time(),
            snapshot_map: &self.snapshots,
            registered_speculative_painters: &RegisteredPaintersImpl,
        };
        // The thread-local context's sequential task list asserts the LAYOUT state when dropped
        let styles = {
            let mut thread_local = ThreadLocalStyleContext::new();
            let mut context = StyleContext {
                shared: &shared,
                thread_local: &mut thread_local,
            };
            resolve_style(
                &mut context,
                BlitzNode(node),
                RuleInclusion::All,
                pseudo,
                None,
            )
        };

        style::thread_state::exit(ThreadState::LAYOUT);

        Some(styles)
    }
}

/// Handle custom painters like images for layouting
///
/// todo: actually implement this
pub struct RegisteredPaintersImpl;
impl RegisteredSpeculativePainters for RegisteredPaintersImpl {
    fn get(&self, _name: &Atom) -> Option<&dyn RegisteredSpeculativePainter> {
        None
    }
}

pub struct RecalcStyle<'a> {
    context: SharedStyleContext<'a>,
    /// Nodes whose `background-image`/`mask-image` layers need flushing to
    /// dedicated storage on the node (see `flush_image_layers_from_style`)
    /// because their style changed during this traversal.
    nodes_needing_style_image_flush: Mutex<Vec<NodeId>>,
    newly_hidden_nodes: Mutex<Vec<NodeId>>,
    /// sarko patch: the styled elements that are size containers (layout/container_query.rs).
    size_containers: Mutex<Vec<NodeId>>,
    /// sarko patch: the styled elements `is_scroll_box` names.
    scroll_boxes: Mutex<Vec<NodeId>>,
    /// sarko patch: `StyleArena::current` of the thread that started a parallel traversal.
    arena: Option<usize>,
    /// sarko patch: the starting thread's pool index, and whether any other thread styled an
    /// element (its allocation cache then needs the flush).
    caller: Option<usize>,
    shared_out: AtomicBool,
}

impl<'a> RecalcStyle<'a> {
    pub fn new(context: SharedStyleContext<'a>) -> Self {
        RecalcStyle {
            context,
            nodes_needing_style_image_flush: Mutex::new(Vec::new()),
            newly_hidden_nodes: Mutex::new(Vec::new()),
            size_containers: Mutex::new(Vec::new()),
            scroll_boxes: Mutex::new(Vec::new()),
            arena: None,
            caller: rayon::current_thread_index(),
            shared_out: AtomicBool::new(false),
        }
    }
}

#[allow(unsafe_code)]
impl<'dom> DomTraversal<BlitzNode<'dom>> for RecalcStyle<'_> {
    fn process_preorder<F: FnMut(BlitzNode<'dom>)>(
        &self,
        context: &mut StyleContext<BlitzNode<'dom>>,
        node: BlitzNode<'dom>,
        note_child: F,
    ) {
        // sarko patch: a pool worker allocates in the document's memory for this element.
        let mut note_child = note_child;
        // The traversal's end (the scope's join) orders this store before the flush's load.
        if rayon::current_thread_index() != self.caller {
            self.shared_out.store(true, Ordering::Relaxed);
        }
        match SARKO_STYLE_ARENA.get().zip(self.arena) {
            Some((a, slot)) => (a.inside)(slot, &mut || self.sarko_preorder(context, node, &mut note_child)),
            None => self.sarko_preorder(context, node, &mut note_child),
        }
    }

    #[inline]
    fn needs_postorder_traversal() -> bool {
        false
    }

    fn process_postorder(
        &self,
        _style_context: &mut StyleContext<BlitzNode<'dom>>,
        _node: BlitzNode<'dom>,
    ) {
        panic!("this should never be called")
    }

    #[inline]
    fn shared_context(&self) -> &SharedStyleContext<'_> {
        &self.context
    }
}

#[allow(unsafe_code)]
impl<'dom> RecalcStyle<'_> {
    fn sarko_preorder<F: FnMut(BlitzNode<'dom>)>(
        &self,
        context: &mut StyleContext<BlitzNode<'dom>>,
        node: BlitzNode<'dom>,
        note_child: F,
    ) {
        if let Some(el) = node.as_element() {
            // let mut data = el.mutate_data().unwrap();
            let mut data = unsafe { el.ensure_data() };
            let was_displayed =
                data.styles.get_primary().is_some() && !data.styles.is_display_none();
            // sarko patch: a `::first-letter` box is made at construction (layout/first_letter.rs),
            // so a changed style rebuilds it. Compared by address: the box usually holds the old
            // style, so the address is not reused while it matters.
            let first_letter = |data: &style::data::ElementData| {
                data.styles
                    .pseudos
                    .get(&style::selector_parser::PseudoElement::FirstLetter)
                    .map(|style| &**style as *const ComputedValues)
            };
            let old_first_letter = first_letter(&data);
            // A `::marker` style box is made at construction too (layout/list.rs). The pseudo
            // is lazy, so stylo does not say when its style changes: probe on a restyle.
            let marker = el.element_data().and_then(|e| e.list_item_data.as_ref()).map(|item| item.style_node.is_some());
            recalc_style_at(self, context, el, &mut data, note_child);
            if let Some(had_marker) = marker
                && data.is_restyle()
                && let Some(style) = data.styles.get_primary()
                && (had_marker
                    || context.shared.stylist.lazily_compute_pseudo_element_style(
                        &context.shared.guards,
                        el,
                        &style::selector_parser::PseudoElement::Marker,
                        style::stylist::RuleInclusion::All,
                        style,
                        true,
                        None,
                    ).is_some())
            {
                data.damage |= RestyleDamage::reconstruct();
            }
            if old_first_letter.is_some_and(|old| first_letter(&data).is_some_and(|new| new != old)) {
                data.damage |= RestyleDamage::reconstruct();
            }

            if was_displayed && data.styles.is_display_none() {
                self.newly_hidden_nodes.lock().unwrap().push(el.id);
            }
            sync_pseudo_element_styles(
                el.0,
                &data,
                &self.nodes_needing_style_image_flush,
                &self.newly_hidden_nodes,
            );
            if let Some(style) = data.styles.get_primary() {
                el.record_out_of_flow(style);
                if style.get_box().container_type.is_size_container_type() {
                    self.size_containers.lock().unwrap().push(el.id);
                }
                let pseudos = data.styles.pseudos.as_optional_array();
                if is_scroll_box(el.0, style)
                    || pseudos.is_some_and(|all| all.iter().flatten().any(|style| is_scroll_box(el.0, style)))
                {
                    self.scroll_boxes.lock().unwrap().push(el.id);
                }
            }

            if !data.damage.is_empty() {
                // Mark the ancestor chain so that the damage propagation pass
                // visits this element.
                el.mark_damaged();

                if data
                    .styles
                    .get_primary()
                    .is_some_and(|style| needs_style_image_flush(el.0, style))
                {
                    self.nodes_needing_style_image_flush
                        .lock()
                        .unwrap()
                        .push(el.id);
                }
            }

            // Gets set later on
            el.0.unset_dirty_descendants();
        }
    }
}

/// Flush updated pseudo-element (`::before`/`::after`) styles from the owning
/// element's freshly-computed stylo data to the pseudo-element's anonymous node.
///
/// Pseudo-element styles are normally flushed to the pseudo-element's node
/// during box construction (see `flush_pseudo_elements`), but in incremental
/// mode box construction only runs for nodes with construction damage.
/// Pseudo-element style changes which don't require reconstruction (e.g.
/// animations/transitions of repaint- or relayout-only properties) must still
/// be flushed to the pseudo-element's node - along with the damage they imply -
/// so that layout and paint see the new style.
///
/// This runs during the style traversal, immediately after the owning element
/// has been restyled, because that is where the old and new pseudo styles can
/// be diffed precisely (the pseudo node's stored primary style is the "old"
/// style; the owner's just-computed pseudo styles are the "new" ones).
///
/// SAFETY: the style traversal has exclusive access to the tree, and each
/// pseudo-element node is only ever accessed from its owning element's
/// `process_preorder` (pseudo nodes are not part of the DOM child list and are
/// not themselves visited by the traversal), so mutating the pseudo node's
/// stylo data here cannot race with any other traversal thread.
#[allow(unsafe_code)]
fn sync_pseudo_element_styles(
    el: &Node,
    data: &style::data::ElementData,
    nodes_needing_style_image_flush: &Mutex<Vec<NodeId>>,
    newly_hidden_nodes: &Mutex<Vec<NodeId>>,
) {
    let before_node_id = el.before();
    let after_node_id = el.after();
    if before_node_id.is_none() && after_node_id.is_none() {
        return;
    }

    // Note: yes these are kinda backwards (see `flush_pseudo_elements`)
    let pseudos = data.styles.pseudos.as_array();
    let before_style = pseudos[1].clone();
    let after_style = pseudos[0].clone();

    // Creation and removal of pseudo-elements is handled during box construction
    // (Stylo generates construction damage for those cases), so only the case
    // where the pseudo-element both was and remains present is handled here.
    for (pe_node_id, pe_style) in [(before_node_id, before_style), (after_node_id, after_style)] {
        let (Some(pe_node_id), Some(pe_style)) = (pe_node_id, pe_style) else {
            continue;
        };
        let pe_node = el.with(pe_node_id);
        let Some(stylo_data) = pe_node.try_stylo_element_data() else {
            continue;
        };
        let mut pe_data = match unsafe { stylo_data.unsafe_stylo_only_mut() } {
            Some(data) => data,
            None => continue,
        };
        let Some(old_style) = pe_data.styles.primary.clone() else {
            continue;
        };
        if std::ptr::eq(&*old_style, &*pe_style) {
            continue;
        }

        let diff = RestyleDamage::compute_style_difference::<BlitzNode>(&old_style, &pe_style);
        if !old_style.get_box().get_display().is_none()
            && pe_style.get_box().get_display().is_none()
        {
            newly_hidden_nodes.lock().unwrap().push(pe_node_id);
        }
        if !diff.damage.is_empty() {
            pe_data.damage.insert(diff.damage);
            pe_node.mark_damaged();

            if needs_style_image_flush(pe_node, &pe_style) {
                nodes_needing_style_image_flush
                    .lock()
                    .unwrap()
                    .push(pe_node_id);
            }
        }
        pe_node.record_out_of_flow(&pe_style);
        pe_data.styles.primary = Some(pe_style);
        pe_data.set_restyled();
    }
}

/// sarko patch: see `BaseDocument::sarko_scroll_boxes`.
fn is_scroll_box(node: &Node, style: &ComputedValues) -> bool {
    use markup5ever::local_name;
    use style::properties::longhands::background_attachment::single_value::computed_value::T as Attachment;
    use style::values::computed::Overflow;
    matches!(style.get_box().overflow_y, Overflow::Auto | Overflow::Scroll)
        || style.get_background().background_attachment.0.contains(&Attachment::Fixed)
        || node.element_data().is_some_and(|el| {
            matches!(el.name.local, local_name!("iframe") | local_name!("textarea") | local_name!("select"))
        })
}

/// Whether a node's `background-image`/`mask-image` layers need flushing to
/// dedicated storage on the node: the URLs referenced by the new style differ
/// from the image data currently stored on the node.
fn needs_style_image_flush(node: &Node, style: &ComputedValues) -> bool {
    use crate::node::ImageResourceData;
    use style::url::ComputedUrl;
    use style::values::computed::image::Image;

    fn out_of_sync(style_images: &[Image], stored: &[Option<ImageResourceData>]) -> bool {
        if style_images.len() != stored.len() {
            // Differing lengths only matter if either side references an image
            // (a style list of `none` layers and empty storage are in sync).
            return style_images
                .iter()
                .any(|image| matches!(crate::sarko_used_image(image), Image::Url(_)))
                || stored.iter().any(Option::is_some);
        }
        std::iter::zip(style_images, stored).any(|(style_image, stored)| {
            match (crate::sarko_used_image(style_image), stored) {
                (Image::Url(ComputedUrl::Valid(url)), Some(data)) => **url != *data.url,
                (Image::Url(ComputedUrl::Valid(_)), None) => true,
                (_, Some(_)) => true,
                (_, None) => false,
            }
        })
    }

    node.data.downcast_element().is_some_and(|el| {
        out_of_sync(
            &style.get_background().background_image.0,
            &el.background_images,
        ) || out_of_sync(&style.get_svg().mask_image.0, &el.mask_images)
            || match &style.get_border().border_image_source {
                // sarko patch: `none` is stored as an empty list
                Image::None => !el.border_images.is_empty(),
                source => out_of_sync(std::slice::from_ref(source), &el.border_images),
            }
    })
}
