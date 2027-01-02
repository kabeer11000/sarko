use crate::NodeTree;
use crate::events::{DragMode, EventQueue, WheelGesture, handle_dom_event};
use crate::layout::construct::ConstructionTask;
use crate::layout::damage::ALL_DAMAGE;
use crate::mutator::ViewportMut;
use crate::net::{
    FontFaceOverrides, ImageHandler, Resource, ResourceHandler, ResourceLoadResponse,
    StylesheetHandler, StylesheetLoader,
};
use crate::node::scrollbar::ScrollbarFade;
use crate::node::{ImageData, NodeFlags, RasterImageData, SpecialElementData, Status, TextBrush};
use crate::scrolling::{ScrollAnimationState, ScrollTarget};
use crate::selection::TextSelection;
use crate::stylo::{BlitzNode, UserAgentStylesheet, init_stylo_prefs};
use crate::stylo::{DeviceChanges, make_device, make_media_data};
use crate::stylo_to_cursor_icon::stylo_to_cursor_icon;
use crate::traversal::TreeTraverser;
use crate::url::DocumentUrl;
use crate::util::ImageType;
use crate::{
    DocumentConfig, DocumentMutator, DummyHtmlParserProvider, ElementData, EventDriver,
    HtmlParserProvider, Node, NodeData, NoopEventHandler, StyleThreading, TextNodeData,
};
use bitflags::bitflags;
use blitz_traits::devtools::DevtoolSettings;
use blitz_traits::events::EventDispatchSource;
use blitz_traits::events::{
    BlitzFocusEvent, BlitzPointerEvent, BlitzPointerId, BlitzResizeEvent, DomEvent, DomEventData,
    HitResult, MouseEventButtons, PointerCoords, UiEvent,
};
use blitz_traits::navigation::{DummyNavigationProvider, NavigationProvider};
use blitz_traits::net::{AbortSignal, DummyNetProvider, NetProvider, Request};
use blitz_traits::node_id::NodeId;
use blitz_traits::shell::{DummyShellProvider, ShellProvider, Viewport};
use blitz_traits::time::Timestamp;
use cursor_icon::CursorIcon;
use linebender_resource_handle::Blob;
use markup5ever::{LocalName, local_name};
use parley::{FontContext, PlainEditorDriver};
use parley_web::InlineBuilderScratch;
use selectors::matching::QuirksMode;
use smallvec::SmallVec;
use std::any::Any;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::{Deref, DerefMut};
use std::rc::Rc;
use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLockReadGuard, RwLockWriteGuard};
use std::task::{Context as TaskContext, Waker};
use std::time::Duration;
use style::Atom;
use style::animation::DocumentAnimationSet;
use style::attr::{AttrIdentifier, AttrValue};
use style::computed_value_flags::ComputedValueFlags;
use style::data::{ElementData as StyloElementData, ElementStyles};
use style::invalidation::element::restyle_hints::RestyleHint;
use style::media_queries::MediaType;
use style::properties::ComputedValues;
use style::properties::style_structs::Font;
use style::selector_parser::ServoElementSnapshot;
use style::servo_arc::Arc as ServoArc;
use style::values::GenericAtomIdent;
use style::values::computed::UserSelect;
use style::values::computed::ui::CursorKind;
use style::{
    device::Device,
    media_queries::MediaList,
    selector_parser::SnapshotMap,
    shared_lock::{SharedRwLock, StylesheetGuards},
    stylesheets::{AllowImportRules, DocumentStyleSheet, Origin, Stylesheet},
    stylist::Stylist,
};
use style_dom::ElementState;
use stylo_taffy::CopyStyleGetters;
use thin_vec::ThinVec;
use url::Url;

#[cfg(feature = "parallel-construct")]
use thread_local::ThreadLocal;

pub enum DocGuard<'a> {
    Ref(&'a BaseDocument),
    RefCell(std::cell::Ref<'a, BaseDocument>),
    RwLock(RwLockReadGuard<'a, BaseDocument>),
    Mutex(MutexGuard<'a, BaseDocument>),
}

impl Deref for DocGuard<'_> {
    type Target = BaseDocument;
    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Ref(base_document) => base_document,
            Self::RefCell(refcell_guard) => refcell_guard,
            Self::RwLock(rw_lock_read_guard) => rw_lock_read_guard,
            Self::Mutex(mutex_guard) => mutex_guard,
        }
    }
}

pub enum DocGuardMut<'a> {
    Ref(&'a mut BaseDocument),
    RefCell(std::cell::RefMut<'a, BaseDocument>),
    RwLock(RwLockWriteGuard<'a, BaseDocument>),
    Mutex(MutexGuard<'a, BaseDocument>),
}

impl Deref for DocGuardMut<'_> {
    type Target = BaseDocument;
    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Ref(base_document) => base_document,
            Self::RefCell(refcell_guard) => refcell_guard,
            Self::RwLock(rw_lock_read_guard) => rw_lock_read_guard,
            Self::Mutex(mutex_guard) => mutex_guard,
        }
    }
}

impl DerefMut for DocGuardMut<'_> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            Self::Ref(base_document) => base_document,
            Self::RefCell(refcell_guard) => &mut *refcell_guard,
            Self::RwLock(rw_lock_read_guard) => &mut *rw_lock_read_guard,
            Self::Mutex(mutex_guard) => &mut *mutex_guard,
        }
    }
}

/// Abstraction over wrappers around [`BaseDocument`] to allow for them all to
/// be driven by [`blitz-shell`](https://docs.rs/blitz-shell)
pub trait Document: Any + 'static {
    fn inner(&self) -> DocGuard<'_>;
    fn inner_mut(&mut self) -> DocGuardMut<'_>;

    /// Update the [`Document`] in response to a [`UiEvent`] (click, keypress, etc)
    fn handle_ui_event(&mut self, event: UiEvent) {
        let mut doc = self.inner_mut();
        let mut driver = EventDriver::new(&mut *doc, NoopEventHandler);
        driver.handle_ui_event(event);
    }

    /// Poll any pending async operations, and flush changes to the underlying [`BaseDocument`]
    ///
    /// The default implementation dispatches the events queued on the document (running
    /// their default actions) and returns whether there were any.
    fn poll(&mut self, task_context: Option<TaskContext>) -> bool {
        let _ = task_context;
        let mut doc = self.inner_mut();
        if !doc.has_pending_events() {
            return false;
        }
        EventDriver::new(&mut *doc, NoopEventHandler).flush_pending_events();
        true
    }

    /// Start a new frame at `now` and resolve style and layout (see
    /// [`BaseDocument::resolve_frame`]), then dispatch any events that resolving queued (such
    /// as resize observer notifications) and resolve again within the same frame, so that
    /// changes made by their handlers are painted in the same frame.
    ///
    /// The loop is capped. If events are still pending when the cap is reached, `waker` is
    /// woken so that they are dispatched by a later [`poll`](Self::poll).
    fn resolve_and_settle(&mut self, now: Timestamp, waker: Option<&Waker>) {
        const MAX_SETTLE_PASSES: usize = 3;

        let mut has_pending_events = {
            let mut inner = self.inner_mut();
            inner.resolve_frame(now);
            inner.has_pending_events()
        };

        let mut settle_passes = 0;
        while has_pending_events {
            if settle_passes == MAX_SETTLE_PASSES {
                if let Some(waker) = waker {
                    waker.wake_by_ref();
                }
                break;
            }

            // Dispatch the queued events, then resolve again: their handlers and default
            // actions may have changed the document, even if `poll` returns false.
            let changed = self.poll(waker.map(TaskContext::from_waker));

            // The exception is a `poll` that left the events in the queue and changed
            // nothing (an implementation that doesn't dispatch queued events). Resolving
            // again would give the same result, so stop rather than spin until the cap.
            let events_not_dispatched = !changed && self.inner().has_pending_events();
            if events_not_dispatched {
                break;
            }

            has_pending_events = {
                let mut inner = self.inner_mut();
                inner.resolve_at_frame_time();
                inner.has_pending_events()
            };
            settle_passes += 1;
        }
    }

    /// Get the [`Document`]'s id
    fn id(&self) -> usize {
        self.inner().id
    }
}

pub struct PlainDocument(pub BaseDocument);
impl Document for PlainDocument {
    fn inner(&self) -> DocGuard<'_> {
        DocGuard::Ref(&self.0)
    }
    fn inner_mut(&mut self) -> DocGuardMut<'_> {
        DocGuardMut::Ref(&mut self.0)
    }
}

impl Document for BaseDocument {
    fn inner(&self) -> DocGuard<'_> {
        DocGuard::Ref(self)
    }
    fn inner_mut(&mut self) -> DocGuardMut<'_> {
        DocGuardMut::Ref(self)
    }
}

impl Document for Rc<RefCell<BaseDocument>> {
    fn inner(&self) -> DocGuard<'_> {
        DocGuard::RefCell(self.borrow())
    }

    fn inner_mut(&mut self) -> DocGuardMut<'_> {
        DocGuardMut::RefCell(self.borrow_mut())
    }
}

pub enum DocumentEvent {
    ResourceLoad(ResourceLoadResponse),
    /// sarko patch: a font to fetch when the document's text needs it.
    FontForRange(crate::net::DeferredFont),
    /// A navigation originating from within an iframe's sub-document
    /// (e.g. a link click), to be applied to the iframe identified by `node_id`.
    NavigateIframe {
        node_id: NodeId,
        url: Url,
    },
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ResizeObserverEntry {
    pub(crate) count: u32,
    pub(crate) last_size: Option<BlitzResizeEvent>,
}

pub struct BaseDocument {
    /// ID of the document
    id: usize,

    // Config
    /// Base url for resolving linked resources (stylesheets, images, fonts, etc)
    pub(crate) url: DocumentUrl,
    /// sarko patch: an iframe document made without a fetch (iframe.rs `attach_iframe_document`).
    pub sarko_about: u8,
    /// sarko patch: the document base URL (HTML 2.4.1), what sub-resources, links and CSS
    /// `url()` resolve against: the first `<base href>` in tree order, else `url`, which stays
    /// the document's (sarko_update_base).
    pub(crate) sarko_base: DocumentUrl,
    // Devtool settings. Currently used to render debug overlays
    pub(crate) devtool_settings: DevtoolSettings,
    // Viewport details such as the dimensions, HiDPI scale, and zoom factor,
    pub(crate) viewport: Viewport,
    /// CSS media type used to evaluate `@media` rules.
    pub(crate) media_type: MediaType,
    /// Changes to the stylist [`Device`] that have been requested since the
    /// last [`resolve`](Self::resolve_frame), to be applied (coalesced into a single
    /// device rebuild) at the start of the next resolve.
    pub(crate) pending_device_changes: DeviceChanges,
    /// Document-wide work for the next [`resolve`](Self::resolve_frame).
    pub(crate) flags: DocumentFlags,
    /// Strategy for Stylo's style traversal during `resolve`.
    pub(crate) style_threading: StyleThreading,
    /// Whether incremental layout is enabled for this document. When disabled,
    /// every node is treated as damaged on every `resolve`, so the same damage
    /// pipeline reconstructs and relays out the whole tree.
    pub(crate) incremental_layout: bool,
    /// sarko patch: the device scale of the last `round_layout`; 0 before the first. A layout
    /// pass that laid out nothing at the same scale skips rounding (see `resolve_layout`).
    pub(crate) sarko_rounded_k: f32,
    /// sarko patch: the last rounding was the vertical writing-mode one.
    pub(crate) sarko_round_all: bool,
    /// sarko patch: a box with a vertical `writing-mode` was laid out in this document. Until then
    /// layout, rounding and geometry take the horizontal-only path.
    pub(crate) sarko_vertical: bool,
    /// sarko patch: applied `line-clamp` points and the containers to find them for (layout/clamp.rs)
    pub(crate) sarko_clamps: Vec<crate::layout::clamp::Clamp>,
    pub(crate) sarko_clamp_seen: Vec<NodeId>,
    /// sarko patch: sticky boxes and the offsets added to their layout (layout/sticky.rs).
    pub(crate) sarko_positioned: crate::layout::sticky::PositionedState,
    /// The time the document was created, on the embedder's clock
    pub(crate) time_origin: Timestamp,
    /// The time of the current frame, set by [`resolve_frame`](Self::resolve_frame)
    pub(crate) frame_time: Timestamp,
    /// How deeply this document is nested within other documents
    /// (0 for a root document). Used to limit `<iframe>` nesting depth.
    pub(crate) subdocument_depth: usize,

    // Events
    pub(crate) tx: Sender<DocumentEvent>,
    // rx will always be Some, except temporarily while processing events
    pub(crate) rx: Option<Receiver<DocumentEvent>>,

    /// A slotmap-backed tree of nodes
    ///
    /// We pin the tree to a guarantee to the nodes it creates that the tree is stable in memory.
    /// There is no way to create the tree - publicly or privately - that would invalidate that invariant.
    pub(crate) nodes: Box<NodeTree>,

    /// The id of the root node (a Document node)
    pub(crate) root_node_id: NodeId,

    // Stylo
    /// The Stylo engine
    pub(crate) stylist: Stylist,
    pub(crate) animations: DocumentAnimationSet,
    /// Stylo shared lock
    pub(crate) guard: SharedRwLock,
    /// Stylo invalidation map. We insert into this map prior to mutating nodes.
    pub(crate) snapshots: SnapshotMap,

    // Parley contexts
    /// A Parley font context
    pub(crate) font_ctx: Arc<Mutex<parley::FontContext>>,
    #[cfg(feature = "parallel-construct")]
    /// Thread-and-document-local copies to the font context
    pub(crate) thread_font_contexts: ThreadLocal<RefCell<Box<FontContext>>>,
    /// A Parley layout context
    pub(crate) layout_ctx: parley::LayoutContext<TextBrush>,
    /// Reusable buffers for building inline layouts (and list markers)
    pub(crate) inline_scratch: InlineBuilderScratch,
    /// sarko patch: some inline formatting context of this document needed bidi reordering;
    /// from then on none gets inline box edges (layout/inline/build.rs `needs_bidi`).
    pub(crate) sarko_bidi_seen: bool,

    /// The real (non-anonymous) node which is currently hovered (if any).
    /// This is never a layout-generated (anonymous) node, so it remains valid
    /// across box-tree reconstruction.
    pub(crate) hover_node_id: Option<NodeId>,
    /// The node an ongoing drag is over (if any). In a parent document this is the
    /// sub-document's node while the drag is over a sub-document.
    pub(crate) drag_target_node_id: Option<NodeId>,
    /// The precise (may be anonymous) layout node under the pointer (if any).
    /// This can be invalidated by box-tree reconstruction, and is re-resolved against
    /// fresh layout at the end of every `resolve` pass.
    pub(crate) hover_hit_node_id: Option<NodeId>,
    /// Whether the node which is currently hovered is a text node/span
    pub(crate) hover_node_is_text: bool,
    /// The last known pointer position in client coordinates (viewport-relative, unscrolled).
    pub(crate) last_client_pointer_position: Option<taffy::Point<f32>>,
    /// sarko patch: the hovered node before `refresh_hover` changed it (layout or DOM change
    /// under a still pointer), until the embedder dispatches the boundary events
    /// (`EventDriver::sarko_flush_hover_change`). Outer None: no pending change.
    pub(crate) sarko_hover_from: Option<Option<NodeId>>,
    /// sarko patch: the hovered element was removed (hover moved to its surviving ancestor);
    /// the embedder fires mouseover there (`EventDriver::sarko_flush_hover_change`).
    pub(crate) sarko_hover_removed: bool,
    /// sarko patch: the @keyframes of the embedder's Web Animations (not in the DOM).
    pub(crate) sarko_anim_sheet: Option<DocumentStyleSheet>,
    /// The node each captured pointer's events are sent to, instead of the node under it
    pub(crate) pointer_captures: SmallVec<[(BlitzPointerId, NodeId); 2]>,
    /// The node which is currently focussed (if any)
    pub(crate) focus_node_id: Option<NodeId>,
    /// The node which is currently active (if any)
    pub(crate) active_node_id: Option<NodeId>,
    /// The node which recieved a mousedown event (if any)
    pub(crate) mousedown_node_id: Option<NodeId>,
    // sarko patch: the last input was a pointer press, not a key: focus moved now (by the
    // click or by a script) shows no ring unless the element takes text (`:focus-visible`).
    pub(crate) sarko_pointer_focus: bool,
    /// sarko patch: the element with `:target`.
    pub(crate) sarko_target: Option<NodeId>,
    /// The timestamp of the last mousedown event (for double-click detection)
    pub(crate) last_mousedown_time: Option<Timestamp>,
    /// The position where mousedown occurred (for selection drags and double-click detection)
    pub(crate) mousedown_position: taffy::Point<f32>,
    /// How many clicks have been made in quick succession
    pub(crate) click_count: u16,
    /// Whether we're currently in a text selection drag (moved 2px+ from mousedown)
    pub(crate) drag_mode: DragMode,
    /// The scrollbar thumb currently under the pointer, if any
    pub(crate) hovered_scrollbar: Option<crate::node::ScrollbarRef>,
    /// The fade-out state of each scroll container whose overlay scrollbars are
    /// showing (it was scrolled, or the pointer left the thumb)
    pub(crate) scrollbar_activity: HashMap<NodeId, ScrollbarFade>,
    /// Whether and what kind of scroll animation is currently in progress
    pub(crate) scroll_animation: ScrollAnimationState,
    /// sarko patch: see scrolling.rs
    pub(crate) sarko_smooth: crate::scrolling::SmoothScrolls,
    /// Scrollers which have moved and are awaiting a `scrollend` event. Includes scrolls
    /// which have already ended but whose `scrollend` has not been queued yet.
    pub(crate) active_scroll_nodes: Vec<ScrollTarget>,
    /// Events which have been generated but not yet dispatched. Drained by the
    /// [`EventDriver`](crate::EventDriver).
    pub(crate) pending_events: EventQueue,
    /// Nodes being observed for layout size changes, refcounted per node.
    pub(crate) resize_observers: HashMap<NodeId, ResizeObserverEntry>,
    /// The trackpad scroll gesture under way, locked to its main axis
    pub(crate) wheel_gesture: WheelGesture,

    /// Text selection state (for non-input text)
    pub(crate) text_selection: TextSelection,
    /// sarko patch: the caret of an editing host (contenteditable), as (inline root, byte
    /// offset in its layout text). Set by the engine from the DOM selection; painted as a bar.
    pub caret: Option<(NodeId, usize)>,

    // TODO: collapse animating state into a bitflags
    /// Whether there are active CSS animations/transitions (so we should re-render every frame)
    pub(crate) has_active_animations: bool,
    /// Whether there is a `<canvas>` element in the DOM (so we should re-render every frame)
    pub(crate) has_canvas: bool,
    /// Whether there are subdocuments that are animating (so we should re-render every frame)
    pub(crate) subdoc_is_animating: bool,

    /// Map of id attribute values to node IDs for fast lookups.
    /// May contain multiple nodes for the same id: `get_element_by_id`
    /// returns the first in tree order.
    pub(crate) nodes_to_id: HashMap<String, SmallVec<[NodeId; 1]>>,
    /// sarko patch: parsed selectors for querySelector/matches/closest (query_selector.rs).
    pub(crate) selector_cache: crate::query_selector::SelectorCache,
    /// sarko patch: every live element whose local name has a '-' (custom elements), by name,
    /// in no order: `querySelector('x-app')` reads it instead of walking the document
    /// (query_selector.rs `query_tag_fast`). Kept by `create_node` and `remove_node_from_tree`
    /// (a node's name never changes); connectedness is checked at query time.
    pub(crate) tag_index: HashMap<LocalName, Vec<NodeId>>,
    /// sarko patch: parsed inline `<svg>`s by serialized source (node/svg.rs `parse_inline_svg`).
    #[cfg(feature = "svg")]
    pub(crate) svg_cache: HashMap<Box<str>, crate::node::SvgImageData>,
    /// sarko patch: inline `<svg>`s built by a forced layout, which has only their size
    /// (node/svg.rs `sarko_build_svg`); the next frame's resolve parses them.
    #[cfg(feature = "svg")]
    pub(crate) sarko_unparsed_svgs: std::collections::BTreeSet<NodeId>,
    /// sarko patch: inside `sarko_resolve_forced`: nothing is painted from this resolve.
    pub(crate) sarko_forced: bool,
    /// Map of `<style>` and `<link>` node IDs to their associated stylesheet
    pub(crate) nodes_to_stylesheet: BTreeMap<NodeId, DocumentStyleSheet>,
    /// sarko patch: the owners in `nodes_to_stylesheet` in document order, the order of the cascade
    /// and of `document.styleSheets`.
    pub(crate) sarko_sheet_order: Vec<NodeId>,
    /// sarko patch: sheets of `<style>`s in inert documents (cssom.rs `sarko_parse_inert_style`).
    pub(crate) sarko_inert_sheets: HashMap<NodeId, DocumentStyleSheet>,
    /// sarko patch: modal dialogs in the order they were shown (`sarko_set_state`).
    sarko_modals: Vec<NodeId>,
    /// Incremented whenever `nodes_to_stylesheet` changes (a stylesheet is
    /// added, replaced or removed), so that CSSOM wrappers can detect that
    /// their cached rule data is stale.
    pub(crate) stylesheet_generation: u64,
    /// Map from form control node ID's to their associated forms node ID's
    pub(crate) controls_to_form: HashMap<NodeId, NodeId>,
    /// Nodes that contain sub documents
    pub(crate) sub_document_nodes: HashSet<NodeId>,
    /// Load state (abort controller and in-flight request id) for each
    /// `<iframe>` element whose sub-document is loaded automatically
    pub(crate) iframe_loads: HashMap<NodeId, crate::iframe::IframeLoad>,
    /// Whether the DOM or focus changed since the accessibility tree was last pushed
    pub(crate) has_changes: bool,
    // sarko patch: a counter of the changes that set `has_changes` (never reset), so the
    // embedder can skip a forced reflow when nothing changed since the last one (getBoundingClientRect
    // in a loop resolved the whole tree per call), and the embedder's key for it.
    pub(crate) change_gen: u64,
    // sarko patch: a counter of tree and attribute changes anywhere, detached subtrees
    // included (change_gen counts only rendered ones), so live HTMLCollections know when to
    // recompute their items.
    pub tree_gen: u64,
    // sarko patch: bumped when an <iframe> enters or leaves the document, so the embedder's
    // frame list is re-queried only then (change_gen moves every animation frame).
    // ponytail: an iframe moved within the document does not bump it (frame order can go
    // stale until the next insert/remove); bump on moves if window.frames order matters.
    pub sarko_iframe_gen: u64,
    // sarko patch: bumped when the window's named elements (HTML 7.2.2.3: embed, form, img,
    // object with a name attribute) may have changed: one of them enters or leaves the
    // document, or its name attribute changes. The embedder caches window named lookups by
    // it (each miss was a document-wide query; frameworks probe window properties per event).
    pub sarko_named_gen: u64,
    // sarko patch: the <base> elements in the document, and a counter of their arrivals,
    // departures and href changes (see `sarko_base_key`).
    pub(crate) sarko_bases: u32,
    pub(crate) sarko_base_gen: u64,
    // sarko patch: set once any element of this document got an `on*` content attribute
    // (inline event handler), never cleared. Event dispatch in the embedder looks the handler
    // attribute up per node of the path only when it is set.
    pub sarko_inline_handlers: bool,
    // sarko patch: the parsed block of the next `style` attribute set, already computed by
    // `sarko_inline_style_set` (CSSOM setProperty), so the set skips the reparse.
    pub sarko_next_style_block: Option<style::properties::PropertyDeclarationBlock>,
    // sarko patch: scrollers moved so far (never reset), so an embedding document can tell
    // whether a wheel event it forwarded into this sub-document scrolled anything.
    pub sarko_scroll_count: u64,
    // sarko patch: nodes flagged SARKO_LIVE_KIDS whose child list changed since the embedder
    // last took them (may repeat; mutator.rs maybe_record_node).
    pub sarko_kids_changed: Vec<NodeId>,
    pub forced_layout_key: (u64, u64),
    /// sarko patch: like `forced_layout_key`, for the style-only forced resolve
    /// (`sarko_resolve_style_forced`).
    pub sarko_forced_style_key: (u64, u64),
    /// sarko patch: families of the web fonts registered so far (`register_web_font`), for
    /// the CSS Font Loading API's FontFaceSet.load()/check() on CSS-connected faces.
    pub web_font_families: Vec<String>,
    /// sarko patch: `@font-face` rules held back until the text needs them (net.rs).
    pub(crate) sarko_deferred_fonts: Vec<crate::net::DeferredFont>,
    pub(crate) sarko_seen_chars: crate::net::SeenChars,
    /// Set of changed nodes for updating the accessibility tree
    pub(crate) deferred_construction_nodes: Vec<ConstructionTask>,

    /// Nodes that contain custom widgets
    #[cfg(feature = "custom-widget")]
    pub(crate) custom_widget_nodes: HashSet<NodeId>,
    /// Rendering resources allocated by custom widgets that should be deallocated during the next render
    #[cfg(feature = "custom-widget")]
    pub(crate) pending_resource_deallocations: Vec<anyrender::ResourceId>,

    /// Cache of loaded images, keyed by URL. Allows reusing images across multiple
    /// elements without re-fetching from the network.
    pub(crate) image_cache: HashMap<String, ImageData>,

    /// Tracks in-flight image requests. When an image is being fetched, additional
    /// requests for the same URL are queued here instead of starting new fetches.
    /// Value is a list of (node_id, image_type) pairs waiting for the image.
    pub(crate) pending_images: HashMap<String, Vec<(NodeId, ImageType)>>,
    /// sarko patch: `<img>` request results for the embedder (HTML "update the image data"):
    /// load/error events to fire, and the last result per element for `complete` /
    /// `naturalWidth`. Cleared for an element when it starts a new load.
    pub sarko_image_events: Vec<(NodeId, bool)>,
    /// sarko patch: `<link>`s whose style sheet was requested since the embedder last looked: each
    /// request gets its own load/error event.
    pub sarko_sheet_requests: Vec<NodeId>,
    pub sarko_image_ok: HashMap<NodeId, bool>,
    /// sarko patch: each `<img>`'s selected source (resolved URL, pixel density, request policy).
    pub(crate) sarko_image_source: HashMap<NodeId, (String, f32, String)>,
    // sarko patch: the `image_cache` key of the pixels an element shows (not of what it asks for
    // now), and the response URL of the images that were redirected (sarko_image_origin).
    pub(crate) sarko_image_shown: HashMap<NodeId, String>,
    pub(crate) sarko_image_from: HashMap<String, String>,
    /// sarko patch: `<style>` elements whose sheet must be (re)built, parsed lazily by
    /// `flush_pending_styles` (before style resolution, CSSOM access and the embedder's
    /// event tick) instead of on every mutation batch. Shadow styles are rewritten (scoped,
    /// deduplicated) right after insertion; parsing each intermediate text cost Reddit a
    /// 95 KB parse per component instance (~30% of its main thread).
    pub sarko_pending_styles: Vec<NodeId>,

