//! Scrolling: user-initiated (interactive) and programmatic scrolling of nodes and the
//! viewport, and the scroll animations (smooth scrolls and flings) which drive them.

use blitz_traits::events::{BlitzScrollEvent, DomEvent, DomEventData, EventDispatchSource};
use blitz_traits::node_id::NodeId;
use blitz_traits::time::Timestamp;
use style::values::computed::Overflow;
use stylo_taffy::CopyStyleGetters;

use crate::events::{DragMode, WheelGesture};
use crate::util::Point;
use crate::{BaseDocument, Node};

fn node_scroll_range(node: &Node, include_hidden: bool) -> (Point<f64>, Point<f64>) {
    let scrollable = |overflow| match overflow {
        Overflow::Scroll | Overflow::Auto => true,
        Overflow::Hidden => include_hidden,
        _ => false,
    };
    let (can_x_scroll, can_y_scroll) = node
        .primary_styles()
        .map(|styles| {
            (
                scrollable(styles.clone_overflow_x()),
                scrollable(styles.clone_overflow_y()),
            )
        })
        .unwrap_or((false, false));
    let (min, max) = node.scroll_range();
    (
        Point {
            x: if can_x_scroll { min.x } else { 0.0 },
            y: if can_y_scroll { min.y } else { 0.0 },
        },
        Point {
            x: if can_x_scroll { max.x } else { 0.0 },
            y: if can_y_scroll { max.y } else { 0.0 },
        },
    )
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScrollBehavior {
    #[default]
    Auto,
    Instant,
    Smooth,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollLogicalPosition {
    Start,
    Center,
    End,
    Nearest,
}

/// What a scroll applies to.
///
/// Per the CSS overflow propagation rules the root element has no scrolling mechanism of its
/// own (its overflow is applied to the viewport), so [`ScrollTarget::Node`] holding the root
/// element is equivalent to [`ScrollTarget::Viewport`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScrollTarget {
    Node(NodeId),
    Viewport,
}

/// How far to scroll.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ScrollAmount {
    /// An absolute scroll offset.
    To(Point<f64>),
    /// A delta to apply to the current scroll offset.
    By(Point<f64>),
}

/// What to do with scroll which the target cannot consume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScrollOverflow {
    /// Discard it: the scroll affects exactly one scroller.
    Clamp,
    /// Transfer it to the next scroller in the scroll chain (the parent node, and eventually
    /// the viewport).
    Chain,
}

/// Who initiated a scroll. Determines which overflow values count as scrollable:
/// `overflow: hidden` boxes have a scrolling box which programmatic scrolls apply to,
/// but no user scrolling mechanism.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScrollSource {
    /// A user-initiated scroll (wheel, touch, scrollbar drag, keyboard).
    User,
    /// A script-initiated scroll (`scrollTo` and friends, fragment navigation).
    Programmatic,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ScrollRequest {
    pub(crate) target: ScrollTarget,
    pub(crate) amount: ScrollAmount,
    pub(crate) overflow: ScrollOverflow,
    pub(crate) source: ScrollSource,
    pub(crate) behavior: ScrollBehavior,
    /// Whether to abort a smooth scroll in progress. Set for user-initiated scrolls, so that
    /// an animation does not fight the user's input for the rest of its duration.
    pub(crate) interrupt_animation: bool,
    /// Timestamp for any `scroll` event produced by this scroll (the causing UI event's
    /// timestamp for input-driven scrolls, or `frame_time()` for programmatic/embedder scrolls).
    pub(crate) timestamp: Timestamp,
}

/// State driving a fling: the scroll which continues, decelerating, after a touch pan
/// is released with some velocity.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FlingState {
    pub(crate) target: NodeId,
    /// The time the fling was last advanced to: the release time of the pan which started
    /// it, then the time of each frame which has integrated it.
    pub(crate) last_seen_time: Timestamp,
    /// Velocity in CSS pixels per millisecond.
    pub(crate) x_velocity: f64,
    pub(crate) y_velocity: f64,
}

/// State driving a smooth (animated) scroll towards a target offset. Used for
/// fragment navigation (`#anchor` links) and programmatic smooth scrolling.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ScrollToState {
    /// What is being scrolled.
    pub(crate) target: ScrollTarget,
    /// The scroll offset at the start of the animation.
    pub(crate) start: Point<f64>,
    /// The scroll offset to animate towards.
    pub(crate) end: Point<f64>,
    /// sarko patch: the embedder's clock (ms) at the first step, not the frame time: frame
    /// clocks stop on idle pages and differ between a document and its frames.
    pub(crate) start_time: Option<f64>,
    pub(crate) last_step: f64,
    /// Eased progress at the last step, in `[0, 1]`.
    pub(crate) eased: f64,
    /// Names this scroll to whoever waits for it to end.
    pub(crate) id: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ScrollAnimationState {
    None,
    Fling(FlingState),
}

/// sarko patch: the smooth scrolls in flight, at most one per scrolling box, advanced by the
/// embedder's rendering steps ([`BaseDocument::sarko_step_scrolls`]).
#[derive(Debug, Default)]
pub(crate) struct SmoothScrolls {
    pub(crate) active: Vec<ScrollToState>,
    seq: u32,
    /// Ids the scroll calls since [`BaseDocument::sarko_take_scroll_waiting`] started or joined.
    waiting: Vec<u32>,
    /// Scrolls which ended: (id, interrupted).
    done: Vec<(u32, bool)>,
}

impl SmoothScrolls {
    fn remove(&mut self, target: ScrollTarget, interrupted: bool) {
        if let Some(i) = self.active.iter().position(|s| s.target == target) {
            let s = self.active.swap_remove(i);
            self.done.push((s.id, interrupted));
        }
    }
}

/// Cubic ease-in-out easing function, mapping a normalised time `t` in `[0, 1]`
/// to an eased progress value in `[0, 1]`. Used to give smooth scrolls a natural
/// acceleration/deceleration curve.
fn ease_in_out_cubic(t: f64) -> f64 {
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        let f = 2.0 * t - 2.0;
        1.0 + (f * f * f) / 2.0
    }
}

impl BaseDocument {
    pub(crate) fn clamp_node_scroll_offset(&mut self, node_id: NodeId) {
        let node = &self.nodes[node_id];
        if !node.is_element()
            || *node.scroll_offset() == Point::ZERO
            || self
                .try_root_element()
                .is_some_and(|root| root.id == node_id)
        {
            return;
        }
        let (min, max) = node_scroll_range(node, true);
        let current = *node.scroll_offset();
        let clamped = Point {
            x: current.x.clamp(min.x, max.x),
            y: current.y.clamp(min.y, max.y),
        };
        if clamped != current {
            *self.nodes[node_id].scroll_offset_mut() = clamped;
            self.nodes.bump_geometry_generation();
        }
    }

    pub(crate) fn reset_node_scroll_state(&mut self, node_id: NodeId) {
        if let Some(layout) = self.nodes[node_id].try_layout_data_mut()
            && layout.scroll_offset != Point::ZERO
        {
            layout.scroll_offset = Point::ZERO;
            self.nodes.bump_geometry_generation();
        }
        self.sarko_smooth.remove(ScrollTarget::Node(node_id), true);
    }

    pub(crate) fn clamp_viewport_scroll(&mut self) {
        let (current, min, max) = self.scroll_state(ScrollTarget::Viewport, false);
        let clamped = Point {
            x: current.x.clamp(min.x, max.x),
            y: current.y.clamp(min.y, max.y),
        };
        if clamped != current {
            self.set_viewport_scroll(clamped);
        }
    }

    pub(crate) fn clamp_scroll_animation(&mut self) {
        // Backwards: finished entries are swap-removed.
        for i in (0..self.sarko_smooth.active.len()).rev() {
            let state = self.sarko_smooth.active[i].clone();
            let (current, min, max) = self.scroll_state(state.target, true);
            let end = Point {
                x: state.end.x.clamp(min.x, max.x),
                y: state.end.y.clamp(min.y, max.y),
            };
            let eased = state.eased;
            if current == end || state.start == end || (end != state.end && eased >= 1.0) {
                self.sarko_smooth.remove(state.target, false);
            } else if end != state.end {
                let state = &mut self.sarko_smooth.active[i];
                state.start = Point {
                    x: (current.x - end.x * eased) / (1.0 - eased),
                    y: (current.y - end.y * eased) / (1.0 - eased),
                };
                state.end = end;
            }
        }
    }

    /// Apply a scroll to the document, returning whether anything moved.
    ///
    /// This is the single scrolling primitive: user-initiated scrolls
    /// ([`BaseDocument::scroll_chain_by`]) and programmatic scrolls
    /// ([`BaseDocument::scroll_to`]) differ only in the [`ScrollRequest`] they build.
    pub(crate) fn scroll(&mut self, request: ScrollRequest) -> bool {
        let target = self.canonical_scroll_target(request.target);

        // Text inputs and sub-documents scroll their own content rather than an overflow
        // scrollport, so they only take part in the chained (user-initiated) path.
        if let (ScrollTarget::Node(node_id), ScrollAmount::By(delta), ScrollOverflow::Chain) =
            (target, request.amount, request.overflow)
        {
            if let Some(has_changed) = self.scroll_inner_content_by(node_id, delta, request) {
                return has_changed;
            }
        }

        let include_hidden = request.source == ScrollSource::Programmatic;
        let (current, min, max) = self.scroll_state(target, include_hidden);
        let unclamped = match request.amount {
            ScrollAmount::To(to) => to,
            ScrollAmount::By(by) => Point {
                x: current.x + by.x,
                y: current.y + by.y,
            },
        };
        let end = Point {
            x: unclamped.x.clamp(min.x, max.x),
            y: unclamped.y.clamp(min.y, max.y),
        };

        if self.should_scroll_smoothly(target, request.behavior) {
            self.start_scroll_animation(target, end);
            return end != current;
        }
        // Any other scroll of the box ends its smooth scroll (CSSOM View "perform a scroll").
        if request.interrupt_animation {
            self.sarko_smooth.remove(target, true);
        }

        let has_changed = self.write_scroll_offset(target, end, request.timestamp);
        if has_changed {
            self.track_scroll(target);
        }

        // Transfer the delta the target could not consume to the next scroller in the chain.
        if request.overflow == ScrollOverflow::Chain {
            let contains = self.contains_scroll(target);
            let remainder = Point {
                x: if contains.x { 0.0 } else { unclamped.x - end.x },
                y: if contains.y { 0.0 } else { unclamped.y - end.y },
            };
            if remainder != Point::ZERO {
                if let Some(next) = self.next_scroller_in_chain(target) {
                    let request = ScrollRequest {
                        target: next,
                        amount: ScrollAmount::By(remainder),
                        ..request
                    };
                    return has_changed | self.scroll(request);
                }
            }
        }

        has_changed
    }