    /// Nodes whose `background-image`/`mask-image` layers need flushing to
    /// dedicated storage on the node because their style changed (populated by
    /// the style traversal and by pseudo-element box construction).
    pub(crate) pending_style_image_nodes: Vec<NodeId>,

    // Tracks in-flight "critical" resources (e.g. stylesheets linked from the `<head>`),
    // keyed by request id
    pub(crate) pending_critical_resources: HashSet<usize>,
    /// sarko patch: in-flight `<link rel=stylesheet>` fetches whose media matches, as
    /// (request id, link element), wherever the link is; the embedder makes parser scripts
    /// wait for them (HTML "a style sheet that is blocking scripts"). Unlike
    /// `pending_critical_resources` it is never released early.
    pub sarko_pending_sheets: Vec<(usize, NodeId)>,

    // Service providers
    /// Network provider. Can be used to fetch assets.
    pub net_provider: Arc<dyn NetProvider>,
    /// Navigation provider. Can be used to navigate to a new page (bubbles up the event
    /// on e.g. clicking a Link)
    pub navigation_provider: Arc<dyn NavigationProvider>,
    /// Shell provider. Can be used to request a redraw or set the cursor icon
    pub shell_provider: Arc<dyn ShellProvider>,
    /// HTML parser provider. Used to parse HTML for setInnerHTML
    pub html_parser_provider: Arc<dyn HtmlParserProvider>,
    /// Carried on every sub-resource `Request` this document issues; aborting
    /// it cancels all in-flight fetches tied to this document. Set via
    /// [`DocumentConfig::abort_signal`].
    pub(crate) abort_signal: Option<AbortSignal>,
    /// Devtools provider notified of DOM mutations. Set via
    /// [`DocumentConfig::devtools_provider`] or [`Self::set_devtools_provider`].
    #[cfg(feature = "devtools")]
    pub(crate) devtools_provider: Option<Arc<dyn blitz_traits::devtools::DevtoolsProvider>>,
    /// Title shown for this document in devtools (instead of its `<title>`).
    /// Set via [`Self::set_devtools_title`].
    #[cfg(feature = "devtools")]
    pub(crate) devtools_title: Option<String>,
    /// Reusable buffers for document-wide passes.
    pub(crate) scratch: DocumentScratch,
}

/// Buffers reused across runs of document-wide passes to avoid reallocating
/// them. Recursive passes use them as stacks: each level pushes above the
/// length it found and truncates back to it before returning.
#[derive(Default)]
pub(crate) struct DocumentScratch {
    /// `(paint order, node)` pairs of the paint lists under construction in
    /// `build_paint_tree_impl`.
    pub(crate) keyed_children: Vec<((i32, i32), NodeId)>,
    /// sarko patch: layout ancestors that an out-of-flow box is hoisted past, in this walk.
    pub(crate) hoisted_through: std::collections::HashSet<NodeId>,
    /// sarko patch: list markers and counter text from the last counter walk.
    pub(crate) counters: crate::layout::counters::CounterCache,
    /// sarko patch: an @counter-style in effect changed (Stylo's flush): the next counter walk
    /// runs even if no box is constructed.
    pub(crate) counter_styles_changed: bool,
    /// sarko patch: the size containers of the document and the size their contents were styled
    /// for, `None` before the first layout (layout/container_query.rs).
    pub(crate) containers: std::collections::HashMap<NodeId, Option<crate::layout::container_query::ContainerSize>>,
    /// sarko patch: see `BaseDocument::sarko_scroll_boxes`.
    pub(crate) scroll_boxes: std::collections::HashSet<NodeId>,
    /// sarko patch: the next style pass is the first one that knows a container's size.
    pub(crate) first_container_size: bool,
    /// sarko patch: the next style pass is for resized containers: animations inside compute
    /// their keyframes again (`cqw`).
    pub(crate) container_resized: bool,
}

bitflags! {
    /// Document-wide work for the next [`resolve`](BaseDocument::resolve_frame).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub(crate) struct DocumentFlags: u8 {
        /// Recompute the transform and scrollable overflow of every node, not
        /// only of the damaged ones. Both are kept in device pixels, so a scale
        /// change makes them stale throughout the tree.
        const RESOLVE_ALL_TRANSFORMS = 0b0000_0001;
    }
}

impl BaseDocument {
    /// Create a new (empty) [`BaseDocument`] with the specified configuration
    pub fn new(config: DocumentConfig) -> Self {
        init_stylo_prefs();

        static ID_GENERATOR: AtomicUsize = AtomicUsize::new(1);

        let id = ID_GENERATOR.fetch_add(1, Ordering::SeqCst);

        let font_ctx = config
            .font_ctx
            .map(|mut font_ctx| {
                font_ctx.source_cache.make_shared();
                // font_ctx.collection.make_shared();
                font_ctx
            })
            .unwrap_or_else(|| {
                use parley::fontique::{Collection, CollectionOptions, SourceCache};
                let mut font_ctx = FontContext {
                    source_cache: SourceCache::new_shared(),
                    collection: Collection::new(CollectionOptions {
                        shared: false,
                        system_fonts: cfg!(all(
                            feature = "system-fonts",
                            not(target_arch = "wasm32")
                        )),
                    }),
                };
                font_ctx
                    .collection
                    .register_fonts(Blob::new(Arc::new(crate::BULLET_FONT) as _), None);
                font_ctx
            });
        let font_ctx = Arc::new(Mutex::new(font_ctx));

        let viewport = config.viewport.unwrap_or_default();
        let media_type = config.media_type.unwrap_or_else(MediaType::screen);
        let device = make_device(&viewport, media_type.clone(), font_ctx.clone());
        let stylist = Stylist::new(device, QuirksMode::NoQuirks);
        let snapshots = SnapshotMap::new();
        let nodes = Box::new(NodeTree::new());
        let guard = SharedRwLock::new();
        let nodes_to_id = HashMap::new();

        let base_url = config
            .base_url
            .and_then(|url| DocumentUrl::from_str(&url).ok())
            .unwrap_or_default();

        let net_provider = config
            .net_provider
            .unwrap_or_else(|| Arc::new(DummyNetProvider));
        let navigation_provider = config
            .navigation_provider
            .unwrap_or_else(|| Arc::new(DummyNavigationProvider));
        let shell_provider = config
            .shell_provider
            .unwrap_or_else(|| Arc::new(DummyShellProvider));
        let html_parser_provider = config
            .html_parser_provider
            .unwrap_or_else(|| Arc::new(DummyHtmlParserProvider));

        let (tx, rx) = channel();

        let mut doc = Self {
            id,
            tx,
            rx: Some(rx),

            guard,
            nodes,
            root_node_id: NodeId::default(),
            stylist,
            animations: DocumentAnimationSet::default(),
            snapshots,
            nodes_to_id,
            selector_cache: Default::default(),
            tag_index: HashMap::new(),
            #[cfg(feature = "svg")]
            svg_cache: Default::default(),
            #[cfg(feature = "svg")]
            sarko_unparsed_svgs: Default::default(),
            sarko_forced: false,
            viewport,
            media_type,
            pending_device_changes: DeviceChanges::empty(),
            flags: DocumentFlags::empty(),
            style_threading: config.style_threading,
            incremental_layout: config.incremental.unwrap_or(true),
            sarko_rounded_k: 0.0,
            sarko_round_all: false,
            sarko_vertical: false,
            sarko_clamps: Vec::new(),
            sarko_clamp_seen: Vec::new(),
            sarko_positioned: Default::default(),
            time_origin: config.time_origin,
            frame_time: config.time_origin,
            subdocument_depth: config.subdocument_depth,
            devtool_settings: DevtoolSettings::default(),
            sarko_base: base_url.clone(),
            url: base_url,
            sarko_about: 0,
            nodes_to_stylesheet: BTreeMap::new(),
            sarko_sheet_order: Vec::new(),
            sarko_inert_sheets: HashMap::new(),
            sarko_modals: Vec::new(),
            stylesheet_generation: 0,
            font_ctx,
            #[cfg(feature = "parallel-construct")]
            thread_font_contexts: ThreadLocal::new(),
            layout_ctx: parley::LayoutContext::new(),
            inline_scratch: InlineBuilderScratch::default(),
            sarko_bidi_seen: false,

            hover_node_id: None,
            drag_target_node_id: None,
            hover_hit_node_id: None,
            hover_node_is_text: false,
            last_client_pointer_position: None,
            sarko_hover_from: None,
            sarko_hover_removed: false,
            sarko_anim_sheet: None,
            focus_node_id: None,
            active_node_id: None,
            mousedown_node_id: None,
            sarko_pointer_focus: false,
            sarko_target: None,
            has_active_animations: false,
            subdoc_is_animating: false,
            has_canvas: false,
            sub_document_nodes: HashSet::new(),
            iframe_loads: HashMap::new(),

            #[cfg(feature = "custom-widget")]
            custom_widget_nodes: HashSet::new(),
            #[cfg(feature = "custom-widget")]
            pending_resource_deallocations: Vec::new(),

            has_changes: false,
            change_gen: 0,
            tree_gen: 0, // sarko patch: see tree_gen
            sarko_iframe_gen: 0,
            sarko_named_gen: 0,
            sarko_bases: 0, // sarko patch
            sarko_base_gen: 0,
            sarko_inline_handlers: false,
            sarko_next_style_block: None,
            sarko_scroll_count: 0, // sarko patch: see sarko_scroll_count
            sarko_kids_changed: Vec::new(),
            forced_layout_key: (0, 0),
            sarko_forced_style_key: (0, 0),
            web_font_families: Vec::new(),
            sarko_deferred_fonts: Vec::new(),
            sarko_seen_chars: Default::default(),
            deferred_construction_nodes: Vec::new(),
            image_cache: HashMap::new(),
            pending_images: HashMap::new(),
            sarko_image_events: Vec::new(),
            sarko_sheet_requests: Vec::new(),
            sarko_image_ok: HashMap::new(),
            sarko_image_source: HashMap::new(),
            sarko_image_shown: HashMap::new(),
            sarko_image_from: HashMap::new(),
            sarko_pending_styles: Vec::new(),
            pending_style_image_nodes: Vec::new(),
            pending_critical_resources: HashSet::new(),
            sarko_pending_sheets: Vec::new(),
            controls_to_form: HashMap::new(),
            net_provider,
            navigation_provider,
            shell_provider,
            html_parser_provider,
            abort_signal: config.abort_signal,
            #[cfg(feature = "devtools")]
            devtools_provider: config.devtools_provider,
            #[cfg(feature = "devtools")]
            devtools_title: None,
            last_mousedown_time: None,
            mousedown_position: taffy::Point::ZERO,
            click_count: 0,
            drag_mode: DragMode::None,
            pointer_captures: SmallVec::new(),
            hovered_scrollbar: None,
            scrollbar_activity: HashMap::new(),
            scroll_animation: ScrollAnimationState::None,
            sarko_smooth: Default::default(), // sarko patch
            active_scroll_nodes: Vec::new(),
            pending_events: EventQueue::default(),
            resize_observers: HashMap::new(),
            wheel_gesture: WheelGesture::default(),
            text_selection: TextSelection::default(),
            caret: None,
            scratch: DocumentScratch::default(),
        };

        // Initialise document with root Document node
        doc.root_node_id = doc.create_node(NodeData::Document(Box::default()));
        doc.root_node_mut().flags.insert(NodeFlags::IS_IN_DOCUMENT);

        for sheet in config.ua_stylesheets {
            doc.add_user_agent_stylesheet(sheet);
        }

        // Stylo data on the root node container is needed to render the node
        let stylo_element_data = StyloElementData {
            styles: ElementStyles {
                primary: Some(
                    ComputedValues::initial_values_with_font_override(Font::initial_values())
                        .to_arc(),
                ),
                ..Default::default()
            },
            ..Default::default()
        };
        let stylo_data = doc.root_node_mut().stylo_element_data_mut();
        *stylo_data.ensure_init_mut() = stylo_element_data;

        doc
    }

    /// Set the Document's networking provider
    pub fn set_net_provider(&mut self, net_provider: Arc<dyn NetProvider>) {
        self.net_provider = net_provider;
    }

    /// Set the Document's navigation provider
    pub fn set_navigation_provider(&mut self, navigation_provider: Arc<dyn NavigationProvider>) {
        self.navigation_provider = navigation_provider;
    }

    /// Set the Document's shell provider
    pub fn set_shell_provider(&mut self, shell_provider: Arc<dyn ShellProvider>) {
        self.shell_provider = shell_provider;
    }

    /// Set (or clear) the Document's devtools provider, which is notified of DOM mutations
    #[cfg(feature = "devtools")]
    pub fn set_devtools_provider(
        &mut self,
        devtools_provider: Option<Arc<dyn blitz_traits::devtools::DevtoolsProvider>>,
    ) {
        self.devtools_provider = devtools_provider;
    }

    /// The title shown for this document in devtools, if overridden with
    /// [`Self::set_devtools_title`]
    #[cfg(feature = "devtools")]
    pub fn devtools_title(&self) -> Option<&str> {
        self.devtools_title.as_deref()
    }

    /// Set (or clear) the title shown for this document in devtools (e.g. as
    /// the CDP target title). Defaults to the document's `<title>`, which an
    /// application's UI document may use for its window title instead.
    #[cfg(feature = "devtools")]
    pub fn set_devtools_title(&mut self, title: Option<String>) {
        self.devtools_title = title;
    }

    /// Set the Document's html parser provider
    pub fn set_html_parser_provider(&mut self, html_parser_provider: Arc<dyn HtmlParserProvider>) {
        self.html_parser_provider = html_parser_provider;
    }

    /// Set base url for resolving linked resources (stylesheets, images, fonts, etc)
    pub fn set_base_url(&mut self, url: &str) {
        self.url = DocumentUrl::from(Url::parse(url).unwrap());
        self.sarko_update_base(); // sarko patch: a relative <base href> follows it
    }

    /// sarko patch: find the document base URL again: a `<base>` came, went or changed its
    /// href, or the document URL changed. Walks only while the document has a `<base>`, and
    /// stops at the first one with an href (normally in the head).
    pub(crate) fn sarko_update_base(&mut self) {
        let mut stack = if self.sarko_bases > 0 { vec![self.root_node().id] } else { Vec::new() };
        let mut found = None;
        while let Some(node) = stack.pop().and_then(|id| self.get_node(id)) {
            if node.flags.is_in_document() && node.data.is_element_with_tag_name(&local_name!("base")) {
                if let Some(href) = node.attr(local_name!("href")) {
                    found = self.url.resolve_relative(href);
                    break;
                }
            }
            stack.extend(node.children.iter().rev().copied());
        }
        self.sarko_base = found.map_or_else(|| self.url.clone(), Into::into);
    }

    /// The base url used for resolving linked resources (stylesheets, images, fonts, etc)
    pub fn base_url(&self) -> &Url {
        &self.url
    }

    pub fn guard(&self) -> &SharedRwLock {
        &self.guard
    }

    pub fn tree(&self) -> &NodeTree {
        &self.nodes
    }

    pub fn id(&self) -> usize {
        self.id
    }

    /// Wrapper around [`crate::net::stamped_request`]. Use the free function
    /// when `&self` would conflict with a held `&mut` borrow on a field.
    pub(crate) fn build_request(&self, url: url::Url) -> Request {
        crate::net::stamped_request(url, self.abort_signal.as_ref())
    }

    /// Fetch the image at `url` for `node_id`, unless it is already being fetched,
    /// in which case `node_id` is queued for it. Callers check `image_cache` first.
    /// sarko patch: record an `<img>` request result (see `sarko_image_events`).
    pub(crate) fn sarko_image_result(&mut self, node_id: NodeId, ok: bool) {
        // a video's poster is not the video: no load or error event for it
        if self.nodes.get(node_id).is_some_and(|n| n.data.is_element_with_tag_name(&local_name!("video"))) {
            return;
        }
        self.sarko_image_ok.insert(node_id, ok);
        self.sarko_image_events.push((node_id, ok));
    }

    /// sarko patch: `<img>` requests or their events are outstanding (they delay window `load`;
    /// `loading=lazy` ones do not, per HTML).
    pub fn sarko_images_loading(&self) -> bool {
        let lazy = |id: NodeId| {
            self.nodes.get(id).and_then(|n| n.attr(local_name!("loading"))).is_some_and(|v| v.eq_ignore_ascii_case("lazy"))
        };
        !self.sarko_image_events.is_empty()
            || self.pending_images.values().flatten().any(|&(id, ref k)| matches!(k, ImageType::Image) && !lazy(id))
    }