    /// Scroll a node which scrolls content of its own rather than an overflow scrollport
    /// (a text input or a sub-document), returning `None` if the node is not such a node.
    fn scroll_inner_content_by(
        &mut self,
        node_id: NodeId,
        delta: Point<f64>,
        request: ScrollRequest,
    ) -> Option<bool> {
        let sub_changed = {
            let node = self.nodes.get_mut(node_id)?;
            node.subdoc_mut().map(|doc| {
                let mut sub_doc = doc.inner_mut();
                let target = sub_doc
                    .get_hover_node_id()
                    .map_or(ScrollTarget::Viewport, ScrollTarget::Node);
                sub_doc.scroll(ScrollRequest {
                    target,
                    amount: ScrollAmount::By(delta),
                    ..request
                })
            })
        };
        if let Some(has_changed) = sub_changed {
            // sarko patch: a frame that could not scroll (at its end, or not scrollable) hands
            // the delta to the outer document's chain. Before, every wheel event over an iframe
            // ended there, so pages with embedded frames (MDN's interactive examples) stopped
            // scrolling once a frame came under the pointer.
            // ponytail: all-or-nothing; a frame that consumes part of a delta keeps all of it
            // (needs the unconsumed remainder back from BaseDocument::scroll).
            if !has_changed && request.overflow == ScrollOverflow::Chain {
                if let Some(next) = self.next_scroller_in_chain(ScrollTarget::Node(node_id)) {
                    return Some(self.scroll(ScrollRequest { target: next, ..request }));
                }
            }
            return Some(has_changed);
        }

        // Single-line inputs scroll their text horizontally, multi-line inputs vertically.
        let node = self.nodes.get_mut(node_id)?;
        node.element_data()?.text_input_data()?;
        let content_box_width = node.final_layout().content_box_width();
        let content_box_height = node.final_layout().content_box_height();
        let input = node
            .element_data_mut()
            .and_then(|el| el.text_input_data_mut())
            .unwrap();

        // `TextInputData::scroll_by` takes (and returns the unconsumed part of) a delta in
        // the opposite direction to a scroll offset.
        let mut remainder = delta;
        if input.is_multiline {
            remainder.y =
                -(input.scroll_by(-delta.y as f32, content_box_width, content_box_height) as f64);
        } else {
            remainder.x =
                -(input.scroll_by(-delta.x as f32, content_box_width, content_box_height) as f64);
        }

        let has_changed = remainder != delta;

        // Text inputs scroll their own content, so they need no scroll container check.
        let contains = self.nodes[node_id].contains_overscroll();
        if contains.x {
            remainder.x = 0.0;
        }
        if contains.y {
            remainder.y = 0.0;
        }

        if remainder != Point::ZERO {
            if let Some(next) = self.next_scroller_in_chain(ScrollTarget::Node(node_id)) {
                let request = ScrollRequest {
                    target: next,
                    amount: ScrollAmount::By(remainder),
                    ..request
                };
                return Some(has_changed | self.scroll(request));
            }
        }

        Some(has_changed)
    }

    /// Whether `overscroll-behavior` stops scroll chaining out of `target` on the x and y axes.
    /// The property applies to scroll containers only.
    fn contains_scroll(&self, target: ScrollTarget) -> Point<bool> {
        let ScrollTarget::Node(node_id) = target else {
            return Point { x: false, y: false };
        };
        self.nodes
            .get(node_id)
            .filter(|node| node.is_scroll_container())
            .map_or(Point { x: false, y: false }, Node::contains_overscroll)
    }

    /// The scroller which unconsumed scroll is transferred to: the node's parent, or the
    /// viewport once the chain runs out of nodes.
    fn next_scroller_in_chain(&self, target: ScrollTarget) -> Option<ScrollTarget> {
        match target {
            ScrollTarget::Viewport => None,
            ScrollTarget::Node(node_id) => Some(
                self.nodes
                    .get(node_id)
                    .and_then(|node| node.parent)
                    .map_or(ScrollTarget::Viewport, ScrollTarget::Node),
            ),
        }
    }

    /// Whether the user may scroll the viewport on the x / y axis: false where the viewport's
    /// overflow (the root's, or the propagated <body>'s) is `hidden` or `clip`.
    fn viewport_user_scrollable(&self) -> (bool, bool) {
        use style::values::computed::Overflow;
        let Some(root) = self.try_root_element() else { return (true, true) };
        let body = root
            .children
            .iter()
            .map(|&c| &self.nodes[c])
            .find(|c| c.overflow_propagates_to_viewport());
        let Some(styles) = body.unwrap_or(root).primary_styles() else { return (true, true) };
        let b = styles.get_box();
        let user = |o: Overflow| !matches!(o, Overflow::Hidden | Overflow::Clip);
        (user(b.overflow_x), user(b.overflow_y))
    }

    /// Resolve a scroll target to the scroller which actually moves: the root element scrolls
    /// the viewport, per the CSS overflow propagation rules.
    fn canonical_scroll_target(&self, target: ScrollTarget) -> ScrollTarget {
        match target {
            ScrollTarget::Node(node_id)
                if self.try_root_element().is_some_and(|el| el.id == node_id) =>
            {
                ScrollTarget::Viewport
            }
            target => target,
        }
    }

    /// Write a scroll target's offset (which must already be clamped to its scrollable
    /// range), dispatching a `scroll` event and returning whether the offset changed.
    fn write_scroll_offset(
        &mut self,
        target: ScrollTarget,
        offset: Point<f64>,
        timestamp: Timestamp,
    ) -> bool {
        match self.canonical_scroll_target(target) {
            ScrollTarget::Viewport => {
                let initial = self.viewport_scroll();
                self.set_viewport_scroll(offset);
                if offset == initial {
                    return false;
                }

                if let Some(data) = self.viewport_scroll_event_data() {
                    // sarko patch: fired at the document, bubbling to the window (CSSOM View
                    // "run the scroll steps"), as scrollend below.
                    let mut event = DomEvent::new(
                        self.root_node().id,
                        DomEventData::Scroll(data),
                        EventDispatchSource::UserAgent,
                        timestamp,
                    );
                    event.bubbles = true;
                    self.queue_event(event);
                }

                self.shell_provider.request_redraw();
                true
            }
            ScrollTarget::Node(node_id) => {
                let Some(node) = self.nodes.get_mut(node_id) else {
                    return false;
                };

                let initial = *node.scroll_offset();
                *node.scroll_offset_mut() = offset;
                if offset == initial {
                    return false;
                }

                self.nodes.bump_geometry_generation();
                let event = self.nodes[node_id].scroll_event_data();
                self.queue_ua_event(node_id, DomEventData::Scroll(event), timestamp);

                self.show_scrollbars(node_id);
                self.shell_provider.request_redraw();
                true
            }
        }
    }

    /// The data of a `scroll` or `scrollend` event for the viewport
    pub(crate) fn viewport_scroll_event_data(&self) -> Option<BlitzScrollEvent> {
        let root = self.try_root_element()?;
        let offset = self.viewport_scroll();
        let layout = *root.final_layout();
        let scale = self.viewport.scale() as f64;
        Some(BlitzScrollEvent {
            scroll_top: offset.y,
            scroll_left: offset.x,
            scroll_width: layout.size.width.max(root.scroll_width()) as i32,
            scroll_height: layout.size.height.max(root.scroll_height()) as i32,
            client_width: (self.viewport.window_size.0 as f64 / scale) as i32,
            client_height: (self.viewport.window_size.1 as f64 / scale) as i32,
        })
    }

    /// Whether a user scroll gesture may still move scrollers: a touch pan or scrollbar
    /// drag is under way, or a wheel gesture has not ended (including one waiting out its
    /// end delay).
    fn scroll_gesture_in_progress(&self) -> bool {
        matches!(
            self.drag_mode,
            DragMode::Panning(_) | DragMode::ScrollbarDrag(_)
        ) || !matches!(self.wheel_gesture, WheelGesture::Idle)
    }

    /// When the document next needs a frame resolved, if no further input arrives first.
    /// Currently this is when a wheel gesture with no end event is taken to have ended. The
    /// embedder should schedule a frame for then, checking this after handling input and
    /// after each resolve.
    pub fn needs_wakeup_at(&self) -> Option<Timestamp> {
        self.wheel_gesture.ends_at()
    }

    /// Record that a scroller moved, so that it gets a `scrollend` event once it settles
    fn track_scroll(&mut self, target: ScrollTarget) {
        self.sarko_scroll_count += 1; // sarko patch: see BaseDocument::sarko_scroll_count
        let target = self.canonical_scroll_target(target);
        if !self.active_scroll_nodes.contains(&target) {
            self.active_scroll_nodes.push(target);
        }
    }

    /// Queue a `scrollend` event for each scroller which moved and which no scroll
    /// animation is still moving.
    pub(crate) fn queue_scrollend_events(&mut self) {
        if self.active_scroll_nodes.is_empty() || self.scroll_gesture_in_progress() {
            return;
        }
        if matches!(self.scroll_animation, ScrollAnimationState::Fling(_)) {
            return;
        }
        // Taken and put back to reuse the allocation
        let mut active = std::mem::take(&mut self.active_scroll_nodes);
        active.retain(|&target| {
            if self.sarko_smooth.active.iter().any(|s| s.target == target) {
                return true;
            }
            self.queue_scrollend_event(target);
            false
        });
        self.active_scroll_nodes = active;
    }

    fn queue_scrollend_event(&mut self, target: ScrollTarget) {
        // Scrollers removed since they moved are pruned here, rather than on removal
        let event_target = match target {
            ScrollTarget::Viewport => self.root_node().id,
            ScrollTarget::Node(node_id) => match self.nodes.get(node_id) {
                Some(node) if node.is_element() && node.flags.is_in_document() => node_id,
                _ => return,
            },
        };
        let data = match target {
            ScrollTarget::Viewport => match self.viewport_scroll_event_data() {
                Some(data) => data,
                None => return,
            },
            ScrollTarget::Node(node_id) => self.nodes[node_id].scroll_event_data(),
        };
        let mut event = DomEvent::new(
            event_target,
            DomEventData::ScrollEnd(data),
            EventDispatchSource::UserAgent,
            self.frame_time(),
        );
        // A viewport `scrollend` targets the document and bubbles to the window
        event.bubbles = target == ScrollTarget::Viewport;
        self.queue_event(event);
    }