    /// sarko patch: `sarko_pending_sheets` whose `<link>` is still in the document: removing it
    /// cancels its hold on scripts and `load`.
    pub fn sarko_live_pending_sheets(&self) -> impl Iterator<Item = (usize, NodeId)> + '_ {
        self.sarko_pending_sheets.iter().copied().filter(|&(_, n)| self.nodes.get(n).is_some_and(|n| n.flags.is_in_document()))
    }

    /// sarko patch: `<img>` state for the embedder: (natural width, natural height, state) with
    /// state 0 = no request (no src), 1 = loading, 2 = completely available, 3 = broken.
    pub fn sarko_image_state(&self, node_id: NodeId) -> (u32, u32, u8) {
        let Some(node) = self.get_node(node_id) else { return (0, 0, 0) };
        let loading = self.pending_images.values().any(|w| w.iter().any(|(n, k)| *n == node_id && matches!(k, ImageType::Image)));
        // Natural size in CSS px: image px over the selected source's density. An SVG without
        // declared dimensions gets the default sizing of a 300x150 object (not density
        // corrected, per HTML).
        let d = self.sarko_image_density(node_id);
        let corrected = |v: f32| v / d;
        let (w, h) = match node.element_data().and_then(|e| e.image_data()) {
            Some(crate::node::ImageData::Raster(r)) => (corrected(r.width as f32), corrected(r.height as f32)),
            #[cfg(feature = "svg")]
            Some(crate::node::ImageData::Svg(svg)) => {
                let ratio = svg.viewbox_aspect_ratio().filter(|r| r.is_finite() && *r > 0.0);
                match (svg.intrinsic_width().map(corrected), svg.intrinsic_height().map(corrected)) {
                    (Some(w), Some(h)) => (w, h),
                    (Some(w), None) => (w, ratio.map_or(150.0, |r| w / r)),
                    (None, Some(h)) => (ratio.map_or(300.0, |r| h * r), h),
                    (None, None) => ratio.map_or((300.0, 150.0), |r| if r >= 2.0 { (300.0, 300.0 / r) } else { (150.0 * r, 150.0) }),
                }
            }
            _ => (0.0, 0.0),
        };
        let size = (w.round() as u32, h.round() as u32);
        match (loading, self.sarko_image_ok.get(&node_id)) {
            (true, _) => (0, 0, 1),
            (false, Some(true)) => (size.0, size.1, 2),
            (false, Some(false)) => (0, 0, 3),
            (false, None) => (size.0, size.1, if size.0 > 0 { 2 } else { 0 }),
        }
    }

    /// sarko patch: how `<img>` `node_id` asks for `url`: "" plainly, "anonymous " or "include "
    /// as a CORS request (`crossorigin`). In front of the URL it is the image's key in
    /// `image_cache` and `pending_images`: the two answers are not interchangeable.
    pub(crate) fn sarko_cors_key(&self, node_id: NodeId, url: &url::Url) -> &'static str {
        let img = self.get_node(node_id).is_some_and(|n| n.data.is_element_with_tag_name(&local_name!("img")));
        if !img || !matches!(url.scheme(), "http" | "https") {
            return "";
        }
        match self.sarko_image_policy(node_id).split(' ').next() {
            Some("anonymous") => "anonymous ",
            Some("include") => "include ",
            _ => "",
        }
    }

    /// sarko patch: where the pixels an `<img>` shows came from. None: no image known.
    /// Some(None): from a CORS request, which any page may read. Some(Some(url)): the response URL.
    pub fn sarko_image_origin(&self, node_id: NodeId) -> Option<Option<&str>> {
        let key = self.sarko_image_shown.get(&node_id)?;
        if key.starts_with("anonymous ") || key.starts_with("include ") {
            return Some(None);
        }
        Some(Some(self.sarko_image_from.get(key).unwrap_or(key)))
    }

    pub(crate) fn fetch_image(&mut self, url: url::Url, node_id: NodeId, image_type: ImageType) {
        let cors = if matches!(image_type, ImageType::Image) { self.sarko_cors_key(node_id, &url) } else { "" };
        let key = format!("{cors}{url}");
        if matches!(image_type, ImageType::Image) {
            self.sarko_image_ok.remove(&node_id); // sarko patch: a new request starts
        }
        let waiting = (node_id, image_type);
        if let Some(waiting_list) = self.pending_images.get_mut(&key) {
            #[cfg(feature = "tracing")]
            tracing::info!("Image {url} already pending, queueing node {node_id}");
            if !waiting_list.contains(&waiting) {
                waiting_list.push(waiting);
            }
            return;
        }

        #[cfg(feature = "tracing")]
        tracing::info!("Fetching image {url}");
        self.pending_images.insert(key, vec![waiting]);
        let mut request = crate::net::sarko_image_request(self.build_request(url));
        if !cors.is_empty() {
            request.headers.insert(crate::net::SARKO_CROSSORIGIN_HEADER, cors.trim().parse().unwrap());
        }
        let mut handler = ImageHandler::new(image_type, self.font_ctx.clone());
        handler.sarko_cors = cors;
        self.net_provider.fetch(
            self.id(),
            request,
            ResourceHandler::boxed(
                self.tx.clone(),
                self.id(),
                None, // Don't pass node_id, we'll handle it via pending_images
                self.shell_provider.clone(),
                handler,
            ),
        );
    }

    pub fn favicon_url(&self) -> Option<String> {
        self.tree().iter().find_map(|(_, node)| {
            let data = &node.data;
            if !data.is_element_with_tag_name(&local_name!("link")) {
                return None;
            }
            let rel = data.attr(local_name!("rel"))?;
            if !rel
                .split_ascii_whitespace()
                .any(|v| v.eq_ignore_ascii_case("icon"))
            {
                return None;
            }
            data.attr(local_name!("href")).map(|s| s.to_string())
        })
    }

    pub fn get_node(&self, node_id: NodeId) -> Option<&Node> {
        self.nodes.get(node_id)
    }

    pub fn get_node_mut(&mut self, node_id: NodeId) -> Option<&mut Node> {
        self.nodes.get_mut(node_id)
    }

    pub fn get_focussed_node_id(&self) -> Option<NodeId> {
        self.focus_node_id
            .or(self.try_root_element().map(|el| el.id))
    }

    pub fn mutate<'doc>(&'doc mut self) -> DocumentMutator<'doc> {
        DocumentMutator::new(self)
    }

    /// Run an event's default action. `default_prevented` says whether a handler prevented
    /// it, in which case only state that must follow every event is updated.
    ///
    /// Events generated in the process (focus, input, click, ...) are queued with
    /// [`queue_event`](Self::queue_event).
    pub fn handle_dom_event(&mut self, event: &mut DomEvent, default_prevented: bool) {
        handle_dom_event(self, event, default_prevented)
    }

    /// Queue an event to be dispatched by an [`EventDriver`](crate::EventDriver).
    ///
    /// Events are queued rather than dispatched so that anything with access to the
    /// document (default actions, state changes such as
    /// [`set_focus_to`](Self::set_focus_to), embedder code) can generate them without
    /// access to a driver.
    ///
    /// A `scroll` or `resize` event replaces an event of the same kind for the same target
    /// at the back of the queue, so several of them queued before the queue is drained
    /// dispatch one event with the latest data. Only the back of the queue is considered,
    /// which keeps these events in order relative to other events.
    pub fn queue_event(&mut self, event: DomEvent) {
        self.pending_events.push(event);
    }

    /// [Queue](Self::queue_event) an event generated by the engine itself
    pub(crate) fn queue_ua_event(
        &mut self,
        target: NodeId,
        data: DomEventData,
        timestamp: Timestamp,
    ) {
        self.queue_event(DomEvent::new(
            target,
            data,
            EventDispatchSource::UserAgent,
            timestamp,
        ));
    }

    /// Take the next queued event (see [`queue_event`](Self::queue_event)), discarding
    /// events whose target node has been dropped since they were queued.
    ///
    /// A node that was only detached from the tree still exists and still gets its events,
    /// as an event can be dispatched to a node that is not in the document.
    pub fn pop_pending_event(&mut self) -> Option<DomEvent> {
        loop {
            let event = self.pending_events.pop()?;
            if self.nodes.contains_key(event.target) {
                return Some(event);
            }
        }
    }

    /// sarko patch: see EventDriver::sarko_flush_scrolls
    pub fn sarko_has_scroll_events(&self) -> bool {
        self.pending_events.has_scrolls()
    }

    /// sarko patch: see EventDriver::sarko_flush_scrolls
    pub(crate) fn sarko_take_scroll_events(&mut self) -> std::collections::VecDeque<DomEvent> {
        self.pending_events.take_scrolls()
    }

    /// Whether there are queued events waiting to be dispatched
    pub fn has_pending_events(&self) -> bool {
        !self.pending_events.is_empty()
    }

    /// Observe `node_id` for layout size changes. Observations are reference-counted per node:
    /// each call to `observe_resize` should be paired with a matching [`unobserve_resize`](Self::unobserve_resize).
    /// A node stays observed while detached from the document, and is automatically unobserved
    /// when it is dropped.
    pub fn observe_resize(&mut self, node_id: NodeId) {
        self.resize_observers
            .entry(node_id)
            .and_modify(|entry| entry.count = entry.count.saturating_add(1))
            .or_insert(ResizeObserverEntry {
                count: 1,
                last_size: None,
            });
    }

    /// Stop observing `node_id` for layout size changes (decrements its observer count and
    /// removes the entry once the count reaches zero).
    pub fn unobserve_resize(&mut self, node_id: NodeId) {
        if let std::collections::hash_map::Entry::Occupied(mut entry) =
            self.resize_observers.entry(node_id)
        {
            if entry.get().count <= 1 {
                entry.remove();
            } else {
                entry.get_mut().count -= 1;
            }
        }
    }

    /// Check all resize-observed nodes against their latest resolved layout and queue
    /// `DomEventData::Resize` events for any whose size changed (or which have not yet reported).
    pub(crate) fn check_resize_observers(&mut self) {
        if self.resize_observers.is_empty() {
            return;
        }

        let nodes = &self.nodes;
        let pending_events = &mut self.pending_events;
        self.resize_observers.retain(|&node_id, entry| {
            // The node was dropped: stop observing it
            let Some(node) = nodes.get(node_id) else {
                return false;
            };
            // A detached node stays observed, as it may be re-attached
            if !node.flags.is_in_document() {
                return true;
            }

            let layout = node.final_layout();
            #[cfg(feature = "writing-mode")]
            let vertical = node.layout_data().writing_mode.is_vertical();
            #[cfg(not(feature = "writing-mode"))]
            let vertical = false;

            let (border_box_width, border_box_height, content_box_width, content_box_height) =
                if vertical {
                    (
                        layout.size.height,
                        layout.size.width,
                        layout.content_box_height(),
                        layout.content_box_width(),
                    )
                } else {
                    (
                        layout.size.width,
                        layout.size.height,
                        layout.content_box_width(),
                        layout.content_box_height(),
                    )
                };

            let current = BlitzResizeEvent {
                border_box_width,
                border_box_height,
                content_box_width,
                content_box_height,
            };

            if entry.last_size != Some(current) {
                entry.last_size = Some(current);
                pending_events.push(DomEvent::new(
                    node_id,
                    DomEventData::Resize(current),
                    EventDispatchSource::UserAgent,
                    self.frame_time,
                ));
            }
            true
        });
    }

    pub fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    /// Find the label's bound input elements:
    /// the element id referenced by the "for" attribute of a given label element
    /// or the first input element which is nested in the label
    /// Note that although there should only be one bound element,
    /// we return all possibilities instead of just the first
    /// in order to allow the caller to decide which one is correct
    pub fn label_bound_input_element(&self, label_node_id: NodeId) -> Option<&Node> {
        let label_element = self.nodes[label_node_id].element_data()?;
        if let Some(target_element_dom_id) = label_element.attr(local_name!("for")) {
            TreeTraverser::new(self)
                .filter_map(|id| {
                    let node = self.get_node(id)?;
                    let element_data = node.element_data()?;
                    if element_data.name.local != local_name!("input") {
                        return None;
                    }
                    let id = element_data.id.as_ref()?;
                    if *id == *target_element_dom_id {
                        Some(node)
                    } else {
                        None
                    }
                })
                .next()
        } else {
            TreeTraverser::new_with_root(self, label_node_id)
                .filter_map(|child_id| {
                    let node = self.get_node(child_id)?;
                    let element_data = node.element_data()?;
                    if element_data.name.local == local_name!("input") {
                        Some(node)
                    } else {
                        None
                    }
                })
                .next()
        }
    }

    pub fn toggle_checkbox(el: &mut ElementData) -> bool {
        let Some(is_checked) = el.checkbox_input_checked() else {
            return false;
        };
        let _ = is_checked;
        let checked = !el.sarko_checkedness(); // sarko patch: HTML checkedness, dirty flag
        el.sarko_set_checkedness(checked, true);

        checked
    }

    pub fn toggle_radio(&mut self, radio_set_name: String, target_radio_id: NodeId) {
        let radio_ids: Vec<NodeId> = self
            .nodes
            .iter()
            .filter_map(|(i, node)| {
                let el = node.data.downcast_element()?;
                (el.attr(local_name!("name")) == Some(&radio_set_name)
                    && el.checkbox_input_checked().is_some())
                .then_some(i)
            })
            .collect();

        for i in radio_ids {
            let checked = i == target_radio_id;
            self.snapshot_node_and(i, ElementState::CHECKED, |node| {
                if let Some(el) = node.element_data_mut() {
                    el.sarko_set_checkedness(checked, checked); // sarko patch: checkedness
                }
                node.mark_ancestors_dirty();
            });
        }
    }

    /// Toggle the `open` attribute of a `<details>` element, expanding or
    /// collapsing it. This is the default action triggered when the element's
    /// first `<summary>` child is activated.
    pub fn toggle_details_open(&mut self, details_id: NodeId) {
        use crate::qual_name;

        let node = &self.nodes[details_id];
        if !node.data.is_element_with_tag_name(&local_name!("details")) {
            return;
        }
        let is_open = node.data.has_attr(local_name!("open"));

        // Note: HTML attributes are in the empty (null) namespace, so the
        // QualName must not use the html namespace here, else it won't match
        // an `open` attribute created by the HTML parser.
        let mut mutator = self.mutate();
        if is_open {
            mutator.clear_attribute(details_id, qual_name!("open"));
        } else {
            mutator.set_attribute(details_id, qual_name!("open"), "");
        }
        drop(mutator);

        self.shell_provider.request_redraw();
    }

    pub fn set_style_property(&mut self, node_id: NodeId, name: &str, value: &str) {
        let node = &mut self.nodes[node_id];
        let did_change = node.element_data_mut().unwrap().set_style_property(
            name,
            value,
            &self.guard,
            self.sarko_base.url_extra_data(),
        );
        if did_change {
            node.set_restyle_hint(RestyleHint::RESTYLE_STYLE_ATTRIBUTE);
        }
    }

    pub fn remove_style_property(&mut self, node_id: NodeId, name: &str) {
        let node = &mut self.nodes[node_id];
        let did_change = node.element_data_mut().unwrap().remove_style_property(
            name,
            &self.guard,
            self.sarko_base.url_extra_data(),
        );
        if did_change {
            node.set_restyle_hint(RestyleHint::RESTYLE_STYLE_ATTRIBUTE);
        }
    }

    pub fn sub_document_node_ids(&self) -> Vec<NodeId> {
        self.sub_document_nodes.iter().copied().collect()
    }

    pub fn set_sub_document(&mut self, node_id: NodeId, mut sub_document: Box<dyn Document>) {
        sub_document.inner_mut().rebase_clock(self.frame_time);
        self.nodes[node_id]
            .element_data_mut()
            .unwrap()
            .set_sub_document(sub_document);
        self.sub_document_nodes.insert(node_id);
    }

    pub fn remove_sub_document(&mut self, node_id: NodeId) {
        self.nodes[node_id]
            .element_data_mut()
            .unwrap()
            .remove_sub_document();
        self.sub_document_nodes.remove(&node_id);
        if let Some(load) = self.iframe_loads.remove(&node_id) {
            load.abort_controller.abort();
        }
    }

    /// Poll all sub-documents (see [`Document::poll`]), allowing them to make progress
    /// on any pending async operations (e.g. JavaScript timers). Hosts which poll a
    /// wrapper around a [`BaseDocument`] should call this from their `poll` implementation.
    ///
    /// Returns `true` if any sub-document reported changes.
    pub fn poll_subdocuments(&mut self, waker: Option<&Waker>) -> bool {
        let mut has_changes = false;
        for node_id in self.sub_document_nodes.iter().copied() {
            let Some(sub_doc) = self
                .nodes
                .get_mut(node_id)
                .and_then(|node| node.subdoc_mut())
            else {
                continue;
            };
            let task_context = waker.map(TaskContext::from_waker);
            has_changes |= sub_doc.poll(task_context);
        }
        has_changes
    }

    #[cfg(feature = "custom-widget")]
    pub fn custom_widget_node_ids(&self) -> Vec<NodeId> {
        self.custom_widget_nodes.iter().copied().collect()
    }

    #[cfg(feature = "custom-widget")]
    pub fn take_pending_resource_deallocations(&mut self) -> Vec<anyrender::ResourceId> {
        std::mem::take(&mut self.pending_resource_deallocations)
    }

    #[cfg(feature = "custom-widget")]
    pub fn set_custom_widget(&mut self, node_id: NodeId, widget: Box<dyn crate::Widget>) {
        self.nodes[node_id]
            .element_data_mut()
            .unwrap()
            .set_custom_widget(widget);
        self.custom_widget_nodes.insert(node_id);
    }

    #[cfg(feature = "custom-widget")]
    pub fn remove_custom_widget(&mut self, node_id: NodeId) {
        let resources_to_deallocate = self.nodes[node_id]
            .element_data_mut()
            .unwrap()
            .remove_custom_widget();
        self.pending_resource_deallocations
            .extend_from_slice(&resources_to_deallocate);
        self.custom_widget_nodes.remove(&node_id);
    }

    pub fn root_node(&self) -> &Node {
        &self.nodes[self.root_node_id]
    }

    pub fn root_node_mut(&mut self) -> &mut Node {
        &mut self.nodes[self.root_node_id]
    }

    pub fn try_root_element(&self) -> Option<&Node> {
        self.root_node().first_element_child()
    }

    pub fn root_element(&self) -> &Node {
        self.try_root_element().unwrap()
    }

    pub fn create_node(&mut self, node_data: NodeData) -> NodeId {
        let tree_ptr = self.nodes.as_mut() as *mut NodeTree;
        let guard = self.guard.clone();
        let tag = match &node_data {
            NodeData::Element(e) if e.name.local.contains('-') => Some(e.name.local.clone()),
            _ => None,
        };

        let id = self
            .nodes
            .insert_with_key(|id| Node::new(tree_ptr, id, guard, node_data));
        if let Some(tag) = tag {
            self.tag_index.entry(tag).or_default().push(id);
        }

        self.has_changes = true;
        self.change_gen += 1; // sarko patch: see change_gen
        id
    }

    /// sarko patch: take `node_id` out of `block`'s list of out-of-flow boxes.
    pub(crate) fn unhoist(&self, block: NodeId, node_id: NodeId) {
        if let Some(e) = self.nodes.get(block).and_then(|n| n.extra()) {
            e.hoisted_children.borrow_mut().retain(|id| *id != node_id);
        }
    }

    /// Remove a node from the node tree, clearing any interaction state
    /// (hover/active/focus/mousedown/selection/drag/scrollbar) that references
    /// it so that stale NodeIds are never dereferenced after the slot is freed.
    pub(crate) fn remove_node_from_tree(&mut self, node_id: NodeId) -> Option<Node> {
        self.clear_interaction_state_for_removed_node(node_id);
        // sarko patch: leave the containing block's hoisted list too, which outlives the node's
        // parent when the block is further up: the next layout indexed the freed slot.
        if let Some(block) = self.nodes.get(node_id).and_then(|n| n.oof_containing_block()) {
            self.unhoist(block, node_id);
        }
        if !self.sarko_inert_sheets.is_empty() {
            self.sarko_inert_sheets.remove(&node_id);
        }
        let node = self.nodes.remove(node_id);
        if let Some(NodeData::Element(e)) = node.as_ref().map(|n| &n.data) {
            if let Some(ids) = self.tag_index.get_mut(&e.name.local) {
                if let Some(k) = ids.iter().position(|&id| id == node_id) {
                    ids.swap_remove(k);
                }
            }
        }
        // sarko patch: a context root owns its `::first-letter` box, which no children list holds.
        if let Some(first_letter) = node.as_ref().and_then(|n| n.element_data()?.first_letter.as_deref()) {
            crate::layout::first_letter::free_first_letter(self, first_letter);
        }
        // and a list item its `::marker` style box.
        let marker = node.as_ref().and_then(|n| n.element_data()?.list_item_data.as_ref()?.style_node);
        if let Some(marker) = marker {
            self.remove_node_from_tree(marker);
        }
        node
    }

    /// The nearest element ancestor of `node_id` that is still in the
    /// document. Used to retarget hover/active state when the node they
    /// reference is removed. Tolerates already-removed ancestors (subtree
    /// teardown proceeds root-first) by giving up and returning `None`.
    fn nearest_surviving_element_ancestor(&self, node_id: NodeId) -> Option<NodeId> {
        let mut current = self.get_node(node_id)?.parent;
        while let Some(id) = current {
            let node = self.get_node(id)?;
            if node.is_element() && node.flags.is_in_document() {
                return Some(id);
            }
            current = node.parent;
        }
        None
    }

    /// Clear any interaction state (hover/active/focus/mousedown/selection/
    /// drag/scrollbar) that references `node_id`, which is being removed from
    /// the document, running the usual teardown steps. `node_id` must still be
    /// present in the slab.
    ///
    /// This matches browser semantics (WebKit `hoveredElementDidDetach` /
    /// `elementInActiveChainDidDetach`, Blink `HoveredElementDetached` /
    /// `ActiveChainNodeDetached`):
    /// - Hover and active retarget to the nearest surviving element ancestor
    ///   as a *transient bridge*: the HOVER/ACTIVE element-state bits along
    ///   the surviving chain stay lit (no one-frame gap in `:hover`/`:active`
    ///   styling), and the subsequent hover diff can unset exactly the right
    ///   bits. Hover is then re-resolved against the pointer position by
    ///   [`Self::refresh_hover`] at the end of the next resolve pass (the
    ///   analogue of WebKit's "fake mouse move"), which corrects the bridge
    ///   value — including cases where the removed node overflowed its
    ///   ancestor's box, so the ancestor was never truly under the pointer.
    /// - Focus resets to the body (encoded as `None`), running blur
    ///   side-effects (clearing focus element state and disabling IME for
    ///   text inputs).
    pub(crate) fn clear_interaction_state_for_removed_node(&mut self, node_id: NodeId) {
        if !self.nodes.contains_key(node_id) {
            return;
        }

        if self.hover_node_id == Some(node_id) {
            self.hover_node_id = self.nearest_surviving_element_ancestor(node_id);
            self.hover_node_is_text = false;
            self.sarko_hover_removed = true; // sarko patch: see sarko_hover_removed
        }
        if self.hover_hit_node_id == Some(node_id) {
            self.hover_hit_node_id = None;
        }
        if self.active_node_id == Some(node_id) {
            self.active_node_id = self.nearest_surviving_element_ancestor(node_id);
        }
        if self.focus_node_id == Some(node_id) {
            let shell_provider = self.shell_provider.clone();
            self.nodes[node_id].blur(shell_provider);
            // Nothing on the chain contains the focus anymore. Only the surviving
            // ancestors need a snapshot for restyling: nodes in the removed subtree had
            // theirs dropped already and may be freed entirely.
            let mut maybe_id = Some(node_id);
            while let Some(node) = maybe_id.and_then(|id| self.get_node(id)) {
                let id = node.id;
                maybe_id = node.parent;
                if node.flags.is_in_document() {
                    self.snapshot_node_and(id, ElementState::FOCUS_WITHIN, |node| {
                        node.remove_focus_within()
                    });
                } else {
                    self.nodes[id].remove_focus_within();
                }
            }
            self.focus_node_id = None;
        }
        if self.mousedown_node_id == Some(node_id) {
            self.mousedown_node_id = None;
        }
        self.pointer_captures
            .retain(|(_, target)| *target != node_id);
        if self.text_selection.anchor.node_or_parent == Some(node_id)
            || self.text_selection.focus.node_or_parent == Some(node_id)
        {
            self.text_selection.clear();
        }
        if self
            .hovered_scrollbar
            .is_some_and(|scrollbar| scrollbar.node_id == node_id)
        {
            self.hovered_scrollbar = None;
        }
        let drag_references_node = match &self.drag_mode {
            DragMode::Panning(state) => state.target == node_id,
            DragMode::ScrollbarDrag(state) => state.scrollbar.node_id == node_id,
            DragMode::Selecting | DragMode::None => false,
        };
        if drag_references_node {
            self.drag_mode = DragMode::None;
        }
        // sarko patch: `remove` hashes the id even when the map is empty, for every node dropped.
        if !self.scrollbar_activity.is_empty() {
            self.scrollbar_activity.remove(&node_id);
        }
    }

    pub(crate) fn drop_node_ignoring_parent(&mut self, node_id: NodeId) -> Option<Node> {
        self.drop_node_ignoring_parent_with(node_id, &mut |_| {})
    }

    /// Like [`Self::drop_node_ignoring_parent`], but calls `on_drop` with the id of
    /// every dropped node (the node itself and all of its descendants).
    pub(crate) fn drop_node_ignoring_parent_with(
        &mut self,
        node_id: NodeId,
        on_drop: &mut dyn FnMut(NodeId),
    ) -> Option<Node> {
        let mut node = self.remove_node_from_tree(node_id);
        if let Some(node) = &mut node {
            on_drop(node_id);
            if let Some(before) = node.before() {
                self.drop_node_ignoring_parent_with(before, on_drop);
            }
            if let Some(after) = node.after() {
                self.drop_node_ignoring_parent_with(after, on_drop);
            }

            for &child in &node.children {
                self.drop_node_ignoring_parent_with(child, on_drop);
            }

            // Anonymous blocks live only in the slab, so deallocate the ones this
            // node owns rather than leaking them.
            for &anon_id in &node.anonymous_blocks {
                self.deallocate_anonymous_block(anon_id);
            }
        }
        node
    }

    /// Deallocate an anonymous block created in a previous construction
    /// round, along with any anonymous blocks nested within it.
    pub(crate) fn deallocate_anonymous_block(&mut self, anon_id: NodeId) {
        // The block may already have been removed from the slab (e.g. a
        // whitespace-only anonymous block dropped during construction).
        if !self.nodes.contains_key(anon_id) {
            return;
        }

        // Free any anonymous blocks that this block owns before removing it.
        let nested = std::mem::take(&mut self.nodes[anon_id].anonymous_blocks);
        for nested_id in nested {
            self.deallocate_anonymous_block(nested_id);
        }

        self.remove_node_from_tree(anon_id);
    }

    /// Whether the DOM or focus changed since the last [`Self::clear_changes`]
    /// (i.e. whether the accessibility tree is out of date)
    pub fn has_changes(&self) -> bool {
        self.has_changes
    }

    /// sarko patch: changes so far (see `change_gen`).
    pub fn change_gen(&self) -> u64 {
        self.change_gen
    }

    /// Mark the accessibility tree as up to date
    pub fn clear_changes(&mut self) {
        self.has_changes = false;
    }

    pub fn create_text_node(&mut self, text: &str) -> NodeId {
        let content = text.to_string();
        let data = NodeData::Text(TextNodeData::new(content));
        self.create_node(data)
    }

    pub fn deep_clone_node(&mut self, node_id: NodeId) -> NodeId {
        // Load existing node
        let node = &self.nodes[node_id];
        let mut data = node.data.clone();

        match &mut data {
            NodeData::Element(elem) | NodeData::AnonymousBlock(elem) => {
                if let Some(arc) = elem.style_attribute.as_mut() {
                    let read_guard = self.guard().read();
                    let block = arc.read_with(&read_guard);
                    *arc = ServoArc::new(self.guard().wrap(block.clone()));
                }
                // sarko patch: a cloned <canvas> is blank (HTML has no cloning steps for its
                // bitmap). The copy also lost the taint of another origin's pixels.
                if elem.name.local == local_name!("canvas") {
                    elem.special_data = SpecialElementData::None;
                }
            }
            _ => {}
        }

        let children = node.children.clone();
        let subtree_filter = node.subtree_filter;

        // Create new node
        let new_node_id = self.create_node(data);
        // sarko patch: the original's filter covers the copy's subtree (node::subtree_filter).
        self.nodes[new_node_id].subtree_filter = subtree_filter;
        // sarko patch: a cloned <img> shows the same image, from the same origin.
        if let Some(key) = self.sarko_image_shown.get(&node_id).cloned() {
            self.sarko_image_shown.insert(new_node_id, key);
        }

        // Recursively clone children
        let new_children: ThinVec<NodeId> = children
            .into_iter()
            .map(|child_id| self.deep_clone_node(child_id))
            .collect();
        for &child_id in &new_children {
            self.nodes[child_id].parent = Some(new_node_id);
        }
        self.nodes[new_node_id].children = new_children;

        new_node_id
    }

    pub(crate) fn remove_and_drop_pe(&mut self, node_id: NodeId) -> Option<Node> {
        fn remove_pe_ignoring_parent(doc: &mut BaseDocument, node_id: NodeId) -> Option<Node> {
            let mut node = doc.remove_node_from_tree(node_id);
            if let Some(node) = &mut node {
                for &child in &node.children {
                    remove_pe_ignoring_parent(doc, child);
                }
                for &anon_id in &node.anonymous_blocks {
                    doc.deallocate_anonymous_block(anon_id);
                }
            }
            node
        }

        let node = remove_pe_ignoring_parent(self, node_id);

        // Update child_idx values
        if let Some(parent_id) = node.as_ref().and_then(|node| node.parent) {
            let parent = &mut self.nodes[parent_id];
            parent.children.retain(|id| *id != node_id);
        }

        node
    }

    pub(crate) fn resolve_url(&self, raw: &str) -> Option<url::Url> {
        self.sarko_base.resolve_relative(raw) // sarko patch
    }

    pub fn print_tree(&self) {
        crate::util::walk_tree(0, self.root_node());
    }

    pub fn print_subtree(&self, node_id: NodeId) {
        crate::util::walk_tree(0, &self.nodes[node_id]);
    }

    pub fn reload_resource_by_href(&mut self, href_to_reload: &str) {
        for &node_id in self.nodes_to_stylesheet.keys() {
            let node = &self.nodes[node_id];
            let Some(element) = node.element_data() else {
                continue;
            };

            if element.name.local == local_name!("link") {
                if let Some(href) = element.attr(local_name!("href")) {
                    // println!("Node {node_id} {href} {href_to_reload} {} {}", resolved_href.as_str(), resolved_href.as_str() == url_to_reload);
                    if href == href_to_reload
                        && let Some(resolved_href) = self.resolve_url(href)
                    {
                        self.net_provider.fetch(
                            self.id(),
                            self.build_request(resolved_href.clone()),
                            ResourceHandler::boxed(
                                self.tx.clone(),
                                self.id,
                                Some(node_id),
                                self.shell_provider.clone(),
                                StylesheetHandler {
                                    source_url: resolved_href,
                                    guard: self.guard.clone(),
                                    net_provider: self.net_provider.clone(),
                                    abort_signal: self.abort_signal.clone(),
                                },
                            ),
                        );
                    }
                }
            }
        }
    }

    /// sarko patch: build the sheets of the `<style>` elements changed since the last call.
    /// HTML "update a style block": an element that is not connected has no sheet (removal
    /// already unloaded it), so it is skipped; one that left and came back is queued again.
    pub fn flush_pending_styles(&mut self) {
        if self.sarko_pending_styles.is_empty() {
            return;
        }
        let mut ids = std::mem::take(&mut self.sarko_pending_styles);
        ids.sort_unstable();
        ids.dedup();
        for id in ids {
            // Connected to a document: this one, or another document's tree kept here
            // (createHTMLDocument), whose rules must not style this one: it only fires `load`.
            let mut top = id;
            while let Some(p) = self.get_node(top).and_then(|n| n.parent) {
                top = p;
            }
            // sarko's inert documents (createHTMLDocument, DOMParser) are rooted at a
            // `#document-fragment` element (platform.js inertDocument).
            let Some(top) = self.get_node(top) else { continue };
            if matches!(top.data, NodeData::Document(_)) {
                self.process_style_element(id);
            } else if top.element_data().is_some_and(|e| &*e.name.local == "#document-fragment") {
                self.sarko_image_events.push((id, true));
            }
        }
    }

    pub fn process_style_element(&mut self, target_id: NodeId) {
        // The document parser already supplies the style element's text.
        // HTML raw text and XML CDATA must retain literal entity spellings.
        let css = self.nodes[target_id].text_content();
        let sheet = self.make_stylesheet(&css, Origin::Author);
        self.add_stylesheet_for_node(sheet, target_id);
        // sarko patch: HTML "update a style block" ends with a `load` event at the element
        // (delivered with the <img> results, see `sarko_image_events`).
        // ponytail: fires without waiting for @import sheets; wait on them if a test needs it.
        self.sarko_image_events.push((target_id, true));
    }

    pub fn remove_user_agent_stylesheet(&mut self, sheet: &UserAgentStylesheet) {
        if self.useragent_stylesheets().any(|s| *s == sheet.0) {
            self.stylist
                .remove_stylesheet(sheet.0.clone(), &self.guard.read());
        }
    }

    /// The document's base URL
    pub fn url(&self) -> &url::Url {
        &self.url
    }

    /// sarko patch: what relative sub-resource URLs resolve against (`<base href>`).
    pub fn sarko_base_url(&self) -> &url::Url {
        &self.sarko_base
    }

    /// sarko patch: changes whenever another `<base href>` may have become the first one, so the
    /// embedder walks for it only then. With several, a move reorders them: any tree change counts.
    pub fn sarko_base_key(&self) -> f64 {
        if self.sarko_bases > 1 { -1.0 - self.tree_gen as f64 } else { self.sarko_base_gen as f64 }
    }

    /// Iterate over the author stylesheets (from `<style>` and `<link>` nodes)
    /// currently associated with this document
    pub fn author_stylesheets(&self) -> impl Iterator<Item = &DocumentStyleSheet> {
        self.sarko_sheet_order.iter().filter_map(|id| self.nodes_to_stylesheet.get(id))
    }

    /// Iterate over the user-agent stylesheets currently associated with this document
    pub fn useragent_stylesheets(&self) -> impl Iterator<Item = &DocumentStyleSheet> {
        (0..self.stylist.sheet_count(Origin::UserAgent))
            .filter_map(|i| self.stylist.sheet_at(Origin::UserAgent, i))
    }

    /// Append a user-agent stylesheet. Adding a sheet that is already present is a no-op.
    pub fn add_user_agent_stylesheet(&mut self, sheet: UserAgentStylesheet) {
        if self.useragent_stylesheets().any(|s| *s == sheet.0) {
            return;
        }
        self.stylist.append_stylesheet(sheet.0, &self.guard.read());
    }

    pub fn make_stylesheet(&self, css: impl AsRef<str>, origin: Origin) -> DocumentStyleSheet {
        let data = Stylesheet::from_str(
            css.as_ref(),
            self.sarko_base.url_extra_data(),
            origin,
            ServoArc::new(self.guard.wrap(MediaList::empty())),
            self.guard.clone(),
            Some(&StylesheetLoader {
                tx: self.tx.clone(),
                doc_id: self.id,
                net_provider: self.net_provider.clone(),
                shell_provider: self.shell_provider.clone(),
                abort_signal: self.abort_signal.clone(),
                import_depth: 0,
            }),
            None,
            QuirksMode::NoQuirks,
            AllowImportRules::Yes,
        );

        DocumentStyleSheet(ServoArc::new(data))
    }

    pub fn upsert_stylesheet_for_node(&mut self, node_id: NodeId) {
        let raw_styles = self.nodes[node_id].text_content();
        let sheet = self.make_stylesheet(raw_styles, Origin::Author);
        self.add_stylesheet_for_node(sheet, node_id);
    }

    fn parse_media_list(&self, media: &str) -> MediaList {
        use cssparser::Parser;
        use style::stylesheets::CssRuleType;

        let mut context = self.stylo_parser_context(CssRuleType::Media);
        MediaList::parse(&mut context, &mut Parser::new(media))
    }

    fn set_stylesheet_media(&self, stylesheet: &DocumentStyleSheet, media: &str) {
        let list = self.parse_media_list(media);
        *stylesheet.0.media.write_with(&mut self.guard.write()) = list;
    }

    /// Whether a `media` attribute value matches the current device
    pub(crate) fn media_matches(&mut self, media: &str) -> bool {
        use style::stylesheets::CustomMediaEvaluator;

        let list = self.parse_media_list(media);
        let quirks_mode = self.stylist.quirks_mode();
        list.evaluate(
            self.stylist_device(),
            quirks_mode,
            &mut CustomMediaEvaluator::none(),
        )
    }

    pub(crate) fn update_stylesheet_media(&mut self, node_id: NodeId, media: &str) {
        if let Some(sheet) = self.nodes_to_stylesheet.get(&node_id) {
            self.set_stylesheet_media(sheet, media);
            self.stylist
                .force_stylesheet_origins_dirty(Origin::Author.into());
        }
    }

    pub fn add_stylesheet_for_node(&mut self, stylesheet: DocumentStyleSheet, node_id: NodeId) {
        self.sarko_inert_sheets.remove(&node_id); // sarko patch: it styles the page from here on
        if let Some(media) = self.nodes[node_id].element_data().and_then(|element| {
            element.attrs.iter().find(|attr| {
                attr.name.ns == markup5ever::ns!() && attr.name.local == local_name!("media")
            })
        }) {
            self.set_stylesheet_media(&stylesheet, &media.value);
        }
        // sarko patch: the root of an `@scope` without one is the parent (BlitzNode::opaque's number).
        if let Some(parent) = self.nodes[node_id].parent.filter(|&p| self.nodes[p].is_element()) {
            stylesheet.0.sarko_scope_root.store((parent.as_u64() as usize).wrapping_add(1), std::sync::atomic::Ordering::Relaxed);
        }
        let old = self.nodes_to_stylesheet.insert(node_id, stylesheet.clone());
        self.stylesheet_generation += 1;

        if let Some(old) = old {
            self.stylist.remove_stylesheet(old, &self.guard.read())
        }

        // Fetch @font-face fonts
        crate::net::fetch_font_face(
            self.tx.clone(),
            self.id,
            Some(node_id),
            &stylesheet.0,
            &self.net_provider,
            &self.shell_provider,
            &self.guard.read(),
            self.abort_signal.as_ref(),
        );

        // Store data on element
        let element = &mut self.nodes[node_id].element_data_mut().unwrap();
        element.special_data = SpecialElementData::Stylesheet(stylesheet.clone());

        // sarko patch: in document order. Ordered by node id, a `<style>` inserted before older
        // ones won over them: style libraries do that (Microsoft's sign-in button lost its fill).
        self.sarko_sheet_order.retain(|id| *id != node_id);
        let at = self
            .sarko_sheet_order
            .iter()
            .rposition(|&id| self.compare_document_order(id, node_id).is_lt())
            .map_or(0, |i| i + 1);
        self.sarko_sheet_order.insert(at, node_id);
        let insertion_point = self
            .sarko_sheet_order
            .get(at + 1)
            .and_then(|id| self.nodes_to_stylesheet.get(id));

        if let Some(insertion_point) = insertion_point {
            self.stylist.insert_stylesheet_before(
                stylesheet,
                insertion_point.clone(),
                &self.guard.read(),
            )
        } else {
            self.stylist
                .append_stylesheet(stylesheet, &self.guard.read())
        }
    }

    pub fn handle_messages(&mut self) {
        // Remove event Reciever from the Document so that we can process events
        // without holding a borrow to the Document
        let rx = self.rx.take().unwrap();

        while let Ok(msg) = rx.try_recv() {
            self.handle_message(msg);
        }

        // Put Reciever back
        self.rx = Some(rx);
    }

    pub fn handle_message(&mut self, msg: DocumentEvent) {
        match msg {
            DocumentEvent::ResourceLoad(resource) => self.load_resource(resource),
            DocumentEvent::FontForRange(font) => {
                self.sarko_deferred_fonts.push(font);
                self.sarko_fetch_needed_fonts();
            }
            DocumentEvent::NavigateIframe { node_id, url } => self.navigate_iframe(node_id, url),
        }
    }

    /// Whether the Document has pending requests for "critical" resources (that should block rendering)
    pub fn has_pending_critical_resources(&self) -> bool {
        !self.pending_critical_resources.is_empty()
    }

    /// sarko patch: stop treating in-flight stylesheets as render-blocking (the embedder's
    /// first-paint deadline passed). They still apply when they arrive.
    pub fn sarko_release_render_blocking(&mut self) {
        self.pending_critical_resources.clear();
    }

    /// sarko patch: resolve style and layout even while render-blocking stylesheets load.
    /// Script that reads style or geometry forces a style update with the sheets loaded so
    /// far (CSSOM getComputedStyle, CSSOM View); only rendering waits for them.
    pub fn sarko_resolve_forced(&mut self) {
        self.handle_messages();
        let pending = std::mem::take(&mut self.pending_critical_resources);
        self.sarko_forced = true;
        self.resolve_at_frame_time();
        self.sarko_forced = false;
        self.pending_critical_resources = pending;
    }

    /// sarko patch: a forced resolve of style only (no box construction or layout), for
    /// getComputedStyle of properties whose resolved value is the computed value. Restyle
    /// damage stays on the nodes (it is cleared only after layout, and the Servo traversal
    /// revisits damaged elements), so the next full resolve still rebuilds and relayouts them.
    pub fn sarko_resolve_style_forced(&mut self) {
        self.handle_messages();
        if self.root_node().first_element_child().is_none() {
            return;
        }
        self.flush_pending_device_changes();
        let now = self.animation_time();
        self.resolve_stylist(now);
        // The styles inside a query container depend on layout.
        // ponytail: lays out for elements outside containers too; the caller could pass the
        // element and check SELF_OR_ANCESTOR_HAS_SIZE_CONTAINER_TYPE.
        if !self.scratch.containers.is_empty() {
            self.sarko_resolve_forced();
        }
    }

    /// sarko patch: the document's CSS animations and transitions, read by the embedder to
    /// dispatch animation/transition events and answer getAnimations().
    pub fn sarko_animations(&self) -> &DocumentAnimationSet {
        &self.animations
    }

    /// sarko patch: change the animations or transitions of an element (script control): `edit`
    /// gets each of its sets and the timeline time (s) and says whether it changed one.
    pub fn sarko_edit_animations(
        &mut self,
        node_id: NodeId,
        mut edit: impl FnMut(&style::animation::AnimationSetKey, &mut style::animation::ElementAnimationSet, f64) -> bool,
    ) {
        let now = self.animation_time();
        let id = match self.nodes.get(node_id) {
            Some(node) => node.opaque(),
            None => return,
        };
        let mut changed = false;
        for (key, set) in self.animations.sets.write().iter_mut().filter(|(key, _)| key.node == id) {
            changed |= edit(key, set, now);
            self.has_active_animations |= set.needs_animation_ticks();
        }
        if changed {
            self.nodes[node_id].set_restyle_hint(RestyleHint::RESTYLE_SELF);
            self.change_gen += 1;
        }
    }

    /// sarko patch: the time (s) of the animation timeline.
    pub fn sarko_animation_time(&self) -> f64 {
        self.animation_time()
    }

    /// sarko patch: replace the stylesheet holding the @keyframes rules of the embedder's
    /// Web Animations. It is an author sheet that no DOM node owns, so pages never see it.
    pub fn sarko_set_anim_sheet(&mut self, css: &str) {
        if let Some(old) = self.sarko_anim_sheet.take() {
            self.stylist.remove_stylesheet(old, &self.guard.read());
        }
        if !css.is_empty() {
            let sheet = self.make_stylesheet(css, Origin::Author);
            self.stylist.append_stylesheet(sheet.clone(), &self.guard.read());
            self.sarko_anim_sheet = Some(sheet);
        }
        self.change_gen += 1;
    }

    /// sarko patch: set (or clear, with "") an element's Web Animations sampler declarations
    /// (`ElementData::sarko_anim`) and restyle it. In a `display: none` subtree nothing renders
    /// the change, so it does not count as one (`change_gen`: no repaint; Reddit runs 31
    /// spinners inside hidden menus and each frame repainted the page for them); the restyle
    /// hint stays and the next forced reflow resolves, so getComputedStyle reads it exactly.
    pub fn sarko_set_anim_decls(&mut self, node_id: NodeId, decls: &str) {
        let extra = self.sarko_base.url_extra_data();
        let guard = self.guard.clone();
        // Stylo cancels an animation that left the `animation-name` list only after the
        // restyle that cascaded it, which would keep its last value until some later restyle:
        // cancel the dropped samplers first, so this restyle no longer sees them.
        if let Some(node) = self.nodes.get(node_id) {
            let key = style::animation::AnimationSetKey::new_for_non_pseudo(node.opaque());
            if let Some(set) = self.animations.sets.write().get_mut(&key) {
                for a in set.animations.iter_mut() {
                    let name: &str = &a.name;
                    let listed = decls.contains(&format!("{name},")) || decls.contains(&format!("{name};"));
                    if name.starts_with("__sarko_wa") && !listed {
                        a.state = style::animation::AnimationState::Canceled;
                    }
                }
            }
        }
        let Some(node) = self.nodes.get_mut(node_id) else { return };
        let Some(el) = node.element_data_mut() else { return };
        el.sarko_anim = (!decls.is_empty()).then(|| {
            ServoArc::new(guard.wrap(style::properties::parse_style_attribute(decls, &extra, None, QuirksMode::NoQuirks, style::stylesheets::CssRuleType::Style)))
        });
        self.nodes[node_id].set_restyle_hint(RestyleHint::RESTYLE_SELF);
        if self.sarko_in_display_none(node_id) {
            self.forced_layout_key = (u64::MAX, u64::MAX);
            self.sarko_forced_style_key = (u64::MAX, u64::MAX);
            return;
        }
        self.change_gen += 1;
    }

    /// sarko patch: whether the node or an ancestor has `display: none` (as of the last style
    /// resolve; nodes never styled count as displayed).
    fn sarko_in_display_none(&self, node_id: NodeId) -> bool {
        let mut cur = Some(node_id);
        while let Some(id) = cur {
            let Some(node) = self.nodes.get(id) else { return false };
            if node.primary_styles().is_some_and(|s| s.get_box().display.is_none()) {
                return true;
            }
            cur = node.parent;
        }
        false
    }

    /// sarko patch: whether a running CSS animation or transition needs another frame.
    /// Unlike `is_animating`, a canvas alone does not count (sarko repaints canvases when
    /// page JS draws) and neither do Blitz scroll animations (sarko owns viewport scroll).
    pub fn sarko_needs_frames(&self) -> bool {
        self.has_active_animations || self.subdoc_is_animating
    }

    /// sarko patch: re-evaluate media queries after the process-wide
    /// `prefers-reduced-motion` setting (`blitz_dom::SARKO_REDUCED_MOTION`) changed.
    pub fn sarko_refresh_media(&mut self) {
        self.queue_device_changes(DeviceChanges::MEDIA_TYPE);
    }

    pub fn load_resource(&mut self, res: ResourceLoadResponse) {
        self.pending_critical_resources.remove(&res.request_id);
        self.sarko_pending_sheets.retain(|(r, _)| *r != res.request_id); // sarko patch

        let resource = match res.result {
            Ok(resource) => resource,
            Err(err) => {
                if let Some(url) = res.resolved_url.as_ref() {
                    let waiting_nodes = self.pending_images.remove(url).unwrap_or_default();
                    // sarko patch: <img> request failed -> broken, `error` event.
                    for &(node_id, ref kind) in &waiting_nodes {
                        if matches!(kind, ImageType::Image) {
                            self.sarko_image_result(node_id, false);
                        }
                    }
                    #[cfg(feature = "tracing")]
                    tracing::warn!(
                        url = url.as_str(),
                        waiting_nodes = waiting_nodes.len(),
                        error = err.as_str(),
                        "Resource load failed"
                    );
                    #[cfg(not(feature = "tracing"))]
                    let _ = (waiting_nodes, err);
                } else {
                    #[cfg(feature = "tracing")]
                    tracing::warn!(error = err.as_str(), "Resource load failed (no url)");
                    #[cfg(not(feature = "tracing"))]
                    let _ = err;
                }
                return;
            }
        };

        match resource {
            Resource::Css(css) => {
                let node_id = res.node_id.unwrap();
                // sarko patch: the <link> may have been removed and freed while its sheet
                // loaded (indexing a freed node panicked: WPT render-blocking-status-link).
                // Out of the document but not freed, it must not style the page either.
                if self.nodes.get(node_id).is_some_and(|n| n.flags.is_in_document()) {
                    self.add_stylesheet_for_node(css, node_id);
                }
            }
            Resource::ImportedCss(import_rule, sheet) => {
                let mut guard = self.guard.write();
                import_rule.write_with(&mut guard).stylesheet =
                    style::stylesheets::import_rule::ImportSheet::Sheet(sheet);
                drop(guard);
                self.stylist
                    .force_stylesheet_origins_dirty(style::stylesheets::OriginSet::all());
            }
            // sarko patch: an image kept encoded until paint (net.rs ImageHandler::parse).
            Resource::EncodedImage(_kind, width, height, bytes, key) => {
                let image = ImageData::Raster(RasterImageData::lazy(width, height, bytes, key));
                let Some(url) = res.resolved_url.as_ref() else {
                    return;
                };
                self.apply_loaded_image(url, image);
            }
            Resource::Image(_kind, width, height, image_data) => {
                // Create the ImageData and cache it
                let image = ImageData::Raster(RasterImageData::new(width, height, image_data));

                let Some(url) = res.resolved_url.as_ref() else {
                    return;
                };

                self.apply_loaded_image(url, image);
            }
            #[cfg(feature = "svg")]
            Resource::Svg(_kind, svg) => {
                // Create the ImageData and cache it
                let image = ImageData::Svg(svg);

                let Some(url) = res.resolved_url.as_ref() else {
                    return;
                };

                self.apply_loaded_image(url, image);
            }
            Resource::DocumentSrc(html) => {
                let Some(node_id) = res.node_id else {
                    return;
                };
                self.apply_iframe_html(node_id, res.request_id, res.resolved_url, &html);
            }
            Resource::Font(bytes, overrides) => self.register_web_font(bytes, overrides),
            Resource::None => {
                // Do nothing
            }
        }
    }

    /// sarko patch: register web font data (an sfnt) under its `@font-face` descriptors and
    /// restyle what may have used a fallback face. Shared by `@font-face` loads and the CSS
    /// Font Loading API (`FontFace` in document.fonts, sarko webstd/fonts.rs).
    pub fn register_web_font(&mut self, bytes: blitz_traits::net::Bytes, overrides: FontFaceOverrides) {
        if let Some(family) = overrides.family_name.as_deref() {
            if !self.web_font_families.iter().any(|f| f.eq_ignore_ascii_case(family)) {
                self.web_font_families.push(family.to_string());
            }
        }
        let font = Blob::new(Arc::new(bytes));

        // Build a `FontInfoOverride` from the `@font-face` descriptors
        // captured during stylesheet parsing. Without this, parley
        // reads the family name from the TTF's own metadata, which
        // means CSS `font-family: 'Avenir Book'` won't match a font
        // file that internally identifies as `Avenir 45 Book`. fontique takes one
        // weight and one style, so a range registers as its lowest.
        let info_override = parley::fontique::FontInfoOverride {
            family_name: overrides.family_name.as_deref(),
            weight: overrides.descriptors.weight.map(|(min, _)| min),
            style: overrides.descriptors.style.map(|(min, _)| min),
            width: overrides.descriptors.width.map(|(min, _)| min),
            ..Default::default()
        };

        // TODO: Investigate eliminating double-box
        let mut global_font_ctx = self.font_ctx.lock().unwrap();
        global_font_ctx
            .collection
            .register_fonts(font.clone(), Some(info_override));

        #[cfg(feature = "parallel-construct")]
        {
            rayon::broadcast(|_ctx| {
                let mut font_ctx = self
                    .thread_font_contexts
                    .get_or(|| RefCell::new(Box::new(global_font_ctx.clone())))
                    .borrow_mut();
                font_ctx
                    .collection
                    .register_fonts(font.clone(), Some(info_override));
            });
        }
        drop(global_font_ctx);

        // Font-relative CSS units can have been computed with the fallback face. sarko patch:
        // only the styles that queried font metrics (Stylo's flags), not the whole document.
        if let Some(root) = self.try_root_element() {
            if style::invalidation::font_metrics::invalidate(BlitzNode(root)) {
                root.mark_ancestors_dirty();
            }
        }
        self.invalidate_inline_contexts();
        // A forced layout later in the same script turn must see the new face.
        self.change_gen += 1; // sarko patch: see change_gen
    }

    /// sarko patch: the document's font context (web fonts included), for canvas text.
    pub fn font_ctx(&self) -> &Arc<Mutex<parley::FontContext>> {
        &self.font_ctx
    }

    /// Cache a loaded image and apply it to all nodes waiting on it
    /// (`<img>` elements, `background-image` layers and `mask-image` layers).
    fn apply_loaded_image(&mut self, url: &str, image: ImageData) {
        // sarko patch: see ImageHandler::bytes
        let (from, url) = url.split_once('\n').map_or((None, url), |(from, url)| (Some(from), url));
        match from {
            Some(from) => drop(self.sarko_image_from.insert(url.to_string(), from.to_string())),
            None => drop(self.sarko_image_from.remove(url)),
        }
        // Get all nodes waiting for this image
        let waiting_nodes = self.pending_images.remove(url).unwrap_or_default();

        #[cfg(feature = "tracing")]
        tracing::info!(
            "Image {url} loaded, applying to {} nodes",
            waiting_nodes.len()
        );

        // Cache the image
        self.image_cache.insert(url.to_string(), image.clone());

        // Apply to all waiting nodes
        for (node_id, image_type) in waiting_nodes {
            let Some(node) = self.get_node_mut(node_id) else {
                continue;
            };

            match image_type {
                ImageType::Image => {
                    let element = node.element_data_mut().unwrap();
                    #[cfg(feature = "custom-widget")]
                    if element.custom_widget_data().is_some() {
                        continue;
                    }
                    element.special_data = SpecialElementData::Image(Box::new(image.clone()));

                    // Clear layout cache
                    node.clear_layout_cache();
                    node.insert_damage(ALL_DAMAGE);
                    self.sarko_image_shown.insert(node_id, url.to_string()); // sarko patch
                    self.sarko_image_result(node_id, true); // sarko patch: `load` event
                }
                ImageType::Background(idx) | ImageType::Mask(idx) | ImageType::Border(idx) => {
                    let layer_image = node.element_data_mut().and_then(|el| {
                        let images = match image_type {
                            ImageType::Background(_) => &mut el.background_images,
                            ImageType::Mask(_) => &mut el.mask_images,
                            ImageType::Border(_) => &mut el.border_images,
                            ImageType::Image => unreachable!(),
                        };
                        images.get_mut(idx)
                    });
                    if let Some(Some(layer_image)) = layer_image {
                        layer_image.status = Status::Ok;
                        layer_image.image = image.clone();
                    }
                }
            }
        }
    }

    /// Snapshot the node's pre-mutation state (element state and attributes) ahead of
    /// an attribute mutation, so that the next style traversal can diff selector matches
    /// then-vs-now and invalidate the affected elements. `attr` is the attribute about to
    /// change; it is recorded as changed even if the element does not have it yet.
    pub fn snapshot_node(&mut self, node_id: NodeId, attr: &LocalName) {
        self.snapshot_node_impl(node_id, Some(attr))
    }

    /// Snapshot only the node's pre-change [`ElementState`] ahead of a state change
    /// (hover/focus/active/etc). Cheaper than [`Self::snapshot_node`] as it does not
    /// copy attributes or trigger attribute/class/id invalidation work.
    pub fn snapshot_node_state_only(&mut self, node_id: NodeId) {
        self.snapshot_node_impl(node_id, None)
    }

    fn snapshot_node_impl(&mut self, node_id: NodeId, changed_attr: Option<&LocalName>) {
        let node = &mut self.nodes[node_id];

        // Do not snapshot nodes that have never been styled. A snapshot records an element's
        // pre-mutation state so a restyle can diff selector matches then-vs-now. An element
        // that has never been styled has no "then" to diff against. Snapshotting it anyway
        // makes Stylo's invalidation unwrap its (absent) primary style and panic.
        let has_been_styled = node.primary_styles().is_some();
        if !has_been_styled {
            return;
        }

        // sarko patch: `:nth-child(of S)` indexes of siblings move when this element starts or
        // stops matching S. ponytail: every sibling restyles on any attribute or state change
        // under a parent with such a rule; match S before and after if that shows in a profile.
        if let Some(parent) = node.parent
            && self.nodes[parent]
                .selector_flags()
                .get()
                .contains(selectors::matching::ElementSelectorFlags::HAS_SLOW_SELECTOR_NTH_OF)
        {
            self.nodes[parent].set_restyle_hint(RestyleHint::RESTYLE_DESCENDANTS);
            self.nodes[parent].set_dirty_descendants();
        }
        let node = &mut self.nodes[node_id];

        let opaque_node_id = node.opaque();
        node.set_has_snapshot(true);
        node.snapshot_handled()
            .store(false, std::sync::atomic::Ordering::SeqCst);

        // A snapshot records the element's state/attributes as they were *before the first
        // mutation* since the last style flush (matching Gecko's ServoElementSnapshot
        // semantics): state is captured at most once, and attributes are captured at most
        // once, but a state-only snapshot is upgraded to also capture attributes if an
        // attribute mutation follows.
        let needs_attrs = changed_attr.is_some()
            && self
                .snapshots
                .get_mut(&opaque_node_id)
                .is_none_or(|snapshot| snapshot.attrs.is_none());

        let (attrs, changed_attrs) = if needs_attrs {
            let node = &self.nodes[node_id];
            let attrs: Option<Vec<_>> = node.attrs().map(|attrs| {
                attrs
                    .iter()
                    .map(|attr| {
                        let ident = AttrIdentifier {
                            local_name: GenericAtomIdent(attr.name.local.clone()),
                            name: GenericAtomIdent(attr.name.local.clone()),
                            namespace: GenericAtomIdent(attr.name.ns.clone()),
                            prefix: None,
                        };

                        let value = if attr.name.local == local_name!("id") {
                            AttrValue::Atom(Atom::from(&*attr.value))
                        } else if attr.name.local == local_name!("class") {
                            let classes = attr
                                .value
                                .split_ascii_whitespace()
                                .map(Atom::from)
                                .collect();
                            AttrValue::TokenList(OnceLock::from(attr.value.clone()), classes)
                        } else {
                            AttrValue::String(attr.value.clone())
                        };

                        (ident, value)
                    })
                    .collect()
            });

            let mut changed_attrs: Vec<_> = attrs
                .as_ref()
                .map(|attrs| attrs.iter().map(|attr| attr.0.name.clone()).collect())
                .unwrap_or_default();
            if let Some(attr) = changed_attr {
                if !changed_attrs.iter().any(|name| name.0 == *attr) {
                    changed_attrs.push(GenericAtomIdent(attr.clone()));
                }
            }

            (attrs, changed_attrs)
        } else {
            (None, Vec::new())
        };

        if let Some(snapshot) = self.snapshots.get_mut(&opaque_node_id) {
            // The existing snapshot's state is preserved: it records the state before
            // the *first* change since the last style flush.
            if needs_attrs {
                snapshot.attrs = attrs;
                snapshot.changed_attrs = changed_attrs;
                snapshot.class_changed = true;
                snapshot.id_changed = true;
                snapshot.other_attributes_changed = true;
            } else if let Some(attr) = changed_attr {
                if !snapshot.changed_attrs.iter().any(|name| name.0 == *attr) {
                    snapshot.changed_attrs.push(GenericAtomIdent(attr.clone()));
                }
            }
        } else {
            self.snapshots.insert(
                opaque_node_id,
                ServoElementSnapshot {
                    state: Some(*self.nodes[node_id].element_state()),
                    attrs,
                    changed_attrs,
                    class_changed: needs_attrs,
                    id_changed: needs_attrs,
                    other_attributes_changed: needs_attrs,
                },
            );
        }
    }

    /// Returns whether any style rule depends on any of the given [`ElementState`] bits.
    /// If not, changing those bits cannot affect styling and snapshotting can be skipped.
    pub fn style_depends_on_state(&self, state: ElementState) -> bool {
        self.stylist.iter_origins().any(|(data, _)| {
            data.has_state_dependency(state) || data.has_nth_of_state_dependency(state)
        })
    }

    /// Apply a state change (hover/focus/active/etc affecting the given [`ElementState`]
    /// bits) to a node, taking a state-only snapshot beforehand if any style rule
    /// depends on those bits.
    /// sarko patch: HTML "custom element state" became "custom" (or "failed": not defined),
    /// for `:defined`, with a state snapshot so dependent styles are invalidated.
    pub fn set_defined(&mut self, node_id: NodeId, defined: bool) {
        let Some(el) = self.get_node(node_id).and_then(|n| n.element_data()) else { return };
        if el.element_state.contains(ElementState::DEFINED) == defined {
            return;
        }
        self.snapshot_node_and(node_id, ElementState::DEFINED, |node| {
            if let Some(el) = node.element_data_mut() {
                el.element_state.set(ElementState::DEFINED, defined);
            }
            node.mark_ancestors_dirty();
        });
    }

    /// sarko patch: the Fullscreen API's "fullscreen flag" (`:fullscreen`), with a state
    /// snapshot so dependent styles are invalidated (the UA sheet sizes the element).
    pub fn sarko_set_fullscreen(&mut self, node_id: NodeId, on: bool) {
        let Some(el) = self.get_node(node_id).and_then(|n| n.element_data()) else { return };
        if el.element_state.contains(ElementState::FULLSCREEN) == on {
            return;
        }
        self.snapshot_node_and(node_id, ElementState::FULLSCREEN, |node| {
            if let Some(el) = node.element_data_mut() {
                el.element_state.set(ElementState::FULLSCREEN, on);
            }
            node.mark_ancestors_dirty();
        });
    }

    pub fn snapshot_node_and(
        &mut self,
        node_id: NodeId,
        state: ElementState,
        cb: impl FnOnce(&mut Node),
    ) {
        if self.style_depends_on_state(state) {
            self.snapshot_node_state_only(node_id);
        }
        cb(&mut self.nodes[node_id]);
    }

    /// sarko patch: the document's target element (`:target`), set by fragment navigation.
    pub(crate) fn sarko_set_target(&mut self, target: Option<NodeId>) {
        let old = std::mem::replace(&mut self.sarko_target, target);
        if old == target {
            return;
        }
        for (id, on) in [(old, false), (target, true)] {
            if let Some(id) = id.filter(|&id| self.nodes.get(id).is_some()) {
                self.snapshot_node_and(id, ElementState::URLTARGET, |node| {
                    if let Some(e) = node.element_data_mut() {
                        e.element_state.set(ElementState::URLTARGET, on);
                    }
                    node.mark_ancestors_dirty();
                });
            }
        }
    }

    /// sarko patch: FocusOptions.focusVisible, `:focus-visible` on the focused element.
    pub fn sarko_set_focus_ring(&mut self, node_id: NodeId, on: bool) {
        self.snapshot_node_and(node_id, ElementState::FOCUSRING, |node| {
            if let Some(e) = node.element_data_mut() {
                e.element_state.set(ElementState::FOCUSRING, on);
            }
        });
    }

    /// sarko patch: set a checkbox/radio's checkedness from the DOM (`checked` IDL setter,
    /// radio group rule), restyling `:checked`; `dirty` sets the dirty checkedness flag.
    pub fn sarko_set_checked(&mut self, node_id: NodeId, on: bool, dirty: bool) {
        if self.nodes.get(node_id).and_then(|n| n.element_data()).is_none() {
            return;
        }
        self.snapshot_node_and(node_id, ElementState::CHECKED, |node| {
            if let Some(e) = node.element_data_mut() {
                e.sarko_set_checkedness(on, dirty);
            }
            node.mark_ancestors_dirty();
        });
        self.has_changes = true;
        self.change_gen += 1;
    }

    /// sarko patch: set an `<option>`'s selectedness (`None`: form reset, back to the
    /// `selected` attribute). Its drop-down is laid out again and live collections
    /// (`selectedOptions`) see a change.
    pub fn sarko_set_selectedness(&mut self, option: NodeId, state: Option<(bool, bool)>) {
        match state {
            Some((on, dirty)) => self.sarko_set_checked(option, on, dirty),
            None => {
                let Some(e) = self.nodes.get_mut(option).and_then(|n| n.element_data_mut()) else { return };
                e.sarko_reset_selectedness();
                self.has_changes = true;
                self.change_gen += 1;
            }
        }
        self.tree_gen += 1;
        if let Some(select) = self.sarko_select_of(option) {
            self.sarko_select_changed(select, None);
        }
    }

    fn sarko_select_of(&self, option: NodeId) -> Option<NodeId> {
        let mut at = self.nodes.get(option).and_then(|n| n.parent);
        while let Some(id) = at {
            if self.nodes[id].data.is_element_with_tag_name(&local_name!("select")) {
                return Some(id);
            }
            at = self.nodes[id].parent;
        }
        None
    }

    fn sarko_select_changed(&mut self, select: NodeId, emptied: Option<Vec<NodeId>>) {
        let node = &mut self.nodes[select];
        if let Some(e) = node.element_data_mut() {
            if emptied.is_some() || e.sarko_control.is_some() {
                e.sarko_control.get_or_insert_default().emptied = emptied;
            }
        }
        node.clear_layout_cache();
        node.insert_damage(ALL_DAMAGE);
        node.mark_ancestors_dirty();
    }

    /// sarko patch: script chose no option of a drop-down (`selectedIndex = -1`).
    pub fn sarko_empty_select(&mut self, select: NodeId) {
        if self.nodes.get(select).is_none_or(|n| n.element_data().is_none()) {
            return;
        }
        let options = self.sarko_options(select);
        self.sarko_select_changed(select, Some(options));
        self.has_changes = true;
        self.change_gen += 1;
        self.tree_gen += 1;
    }

    /// sarko patch: an option that became selected by its `selected` attribute or by being
    /// inserted deselects the others of a drop-down (the HTML selectedness setting algorithm).
    pub(crate) fn sarko_option_took_selection(&mut self, option: NodeId) {
        let selected = |doc: &Self, o: NodeId| doc.nodes[o].element_data().is_some_and(|e| e.sarko_checkedness());
        if !selected(self, option) {
            return;
        }
        let Some(select) = self.sarko_select_of(option) else { return };
        if self.nodes[select].attr(local_name!("multiple")).is_some() {
            return;
        }
        for other in self.sarko_options(select) {
            if other != option && selected(self, other) {
                self.sarko_set_checked(other, false, false);
            }
        }
        self.sarko_select_changed(select, None);
    }

    /// sarko patch: whether the document is in quirks mode.
    pub fn sarko_quirks_mode(&self) -> bool {
        self.stylist.quirks_mode() == selectors::matching::QuirksMode::Quirks
    }

    /// sarko patch: the form-control states the embedder computes (:valid, :invalid,
    /// :user-valid, :user-invalid, :in-range, :out-of-range, :indeterminate,
    /// :placeholder-shown): bit i of `bits` is `VALIDITY[i]`.
    pub fn sarko_set_control_states(&mut self, node_id: NodeId, bits: u32) {
        let Some(el) = self.nodes.get(node_id).and_then(|n| n.element_data()) else { return };
        let mut new = el.element_state - sarko_control_states();
        for (i, s) in SARKO_CONTROL_STATES.iter().enumerate() {
            new.set(*s, bits & (1 << i) != 0);
        }
        let changed = new ^ el.element_state;
        if changed.is_empty() {
            return;
        }
        self.snapshot_node_and(node_id, changed, |node| {
            if let Some(el) = node.element_data_mut() {
                el.element_state = new;
            }
            node.mark_ancestors_dirty();
        });
        self.has_changes = true;
        self.change_gen += 1;
    }

    /// sarko patch: whether any style rule depends on a `sarko_set_control_states` state.
    pub fn sarko_styles_use_control_states(&self) -> bool {
        self.style_depends_on_state(sarko_control_states())
    }

    /// sarko patch: set or clear a state bit page JS owns (HTML popover/dialog, kept by the
    /// embedder): `which` 0 = :popover-open, 1 = :modal. Restyles the element (forced layout
    /// sees the change through `change_gen`).
    pub fn sarko_set_state(&mut self, node_id: NodeId, which: u8, on: bool) {
        let state = match which {
            0 => ElementState::POPOVER_OPEN,
            1 => ElementState::MODAL,
            _ => return,
        };
        if which == 1 {
            self.sarko_modals.retain(|&m| m != node_id);
            if on {
                self.sarko_modals.push(node_id);
            }
        }
        let Some(el) = self.nodes.get(node_id).and_then(|n| n.element_data()) else { return };
        if el.element_state.contains(state) == on {
            return;
        }
        self.snapshot_node_and(node_id, state, |node| {
            if let Some(el) = node.element_data_mut() {
                el.element_state.set(state, on);
            }
            node.mark_ancestors_dirty();
        });
        self.has_changes = true;
        self.change_gen += 1;
    }

    /// sarko patch: the topmost modal dialog that is open and in the document.
    fn sarko_modal(&self) -> Option<NodeId> {
        let root = self.root_node().id;
        self.sarko_modals.iter().rev().copied().find(|&m| {
            self.get_node(m).is_some_and(|n| n.attr(local_name!("open")).is_some())
                && std::iter::successors(Some(m), |&n| self.get_node(n)?.parent).any(|n| n == root)
        })
    }

    /// sarko patch: HTML "blocked by a modal dialog": `node_id` is outside the topmost one.
    /// Shadow trees are flattened, so the parent chain is the flat tree.
    pub fn sarko_blocked_by_modal(&self, node_id: NodeId) -> bool {
        self.sarko_modal()
            .is_some_and(|m| !std::iter::successors(Some(node_id), |&n| self.get_node(n)?.parent).any(|n| n == m))
    }

    // Takes (x, y) co-ordinates (relative to the )
    pub fn hit(&self, x: f32, y: f32) -> Option<HitResult> {
        self.hit_with_scrollbar(x, y).0
    }

    /// The topmost element at viewport coordinates (x, y), or `None` if the point
    /// is outside the viewport. Anonymous boxes and text nodes are resolved to
    /// their nearest element; a point over the background hits the root element.
    ///
    /// This implements the hit-testing semantics of `document.elementFromPoint()`.
    /// Hit testing consults layout, so [`resolve`](Self::resolve_frame) should be called
    /// before this method to ensure layout is up to date.
    pub fn element_from_point(&self, x: f32, y: f32) -> Option<NodeId> {
        let viewport = self.viewport();
        let scale = viewport.scale();
        let (viewport_width, viewport_height) = (
            viewport.window_size.0 as f32 / scale,
            viewport.window_size.1 as f32 / scale,
        );
        if x < 0.0 || y < 0.0 || x > viewport_width || y > viewport_height {
            return None;
        }

        // sarko patch: hit testing takes page coordinates (fixed boxes take the viewport
        // scroll back off); the arguments are viewport coordinates.
        let scroll = self.viewport_scroll();
        let Some(hit) = self.hit(x + scroll.x as f32, y + scroll.y as f32) else {
            // The point is within the viewport but over no box: the root element
            // (which covers the viewport in an HTML document) is the hit target
            return self.try_root_element().map(|root| root.id);
        };

        // Resolve anonymous boxes / pseudo-elements, then text nodes, to elements
        let mut node_id = self.nearest_non_anonymous_ancestor(hit.node_id)?;
        loop {
            let node = self.get_node(node_id)?;
            if node.is_element() {
                return Some(node_id);
            }
            node_id = node.parent?;
        }
    }

    /// All elements at viewport coordinates (x, y), from topmost to bottommost,
    /// as for `document.elementsFromPoint()`.
    ///
    /// The spec's paint-order list is approximated with the hit element followed
    /// by its ancestor elements (which is correct for non-overlapping content).
    /// As with [`element_from_point`](Self::element_from_point), layout should be
    /// resolved before calling this method.
    pub fn elements_from_point(&self, x: f32, y: f32) -> Vec<NodeId> {
        let mut element_ids = Vec::new();
        let mut current = self.element_from_point(x, y);
        while let Some(node_id) = current {
            element_ids.push(node_id);
            current = self
                .get_node(node_id)
                .and_then(|node| node.parent)
                .filter(|parent_id| {
                    self.get_node(*parent_id)
                        .is_some_and(|node| node.is_element())
                });
        }
        element_ids
    }

    /// Walk up the tree to the nearest DOM node whose id is stable across
    /// box-tree reconstruction, so canonicalized interaction state never goes
    /// stale.
    ///
    /// Layout-generated nodes (anonymous blocks and `::before`/`::after`
    /// pseudo-elements, both stored as anonymous blocks) get new ids on every
    /// reconstruction, so we skip any anonymous node *and* a non-anonymous node
    /// whose parent is anonymous (the pseudo's text content). The first
    /// non-anonymous node with a non-anonymous parent is a real DOM node; the
    /// root element's `Document` parent guarantees termination.
    ///
    /// Returns `None` if `node_id` (or an ancestor) no longer exists.
    pub fn nearest_non_anonymous_ancestor(&self, node_id: NodeId) -> Option<NodeId> {
        // Recurse up the tree keeping a window of the current node and its
        // parent, advancing one step per iteration so each node is looked up
        // exactly once.
        let mut node = self.get_node(node_id)?;
        loop {
            let parent = match node.parent {
                Some(parent_id) => self.get_node(parent_id)?,
                None => return Some(node.id),
            };
            if !node.is_anonymous() && !parent.is_anonymous() {
                return Some(node.id);
            }
            node = parent;
        }
    }

    pub fn focus_next_node(&mut self) -> Option<NodeId> {
        self.focus_next_node_at(self.frame_time())
    }

    pub(crate) fn focus_next_node_at(&mut self, timestamp: Timestamp) -> Option<NodeId> {
        let focussed_node_id = self.get_focussed_node_id()?;
        let id = self.next_node(&self.nodes[focussed_node_id], |node| node.is_focussable())?;
        self.set_focus_to_at(id, timestamp);
        Some(id)
    }

    /// Move focus to the previous focussable node in the document
    pub fn focus_prev_node(&mut self) -> Option<NodeId> {
        self.focus_prev_node_at(self.frame_time())
    }

    pub(crate) fn focus_prev_node_at(&mut self, timestamp: Timestamp) -> Option<NodeId> {
        let focussed_node_id = self.get_focussed_node_id()?;
        let id = self.prev_node(&self.nodes[focussed_node_id], |node| node.is_focussable())?;
        self.set_focus_to_at(id, timestamp);
        Some(id)
    }

    /// Clear the focussed node, queueing blur and focusout events for it
    pub fn clear_focus(&mut self) {
        self.clear_focus_at(self.frame_time());
    }

    pub(crate) fn clear_focus_at(&mut self, timestamp: Timestamp) {
        if let Some(id) = self.focus_node_id {
            let shell_provider = self.shell_provider.clone();
            self.snapshot_node_and(id, ElementState::FOCUS | ElementState::FOCUSRING, |node| {
                node.blur(shell_provider)
            });
            for &ancestor in self.node_element_ancestors(id).iter() {
                self.snapshot_node_and(ancestor, ElementState::FOCUS_WITHIN, |node| {
                    node.remove_focus_within()
                });
            }
            self.focus_node_id = None;
            self.has_changes = true;
            self.change_gen += 1; // sarko patch: see change_gen
            self.shell_provider.request_redraw();

            self.queue_ua_event(id, DomEventData::Blur(BlitzFocusEvent), timestamp);
            self.queue_ua_event(id, DomEventData::FocusOut(BlitzFocusEvent), timestamp);
        }
    }

    pub fn set_mousedown_node_id(&mut self, node_id: Option<NodeId>) {
        self.sarko_pointer_focus |= node_id.is_some(); // sarko patch
        self.mousedown_node_id = node_id.and_then(|id| self.nearest_non_anonymous_ancestor(id));
    }

    /// Focus the given node, returning whether the focus changed. Queues blur and focusout
    /// events for the previously focussed node and focus and focusin events for the new one.
    pub fn set_focus_to(&mut self, focus_node_id: NodeId) -> bool {
        self.set_focus_to_at(focus_node_id, self.frame_time())
    }

    pub(crate) fn set_focus_to_at(&mut self, focus_node_id: NodeId, timestamp: Timestamp) -> bool {
        let Some(focus_node_id) = self.nearest_non_anonymous_ancestor(focus_node_id) else {
            return false;
        };
        if Some(focus_node_id) == self.focus_node_id {
            return false;
        }
        // A node that is not in the document cannot be focused
        if !self.nodes[focus_node_id].flags.is_in_document() {
            return false;
        }

        #[cfg(feature = "tracing")]
        tracing::info!("Focussed node {focus_node_id}");

        let shell_provider = self.shell_provider.clone();

        // Remove focus from the old node
        let old_focus_node_id = self.focus_node_id;
        if let Some(id) = old_focus_node_id {
            self.snapshot_node_and(id, ElementState::FOCUS | ElementState::FOCUSRING, |node| {
                node.blur(shell_provider.clone())
            });
        }

        // Focus the new node
        let pointer = self.sarko_pointer_focus; // sarko patch
        self.snapshot_node_and(
            focus_node_id,
            ElementState::FOCUS | ElementState::FOCUSRING,
            |node| {
                node.focus(shell_provider);
                // sarko patch: see sarko_pointer_focus
                if pointer
                    && let Some(data) = node.element_data_mut()
                    && data.text_input_data().is_none()
                    && !data.attr(local_name!("contenteditable")).is_some_and(|v| v != "false")
                {
                    data.element_state.remove(ElementState::FOCUSRING);
                }
            },
        );

        // Update :focus-within on the ancestor chains (shared prefix stays)
        let old_node_path = self.maybe_node_element_ancestors(self.focus_node_id);
        let new_node_path = self.node_element_ancestors(focus_node_id);
        let same_count = old_node_path
            .iter()
            .zip(&new_node_path)
            .take_while(|(o, n)| o == n)
            .count();
        for &id in old_node_path.iter().skip(same_count) {
            self.snapshot_node_and(id, ElementState::FOCUS_WITHIN, |node| {
                node.remove_focus_within()
            });
        }
        for &id in new_node_path.iter().skip(same_count) {
            self.snapshot_node_and(id, ElementState::FOCUS_WITHIN, |node| {
                node.add_focus_within()
            });
        }

        self.focus_node_id = Some(focus_node_id);
        self.has_changes = true;
        self.change_gen += 1; // sarko patch: see change_gen

        // The focus is styled (:focus, :focus-visible, :focus-within), so
        // moving it changes what is on screen. Nothing else asks for the
        // frame: a keyboard focus change touches no layout and no content.
        self.shell_provider.request_redraw();

        if let Some(id) = old_focus_node_id {
            self.queue_ua_event(id, DomEventData::Blur(BlitzFocusEvent), timestamp);
            self.queue_ua_event(id, DomEventData::FocusOut(BlitzFocusEvent), timestamp);
        }
        self.queue_ua_event(
            focus_node_id,
            DomEventData::Focus(BlitzFocusEvent),
            timestamp,
        );
        self.queue_ua_event(
            focus_node_id,
            DomEventData::FocusIn(BlitzFocusEvent),
            timestamp,
        );

        true
    }

    /// Focus the nearest inclusive ancestor of `target` that is focussable (including
    /// `tabindex="-1"` elements), or clear focus if there is none. A disabled element
    /// ends the search without changing focus.
    pub fn focus_nearest_focussable_ancestor(&mut self, target: NodeId) {
        self.focus_nearest_focussable_ancestor_at(target, self.frame_time());
    }

    pub(crate) fn focus_nearest_focussable_ancestor_at(
        &mut self,
        target: NodeId,
        timestamp: Timestamp,
    ) {
        let mut maybe_node_id = Some(target);
        let focus_target = loop {
            let Some(node_id) = maybe_node_id else {
                break None;
            };
            let node = &self.nodes[node_id];
            if let Some(el) = node.element_data() {
                if el.has_attr(local_name!("disabled")) {
                    return;
                }
                if el.is_focussable || el.attr_parsed::<i32>(local_name!("tabindex")).is_some() {
                    break Some(node_id);
                }
            }
            maybe_node_id = node.parent;
        };

        if let Some(node_id) = focus_target {
            self.set_focus_to_at(node_id, timestamp);
        } else {
            self.clear_focus_at(timestamp);
        }
    }

    pub fn active_node(&mut self) -> bool {
        let Some(hover_node_id) = self.get_hover_node_id() else {
            return false;
        };

        if let Some(active_node_id) = self.active_node_id {
            if active_node_id == hover_node_id {
                return true;
            }
            self.unactive_node();
        }

        // hover_node_id is canonicalized when stored, so this always holds.
        debug_assert!(
            self.get_node(hover_node_id)
                .is_some_and(|node| !node.is_anonymous()),
            "interaction state must reference DOM nodes, not layout-generated nodes"
        );
        let active_node_id = Some(hover_node_id);

        let node_path = self.maybe_node_element_ancestors(active_node_id);
        for &id in node_path.iter() {
            self.snapshot_node_and(id, ElementState::ACTIVE, |node| node.active());
        }

        self.active_node_id = active_node_id;

        true
    }

    pub fn unactive_node(&mut self) -> bool {
        let Some(active_node_id) = self.active_node_id.take() else {
            return false;
        };

        let node_path = self.maybe_node_element_ancestors(Some(active_node_id));
        for &id in node_path.iter() {
            self.snapshot_node_and(id, ElementState::ACTIVE, |node| node.unactive());
        }

        true
    }

    /// The scrollbar thumb currently under the pointer, if any.
    pub fn hovered_scrollbar(&self) -> Option<crate::node::ScrollbarRef> {
        self.hovered_scrollbar
    }

    /// The scrollbar thumb currently being dragged, if any.
    pub fn scrollbar_drag_target(&self) -> Option<crate::node::ScrollbarRef> {
        match &self.drag_mode {
            DragMode::ScrollbarDrag(state) => Some(state.scrollbar),
            _ => None,
        }
    }

    /// The opacity of `node_id`'s overlay scrollbars as of the last resolve.
    /// They show at full opacity on scroll and fade
    /// out after a delay (Chromium's overlay timings); the pointer resting on
    /// a thumb, or dragging it, holds them visible.
    pub fn scrollbar_opacity(&self, node_id: NodeId) -> f32 {
        let interacting = |scrollbar: &crate::node::ScrollbarRef| scrollbar.node_id == node_id;
        if self.hovered_scrollbar.as_ref().is_some_and(interacting)
            || self
                .scrollbar_drag_target()
                .as_ref()
                .is_some_and(interacting)
        {
            return 1.0;
        }
        self.scrollbar_activity
            .get(&node_id)
            .map_or(0.0, ScrollbarFade::opacity)
    }

    /// Show `node_id`'s overlay scrollbars at full opacity and restart their
    /// fade-out delay from the next resolved frame.
    pub(crate) fn show_scrollbars(&mut self, node_id: NodeId) {
        if cfg!(feature = "scrollbars") {
            self.scrollbar_activity
                .insert(node_id, ScrollbarFade::shown());
        }
    }

    /// Whether any overlay scrollbars are awaiting or animating their
    /// fade-out (so frames must keep rendering until they finish).
    fn scrollbars_animating(&self) -> bool {
        !self.scrollbar_activity.is_empty()
    }

    /// [`hit`](Self::hit), also resolving the innermost overlay scrollbar
    /// thumb under the point (shares the traversal, so it costs nothing
    /// extra).
    pub(crate) fn hit_with_scrollbar(
        &self,
        x: f32,
        y: f32,
    ) -> (Option<HitResult>, Option<crate::node::ScrollbarRef>) {
        if self.root_node().first_element_child().is_none() {
            #[cfg(feature = "tracing")]
            tracing::warn!("No DOM - not resolving hit test");
            return (None, None);
        }
        let mut scrollbar = None;
        let hit = self
            .root_element()
            .hit_inner(x, y, self.viewport().scale_f64(), &mut scrollbar);
        // sarko patch: everything outside a modal dialog is inert. A point there is on the
        // dialog's ::backdrop (not generated as a box), whose events target the dialog
        // (popover.js light dismiss and pages' `target === dialog` rely on that).
        // ponytail: `::backdrop { display: none }` should hit the root element instead, and
        // there is no real top layer: content painted over the dialog also lands here.
        if let Some(modal) = self.sarko_modal() {
            scrollbar = scrollbar.filter(|s| !self.sarko_blocked_by_modal(s.node_id));
            if hit.as_ref().is_none_or(|h| self.sarko_blocked_by_modal(h.node_id)) {
                return (Some(HitResult { node_id: modal, x, y, is_text: false }), scrollbar);
            }
        }
        // sarko patch: a point on an image with a map hits the area under it.
        let hit = hit.map(|h| match self.sarko_area_at(h.node_id, h.x, h.y) {
            Some(area) => HitResult { node_id: area, ..h },
            None => h,
        });
        (hit, scrollbar)
    }

    pub fn set_hover_to(&mut self, x: f32, y: f32) -> bool {
        // Record the pointer position in client (unscrolled) coordinates so
        // that `refresh_hover` can re-resolve hover state after layout or
        // scroll changes.
        self.last_client_pointer_position = Some(taffy::Point {
            x: x - self.viewport_scroll().x as f32,
            y: y - self.viewport_scroll().y as f32,
        });

        let (hit, hovered_scrollbar) = self.hit_with_scrollbar(x, y);
        // A faded-out thumb is not interactive: pointer moves never fade
        // overlay scrollbars back in (only scrolling shows them).
        let hovered_scrollbar =
            hovered_scrollbar.filter(|scrollbar| self.scrollbar_opacity(scrollbar.node_id) > 0.0);
        // Scrollbar-thumb hover is part of hover state: track it here so a
        // pointer crossing a thumb restyles it even when the hit node (the
        // content under the overlay thumb) is unchanged.
        let scrollbar_changed = hovered_scrollbar != self.hovered_scrollbar;
        if scrollbar_changed {
            // Entering a thumb restores full opacity mid-fade; leaving one
            // restarts the fade-out delay.
            for scrollbar in [self.hovered_scrollbar, hovered_scrollbar]
                .into_iter()
                .flatten()
            {
                self.show_scrollbars(scrollbar.node_id);
            }
        }
        self.hovered_scrollbar = hovered_scrollbar;

        // Store both the precise layout node that was hit (transient: used for
        // cursor/style queries) and its canonical DOM target (persistent: must
        // not reference layout-generated nodes, whose ids die on box-tree
        // reconstruction).
        let hit_node_id = hit.map(|hit| hit.node_id);
        let new_is_text = hit.map(|hit| hit.is_text).unwrap_or(false);

        self.set_hover_node(hit_node_id, new_is_text) || scrollbar_changed
    }

    /// Like [`Self::set_hover_to`], except that a captured pointer hovers its capture
    /// target wherever it is, so the target keeps `:hover` and its cursor during a drag.
    pub fn set_pointer_hover_to(&mut self, pointer_id: BlitzPointerId, x: f32, y: f32) -> bool {
        let Some(target) = self.pointer_capture_target(pointer_id) else {
            return self.set_hover_to(x, y);
        };

        self.last_client_pointer_position = Some(taffy::Point {
            x: x - self.viewport_scroll().x as f32,
            y: y - self.viewport_scroll().y as f32,
        });
        self.set_hover_node(Some(target), false)
    }

    /// Hover the given (possibly anonymous) node, returning whether the hovered node changed
    fn set_hover_node(&mut self, hit_node_id: Option<NodeId>, is_text: bool) -> bool {
        let hover_node_id = hit_node_id.and_then(|id| self.nearest_non_anonymous_ancestor(id));

        self.hover_hit_node_id = hit_node_id;
        self.hover_node_is_text = is_text;

        // Return early if the new node is the same as the already-hovered node
        if hover_node_id == self.hover_node_id {
            return false;
        }

        let old_node_path = self.maybe_node_element_ancestors(self.hover_node_id);
        let new_node_path = self.maybe_node_element_ancestors(hover_node_id);
        let same_count = old_node_path
            .iter()
            .zip(&new_node_path)
            .take_while(|(o, n)| o == n)
            .count();
        for &id in old_node_path.iter().skip(same_count) {
            self.snapshot_node_and(id, ElementState::HOVER, |node| node.unhover());
        }
        for &id in new_node_path.iter().skip(same_count) {
            self.snapshot_node_and(id, ElementState::HOVER, |node| node.hover());
        }

        self.hover_node_id = hover_node_id;

        // Request redraw
        self.shell_provider.request_redraw();

        true
    }

    pub fn clear_hover(&mut self) -> bool {
        // The pointer is no longer over the document, so stop re-resolving
        // hover state against it.
        self.last_client_pointer_position = None;
        self.hover_hit_node_id = None;

        let Some(hover_node_id) = self.hover_node_id else {
            return false;
        };

        let old_node_path = self.maybe_node_element_ancestors(Some(hover_node_id));
        for &id in old_node_path.iter() {
            self.snapshot_node_and(id, ElementState::HOVER, |node| node.unhover());
        }

        self.hover_node_id = None;
        self.hover_node_is_text = false;

        // Request redraw
        self.shell_provider.request_redraw();

        true
    }

    /// Re-resolve hover state against the current layout using the last known
    /// pointer position.
    ///
    /// TODO: synthesizing pointerenter/pointerleave DOM events for
    /// hover changes caused by layout shifts.
    pub fn refresh_hover(&mut self) -> bool {
        let Some(pos) = self.last_client_pointer_position else {
            return false;
        };
        // A captured pointer hovers its capture target, whatever is under it
        if !self.pointer_captures.is_empty() {
            return false;
        }
        let x = pos.x + self.viewport_scroll().x as f32;
        let y = pos.y + self.viewport_scroll().y as f32;
        let prev_hover = self.hover_state();
        let changed = self.set_hover_to(x, y);
        if self.hover_state() != prev_hover {
            self.update_cursor();
        }
        if changed && self.sarko_hover_from.is_none() {
            self.sarko_hover_from = Some(prev_hover.0); // sarko patch: see sarko_hover_from
        }
        changed
    }

    /// The hover state that determines the cursor: the hovered node, the precise hit
    /// node and whether the hit is text
    pub(crate) fn hover_state(&self) -> (Option<NodeId>, Option<NodeId>, bool) {
        (
            self.hover_node_id,
            self.hover_hit_node_id,
            self.hover_node_is_text,
        )
    }

    /// Send the current cursor to the shell.
    ///
    /// Hover updates don't send the cursor themselves: the cursor of a node hosting a
    /// sub-document is only known once the sub-document has handled the event.
    pub(crate) fn update_cursor(&self) {
        self.shell_provider.set_cursor(self.get_cursor());
    }

    /// The node that the given pointer is captured by (if any)
    pub fn pointer_capture_target(&self, pointer_id: BlitzPointerId) -> Option<NodeId> {
        self.pointer_captures
            .iter()
            .find(|(id, _)| *id == pointer_id)
            .map(|(_, target)| *target)
    }

    /// Whether the given node has captured the given pointer
    pub fn has_pointer_capture(&self, node_id: NodeId, pointer_id: BlitzPointerId) -> bool {
        self.pointer_capture_target(pointer_id) == Some(node_id)
    }

    /// Send the given pointer's events to the given node instead of the node under the
    /// pointer, until the pointer is released or cancelled or the capture is released.
    ///
    /// This replaces any other node's capture of the pointer. Returns `false` if the node
    /// is not in the document.
    pub fn set_pointer_capture(&mut self, node_id: NodeId, pointer_id: BlitzPointerId) -> bool {
        if !self
            .get_node(node_id)
            .is_some_and(|node| node.flags.is_in_document())
        {
            return false;
        }
        if self.has_pointer_capture(node_id, pointer_id) {
            return true;
        }

        let timestamp = self.frame_time();
        self.release_pointer_capture_at(pointer_id, None, timestamp);
        self.pointer_captures.push((pointer_id, node_id));
        self.queue_ua_event(
            node_id,
            DomEventData::GotPointerCapture(self.pointer_capture_event(pointer_id)),
            timestamp,
        );
        true
    }

    /// Stop capturing the given pointer, returning whether it was captured. If `node_id`
    /// is given then the capture is only released if that node holds it.
    pub fn release_pointer_capture(
        &mut self,
        pointer_id: BlitzPointerId,
        node_id: Option<NodeId>,
    ) -> bool {
        self.release_pointer_capture_at(pointer_id, node_id, self.frame_time())
    }

    pub(crate) fn release_pointer_capture_at(
        &mut self,
        pointer_id: BlitzPointerId,
        node_id: Option<NodeId>,
        timestamp: Timestamp,
    ) -> bool {
        let Some(idx) = self.pointer_captures.iter().position(|(id, target)| {
            *id == pointer_id && node_id.is_none_or(|node_id| node_id == *target)
        }) else {
            return false;
        };

        let (_, target) = self.pointer_captures.remove(idx);
        self.queue_ua_event(
            target,
            DomEventData::LostPointerCapture(self.pointer_capture_event(pointer_id)),
            timestamp,
        );
        true
    }

    fn pointer_capture_event(&self, pointer_id: BlitzPointerId) -> BlitzPointerEvent {
        let client = self.last_client_pointer_position.unwrap_or_default();
        let scroll = self.viewport_scroll();
        BlitzPointerEvent {
            id: pointer_id,
            is_primary: true,
            coords: PointerCoords {
                page_x: client.x + scroll.x as f32,
                page_y: client.y + scroll.y as f32,
                screen_x: client.x,
                screen_y: client.y,
                client_x: client.x,
                client_y: client.y,
            },
            button: Default::default(),
            buttons: MouseEventButtons::None,
            mods: Default::default(),
            details: Default::default(),
            element: Default::default(),
            active_pointers: Default::default(),
        }
    }

    pub fn get_hover_node_id(&self) -> Option<NodeId> {
        self.hover_node_id
    }

    pub fn get_mousedown_node_id(&self) -> Option<NodeId> {
        self.mousedown_node_id
    }

    pub fn set_viewport(&mut self, viewport: Viewport) {
        let changes = DeviceChanges::from_viewports(&self.viewport, &viewport);
        self.viewport = viewport;
        self.queue_device_changes(changes);
        // sarko patch: the environment changed: `sizes`, `media` and densities pick again.
        let responsive: Vec<NodeId> = self.sarko_image_source.keys().copied().filter(|id| self.get_node(*id).is_some() && self.sarko_selection_changed(*id)).collect();
        if !responsive.is_empty() {
            let mut mutr = self.mutate();
            for id in responsive {
                mutr.load_image(id);
            }
        }
    }

    /// Returns the current CSS media type used to evaluate `@media` rules.
    pub fn media_type(&self) -> &MediaType {
        &self.media_type
    }

    /// Sets the CSS media type used to evaluate `@media` rules (e.g. `screen` or `print`)
    /// and queues a stylist device rebuild so updated rules apply on the next restyle.
    pub fn set_media_type(&mut self, media_type: MediaType) {
        if self.media_type == media_type {
            return;
        }
        self.media_type = media_type;
        self.queue_device_changes(DeviceChanges::MEDIA_TYPE);
    }

    pub fn viewport(&self) -> &Viewport {
        &self.viewport
    }

    pub fn viewport_mut(&mut self) -> ViewportMut<'_> {
        ViewportMut::new(self)
    }

    pub fn zoom_by(&mut self, increment: f32) {
        *self.viewport_mut().zoom_mut() += increment;
    }

    pub fn zoom_to(&mut self, zoom: f32) {
        *self.viewport_mut().zoom_mut() = zoom;
    }

    pub fn get_viewport(&self) -> Viewport {
        self.viewport.clone()
    }

    /// Returns whether incremental layout is currently enabled for this document.
    ///
    /// Both modes run the same style → damage → box construction → layout
    /// pipeline. In incremental mode only nodes carrying `RestyleDamage` (from
    /// mutations or restyles) are reconstructed and have their layout caches
    /// cleared; in non-incremental mode every node is marked damaged at the
    /// start of each `resolve`, so everything is rebuilt each frame.
    pub fn incremental_layout(&self) -> bool {
        self.incremental_layout
    }

    /// Enables or disables incremental layout for this document.
    ///
    /// Disabling it does not switch to a separate code path: all nodes are
    /// simply treated as damaged on every `resolve` (see [`Self::incremental_layout`]).
    pub fn set_incremental_layout(&mut self, enabled: bool) {
        self.incremental_layout = enabled;
    }

    pub fn devtools(&self) -> &DevtoolSettings {
        &self.devtool_settings
    }

    pub fn devtools_mut(&mut self) -> &mut DevtoolSettings {
        &mut self.devtool_settings
    }

    pub fn subdoc(&self, node_id: NodeId) -> Option<&dyn Document> {
        self.get_node(node_id)
            .and_then(|node| node.element_data())
            .and_then(|el| el.sub_doc_data())
    }

    pub fn subdoc_mut(&mut self, node_id: NodeId) -> Option<&mut dyn Document> {
        self.get_node_mut(node_id)
            .and_then(|node| node.element_data_mut())
            .and_then(|el| el.sub_doc_data_mut())
    }

    /// The time of the current frame, as set by [`set_frame_time`](Self::set_frame_time)
    pub fn frame_time(&self) -> Timestamp {
        self.frame_time
    }

    /// Start a new frame at `now` (on the same clock as the document's
    /// [`time_origin`](Self::time_origin)) without resolving. Followed by
    /// [`resolve_at_frame_time`](Self::resolve_at_frame_time), this is equivalent to
    /// [`resolve_frame`](Self::resolve_frame).
    pub fn set_frame_time(&mut self, now: Timestamp) {
        debug_assert!(
            now >= self.frame_time,
            "set_frame_time called with a time before the current frame"
        );
        self.frame_time = now;
    }

    /// The time the document was created, on the embedder's clock
    pub fn time_origin(&self) -> Timestamp {
        self.time_origin
    }

    /// Move the document onto another clock whose current time is `now`, keeping the time
    /// elapsed on the document's timeline.
    ///
    /// For documents which join an embedder whose clock is already running (e.g. a page
    /// loaded into a browser tab, or a replacement document), so that animations started
    /// before they joined aren't fast-forwarded by the embedder's uptime.
    pub fn rebase_clock(&mut self, now: Timestamp) {
        let elapsed = self.frame_time - self.time_origin;
        self.time_origin = Timestamp::from_duration(now.since_origin().saturating_sub(elapsed));
        self.frame_time = now;
    }

    /// The current time of the document's animation timeline, in seconds
    pub(crate) fn animation_time(&self) -> f64 {
        self.frame_elapsed().as_secs_f64()
    }

    /// Frame time relative to the document origin, so animation state survives a clock rebase.
    pub(crate) fn frame_elapsed(&self) -> Duration {
        self.frame_time - self.time_origin
    }

    pub fn is_animating(&self) -> bool {
        #[cfg(feature = "custom-widget")]
        let custom_widget_is_animating = self.custom_widget_nodes.iter().any(|&node_id| {
            self.nodes[node_id]
                .element_data()
                .and_then(|el| el.custom_widget_data())
                .is_some_and(|data| data.widget.requires_redraw())
        });
        #[cfg(not(feature = "custom-widget"))]
        let custom_widget_is_animating = false;

        self.has_canvas
            | self.has_active_animations
            | self.subdoc_is_animating
            | custom_widget_is_animating
            | (self.scroll_animation != ScrollAnimationState::None)
            | !self.sarko_smooth.active.is_empty() // sarko patch
            | self.scrollbars_animating()
    }

    /// Record pending [`DeviceChanges`] and request a redraw so that they are
    /// flushed (via [`Self::flush_pending_device_changes`]) on the next resolve.
    pub(crate) fn queue_device_changes(&mut self, changes: DeviceChanges) {
        if changes.is_empty() {
            return;
        }
        self.pending_device_changes |= changes;
        self.shell_provider.request_redraw();
    }

    /// Apply any pending device changes to the stylist's device, coalescing all
    /// changes since the last flush into a single update of its [`MediaData`](style::device::servo::MediaData).
    pub(crate) fn flush_pending_device_changes(&mut self) {
        let changes = std::mem::take(&mut self.pending_device_changes);
        if changes.is_empty() {
            return;
        }

        let media_data = make_media_data(&self.viewport, self.media_type.clone());
        let device = self.stylist.device_mut();
        let old_viewport_size = device.au_viewport_size();
        device.set_media_data(media_data);
        let viewport_units_changed =
            old_viewport_size != device.au_viewport_size() && device.used_viewport_size();
        self.restyle_for_device_change(viewport_units_changed);

        // Text is shaped at a specific scale factor, so cached inline layouts
        // must be invalidated when the scale changes, as must every node's
        // transform and scrollable overflow (kept in device pixels).
        if changes.contains(DeviceChanges::SCALE) {
            self.invalidate_inline_contexts();
            self.flags.insert(DocumentFlags::RESOLVE_ALL_TRANSFORMS);
        }

        // Color-scheme changes affect values that are resolved at cascade time
        // (`light-dark()`, system colors) without necessarily flipping any
        // media query result, so conservatively recascade the whole tree.
        if changes.contains(DeviceChanges::COLOR_SCHEME) {
            if let Some(root_id) = self.try_root_element().map(|el| el.id) {
                self.nodes[root_id].set_restyle_hint(RestyleHint::recascade_subtree());
            }
        }
    }

    /// Update the device and reset the stylist to process the new size
    pub fn set_stylist_device(&mut self, device: Device) {
        // Seed the new device with the root element's current style and font-relative
        // unit state (used to resolve rem/rlh/rex/rch/rcap/ric units). Stylo only
        // updates this state when the root element's style *changes* during a restyle,
        // so a freshly-built device would otherwise resolve these units against the
        // default font-size (16px) until the root's font-size next changes.
        let root_styles = self
            .try_root_element()
            .and_then(|root| root.primary_styles());
        if let Some(root_style) = root_styles.as_deref() {
            device.set_root_style(root_style);

            let font = root_style.get_font();
            let font_size = font.slow_clone_font_size().computed_size();
            device.set_root_font_size(root_style.effective_zoom.unzoom(font_size.px()));

            let line_height = device
                .calc_line_height(font, root_style.writing_mode, None)
                .0;
            device.set_root_line_height(root_style.effective_zoom.unzoom(line_height.px()));
        }
        drop(root_styles);

        let viewport_size_changed =
            self.stylist.device().au_viewport_size() != device.au_viewport_size();
        let styles_used_viewport_units = self.stylist.device().used_viewport_size();
        *self.stylist.device_mut() = device;
        self.restyle_for_device_change(viewport_size_changed && styles_used_viewport_units);
    }

    /// Invalidate the styles that a change to the stylist's device affects.
    /// `viewport_units_changed` is whether styles that used viewport units need recomputing.
    fn restyle_for_device_change(&mut self, viewport_units_changed: bool) {
        let origins = {
            let guard = &self.guard;
            let guards = StylesheetGuards {
                author: &guard.read(),
                ua_or_user: &guard.read(),
            };
            self.stylist
                .media_features_change_changed_style(&guards, self.stylist.device())
        };

        // Only fully invalidate element styles when the media query results of
        // some origin actually changed. `force_stylesheet_origins_dirty` fully
        // invalidates styles even when `origins` is empty, which would force a
        // full restyle on every viewport resize.
        if !origins.is_empty() {
            self.stylist.force_stylesheet_origins_dirty(origins);
        }

        // Styles that resolve viewport units (vw/vh/etc) still need recomputing
        // when the viewport size changes, even if no media query results
        // changed. Invalidate just the elements whose styles use viewport
        // units (tracked via per-element computed value flags).
        if viewport_units_changed {
            if self
                .stylist
                .get_custom_property_initial_values_flags()
                .intersects(ComputedValueFlags::USES_VIEWPORT_UNITS)
            {
                self.stylist.rebuild_initial_values_for_custom_properties();
            }
            if let Some(root) = self.try_root_element() {
                style::invalidation::viewport_units::invalidate(BlitzNode(root));
            }
        }
    }

    pub fn stylist_device(&mut self) -> &Device {
        self.flush_pending_device_changes();
        self.stylist.device()
    }

    pub fn get_cursor(&self) -> Option<CursorIcon> {
        // Prefer the precise hit node: `cursor` and `user-select` may be set on
        // a pseudo-element or resolved on an anonymous box, and text hits carry
        // is_text via the hit node. Fall back to the canonical hover node if
        // the hit node has been removed (it is transient across resolves), and
        // to the default cursor if the pointer is over no box.
        let Some(node_id) = self
            .hover_hit_node_id
            .filter(|&id| self.nodes.contains_key(id))
            .or(self.get_hover_node_id())
        else {
            return Some(CursorIcon::Default);
        };
        let node = &self.nodes[node_id];

        if let Some(subdoc) = node.subdoc().map(|doc| doc.inner())
            && subdoc.get_hover_node_id().is_some()
        {
            return subdoc.get_cursor();
        }

        let style = node.primary_styles()?;
        let user_select = style.clone_user_select();
        let keyword = style.get_cursor().keyword;

        // Return cursor from style if it is non-auto
        if keyword != CursorKind::Auto {
            return stylo_to_cursor_icon(keyword);
        }

        // Return text cursor for text inputs
        if node
            .element_data()
            .is_some_and(|e| e.text_input_data().is_some())
        {
            return Some(CursorIcon::Text);
        }

        // Return text cursor for text nodes
        if self.hover_node_is_text {
            return Some(match user_select {
                UserSelect::Text | UserSelect::All | UserSelect::Contain => CursorIcon::Text,
                UserSelect::Auto => {
                    // `cursor: auto; user-select: auto` over button text resolves to the
                    // default arrow cursor rather than an I-beam, matching browsers.
                    let mut maybe_node = Some(node);
                    while let Some(node) = maybe_node {
                        if node
                            .data
                            .downcast_element()
                            .is_some_and(|el| el.is_button())
                        {
                            return Some(CursorIcon::Default);
                        }
                        maybe_node = node.parent.map(|node_id| node.with(node_id));
                    }
                    CursorIcon::Text
                }
                UserSelect::None => CursorIcon::Default,
            });
        }

        // Else fallback to default cursor
        Some(CursorIcon::Default)
    }

    pub fn viewport_scroll(&self) -> crate::Point<f64> {
        self.nodes.viewport_scroll()
    }

    pub fn set_viewport_scroll(&mut self, scroll: crate::Point<f64>) {
        self.nodes.set_viewport_scroll(scroll);
    }

    /// sarko patch: put the viewport at `y`, which the embedder keeps, leaving the horizontal
    /// scroll as it is.
    pub fn sarko_set_scroll_y(&mut self, y: f64) {
        let x = self.viewport_scroll().x;
        self.set_viewport_scroll(crate::Point { x, y });
    }

    /// Find the node targeted by a URL fragment (the `#...` part of a URL).
    ///
    /// Per the HTML spec, this is the element whose `id` matches the fragment, falling
    /// back to the first `<a>` element whose `name` attribute matches.
    pub fn get_fragment_target(&self, fragment: &str) -> Option<NodeId> {
        if let Some(node_id) = self.get_element_by_id(fragment) {
            return Some(node_id);
        }

        // Fall back to a named anchor: `<a name="...">`
        self.nodes.iter().find_map(|(id, node)| {
            let el = node.element_data()?;
            (el.name.local == local_name!("a") && el.attr(local_name!("name")) == Some(fragment))
                .then_some(id)
        })
    }

    /// `node_id`'s document-relative position and unrounded (sub-pixel) layout in physical
    /// coordinates, for CSSOM geometry APIs such as `getBoundingClientRect`.
    #[cfg(not(feature = "writing-mode"))]
    pub(crate) fn physical_unrounded_geometry(
        &self,
        node_id: NodeId,
    ) -> (crate::util::Point<f32>, taffy::Layout) {
        let pos = self.unrounded_point(node_id, 0.0, 0.0);
        (pos, *self.nodes[node_id].unrounded_layout())
    }

    #[cfg(not(feature = "writing-mode"))]
    pub(crate) fn placed_vertically(&self, _node_id: NodeId) -> bool {
        false
    }

    /// sarko patch: the document position of the point `(x, y)` of `node_id`'s border box,
    /// through the column slices of multi-column ancestors.
    pub(crate) fn unrounded_point(&self, node_id: NodeId, x: f32, y: f32) -> crate::util::Point<f32> {
        let mut pos = crate::util::Point { x, y };
        let mut current = Some(node_id);
        while let Some(id) = current {
            // sarko patch: a node moved under a display:none ancestor keeps the containing
            // block of its last layout, which may have been freed since: stop there.
            let Some(node) = self.nodes.get(id) else { break };
            pos.x += node.unrounded_layout().location.x - node.scroll_offset().x as f32;
            pos.y += node.unrounded_layout().location.y - node.scroll_offset().y as f32;
            current = node.containing_block();
            if let Some(parent) = current.and_then(|id| self.nodes.get(id)) {
                (pos.x, pos.y) = node.column_shifted(parent, pos.x, pos.y);
            }
        }
        pos
    }

    /// sarko patch: what a box cut by columns adds to its top-left corner and size: `(dx, dy,
    /// width, height)` of the union of its slices.
    fn column_union(&self, node_id: NodeId) -> Option<(f32, f32, f32, f32)> {
        let node = self.nodes.get(node_id)?;
        let size = node.unrounded_layout().size;
        let (mut x, mut y) = (0.0, 0.0);
        let mut current = node;
        loop {
            let parent = self.nodes.get(current.containing_block()?)?;
            x += current.unrounded_layout().location.x;
            y += current.unrounded_layout().location.y;
            if let Some(columns) = parent.multicol() {
                if current.is_out_of_flow() {
                    return None;
                }
                let (x0, y0, x1, y1) = columns.painted_rect(x, y, size.width, size.height);
                let (dx, dy) = columns.shift(y);
                return Some((x0 - x - dx, y0 - y - dy, x1 - x0, y1 - y0));
            }
            current = parent;
        }
    }

    /// The page scroll to take off a node's position to get client coordinates. Zero for a
    /// box anchored to the viewport (see [`Node::is_viewport_anchored`]), which does not move
    /// with the page.
    fn client_scroll_offset(&self, node: &Node) -> crate::Point<f64> {
        match node.is_viewport_anchored() {
            true => crate::Point::ZERO,
            false => self.viewport_scroll(),
        }
    }

    /// Computes the size and position of the `Node` relative to the viewport
    /// sarko patch: every element from `node_id` up is styled and not `display: none`.
    fn sarko_generates_box_chain(&self, node_id: NodeId) -> bool {
        let mut c = Some(node_id);
        while let Some(id) = c {
            let Some(n) = self.nodes.get(id) else { return false };
            if n.is_element() && n.primary_styles().is_none_or(|s| s.clone_display().is_none()) {
                return false;
            }
            c = n.parent;
        }
        true
    }

    pub fn get_client_bounding_rect(&self, node_id: NodeId) -> Option<BoundingRect> {
        // sarko patch: a node in a display:none subtree has no box (all zeros, CSSOM View);
        // its layout links may be stale (sarko moves unassigned slottables under a
        // display:none holder after their last layout).
        self.get_node(node_id)?;
        if !self.sarko_generates_box_chain(node_id) {
            return Some(BoundingRect { x: 0.0, y: 0.0, width: 0.0, height: 0.0 });
        }
        // Non-atomic inline elements have no layout box of their own: return
        // the union of their per-line-box fragment rects.
        if let Some(rects) = self.inline_fragment_rects(node_id) {
            let r = rects.reduce(BoundingRect::union)?;
            return self.sarko_transformed_fragment(node_id, r);
        }

        let node = self.get_node(node_id)?;
        // sarko patch: a text or comment node outside inline layout has no box.
        if !node.is_element() && !node.is_anonymous() && node_id != self.root_node_id {
            return None;
        }
        let (pos, layout) = self.physical_unrounded_geometry(node_id);
        let size = layout.size;
        let scroll = self.client_scroll_offset(node);
        // sarko patch: physical_unrounded_geometry also subtracts the node's own scroll offset
        // (right for content inside it, e.g. inline fragments); a scroll container's own border
        // box does not move when it scrolls its content (CSSOM View getBoundingClientRect).
        let own = node.scroll_offset();

        let (dx, dy, width, height) = self.column_union(node_id).unwrap_or((0.0, 0.0, size.width, size.height));
        let r = self.transformed_bounds(
            node_id,
            BoundingRect {
                x: (pos.x + dx) as f64 + own.x,
                y: (pos.y + dy) as f64 + own.y,
                width: width as f64,
                height: height as f64,
            },
        );
        Some(BoundingRect {
            x: snap_to_layout_unit(r.x - scroll.x),
            y: snap_to_layout_unit(r.y - scroll.y),
            width: snap_to_layout_unit(r.width),
            height: snap_to_layout_unit(r.height),
        })
    }

    /// sarko patch: fragments are client rects; transform them in document space.
    fn sarko_transformed_fragment(&self, node_id: NodeId, r: BoundingRect) -> Option<BoundingRect> {
        let root = self.get_node(node_id)?.inline_root_ancestor()?.id;
        let scroll = self.client_scroll_offset(&self.nodes[root]);
        let r = BoundingRect { x: r.x + scroll.x, y: r.y + scroll.y, ..r };
        let r = self.transformed_bounds(root, r);
        Some(BoundingRect { x: r.x - scroll.x, y: r.y - scroll.y, ..r })
    }

    /// sarko patch: CSSOM View `getClientRects()`: one rect per line box fragment of an inline
    /// box, else the bounding rect.
    pub fn sarko_client_rects(&self, node_id: NodeId) -> Vec<BoundingRect> {
        if self.get_node(node_id).is_some() && self.sarko_generates_box_chain(node_id) {
            if let Some(rects) = self.inline_fragment_rects(node_id) {
                let all: Vec<_> = rects.filter_map(|r| self.sarko_transformed_fragment(node_id, r)).collect();
                if !all.is_empty() {
                    return all;
                }
            }
        }
        self.get_client_bounding_rect(node_id).into_iter().collect()
    }

    /// sarko patch: the bounding box of document-space `rect` after the CSS transforms
    /// (transform, translate, rotate, scale) of `start` and each of its containing blocks.
    /// CSSOM View's getBoundingClientRect is the box of the *transformed* border box; without
    /// this, pages that position by it (drag code taking the grab offset from the rect centre)
    /// were off by the transform, e.g. `translate: -50% -50%` put a dragged sticker half its
    /// size below-right of the pointer. Same frame model as `Node::hit`: a node's transform
    /// acts around its position from `physical_unrounded_geometry` and stores translations in
    /// device pixels.
    fn transformed_bounds(&self, start: NodeId, rect: BoundingRect) -> BoundingRect {
        let (x0, y0) = (rect.x, rect.y);
        let (x1, y1) = (x0 + rect.width, y0 + rect.height);
        let mut pts = [(x0, y0), (x1, y0), (x0, y1), (x1, y1)].map(|(x, y)| kurbo::Point::new(x, y));
        let scale = self.viewport().scale_f64();
        let mut any = false;
        let mut cur = Some(start);
        while let Some(id) = cur {
            let node = &self.nodes[id];
            if let Some(t) = node.transform().as_deref() {
                let (o, _) = self.physical_unrounded_geometry(id);
                let o = kurbo::Vec2::new(o.x as f64, o.y as f64);
                let [a, b, c, d, e, f] = t.as_coeffs();
                let t = kurbo::Affine::new([a, b, c, d, e / scale, f / scale]);
                for p in &mut pts {
                    *p = t * (*p - o) + o;
                }
                any = true;
            }
            cur = node.containing_block();
        }
        if !any {
            return rect;
        }
        let (mut lo, mut hi) = (pts[0], pts[0]);
        for p in &pts[1..] {
            (lo.x, lo.y, hi.x, hi.y) = (lo.x.min(p.x), lo.y.min(p.y), hi.x.max(p.x), hi.y.max(p.y));
        }
        BoundingRect { x: lo.x, y: lo.y, width: hi.x - lo.x, height: hi.y - lo.y }
    }

    /// CSSOM View's `offsetLeft`/`offsetTop`/`offsetWidth`/`offsetHeight` as a single rect:
    /// the node's border box, positioned relative to the padding edge of its `offsetParent`
    /// (or to the initial containing block when the `offsetParent` is a non-positioned
    /// `body`, or there is none).
    ///
    /// Nodes with their own layout box use that box directly. Non-atomic inline elements
    /// have no layout box: they use the bounding box of their per-line-box fragments, and
    /// their `offsetParent` is resolved from the containing inline root.
    pub fn offset_rect(&self, node_id: NodeId) -> Option<BoundingRect> {
        let node = self.get_node(node_id)?;

        // sarko patch: against an inline offset parent, offsets are from the border edge of
        // its first box.
        // Not through a slot: an ancestor inside a shadow tree is hidden from slotted content.
        let in_own_tree = |id| {
            std::iter::successors(node.parent, |p| self.get_node(*p)?.parent)
                .take_while(|p| !self.get_node(*p).is_some_and(|n| n.data.is_element_with_tag_name(&local_name!("slot"))))
                .any(|p| p == id)
        };
        if let Some(parent) = node.offset_parent().filter(|p| p.is_non_atomic_inline() && in_own_tree(p.id)) {
            let of = *self.node_client_rects(parent.id).first()?;
            let all = self.node_client_rects(node_id);
            let bounds = all.into_iter().reduce(BoundingRect::union)?;
            return Some(BoundingRect { x: bounds.x - of.x, y: bounds.y - of.y, ..bounds });
        }

        // Nodes with their own layout box: use it directly
        let Some(rects) = self.inline_fragment_rects(node_id) else {
            let pos = node.offset_top_left();
            let size = node.unrounded_layout().size;
            #[cfg(feature = "writing-mode")]
            let size = match node.containing_block() {
                Some(parent) if self.nodes[parent].layout_data().writing_mode.is_vertical() => {
                    size.transpose()
                }
                _ => size,
            };
            return Some(BoundingRect {
                x: pos.x as f64,
                y: pos.y as f64,
                width: size.width as f64,
                height: size.height as f64,
            });
        };

        // Union the per-line-box fragments into a single bounding box
        let bounds = rects.reduce(BoundingRect::union)?;

        // Resolve the offsetParent from the inline root (the root itself if it is positioned)
        let inline_root = node.inline_root_ancestor()?;

        // Fragment rects are viewport-relative; convert to document-relative
        let scroll = self.client_scroll_offset(inline_root);
        let mut x = bounds.x + scroll.x;
        let mut y = bounds.y + scroll.y;
        let offset_parent = if inline_root.is_offset_parent() {
            Some(inline_root)
        } else {
            inline_root.offset_parent()
        };
        // Make the position relative to the offsetParent's padding edge
        if let Some(parent) = offset_parent.filter(|parent| !parent.is_static_body()) {
            let (parent_pos, parent_layout) = self.physical_unrounded_geometry(parent.id);
            let border = parent_layout.border;
            x -= (parent_pos.x + border.left) as f64;
            y -= (parent_pos.y + border.top) as f64;
        }

        Some(BoundingRect {
            x,
            y,
            width: bounds.width,
            height: bounds.height,
        })
    }

    /// Computes the sizes and positions of the `Node`'s box fragments relative to the
    /// viewport (CSSOM `getClientRects()` semantics). Nodes with their own layout box
    /// return a single rect. Non-atomic inline elements (which are laid out as style
    /// spans within an inline root's text layout) return one rect per line box.
    pub fn node_client_rects(&self, node_id: NodeId) -> Vec<BoundingRect> {
        match self.inline_fragment_rects(node_id) {
            Some(rects) => rects.collect(),
            None => self.get_client_bounding_rect(node_id).into_iter().collect(),
        }
    }

    /// Computes per-line-box fragment rects for a non-atomic inline element by walking
    /// the containing inline root's text layout. Returns `None` for nodes that have
    /// their own layout box (which should use `get_client_bounding_rect` instead).
    pub fn inline_fragment_rects(
        &self,
        node_id: NodeId,
    ) -> Option<impl Iterator<Item = BoundingRect> + '_> {
        let node = self.get_node(node_id)?;

        // Only non-atomic inline elements lack their own layout box: they are
        // flattened into the containing inline root's text layout as style spans.
        let fragments = node.inline_fragment_boxes()?;
        let inline_root = node.inline_root_ancestor()?;

        // Fragment boxes are relative to the inline root's border box.
        let scroll = self.client_scroll_offset(inline_root);
        let root = inline_root.id;

        Some(fragments.map(move |rect| {
            // sarko patch: each line's box is in its own column.
            let at = if self.placed_vertically(root) {
                let (pos, _) = self.physical_unrounded_geometry(root);
                crate::util::Point { x: pos.x + rect.left, y: pos.y + rect.top }
            } else {
                self.unrounded_point(root, rect.left, rect.top)
            };
            BoundingRect {
                x: snap_to_layout_unit(at.x as f64 - scroll.x),
                y: snap_to_layout_unit(at.y as f64 - scroll.y),
                width: snap_to_layout_unit((rect.right - rect.left) as f64),
                height: snap_to_layout_unit((rect.bottom - rect.top) as f64),
            }
        }))
    }

    /// The first element in tree order with the given tag name. The root element and
    /// its children are checked first as a fast path before a full tree search, making
    /// this suitable for the `documentElement`/`head`/`body` document accessors.
    pub fn find_element_by_tag_name(&self, tag: &LocalName) -> Option<&Node> {
        let root = self.try_root_element()?;
        if root.data.is_element_with_tag_name(tag) {
            return Some(root);
        }
        root.children
            .iter()
            .copied()
            .find(|child_id| {
                self.get_node(*child_id)
                    .is_some_and(|child| child.data.is_element_with_tag_name(tag))
            })
            .or_else(|| {
                TreeTraverser::new(self)
                    .find(|node_id| self.nodes[*node_id].data.is_element_with_tag_name(tag))
            })
            .map(|node_id| &self.nodes[node_id])
    }

    /// The document's `body` element, as for `document.body`
    pub fn find_body_node(&self) -> Option<&Node> {
        self.find_element_by_tag_name(&local_name!("body"))
    }

    /// The document's `head` element, as for `document.head`
    pub fn find_head_node(&self) -> Option<&Node> {
        self.find_element_by_tag_name(&local_name!("head"))
    }

    /// The document's `title` element
    pub fn find_title_node(&self) -> Option<&Node> {
        self.find_element_by_tag_name(&local_name!("title"))
    }

    pub fn with_text_input(
        &mut self,
        node_id: NodeId,
        cb: impl FnOnce(PlainEditorDriver<TextBrush>),
    ) {
        let Some(node) = self.nodes.get_mut(node_id) else {
            return;
        };

        if let Some(text_input) = node
            .element_data_mut()
            .and_then(|el| el.text_input_data_mut())
        {
            let mut font_ctx = self.font_ctx.lock().unwrap();
            let layout_ctx = &mut self.layout_ctx;
            let driver = text_input.editor.driver(&mut font_ctx, layout_ctx);
            cb(driver)
        }
    }

    /// Recompute the scroll offset of the text input at `node_id` (if any) so that its caret
    /// remains visible within the input's content box.
    pub(crate) fn clamp_text_input_scroll(&mut self, node_id: NodeId) {
        let Some(node) = self.nodes.get_mut(node_id) else {
            return;
        };

        let content_box_width = node.final_layout().content_box_width();
        let content_box_height = node.final_layout().content_box_height();

        if let Some(text_input) = node
            .element_data_mut()
            .and_then(|el| el.text_input_data_mut())
        {
            text_input.clamp_scroll_offset(content_box_width, content_box_height);
        }
    }

    pub(crate) fn compute_has_canvas(&self) -> bool {
        TreeTraverser::new(self).any(|node_id| {
            let node = &self.nodes[node_id];
            let Some(element) = node.element_data() else {
                return false;
            };
            element.name.local == local_name!("canvas") && element.has_attr(local_name!("src"))
        })
    }

    // Text selection methods

    /// Find the text position (inline_root_id, byte_offset) at a given point.
    /// Uses hit() for proper coordinate transformation, then finds the inline root
    /// and byte offset.
    pub fn find_text_position(&self, x: f32, y: f32) -> Option<(NodeId, usize)> {
        let hit = self.hit(x, y)?;
        let hit_node = self.get_node(hit.node_id)?;
        let inline_root = hit_node.inline_root_ancestor()?;
        let byte_offset = inline_root.text_offset_at_point(hit.x, hit.y)?;
        Some((inline_root.id, byte_offset))
    }

    /// Set the text selection range (creates a new selection from anchor to focus)
    pub fn set_text_selection(
        &mut self,
        anchor_node: NodeId,
        anchor_offset: usize,
        focus_node: NodeId,
        focus_offset: usize,
    ) {
        self.text_selection =
            TextSelection::new(anchor_node, anchor_offset, focus_node, focus_offset);

        // For anonymous blocks, switch to storing parent+sibling_index (stable reference)
        if let (Some(parent), Some(idx)) = self.anonymous_block_location(anchor_node) {
            self.text_selection
                .anchor
                .set_anonymous(parent, idx, anchor_offset);
        }
        if let (Some(parent), Some(idx)) = self.anonymous_block_location(focus_node) {
            self.text_selection
                .focus
                .set_anonymous(parent, idx, focus_offset);
        }
    }

    /// Get the parent ID and sibling index for a node if it's an anonymous block.
    /// Returns (None, None) for non-anonymous blocks.
    fn anonymous_block_location(&self, node_id: NodeId) -> (Option<NodeId>, Option<usize>) {
        let Some(node) = self.get_node(node_id) else {
            return (None, None);
        };

        if !node.is_anonymous() {
            return (None, None);
        }

        let Some(parent_id) = node.parent else {
            return (None, None);
        };

        let Some(parent) = self.get_node(parent_id) else {
            return (Some(parent_id), None);
        };

        let layout_children = parent.layout_children.borrow();
        let Some(children) = layout_children.as_ref() else {
            return (Some(parent_id), None);
        };

        // Find the index of this anonymous block among siblings
        let mut anon_index = 0;
        for &child_id in children.iter() {
            if child_id == node_id {
                return (Some(parent_id), Some(anon_index));
            }
            if self.get_node(child_id).is_some_and(|n| n.is_anonymous()) {
                anon_index += 1;
            }
        }

        (Some(parent_id), None)
    }

    /// sarko patch: the selection's (anchor, focus) as (inline root, layout byte offset), with
    /// anonymous blocks resolved; None without a selection. The DOM Selection mirrors this.
    pub fn text_selection_points(&self) -> Option<((NodeId, usize), (NodeId, usize))> {
        let lookup = |parent_id, idx| self.find_anonymous_block_by_index(parent_id, idx);
        let s = &self.text_selection;
        let a = s.anchor.resolve_node_id(lookup)?;
        let f = s.focus.resolve_node_id(lookup)?;
        Some(((a, s.anchor.offset), (f, s.focus.offset)))
    }

    /// Clear the text selection
    pub fn clear_text_selection(&mut self) {
        self.text_selection.clear();
    }

    /// Update the selection focus point (used during mouse drag to extend selection).
    pub fn update_selection_focus(&mut self, focus_node: NodeId, focus_offset: usize) {
        // For anonymous blocks, store parent+sibling_index; otherwise store node directly
        if let (Some(parent), Some(idx)) = self.anonymous_block_location(focus_node) {
            self.text_selection
                .focus
                .set_anonymous(parent, idx, focus_offset);
        } else {
            self.text_selection.set_focus(focus_node, focus_offset);
        }
    }

    /// Extend text selection to the given point. Returns true if selection was updated.
    /// This is a convenience method that combines find_text_position and update_selection_focus.
    pub fn extend_text_selection_to_point(&mut self, x: f32, y: f32) -> bool {
        if !self.text_selection.anchor.is_some() {
            return false;
        }

        if let Some((node, offset)) = self.find_text_position(x, y) {
            self.update_selection_focus(node, offset);
            self.shell_provider.request_redraw();
            true
        } else {
            false
        }
    }

    /// Find the Nth anonymous block under a parent.
    fn find_anonymous_block_by_index(
        &self,
        parent_id: NodeId,
        target_index: usize,
    ) -> Option<NodeId> {
        let parent = self.get_node(parent_id)?;
        let layout_children = parent.layout_children.borrow();
        let children = layout_children.as_ref()?;

        children
            .iter()
            .filter(|&&child_id| self.get_node(child_id).is_some_and(|n| n.is_anonymous()))
            .nth(target_index)
            .copied()
    }

    /// Check if there is an active (non-empty) text selection
    pub fn has_text_selection(&self) -> bool {
        self.text_selection.is_active()
    }

    /// Get the selected text content, supporting selection across multiple inline roots.
    pub fn get_selected_text(&self) -> Option<String> {
        let ranges = self.get_text_selection_ranges();
        if ranges.is_empty() {
            return None;
        }

        let mut result = String::new();
        for (node_id, start, end) in &ranges {
            let node = self.get_node(*node_id)?;
            let element_data = node.element_data()?;
            let inline_layout = element_data.inline_layout_data.as_ref()?;

            let Some(text) = inline_layout.text.get(*start..*end) else {
                continue;
            };
            let mut chars = text
                .char_indices()
                .filter(|&(i, _)| !inline_layout.is_inline_box_char(start + i))
                .map(|(_, c)| c)
                .peekable();
            if chars.peek().is_none() {
                continue;
            }

            if !result.is_empty() {
                result.push(' ');
            }
            result.extend(chars);
        }

        if result.is_empty() {
            None
        } else {
            Some(result)
        }
    }

    /// Get all selection ranges as Vec<(node_id, start_offset, end_offset)>.
    /// Returns empty vec if no selection.
    pub fn get_text_selection_ranges(&self) -> Vec<(NodeId, usize, usize)> {
        let lookup = |parent_id, idx| self.find_anonymous_block_by_index(parent_id, idx);

        let anchor_node = match self.text_selection.anchor.resolve_node_id(lookup) {
            Some(id) => id,
            None => return Vec::new(),
        };
        let focus_node = match self.text_selection.focus.resolve_node_id(lookup) {
            Some(id) => id,
            None => return Vec::new(),
        };

        // Guard against stale selection endpoints: nodes may have been removed from
        // the document (e.g. by script) since the selection was made.
        let node_is_in_doc = |node_id: NodeId| {
            self.nodes
                .get(node_id)
                .is_some_and(|node| node.flags.is_in_document())
        };
        if !node_is_in_doc(anchor_node) || !node_is_in_doc(focus_node) {
            return Vec::new();
        }

        // Single node selection
        if anchor_node == focus_node {
            let start = self
                .text_selection
                .anchor
                .offset
                .min(self.text_selection.focus.offset);
            let end = self
                .text_selection
                .anchor
                .offset
                .max(self.text_selection.focus.offset);

            if start == end {
                return Vec::new();
            }
            return vec![(anchor_node, start, end)];
        }

        // Multi-node selection: collect all inline roots between anchor and focus
        let inline_roots = self.collect_inline_roots_in_range(anchor_node, focus_node);
        if inline_roots.is_empty() {
            return Vec::new();
        }

        // Determine document order using the collected inline_roots order
        // (inline_roots is already in document order from first to last)
        let first_in_roots = inline_roots[0];

        let (first_node, first_offset, last_node, last_offset) =
            if first_in_roots == anchor_node || (first_in_roots != focus_node) {
                // anchor is first (or neither endpoint is in roots, which shouldn't happen)
                (
                    anchor_node,
                    self.text_selection.anchor.offset,
                    focus_node,
                    self.text_selection.focus.offset,
                )
            } else {
                // focus is first
                (
                    focus_node,
                    self.text_selection.focus.offset,
                    anchor_node,
                    self.text_selection.anchor.offset,
                )
            };

        let mut ranges = Vec::with_capacity(inline_roots.len());

        for &node_id in &inline_roots {
            let Some(node) = self.get_node(node_id) else {
                continue;
            };
            let Some(element_data) = node.element_data() else {
                continue;
            };
            let Some(inline_layout) = element_data.inline_layout_data.as_ref() else {
                continue;
            };

            let text_len = inline_layout.text.len();

            if node_id == first_node && node_id == last_node {
                let start = first_offset.min(last_offset);
                let end = first_offset.max(last_offset);
                if start < end && end <= text_len {
                    ranges.push((node_id, start, end));
                }
            } else if node_id == first_node {
                if first_offset < text_len {
                    ranges.push((node_id, first_offset, text_len));
                }
            } else if node_id == last_node {
                if last_offset > 0 && last_offset <= text_len {
                    ranges.push((node_id, 0, last_offset));
                }
            } else if text_len > 0 {
                ranges.push((node_id, 0, text_len));
            }
        }

        ranges
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoundingRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl BoundingRect {
    /// The smallest rect containing both `self` and `other`.
    pub fn union(self, other: BoundingRect) -> BoundingRect {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        BoundingRect {
            x,
            y,
            width: (self.x + self.width).max(other.x + other.width) - x,
            height: (self.y + self.height).max(other.y + other.height) - y,
        }
    }
}

/// Snap a CSSOM geometry value to a 1/64px grid (the precision of Blink's `LayoutUnit`).
/// Layout values are accumulated in `f32`, so e.g. seven `55/7`-wide flex items would
/// otherwise end at `55.0000005` and appear to overflow their 55px container.
fn snap_to_layout_unit(value: f64) -> f64 {
    (value * 64.0).round() / 64.0
}

impl Drop for BaseDocument {
    fn drop(&mut self) {
        #[cfg(feature = "devtools")]
        if let Some(provider) = &self.devtools_provider {
            provider.document_dropped();
        }
    }
}

impl AsRef<BaseDocument> for BaseDocument {
    fn as_ref(&self) -> &BaseDocument {
        self
    }
}

impl AsMut<BaseDocument> for BaseDocument {
    fn as_mut(&mut self) -> &mut BaseDocument {
        self
    }
}

#[cfg(test)]
mod zoom_tests {
    use super::*;
    use blitz_traits::shell::ColorScheme;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct CountingShellProvider {
        redraw_count: AtomicUsize,
    }
    impl ShellProvider for CountingShellProvider {
        fn request_redraw(&self) {
            self.redraw_count.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn zoom_requests_redraw() {
        let shell_provider = Arc::new(CountingShellProvider::default());
        let mut doc = BaseDocument::new(DocumentConfig {
            viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
            shell_provider: Some(shell_provider.clone() as _),
            ..Default::default()
        });
        doc.resolve_at_frame_time();

        let base = shell_provider.redraw_count.load(Ordering::SeqCst);
        doc.zoom_by(0.5);
        assert!(shell_provider.redraw_count.load(Ordering::SeqCst) > base);

        let base = shell_provider.redraw_count.load(Ordering::SeqCst);
        doc.zoom_to(1.0);
        assert!(shell_provider.redraw_count.load(Ordering::SeqCst) > base);
    }
}

#[cfg(test)]
mod hover_state_tests {
    use super::*;
    use crate::{Attribute, qual_name};
    use blitz_traits::shell::ColorScheme;

    /// Build `<html><body style="margin:0"><div style="width:300px">some text
    /// <div style="height:50px"></div></div></body></html>` manually (the HTML
    /// parser lives in blitz-html, which would be a circular dev-dependency).
    /// The bare text next to a block sibling gets wrapped in an anonymous
    /// block, which becomes the inline root: text hits report the anonymous
    /// block as the hit node.
    fn make_doc() -> (BaseDocument, NodeId) {
        let mut doc = BaseDocument::new(DocumentConfig {
            viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
            ..Default::default()
        });
        let root_id = doc.root_node().id;
        let style = |value: &str| Attribute {
            name: qual_name!("style"),
            value: value.to_string(),
        };

        let mut mutator = doc.mutate();
        let html = mutator.create_element(qual_name!("html"), vec![]);
        let body = mutator.create_element(qual_name!("body"), vec![style("margin:0")]);
        let container = mutator.create_element(qual_name!("div"), vec![style("width:300px")]);
        let text = mutator.create_text_node("some text");
        let block = mutator.create_element(qual_name!("div"), vec![style("height:50px")]);
        mutator.append_children(container, &[text, block]);
        mutator.append_children(body, &[container]);
        mutator.append_children(html, &[body]);
        mutator.append_children(root_id, &[html]);
        drop(mutator);

        doc.resolve_at_frame_time();
        (doc, container)
    }

    /// Whether text laid out with a real (non-zero-metric) font. Without the
    /// `system-fonts` feature text measures 0x0 and text hits are impossible,
    /// making these tests vacuous.
    fn text_has_size(doc: &BaseDocument, container: NodeId) -> bool {
        doc.nodes[container].final_layout().size.height > 50.0
    }

    /// Regression test: hovering bare text wrapped in an anonymous block must
    /// report a text cursor. The hit node for such text is the anonymous
    /// inline root itself, while the *stored* hover target is canonicalized to
    /// the containing element — the cursor must be derived from the precise
    /// hit node, not the canonical target.
    #[test]
    fn hovering_text_in_anonymous_block_reports_text_cursor() {
        let (mut doc, container) = make_doc();
        if !text_has_size(&doc, container) {
            eprintln!("skipping: no usable font (text measures 0x0)");
            return;
        }

        doc.set_hover_to(5.0, 8.0);
        assert!(doc.hover_node_is_text, "expected a text hit");
        let hit_id = doc.hover_hit_node_id.expect("expected a hit node");
        assert!(
            doc.nodes[hit_id].is_anonymous(),
            "expected the hit node to be the anonymous inline root"
        );
        assert_eq!(
            doc.get_hover_node_id(),
            Some(container),
            "expected the stored hover target to be the containing element"
        );
        assert_eq!(doc.get_cursor(), Some(CursorIcon::Text));
    }

    /// Hovering the empty region of the anonymous block (right of the text) is
    /// not a text hit: default cursor, same canonical hover target.
    #[test]
    fn hovering_anonymous_block_whitespace_reports_default_cursor() {
        let (mut doc, container) = make_doc();
        if !text_has_size(&doc, container) {
            eprintln!("skipping: no usable font (text measures 0x0)");
            return;
        }

        doc.set_hover_to(250.0, 8.0);
        assert!(!doc.hover_node_is_text);
        assert_eq!(doc.get_hover_node_id(), Some(container));
        assert_eq!(doc.get_cursor(), Some(CursorIcon::Default));
    }

    /// Hovering below the content hits no box: default cursor (`None` would hide it).
    #[test]
    fn hovering_below_content_reports_default_cursor() {
        let (mut doc, _) = make_doc();

        doc.set_hover_to(5.0, 250.0);
        assert_eq!(doc.get_hover_node_id(), None);
        assert_eq!(doc.get_cursor(), Some(CursorIcon::Default));
    }
}

#[cfg(test)]
mod hover_invalidation_tests {
    use super::*;
    use crate::{Attribute, QualName, qual_name};
    use blitz_traits::shell::ColorScheme;

    /// Build `<html><body style="margin:0"><div style="width:300px;height:100px">
    /// <span>text</span></div></body></html>` with a `div:hover` rule.
    fn make_doc() -> (BaseDocument, NodeId, NodeId) {
        let mut doc = BaseDocument::new(DocumentConfig {
            viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
            ..Default::default()
        });
        let sheet = UserAgentStylesheet::parse(
            "div:hover { background-color: rgb(255, 0, 0); } div:hover span { color: rgb(0, 255, 0); }",
        );
        doc.add_user_agent_stylesheet(sheet);
        let root_id = doc.root_node().id;
        let style = |value: &str| Attribute {
            name: qual_name!("style"),
            value: value.to_string(),
        };

        let mut mutator = doc.mutate();
        let html = mutator.create_element(qual_name!("html"), vec![]);
        let body = mutator.create_element(qual_name!("body"), vec![style("margin:0")]);
        let div =
            mutator.create_element(qual_name!("div"), vec![style("width:300px;height:100px")]);
        let span = mutator.create_element(qual_name!("span"), vec![]);
        let text = mutator.create_text_node("some text");
        mutator.append_children(span, &[text]);
        mutator.append_children(div, &[span]);
        mutator.append_children(body, &[div]);
        mutator.append_children(html, &[body]);
        mutator.append_children(root_id, &[html]);
        drop(mutator);

        doc.resolve_at_frame_time();
        (doc, div, span)
    }

    fn bg_color(doc: &BaseDocument, id: NodeId) -> String {
        format!(
            "{:?}",
            doc.nodes[id]
                .primary_styles()
                .unwrap()
                .get_background()
                .background_color
        )
    }

    fn text_color(doc: &BaseDocument, id: NodeId) -> String {
        format!(
            "{:?}",
            doc.nodes[id].primary_styles().unwrap().clone_color()
        )
    }

    #[test]
    fn hover_styles_apply_and_clear() {
        let (mut doc, div, span) = make_doc();
        let initial_bg = bg_color(&doc, div);
        let initial_color = text_color(&doc, span);

        // Hover the div
        doc.set_hover_to(10.0, 10.0);
        assert!(doc.nodes[div].is_hovered());
        doc.resolve_at_frame_time();
        let hovered_bg = bg_color(&doc, div);
        let hovered_color = text_color(&doc, span);
        assert_ne!(initial_bg, hovered_bg, "hover should change div background");
        assert_ne!(
            initial_color, hovered_color,
            "hover should change span color"
        );

        // Move the pointer off the div (below it, over the body)
        doc.set_hover_to(10.0, 200.0);
        assert!(!doc.nodes[div].is_hovered());
        doc.resolve_at_frame_time();
        assert_eq!(
            bg_color(&doc, div),
            initial_bg,
            "unhover should restore div background"
        );
        assert_eq!(
            text_color(&doc, span),
            initial_color,
            "unhover should restore span color"
        );
    }

    /// Mimics BBC's headline hover pattern: `a:link:hover .headline` with the
    /// headline several levels below the anchor.
    #[test]
    fn ancestor_hover_with_link_state_updates_descendant() {
        let mut doc = BaseDocument::new(DocumentConfig {
            viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
            ..Default::default()
        });
        let sheet = UserAgentStylesheet::parse(
            ".promo:link:hover .headline, .promo:visited:hover .headline { color: rgb(184, 0, 0); text-decoration-line: underline; }",
        );
        doc.add_user_agent_stylesheet(sheet);
        let root_id = doc.root_node().id;
        let attr = |name: QualName, value: &str| Attribute {
            name,
            value: value.to_string(),
        };

        let mut mutator = doc.mutate();
        let html = mutator.create_element(qual_name!("html"), vec![]);
        let body = mutator.create_element(
            qual_name!("body"),
            vec![attr(qual_name!("style"), "margin:0")],
        );
        let a = mutator.create_element(
            qual_name!("a"),
            vec![
                attr(qual_name!("href"), "https://example.com"),
                attr(qual_name!("class"), "promo"),
                attr(
                    qual_name!("style"),
                    "display:block;width:300px;height:100px",
                ),
            ],
        );
        let p = mutator.create_element(qual_name!("p"), vec![]);
        let span = mutator.create_element(
            qual_name!("span"),
            vec![attr(qual_name!("class"), "headline")],
        );
        let text = mutator.create_text_node("Headline text");
        mutator.append_children(span, &[text]);
        mutator.append_children(p, &[span]);
        mutator.append_children(a, &[p]);
        mutator.append_children(body, &[a]);
        mutator.append_children(html, &[body]);
        mutator.append_children(root_id, &[html]);
        drop(mutator);

        doc.resolve_at_frame_time();
        let initial_color = text_color(&doc, span);

        doc.set_hover_to(10.0, 10.0);
        assert!(doc.nodes[a].is_hovered());
        doc.resolve_at_frame_time();
        let hovered_color = text_color(&doc, span);
        assert_ne!(
            initial_color, hovered_color,
            "hovering the anchor should change the headline color"
        );

        doc.set_hover_to(10.0, 200.0);
        assert!(!doc.nodes[a].is_hovered());
        doc.resolve_at_frame_time();
        assert_eq!(
            text_color(&doc, span),
            initial_color,
            "unhovering the anchor should restore the headline color"
        );
    }

    /// Toggling a checkbox must invalidate `:checked`-dependent styles.
    #[test]
    fn checkbox_toggle_updates_checked_styles() {
        let mut doc = BaseDocument::new(DocumentConfig {
            viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
            ..Default::default()
        });
        let sheet = UserAgentStylesheet::parse(
            "input:checked { color: rgb(184, 0, 0); } input:checked + label { color: rgb(0, 184, 0); }",
        );
        doc.add_user_agent_stylesheet(sheet);
        let root_id = doc.root_node().id;
        let attr = |name: QualName, value: &str| Attribute {
            name,
            value: value.to_string(),
        };

        let mut mutator = doc.mutate();
        let html = mutator.create_element(qual_name!("html"), vec![]);
        let body = mutator.create_element(
            qual_name!("body"),
            vec![attr(qual_name!("style"), "margin:0")],
        );
        let input = mutator.create_element(
            qual_name!("input"),
            vec![attr(qual_name!("type"), "checkbox")],
        );
        let label = mutator.create_element(qual_name!("label"), vec![]);
        let text = mutator.create_text_node("label text");
        mutator.append_children(label, &[text]);
        mutator.append_children(body, &[input, label]);
        mutator.append_children(html, &[body]);
        mutator.append_children(root_id, &[html]);
        drop(mutator);

        doc.resolve_at_frame_time();
        let initial_input_color = text_color(&doc, input);
        let initial_label_color = text_color(&doc, label);

        // Toggle the checkbox on (as the click handler does)
        doc.snapshot_node_and(input, ElementState::CHECKED, |node| {
            if let Some(el) = node.element_data_mut() {
                BaseDocument::toggle_checkbox(el);
            }
            node.mark_ancestors_dirty();
        });
        doc.resolve_at_frame_time();
        assert_ne!(
            text_color(&doc, input),
            initial_input_color,
            "checking should change the input color"
        );
        assert_ne!(
            text_color(&doc, label),
            initial_label_color,
            "checking should change the sibling label color"
        );

        // Toggle the checkbox back off
        doc.snapshot_node_and(input, ElementState::CHECKED, |node| {
            if let Some(el) = node.element_data_mut() {
                BaseDocument::toggle_checkbox(el);
            }
            node.mark_ancestors_dirty();
        });
        doc.resolve_at_frame_time();
        assert_eq!(
            text_color(&doc, input),
            initial_input_color,
            "unchecking should restore the input color"
        );
        assert_eq!(
            text_color(&doc, label),
            initial_label_color,
            "unchecking should restore the sibling label color"
        );
    }

    /// A repaint-only style change to an existing `::before` pseudo-element
    /// (no box construction damage) must be flushed to the pseudo-element's
    /// anonymous node during the style traversal.
    #[test]
    fn hover_updates_existing_pseudo_element_style() {
        let mut doc = BaseDocument::new(DocumentConfig {
            viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
            ..Default::default()
        });
        let sheet = UserAgentStylesheet::parse(
            "div::before { content: \"x\"; color: rgb(1, 2, 3); } \
             div:hover::before { color: rgb(0, 0, 255); }",
        );
        doc.add_user_agent_stylesheet(sheet);
        let root_id = doc.root_node().id;
        let style = |value: &str| Attribute {
            name: qual_name!("style"),
            value: value.to_string(),
        };

        let mut mutator = doc.mutate();
        let html = mutator.create_element(qual_name!("html"), vec![]);
        let body = mutator.create_element(qual_name!("body"), vec![style("margin:0")]);
        let div = mutator.create_element(
            qual_name!("div"),
            vec![style("display:block;width:300px;height:100px")],
        );
        let text = mutator.create_text_node("some text");
        mutator.append_children(div, &[text]);
        mutator.append_children(body, &[div]);
        mutator.append_children(html, &[body]);
        mutator.append_children(root_id, &[html]);
        drop(mutator);

        doc.resolve_at_frame_time();
        let before = doc.nodes[div].before().expect("::before node should exist");
        let initial_color = text_color(&doc, before);

        doc.set_hover_to(10.0, 10.0);
        assert!(doc.nodes[div].is_hovered());
        doc.resolve_at_frame_time();
        assert_ne!(
            text_color(&doc, before),
            initial_color,
            "hover should change the ::before color"
        );

        doc.set_hover_to(10.0, 200.0);
        assert!(!doc.nodes[div].is_hovered());
        doc.resolve_at_frame_time();
        assert_eq!(
            text_color(&doc, before),
            initial_color,
            "unhover should restore the ::before color"
        );
    }

    /// Background-image layers must be flushed to the node's dedicated image
    /// storage when its style changes (queued during the style traversal),
    /// now that image flushing no longer runs on every node in the flush pass.
    #[test]
    fn hover_updates_background_image_layers() {
        let mut doc = BaseDocument::new(DocumentConfig {
            viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
            ..Default::default()
        });
        let sheet = UserAgentStylesheet::parse(
            "div { background-image: url(\"https://example.com/a.png\"); } \
             div:hover { background-image: url(\"https://example.com/b.png\"); }",
        );
        doc.add_user_agent_stylesheet(sheet);
        let root_id = doc.root_node().id;
        let style = |value: &str| Attribute {
            name: qual_name!("style"),
            value: value.to_string(),
        };

        let mut mutator = doc.mutate();
        let html = mutator.create_element(qual_name!("html"), vec![]);
        let body = mutator.create_element(qual_name!("body"), vec![style("margin:0")]);
        let div = mutator.create_element(
            qual_name!("div"),
            vec![style("display:block;width:300px;height:100px")],
        );
        mutator.append_children(body, &[div]);
        mutator.append_children(html, &[body]);
        mutator.append_children(root_id, &[html]);
        drop(mutator);

        let background_image_url = |doc: &BaseDocument, id: NodeId| -> Option<String> {
            let elem = doc.nodes[id].data.downcast_element().unwrap();
            elem.background_images
                .first()
                .and_then(|img| img.as_ref())
                .map(|img| img.url.as_str().to_string())
        };

        doc.resolve_at_frame_time();
        assert_eq!(
            background_image_url(&doc, div).as_deref(),
            Some("https://example.com/a.png"),
            "initial resolve should flush the background image"
        );

        doc.set_hover_to(10.0, 10.0);
        assert!(doc.nodes[div].is_hovered());
        doc.resolve_at_frame_time();
        assert_eq!(
            background_image_url(&doc, div).as_deref(),
            Some("https://example.com/b.png"),
            "hover should flush the changed background image"
        );

        doc.set_hover_to(10.0, 200.0);
        assert!(!doc.nodes[div].is_hovered());
        doc.resolve_at_frame_time();
        assert_eq!(
            background_image_url(&doc, div).as_deref(),
            Some("https://example.com/a.png"),
            "unhover should flush the restored background image"
        );
    }
}

#[cfg(test)]
mod picture_display_tests {
    use super::*;
    use crate::qual_name;
    use blitz_traits::shell::ColorScheme;

    /// `<picture>` must generate a box (inline, as in browsers): the
    /// aspect-ratio wrapper pattern relies on it for its absolutely positioned
    /// child. `display: contents` would leave the `<img>` in flow instead.
    #[test]
    fn picture_is_not_display_contents() {
        let mut doc = BaseDocument::new(DocumentConfig {
            viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
            ..Default::default()
        });
        let root_id = doc.root_node().id;
        let mut mutator = doc.mutate();
        let html = mutator.create_element(qual_name!("html"), vec![]);
        let body = mutator.create_element(qual_name!("body"), vec![]);
        let picture = mutator.create_element(qual_name!("picture"), vec![]);
        mutator.append_children(body, &[picture]);
        mutator.append_children(html, &[body]);
        mutator.append_children(root_id, &[html]);
        drop(mutator);

        doc.resolve_at_frame_time();
        let display = doc.nodes[picture]
            .primary_styles()
            .expect("picture should be styled")
            .get_box()
            .display;
        assert!(!display.is_contents());
    }
}

#[cfg(test)]
mod inline_with_only_block_children_tests {
    use super::*;
    use crate::qual_name;
    use blitz_traits::shell::ColorScheme;

    #[test]
    fn inline_with_only_block_children_is_detected() {
        let mut doc = BaseDocument::new(DocumentConfig {
            viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
            ..Default::default()
        });
        doc.add_user_agent_stylesheet(crate::UserAgentStylesheet::parse(
            "html, body, div { display: block } b { display: contents }",
        ));
        let root_id = doc.root_node().id;
        let mut mutator = doc.mutate();
        let html = mutator.create_element(qual_name!("html"), vec![]);
        mutator.append_children(root_id, &[html]);
        let body = mutator.create_element(qual_name!("body"), vec![]);
        mutator.append_children(html, &[body]);

        let inline_with_block = mutator.create_element(qual_name!("span"), vec![]);
        mutator.append_children(body, &[inline_with_block]);
        let block_child = mutator.create_element(qual_name!("div"), vec![]);
        mutator.append_children(inline_with_block, &[block_child]);

        let inline_with_whitespace_and_block = mutator.create_element(qual_name!("span"), vec![]);
        mutator.append_children(body, &[inline_with_whitespace_and_block]);
        let whitespace = mutator.create_text_node("\n  ");
        mutator.append_children(inline_with_whitespace_and_block, &[whitespace]);
        let block_child = mutator.create_element(qual_name!("div"), vec![]);
        mutator.append_children(inline_with_whitespace_and_block, &[block_child]);

        let inline_with_text_and_block = mutator.create_element(qual_name!("span"), vec![]);
        mutator.append_children(body, &[inline_with_text_and_block]);
        let text = mutator.create_text_node("text");
        mutator.append_children(inline_with_text_and_block, &[text]);
        let block_child = mutator.create_element(qual_name!("div"), vec![]);
        mutator.append_children(inline_with_text_and_block, &[block_child]);

        // The nested span is itself laid out as a block box, so the outer span has
        // block-level content only. Chrome paints nothing for the outer span either.
        let inline_with_nested_block = mutator.create_element(qual_name!("span"), vec![]);
        mutator.append_children(body, &[inline_with_nested_block]);
        let nested_inline = mutator.create_element(qual_name!("span"), vec![]);
        mutator.append_children(inline_with_nested_block, &[nested_inline]);
        let block_child = mutator.create_element(qual_name!("div"), vec![]);
        mutator.append_children(nested_inline, &[block_child]);

        let inline_with_comment_and_block = mutator.create_element(qual_name!("span"), vec![]);
        mutator.append_children(body, &[inline_with_comment_and_block]);
        let comment = mutator.create_comment_node("comment");
        mutator.append_children(inline_with_comment_and_block, &[comment]);
        let block_child = mutator.create_element(qual_name!("div"), vec![]);
        mutator.append_children(inline_with_comment_and_block, &[block_child]);

        let inline_with_contents_text_and_block =
            mutator.create_element(qual_name!("span"), vec![]);
        mutator.append_children(body, &[inline_with_contents_text_and_block]);
        let contents = mutator.create_element(qual_name!("b"), vec![]);
        mutator.append_children(inline_with_contents_text_and_block, &[contents]);
        let text = mutator.create_text_node("text");
        mutator.append_children(contents, &[text]);
        let block_child = mutator.create_element(qual_name!("div"), vec![]);
        mutator.append_children(inline_with_contents_text_and_block, &[block_child]);

        let inline_with_text = mutator.create_element(qual_name!("span"), vec![]);
        mutator.append_children(body, &[inline_with_text]);
        let text = mutator.create_text_node("text");
        mutator.append_children(inline_with_text, &[text]);

        let empty_inline = mutator.create_element(qual_name!("span"), vec![]);
        mutator.append_children(body, &[empty_inline]);

        let block_with_block = mutator.create_element(qual_name!("div"), vec![]);
        mutator.append_children(body, &[block_with_block]);
        let nested_block = mutator.create_element(qual_name!("div"), vec![]);
        mutator.append_children(block_with_block, &[nested_block]);
        drop(mutator);

        doc.resolve_at_frame_time();
        assert!(doc.nodes[inline_with_block].is_inline_with_only_block_children());
        assert!(doc.nodes[inline_with_whitespace_and_block].is_inline_with_only_block_children());
        assert!(!doc.nodes[inline_with_text_and_block].is_inline_with_only_block_children());
        assert!(doc.nodes[inline_with_nested_block].is_inline_with_only_block_children());
        assert!(doc.nodes[inline_with_comment_and_block].is_inline_with_only_block_children());
        assert!(
            !doc.nodes[inline_with_contents_text_and_block].is_inline_with_only_block_children()
        );
        assert!(!doc.nodes[inline_with_text].is_inline_with_only_block_children());
        assert!(!doc.nodes[empty_inline].is_inline_with_only_block_children());
        assert!(!doc.nodes[block_with_block].is_inline_with_only_block_children());
    }

    #[test]
    fn inline_with_only_block_children_follows_child_edits() {
        let mut doc = BaseDocument::new(DocumentConfig {
            viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
            ..Default::default()
        });
        doc.add_user_agent_stylesheet(crate::UserAgentStylesheet::parse(
            "html, body, div { display: block }",
        ));
        let root_id = doc.root_node().id;
        let mut mutator = doc.mutate();
        let html = mutator.create_element(qual_name!("html"), vec![]);
        mutator.append_children(root_id, &[html]);
        let body = mutator.create_element(qual_name!("body"), vec![]);
        mutator.append_children(html, &[body]);
        let span = mutator.create_element(qual_name!("span"), vec![]);
        mutator.append_children(body, &[span]);
        let text = mutator.create_text_node("text");
        mutator.append_children(span, &[text]);
        let block_child = mutator.create_element(qual_name!("div"), vec![]);
        mutator.append_children(span, &[block_child]);
        drop(mutator);
        doc.resolve_at_frame_time();
        assert!(!doc.nodes[span].is_inline_with_only_block_children());

        let mut mutator = doc.mutate();
        mutator.remove_and_drop_node(text);
        drop(mutator);
        doc.resolve_at_frame_time();
        assert!(doc.nodes[span].is_inline_with_only_block_children());

        let mut mutator = doc.mutate();
        let inline_child = mutator.create_element(qual_name!("span"), vec![]);
        mutator.append_children(span, &[inline_child]);
        drop(mutator);
        doc.resolve_at_frame_time();
        assert!(!doc.nodes[span].is_inline_with_only_block_children());
    }

    #[test]
    fn inline_with_only_block_children_follows_text_edits() {
        let mut doc = BaseDocument::new(DocumentConfig {
            viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
            ..Default::default()
        });
        doc.add_user_agent_stylesheet(crate::UserAgentStylesheet::parse(
            "html, body, div { display: block }",
        ));
        let root_id = doc.root_node().id;
        let mut mutator = doc.mutate();
        let html = mutator.create_element(qual_name!("html"), vec![]);
        mutator.append_children(root_id, &[html]);
        let body = mutator.create_element(qual_name!("body"), vec![]);
        mutator.append_children(html, &[body]);
        let span = mutator.create_element(qual_name!("span"), vec![]);
        mutator.append_children(body, &[span]);
        let whitespace = mutator.create_text_node("\n  ");
        mutator.append_children(span, &[whitespace]);
        let block_child = mutator.create_element(qual_name!("div"), vec![]);
        mutator.append_children(span, &[block_child]);
        drop(mutator);
        doc.resolve_at_frame_time();
        assert!(doc.nodes[span].is_inline_with_only_block_children());

        let mut mutator = doc.mutate();
        mutator.append_text_to_node(whitespace, "x").unwrap();
        drop(mutator);
        doc.resolve_at_frame_time();
        assert!(!doc.nodes[span].is_inline_with_only_block_children());
    }

    #[test]
    fn inline_with_only_block_children_follows_contents_descendant_edits() {
        let mut doc = BaseDocument::new(DocumentConfig {
            viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
            ..Default::default()
        });
        doc.add_user_agent_stylesheet(crate::UserAgentStylesheet::parse(
            "html, body, div { display: block } b { display: contents }",
        ));
        let root_id = doc.root_node().id;
        let mut mutator = doc.mutate();
        let html = mutator.create_element(qual_name!("html"), vec![]);
        mutator.append_children(root_id, &[html]);
        let body = mutator.create_element(qual_name!("body"), vec![]);
        mutator.append_children(html, &[body]);
        let span = mutator.create_element(qual_name!("span"), vec![]);
        mutator.append_children(body, &[span]);
        let contents = mutator.create_element(qual_name!("b"), vec![]);
        mutator.append_children(span, &[contents]);
        let block_in_contents = mutator.create_element(qual_name!("div"), vec![]);
        mutator.append_children(contents, &[block_in_contents]);
        let block_child = mutator.create_element(qual_name!("div"), vec![]);
        mutator.append_children(span, &[block_child]);
        drop(mutator);
        doc.resolve_at_frame_time();
        assert!(doc.nodes[span].is_inline_with_only_block_children());

        let mut mutator = doc.mutate();
        let text = mutator.create_text_node("text");
        mutator.append_children(contents, &[text]);
        drop(mutator);
        doc.resolve_at_frame_time();
        assert!(!doc.nodes[span].is_inline_with_only_block_children());
    }
}

#[cfg(test)]
mod font_face_override_tests {
    use super::*;
    use crate::net::{FontFaceOverrides, Resource, ResourceLoadResponse};
    use crate::text::FaceDescriptors;
    use crate::text::parlance::{FontStyle, FontWeight};

    /// Regression-pin for the `@font-face` descriptor-honouring fix.
    ///
    /// The bug was that `Resource::Font` carried only the raw font bytes,
    /// so `load_resource` registered fonts with `info_override = None` and
    /// parley fell back to the TTF's internal `name` table. After the fix,
    /// `Resource::Font` carries `FontFaceOverrides` and `load_resource`
    /// builds a `FontInfoOverride` from them — meaning a CSS-declared
    /// `font-family` alias wins over the file's own metadata.
    ///
    /// We drive `load_resource` directly with a fabricated response rather
    /// than go through HTML parsing → `fetch_font_face`, because the
    /// downstream HTML parser lives in `blitz-html` (would be a circular
    /// crate dependency). The mapping from `@font-face` descriptors into
    /// `FontFaceOverrides` is covered by the unit tests in `text/fonts.rs`; this
    /// test pins the load-side of the pipeline.
    #[test]
    fn font_face_overrides_alias_family_name() {
        const ALIAS: &str = "AliasedFamily";

        let mut document = BaseDocument::new(DocumentConfig::default());

        // Sanity: the alias name is not registered before we feed the font.
        {
            let mut ctx = document.font_ctx.lock().unwrap();
            assert!(
                ctx.collection.family_id(ALIAS).is_none(),
                "alias must not exist before registration",
            );
        }

        // Drive `load_resource` with a `Resource::Font` whose overrides
        // assert the CSS-side family name. We use the bullet font as a
        // valid font payload — its internal `name` table is irrelevant to
        // the assertion; what matters is whether the override wins.
        let response = ResourceLoadResponse {
            request_id: 0,
            node_id: None,
            resolved_url: Some(String::from("test://aliased-family")),
            result: Ok(Resource::Font(
                blitz_traits::net::Bytes::from_static(crate::BULLET_FONT),
                FontFaceOverrides {
                    family_name: Some(String::from(ALIAS)),
                    descriptors: FaceDescriptors {
                        weight: Some((FontWeight::new(800.0), FontWeight::new(800.0))),
                        style: Some((FontStyle::Italic, FontStyle::Italic)),
                        width: None,
                    },
                },
            )),
        };
        document.load_resource(response);

        // The override must have taken effect: parley's `Collection` now
        // resolves the CSS-declared alias to a registered family.
        let mut ctx = document.font_ctx.lock().unwrap();
        let family_id = ctx
            .collection
            .family_id(ALIAS)
            .expect("CSS-declared family name should be registered as a family alias");
        let resolved_name = ctx
            .collection
            .family_name(family_id)
            .expect("family id should resolve back to a name");
        assert_eq!(
            resolved_name, ALIAS,
            "registered family should report the CSS-declared name, \
             not the font file's internal `name` table entry",
        );
    }
}

#[cfg(test)]
mod change_tracking_tests {
    use super::*;
    use crate::qual_name;
    use blitz_traits::shell::ColorScheme;

    #[test]
    fn mutations_and_focus_changes_are_tracked() {
        let mut doc = BaseDocument::new(DocumentConfig {
            viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
            ..Default::default()
        });
        let root_id = doc.root_node().id;
        let mut mutator = doc.mutate();
        let html = mutator.create_element(qual_name!("html"), vec![]);
        let body = mutator.create_element(qual_name!("body"), vec![]);
        let button = mutator.create_element(qual_name!("button"), vec![]);
        mutator.append_children(body, &[button]);
        mutator.append_children(html, &[body]);
        mutator.append_children(root_id, &[html]);
        drop(mutator);
        doc.resolve_at_frame_time();
        assert!(doc.has_changes());

        doc.clear_changes();
        assert!(!doc.has_changes());

        doc.mutate()
            .set_attribute(button, qual_name!("aria-label"), "Submit");
        assert!(doc.has_changes());

        doc.clear_changes();
        assert!(doc.set_focus_to(button));
        assert!(doc.has_changes());

        doc.clear_changes();
        doc.clear_focus();
        assert!(doc.has_changes());
    }
}

/// sarko patch: see `BaseDocument::sarko_set_control_states`.
const SARKO_CONTROL_STATES: [ElementState; 8] = [
    ElementState::VALID,
    ElementState::INVALID,
    ElementState::USER_VALID,
    ElementState::USER_INVALID,
    ElementState::INRANGE,
    ElementState::OUTOFRANGE,
    ElementState::INDETERMINATE,
    ElementState::PLACEHOLDER_SHOWN,
];

pub(crate) fn sarko_control_states() -> ElementState {
    SARKO_CONTROL_STATES.iter().fold(ElementState::empty(), |a, &s| a | s)
}