    pub fn scroll_node_by(&mut self, node_id: NodeId, x: f64, y: f64) {
        self.scroll_node_by_has_changed(node_id, x, y);
    }

    /// Scroll a node by given x and y
    /// Will bubble scrolling up to parent node once it can no longer scroll further
    /// If we're already at the root node, bubbles scrolling up to the viewport
    pub fn scroll_node_by_has_changed(&mut self, node_id: NodeId, x: f64, y: f64) -> bool {
        self.scroll(ScrollRequest {
            target: ScrollTarget::Node(node_id),
            // A user-facing scroll delta moves the content, i.e. the opposite direction
            // to the scroll offset.
            amount: ScrollAmount::By(Point { x: -x, y: -y }),
            overflow: ScrollOverflow::Chain,
            source: ScrollSource::User,
            behavior: ScrollBehavior::Instant,
            interrupt_animation: true,
            timestamp: self.frame_time(),
        })
    }

    pub fn scroll_viewport_by(&mut self, x: f64, y: f64) {
        self.scroll_viewport_by_has_changed(x, y);
    }

    /// Scroll the viewport by the given values
    pub fn scroll_viewport_by_has_changed(&mut self, x: f64, y: f64) -> bool {
        self.scroll(ScrollRequest {
            target: ScrollTarget::Viewport,
            amount: ScrollAmount::By(Point { x: -x, y: -y }),
            overflow: ScrollOverflow::Clamp,
            source: ScrollSource::User,
            behavior: ScrollBehavior::Instant,
            interrupt_animation: true,
            timestamp: self.frame_time(),
        })
    }

    /// Scroll by a user-facing delta, chaining unconsumed scroll to ancestors.
    /// `timestamp` is the time of the input event (or frame) driving the scroll.
    pub(crate) fn scroll_chain_by(
        &mut self,
        anchor_node_id: Option<NodeId>,
        scroll_x: f64,
        scroll_y: f64,
        timestamp: Timestamp,
    ) -> bool {
        self.scroll(ScrollRequest {
            target: anchor_node_id.map_or(ScrollTarget::Viewport, ScrollTarget::Node),
            amount: ScrollAmount::By(Point {
                x: -scroll_x,
                y: -scroll_y,
            }),
            overflow: ScrollOverflow::Chain,
            source: ScrollSource::User,
            behavior: ScrollBehavior::Instant,
            // A user-initiated scroll aborts any smooth scroll in progress, so that the
            // two do not fight over the scroll offset for the rest of the animation.
            interrupt_animation: true,
            timestamp,
        })
    }

    /// Duration of an animated scroll, in ms.
    const SMOOTH_SCROLL_MS: f64 = 300.0;

    /// Returns the current, minimum and maximum scroll offsets for the given
    /// scroll target. `include_hidden` controls whether
    /// `overflow: hidden` axes count as scrollable (they do for programmatic scrolls,
    /// which apply to any scrolling box, but not for user scrolls).
    pub(crate) fn scroll_state(
        &self,
        target: ScrollTarget,
        include_hidden: bool,
    ) -> (Point<f64>, Point<f64>, Point<f64>) {
        match self.canonical_scroll_target(target) {
            ScrollTarget::Viewport => {
                // The viewport scrolls the root element's scrollable overflow, which includes
                // both the root element itself and any content which overflows it (e.g. when
                // the root element has a fixed height but its content is taller). A document
                // without a root element has no scrollable content.
                let (content_width, content_height) = match self.try_root_element() {
                    Some(root) => {
                        let layout = root.final_layout();
                        (
                            layout.size.width.max(root.scroll_width()) as f64,
                            layout.size.height.max(root.scroll_height()) as f64,
                        )
                    }
                    None => (0.0, 0.0),
                };
                let scale = self.viewport.scale() as f64;
                let window_width = self.viewport.window_size.0 as f64 / scale;
                let window_height = self.viewport.window_size.1 as f64 / scale;
                // sarko patch: the viewport's overflow is the root's, or the <body>'s when the
                // root is `visible` (CSS Overflow 3 section 3.3). `hidden` (and `clip`, which
                // the viewport treats as `hidden`) block user scrolling, not script scrolling.
                let (user_x, user_y) = self.viewport_user_scrollable();
                let max = Point {
                    x: if include_hidden || user_x { (content_width - window_width).max(0.0) } else { 0.0 },
                    y: if include_hidden || user_y { (content_height - window_height).max(0.0) } else { 0.0 },
                };
                (self.viewport_scroll(), Point::ZERO, max)
            }
            ScrollTarget::Node(node_id) => {
                let Some(node) = self.nodes.get(node_id) else {
                    return (Point::ZERO, Point::ZERO, Point::ZERO);
                };

                let (min, max) = node_scroll_range(node, include_hidden);
                (*node.scroll_offset(), min, max)
            }
        }
    }

    /// Start a smooth (animated) scroll towards the given absolute scroll offset, replacing
    /// the box's one in flight unless that already goes there.
    fn start_scroll_animation(&mut self, target: ScrollTarget, end: Point<f64>) {
        // Within half a pixel: scrollIntoView mid-scroll computes its target from f32 positions.
        let same = |s: &&ScrollToState| s.target == target && (s.end.x - end.x).abs() < 0.5 && (s.end.y - end.y).abs() < 0.5;
        if let Some(s) = self.sarko_smooth.active.iter().find(same) {
            let id = s.id;
            self.sarko_smooth.waiting.push(id);
            return;
        }
        self.sarko_smooth.remove(target, true);
        let start = self.scroll_state(target, true).0;
        if start == end {
            return;
        }
        self.sarko_smooth.seq += 1;
        let id = self.sarko_smooth.seq;
        self.sarko_smooth.waiting.push(id);
        self.sarko_smooth.active.push(ScrollToState {
            target,
            start,
            end,
            start_time: None,
            last_step: 0.0,
            eased: 0.0,
            id,
        });

        // Ensure the frame loop runs so the animation is driven to completion.
        self.shell_provider.request_redraw();
    }

    /// Whether the embedder's rendering steps have scrolling work: a smooth scroll in flight,
    /// one to report as ended, or events to dispatch.
    pub fn sarko_scrolling(&self) -> bool {
        !self.sarko_smooth.active.is_empty() || !self.sarko_smooth.done.is_empty() || self.sarko_has_scroll_events()
    }

    /// Advance the smooth scrolls to `now` (ms), each at most once per frame of `period` ms.
    /// Returns whether anything moved.
    pub fn sarko_step_scrolls(&mut self, now: f64, period: f64) -> bool {
        let mut moved = false;
        for i in (0..self.sarko_smooth.active.len()).rev() {
            let state = &mut self.sarko_smooth.active[i];
            if state.start_time.is_some() && now - state.last_step < period * 0.75 {
                continue;
            }
            let began = *state.start_time.get_or_insert(now);
            state.last_step = now;
            let progress = ((now - began) / Self::SMOOTH_SCROLL_MS).clamp(0.0, 1.0);
            state.eased = ease_in_out_cubic(progress);
            let state = state.clone();
            let offset = Point {
                x: state.start.x + (state.end.x - state.start.x) * state.eased,
                y: state.start.y + (state.end.y - state.start.y) * state.eased,
            };
            if self.write_scroll_offset(state.target, offset, self.frame_time()) {
                self.track_scroll(state.target);
                moved = true;
            }
            if progress >= 1.0 {
                self.sarko_smooth.remove(state.target, false);
                self.queue_scrollend_events();
            }
        }
        moved
    }

    /// The smooth scrolls the calls since the last take started (or joined).
    pub fn sarko_take_scroll_waiting(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.sarko_smooth.waiting)
    }

    /// The smooth scrolls which ended since the last take: (id, interrupted).
    pub fn sarko_take_scroll_done(&mut self) -> Vec<(u32, bool)> {
        std::mem::take(&mut self.sarko_smooth.done)
    }

    fn should_scroll_smoothly(&self, target: ScrollTarget, behavior: ScrollBehavior) -> bool {
        match behavior {
            ScrollBehavior::Auto => {
                let styled_node = match target {
                    ScrollTarget::Node(node_id) => self.nodes.get(node_id),
                    ScrollTarget::Viewport => self.try_root_element(),
                };
                styled_node.is_some_and(|node| {
                    node.primary_styles().is_some_and(|style| {
                        style.clone_scroll_behavior()
                            == style::computed_values::scroll_behavior::T::Smooth
                    })
                })
            }
            ScrollBehavior::Instant => false,
            ScrollBehavior::Smooth => true,
        }
    }

    /// Scroll an element to the given absolute scroll offset in CSS pixels.
    ///
    /// Unlike a user-initiated scroll, a programmatic scroll targets exactly one scroller:
    /// scroll the element cannot consume is discarded rather than transferred to an ancestor.
    pub fn scroll_to(&mut self, node_id: NodeId, x: f64, y: f64, behavior: ScrollBehavior) {
        self.scroll_programmatically(node_id, ScrollAmount::To(Point { x, y }), behavior);
    }

    /// Scroll an element by the given relative offset in CSS pixels.
    pub fn scroll_by(&mut self, node_id: NodeId, x: f64, y: f64, behavior: ScrollBehavior) {
        self.scroll_programmatically(node_id, ScrollAmount::By(Point { x, y }), behavior);
    }

    fn scroll_programmatically(
        &mut self,
        node_id: NodeId,
        amount: ScrollAmount,
        behavior: ScrollBehavior,
    ) {
        if self.nodes.get(node_id).is_none() {
            return;
        }

        self.scroll(ScrollRequest {
            target: ScrollTarget::Node(node_id),
            amount,
            overflow: ScrollOverflow::Clamp,
            source: ScrollSource::Programmatic,
            behavior,
            interrupt_animation: true,
            timestamp: self.frame_time(),
        });
    }

    fn aligned_scroll_offset(
        current: f64,
        viewport_size: f64,
        target_start: f64,
        target_size: f64,
        position: ScrollLogicalPosition,
    ) -> f64 {
        let target_end = target_start + target_size;
        match position {
            ScrollLogicalPosition::Start => target_start,
            ScrollLogicalPosition::Center => target_start - (viewport_size - target_size) / 2.0,
            ScrollLogicalPosition::End => target_end - viewport_size,
            ScrollLogicalPosition::Nearest => {
                let viewport_end = current + viewport_size;
                if (target_start >= current && target_end <= viewport_end)
                    || (target_start <= current && target_end >= viewport_end)
                {
                    current
                } else {
                    let start_offset = target_start;
                    let end_offset = target_end - viewport_size;
                    if (start_offset - current).abs() < (end_offset - current).abs() {
                        start_offset
                    } else {
                        end_offset
                    }
                }
            }
        }
    }

    /// Scroll every scrolling box around the element, then the viewport, so that it has the
    /// requested alignment in each axis (CSSOM View "scroll into view").
    pub fn scroll_into_view(
        &mut self,
        node_id: NodeId,
        behavior: ScrollBehavior,
        vertical: ScrollLogicalPosition,
        horizontal: ScrollLogicalPosition,
    ) {
        let Some(node) = self.nodes.get(node_id) else {
            return;
        };
        let mut target =
            node.absolute_position(node.scroll_offset().x as f32, node.scroll_offset().y as f32);
        let target_size = node.final_layout().size;
        // sarko patch: the target is aligned with its scroll-margin, inside each scroller's
        // scroll-padding (CSS Scroll Snap 1; anchors below sticky headers rely on both).
        let [mt, mr, mb, ml] = sarko_scroll_margin(node);
        let width = target_size.width as f64 + ml + mr;
        let height = target_size.height as f64 + mt + mb;
        // sarko patch: nested scroll containers, innermost first. Each one's (clamped) move is
        // taken off the target's position before the next box out is aligned.
        let root = self.try_root_element().map(|root| root.id);
        let mut next = node.containing_block();
        // `vertical` and `horizontal` arrive as `block` and `inline`: each scrolling box maps
        // them to its own axes.
        let (block, inline) = (vertical, horizontal);
        while let Some(id) = next.filter(|id| Some(*id) != root) {
            let Some(a) = self.nodes.get(id) else {
                break;
            };
            next = a.containing_block();
            let (min, max) = node_scroll_range(a, true);
            if min == max {
                continue;
            }
            let cur = *a.scroll_offset();
            let l = a.final_layout();
            let port_x = (l.size.width - l.border.left - l.border.right - l.scrollbar_size.width) as f64;
            let port_y = (l.size.height - l.border.top - l.border.bottom - l.scrollbar_size.height) as f64;
            let at = a.absolute_position(cur.x as f32, cur.y as f32);
            let [pt, pr, pb, pl] = sarko_scroll_padding(a, port_x, port_y);
            let (horizontal, vertical) = sarko_physical(a, block, inline);
            let x = Self::sarko_padded_offset(
                cur.x,
                port_x,
                (target.x - at.x - l.border.left) as f64 + cur.x - ml,
                width,
                (pl, pr),
                horizontal,
            )
            .clamp(min.x, max.x);
            let y = Self::sarko_padded_offset(
                cur.y,
                port_y,
                (target.y - at.y - l.border.top) as f64 + cur.y - mt,
                height,
                (pt, pb),
                vertical,
            )
            .clamp(min.y, max.y);
            if (x, y) != (cur.x, cur.y) {
                target.x -= (x - cur.x) as f32;
                target.y -= (y - cur.y) as f32;
                self.scroll_to(id, x, y, behavior);
            }
        }
        let Some(root_id) = self.try_root_element().map(|root| root.id) else {
            return;
        };
        let scale = self.viewport.scale() as f64;
        let viewport_width = self.viewport.window_size.0 as f64 / scale;
        let viewport_height = self.viewport.window_size.1 as f64 / scale;
        let root_node = &self.nodes[root_id];
        let [pt, pr, pb, pl] = sarko_scroll_padding(root_node, viewport_width, viewport_height);
        let (horizontal, vertical) = sarko_physical(root_node, block, inline);
        let x = Self::sarko_padded_offset(
            self.viewport_scroll().x,
            viewport_width,
            target.x as f64 - ml,
            width,
            (pl, pr),
            horizontal,
        );
        let y = Self::sarko_padded_offset(
            self.viewport_scroll().y,
            viewport_height,
            target.y as f64 - mt,
            height,
            (pt, pb),
            vertical,
        );
        self.scroll_to(root_id, x, y, behavior);
    }

    /// sarko patch: `aligned_scroll_offset` within the port minus its scroll-padding.
    fn sarko_padded_offset(
        current: f64,
        port: f64,
        target_start: f64,
        target_size: f64,
        (start, end): (f64, f64),
        position: ScrollLogicalPosition,
    ) -> f64 {
        Self::aligned_scroll_offset(current + start, port - start - end, target_start, target_size, position) - start
    }

    /// Resolve a URL fragment (the `#...` part of a URL) to a scroll target.
    ///
    /// Returns `None` if the fragment matches no element and is not a top-of-document
    /// fragment. Otherwise returns `Some(target)`, where `target` is `Some(node_id)` for
    /// the element to scroll to, or `None` to scroll to the top of the document (matching
    /// browser behaviour for empty and `top` fragments).
    fn resolve_fragment_scroll_target(&self, fragment: &str) -> Option<Option<NodeId>> {
        // Fragments are percent-encoded in URLs (e.g. `%20`); decode before matching.
        let decoded = percent_encoding::percent_decode_str(fragment)
            .decode_utf8_lossy()
            .into_owned();

        if !decoded.is_empty() {
            if let Some(node_id) = self.get_fragment_target(&decoded) {
                return Some(Some(node_id));
            }
        }

        // An empty fragment, or the special "top" fragment when no matching element exists,
        // scrolls to the top of the document.
        if decoded.is_empty() || decoded.eq_ignore_ascii_case("top") {
            return Some(None);
        }

        None
    }

    fn scroll_to_fragment_with_behavior(
        &mut self,
        fragment: &str,
        behavior: ScrollBehavior,
    ) -> bool {
        let resolved = self.resolve_fragment_scroll_target(fragment);
        self.sarko_set_target(resolved.flatten()); // sarko patch
        match resolved {
            Some(Some(node_id)) => {
                self.scroll_into_view(
                    node_id,
                    behavior,
                    ScrollLogicalPosition::Start,
                    ScrollLogicalPosition::Nearest,
                );
                true
            }
            Some(None) => {
                let root_id = self.root_element().id;
                self.scroll_to(root_id, 0.0, 0.0, behavior);
                true
            }
            None => false,
        }
    }

    /// Scroll to the element targeted by the given URL fragment (the `#...` part of a URL).
    ///
    /// An empty fragment (or a `top` fragment that matches no element) scrolls to the top
    /// of the document, matching browser behaviour. Returns `true` if a scroll target was
    /// found.
    pub fn scroll_to_fragment(&mut self, fragment: &str) -> bool {
        self.scroll_to_fragment_with_behavior(fragment, ScrollBehavior::Auto)
    }

    /// Like [`BaseDocument::scroll_to_fragment`], but animates the viewport towards the
    /// target instead of jumping instantly. Returns `true` if a scroll target was found.
    pub fn scroll_to_fragment_smooth(&mut self, fragment: &str) -> bool {
        self.scroll_to_fragment_with_behavior(fragment, ScrollBehavior::Smooth)
    }

    /// Advance the fling in progress (if any) to the current frame time.
    pub fn resolve_scroll_animation(&mut self) {
        let now = self.frame_time();
        match &mut self.scroll_animation {
            ScrollAnimationState::Fling(fling_state) => {
                let time_diff_ms = (now - fling_state.last_seen_time).as_secs_f64() * 1000.0;
                if time_diff_ms == 0.0 {
                    return;
                }

                // 0.95 @ 60fps normalized to actual frame times
                let deceleration = 0.95f64.powf(time_diff_ms / 16.66666);

                fling_state.x_velocity *= deceleration;
                fling_state.y_velocity *= deceleration;
                fling_state.last_seen_time = now;
                let fling_state = fling_state.clone();

                let dx = fling_state.x_velocity * time_diff_ms;
                let dy = fling_state.y_velocity * time_diff_ms;

                self.scroll_chain_by(Some(fling_state.target), dx, dy, now);
                if fling_state.x_velocity.abs() < 0.1 && fling_state.y_velocity.abs() < 0.1 {
                    self.scroll_animation = ScrollAnimationState::None;
                }
            }
            ScrollAnimationState::None => {
                // Do nothing
            }
        }
    }
}

/// sarko patch: the horizontal and vertical positions for `block` and `inline` in the scrolling
/// box's writing mode and direction (CSSOM View "scroll an element into view").
fn sarko_physical(
    container: &crate::node::Node,
    block: ScrollLogicalPosition,
    inline: ScrollLogicalPosition,
) -> (ScrollLogicalPosition, ScrollLogicalPosition) {
    let flip = |p, reversed| match p {
        ScrollLogicalPosition::Start if reversed => ScrollLogicalPosition::End,
        ScrollLogicalPosition::End if reversed => ScrollLogicalPosition::Start,
        p => p,
    };
    let Some(wm) = container.primary_styles().map(|s| s.writing_mode) else { return (inline, block) };
    if wm.is_vertical() {
        (flip(block, !wm.is_vertical_lr()), flip(inline, !wm.is_inline_tb()))
    } else {
        (flip(inline, !wm.is_bidi_ltr()), block)
    }
}

/// sarko patch: top, right, bottom, left.
fn sarko_scroll_margin(node: &crate::node::Node) -> [f64; 4] {
    node.primary_styles().map_or([0.0; 4], |s| {
        let m = s.get_margin();
        [&m.scroll_margin_top, &m.scroll_margin_right, &m.scroll_margin_bottom, &m.scroll_margin_left].map(|v| v.px() as f64)
    })
}

/// sarko patch: top, right, bottom, left; percentages are of the scrollport. `auto` is 0.
fn sarko_scroll_padding(node: &crate::node::Node, width: f64, height: f64) -> [f64; 4] {
    use style::values::generics::length::GenericLengthPercentageOrAuto as Lpa;
    node.primary_styles().map_or([0.0; 4], |s| {
        let p = s.get_padding();
        let px = |v: &style::values::computed::NonNegativeLengthPercentageOrAuto, basis: f64| match v {
            Lpa::LengthPercentage(l) => l.0.resolve(style::values::computed::Length::new(basis as f32)).px() as f64,
            Lpa::Auto => 0.0,
        };
        [px(&p.scroll_padding_top, height), px(&p.scroll_padding_right, width), px(&p.scroll_padding_bottom, height), px(&p.scroll_padding_left, width)]
    })
}
