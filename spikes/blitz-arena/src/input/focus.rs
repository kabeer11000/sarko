//! Focus: sequential (Tab) order, focus()/blur() requests from page JS, the focused element,
//! and scrolling it into view.

use super::{Bridge, rt};
use super::bridge::{SHIM, ctx, ensure_shim};
use crate::engine::{App, Root};
use crate::js;
use blitz_dom::{BaseDocument, EventDriver, NodeId, local_name};

/// HTML "rules for parsing integers" prefix check: a tabindex counts only when it is a valid
/// integer (optional whitespace and sign, then digits); `tabindex=invalid` does not make an
/// element focusable.
fn valid_tabindex(v: &str) -> bool {
    let v = v.trim_start_matches([' ', '\t', '\n', '\x0c', '\r']);
    let v = v.strip_prefix(['-', '+']).unwrap_or(v);
    v.starts_with(|c: char| c.is_ascii_digit())
}

/// Whether element `id` is a focusable area for focus() (HTML "focusable area"): not disabled,
/// and focusable by default or with a valid tabindex. Blitz's default set is corrected for
/// `<input type=hidden>` (never) and `<summary>` (only the first summary child of a
/// `<details>`, the details' summary).
fn focusable_area(doc: &BaseDocument, id: NodeId) -> bool {
    let Some(n) = doc.get_node(id) else { return false };
    let Some(e) = n.element_data() else { return false };
    if e.has_attr(local_name!("disabled")) || doc.sarko_blocked_by_modal(id) {
        return false;
    }
    // wpt-html: an inert node (the `inert` attribute on it or an ancestor) is not focusable.
    // https://html.spec.whatwg.org/#the-inert-attribute
    let mut a = Some(id);
    while let Some(x) = a.and_then(|x| doc.get_node(x)) {
        if x.element_data().is_some_and(|e| e.has_attr(local_name!("inert"))) {
            return false;
        }
        a = x.parent;
    }
    if e.attr(local_name!("tabindex")).is_some_and(valid_tabindex) {
        return true;
    }
    if !e.is_focussable {
        return false;
    }
    match &*e.name.local {
        "input" => !e.attr(local_name!("type")).is_some_and(|t| t.eq_ignore_ascii_case("hidden")),
        "summary" => n.parent.and_then(|p| doc.get_node(p)).is_some_and(|p| {
            p.element_data().is_some_and(|pe| &*pe.name.local == "details")
                && p.children.iter().find(|&&c| doc.get_node(c).and_then(|c| c.element_data()).is_some_and(|ce| &*ce.name.local == "summary")) == Some(&id)
        }),
        _ => true,
    }
}

/// HTML "being rendered", as far as focus cares: styled, no `display: none` on it or an
/// ancestor, and visible. Styles must be flushed (`webstd::fresh`).
fn rendered(doc: &BaseDocument, id: NodeId) -> bool {
    use style::values::computed::Display;
    let Some(n) = doc.get_node(id) else { return false };
    if n.primary_styles().is_none_or(|s| s.get_inherited_box().visibility != style::computed_values::visibility::T::Visible) {
        return false;
    }
    let mut a = Some(id);
    while let Some(x) = a.and_then(|x| doc.get_node(x)) {
        if x.primary_styles().is_some_and(|s| s.get_box().display == Display::None) {
            return false;
        }
        a = x.parent;
    }
    true
}

/// Where Tab (`back`: Shift+Tab) goes from `from`: positive tabindex first in ascending order,
/// then the rest in tree order, wrapping. From an element that is not a stop (nothing focused,
/// tabindex=-1, a clicked paragraph) it is the next stop in tree order.
/// ponytail: one scope per document; shadow roots and radio groups do not order separately.
fn next_in_tab_order(doc: &BaseDocument, from: Option<NodeId>, back: bool) -> Option<NodeId> {
    let mut stops: Vec<(i32, usize, NodeId)> = Vec::new(); // (tabindex key, tree position, node)
    let mut at = 0;
    let mut stack = vec![doc.root_node().id];
    let mut pos = 0;
    while let Some(id) = stack.pop() {
        let Some(n) = doc.get_node(id) else { continue };
        pos += 1;
        if from == Some(id) {
            at = pos;
        }
        if let Some(el) = n.element_data() {
            let index = el.attr(local_name!("tabindex")).and_then(|v| v.trim().parse::<i32>().ok());
            if index.is_none_or(|t| t >= 0) && n.is_focussable() && focusable_area(doc, id) && rendered(doc, id) {
                stops.push((index.filter(|&t| t > 0).unwrap_or(i32::MAX), pos, id));
            }
        }
        stack.extend(n.children.iter().rev());
    }
    stops.sort_unstable_by_key(|s| (s.0, s.1));
    let len = stops.len();
    let next = match stops.iter().position(|s| Some(s.2) == from) {
        Some(i) => Some((i + if back { len - 1 } else { 1 }) % len),
        None if at == 0 => len.checked_sub(1).map(|last| if back { last } else { 0 }),
        None => {
            let normal = stops.partition_point(|s| s.0 != i32::MAX);
            let tail = &stops[normal..];
            if back { tail.iter().rposition(|s| s.1 < at) } else { tail.iter().position(|s| s.1 > at) }
                .map(|i| i + normal)
                .or_else(|| len.checked_sub(1).map(|last| if back { last } else { 0 }))
        }
    };
    next.map(|i| stops[i].2)
}

/// The Tab key's default action.
pub(super) fn move_tab(p: *mut Root, back: bool) {
    let doc = &mut rt(p).doc;
    crate::webstd::fresh(doc);
    let root = doc.try_root_element().map(|n| n.id);
    let from = doc.get_focussed_node_id().filter(|&id| Some(id) != root);
    if let Some(id) = next_in_tab_order(doc, from, back) {
        doc.set_focus_to(id);
        EventDriver::new(&mut rt(p).doc, Bridge(p)).flush_pending_events();
    }
}

/// Focusing inside a frame focuses the `<iframe>`s above it, so keys reach the frame.
/// https://html.spec.whatwg.org/multipage/interaction.html#focus-update-steps
fn focus_containers(mut p: *mut Root) {
    while rt(p).frame.parent != 0 {
        let node = NodeId::from_u64(rt(p).frame.node);
        p = rt(p).frame.parent as *mut Root;
        if rt(p).doc.get_node(node).is_some() && rt(p).doc.set_focus_to(node) {
            ensure_shim(rt(p));
            EventDriver::new(&mut rt(p).doc, Bridge(p)).flush_pending_events();
        }
    }
}

/// The focusing steps' scroll: nothing when the element shows, centred when it is off screen.
fn reveal(doc: &mut BaseDocument, id: NodeId) {
    use blitz_dom::{ScrollBehavior, ScrollLogicalPosition as P};
    crate::webstd::fresh(doc);
    let Some(rect) = doc.get_client_bounding_rect(id) else { return };
    let height = doc.viewport().logical_size().1 as f64;
    let block = if rect.y + rect.height <= 0.0 || rect.y >= height { P::Center } else { P::Nearest };
    doc.scroll_into_view(id, ScrollBehavior::Auto, block, P::Nearest);
}

/// HTML "flush autofocus candidates", a rendering step of the top document: the first rendered,
/// focusable `[autofocus]` element takes the focus, unless the URL points at an element. The
/// tree is searched only when there is a reason: once after load, then after script sets the
/// attribute or parses markup naming it (`autofocus_idle`, jsdom.rs). Any focus ends it for
/// good (bridge.rs).
/// ponytail: tree order, not insertion order; frames do not autofocus; an element that got the
/// attribute while detached and is inserted a frame later, or comes from a cloned template, is
/// missed (needs an insertion hook in blitz-dom's mutator).
pub(crate) fn autofocus(p: *mut Root) {
    if crate::frames::top_of(p) != p {
        return;
    }
    let r = rt(p);
    if r.js.autofocus_done || r.js.autofocus_idle || !r.js.loaded() {
        return;
    }
    r.js.autofocus_idle = true;
    let doc = &mut r.doc;
    let root = doc.try_root_element().map(|n| n.id);
    if doc.get_focussed_node_id().is_some_and(|id| Some(id) != root) {
        r.js.autofocus_done = true;
        return;
    }
    let target = doc.url().fragment().filter(|f| !f.is_empty()).map(str::to_owned);
    let mut candidates = Vec::new();
    let mut stack = vec![doc.root_node().id];
    while let Some(id) = stack.pop() {
        let Some(n) = doc.get_node(id) else { continue };
        if let Some(el) = n.element_data() {
            if target.is_some() && el.attr(local_name!("id")) == target.as_deref() {
                r.js.autofocus_done = true;
                return;
            }
            if el.attr(local_name!("autofocus")).is_some() {
                candidates.push(id);
            }
        }
        stack.extend(n.children.iter().rev());
    }
    if candidates.is_empty() {
        return;
    }
    crate::webstd::fresh(doc);
    let Some(id) = candidates.into_iter().find(|&id| focusable_area(doc, id) && rendered(doc, id)) else { return };
    r.js.autofocus_done = true;
    if r.js.has_ctx() {
        ensure_shim(r); // before the focus events, which go to the page
    }
    if r.doc.set_focus_to(id) {
        reveal(&mut r.doc, id);
        r.scroll = r.doc.viewport_scroll().y;
        r.js.dirty = true;
        EventDriver::new(&mut rt(p).doc, Bridge(p)).flush_pending_events();
    }
}

impl App {

    /// Per frame: install the input shim, sync the caret, and dispatch boundary events for
    /// hover changes under a still pointer. (focus()/blur() run synchronously: `native`.)
    pub fn tick_input(&mut self) {
        crate::dnd::os_tick(self); // drags from other applications (src/dnd)
        let tab = &self.tabs[self.active];
        let (Some(a), Some(r)) = (tab.arena(), tab.root()) else { return };
        if !r.js.has_ctx() {
            return;
        }
        let p = r as *mut Root;
        let repaint = a.enter(|| {
            let r = rt(p);
            if js::call(ctx(r), "__sarko_ipoll", 0.0, None) == 0.0 {
                js::eval(ctx(r), SHIM, "sarko:input");
            }
            let mut repaint = crate::editing::caret::to_blitz(r); // selection highlight and caret (src/editing)
            let focused = crate::frames::focused_document(p);
            if focused != p && rt(focused).js.has_ctx() {
                repaint |= crate::editing::caret::to_blitz(rt(focused));
            }
            repaint
        });
        if repaint {
            self.content_dirty = true;
        }
        self.hover_after_changes();
    }

    /// The focused element (Blitz reports the root element when nothing is focused).
    pub fn focused(&self) -> Option<NodeId> {
        let doc = &self.tabs[self.active].root()?.doc;
        doc.get_focussed_node_id().filter(|&id| doc.try_root_element().is_none_or(|r| r.id != id))
    }

    /// Something in the active page other than its body has the keyboard focus.
    pub fn page_has_focus(&self) -> bool {
        self.tabs[self.active].arena().is_some_and(|a| a.enter(|| self.focused().is_some_and(|id| !self.is_body(id))))
    }

    /// Whether `id` is the active document's <body>.
    pub fn is_body(&self, id: NodeId) -> bool {
        let Some(r) = self.tabs[self.active].root() else { return false };
        r.doc.get_node(id).and_then(|n| n.element_data()).is_some_and(|e| e.name.local == blitz_dom::local_name!("body"))
    }

    /// Whether the focused element takes typing (<input>, <textarea>).
    pub fn editable_focus(&self) -> bool {
        let Some(r) = self.tabs[self.active].root() else { return false };
        r.doc.get_focussed_node_id().and_then(|id| r.doc.get_node(id)).and_then(|n| n.element_data()).is_some_and(|e| e.text_input_data().is_some())
    }

    pub(super) fn scroll_focus_into_view(&mut self) {
        let Some(id) = self.focused() else { return };
        self.with_page(|p| {
            let doc = &mut rt(p).doc;
            let (Some(rect), vh) = (doc.get_client_bounding_rect(id), doc.viewport().logical_size().1 as f64) else { return };
            let dy = if rect.y < 0.0 {
                rect.y - 24.0
            } else if rect.y + rect.height > vh {
                (rect.y + rect.height - vh + 24.0).min(rect.y)
            } else {
                return;
            };
            doc.scroll_viewport_by(0.0, -dy);
        });
    }
}

/// Ops 1170 focus() / 1171 blur() (node): run the focusing / unfocusing steps now, so
/// blur, focusout, focus and focusin have fired (and activeElement changed) when the call
/// returns. https://html.spec.whatwg.org/multipage/interaction.html#dom-focus
/// Op 1172: the focused element's node id (document.activeElement).
pub(crate) fn native(p: *mut Root, op: i32, a: &[js::Arg]) -> js::Ret {
    let r = rt(p);
    if op == 1172 {
        // The focused element for document.activeElement (input/bridge.rs): Blitz's focus is
        // the one source of truth; 0 when the viewport (root element) has focus or the focused
        // node left the document (HTML "focus fixup": the body is the active element).
        let doc = &r.doc;
        let root = doc.try_root_element().map(|n| n.id);
        return js::Ret::Num(doc.get_focussed_node_id().filter(|&id| Some(id) != root && doc.get_node(id).is_some_and(|n| n.flags.is_in_document())).map_or(0.0, |id| id.as_u64() as f64));
    }
    // Op 1173: the dialog focusing steps set the autofocus processed flag, focused or not.
    if op == 1173 {
        rt(crate::frames::top_of(p)).js.autofocus_done = true;
        return js::Ret::Undef;
    }
    ensure_shim(r); // the Bridge mirrors the events through the shim
    let doc = &mut r.doc;
    let Some(id) = a.first().and_then(crate::jsdom::id_of).filter(|&n| doc.get_node(n).is_some()) else { return js::Ret::Undef };
    if op == 1170 {
        // Step 1: "If the element is not a focusable area, return": disabled elements,
        // elements that are neither focusable by default nor have a tabindex, nodes outside
        // the document (Blitz's rules, as for clicks).
        // ponytail: "being rendered" (display:none) and delegatesFocus are not checked.
        let focusable = doc.get_node(id).is_some_and(|n| n.flags.is_in_document() && focusable_area(doc, id));
        // In a designMode frame the body stands for the document, which takes focus.
        if focusable || r.js.editing.exec.design_mode {
            focus_containers(p);
        }
        // Already focused: set_focus_to changes nothing and queues no events.
        if !focusable || !doc.set_focus_to(id) {
            return js::Ret::Undef;
        }
        // FocusOptions.focusVisible overrides the heuristic when focus moves.
        if let Some(&js::Arg::Num(v @ (0.0 | 1.0))) = a.get(1) {
            doc.sarko_set_focus_ring(id, v == 1.0);
        }
        // Third argument: FocusOptions.preventScroll.
        if !matches!(a.get(2), Some(&js::Arg::Num(v)) if v == 1.0) {
            reveal(doc, id);
            r.scroll = r.doc.viewport_scroll().y;
            r.js.dirty = true;
        }
    } else {
        // https://html.spec.whatwg.org/multipage/interaction.html#dom-blur: only the focused
        // element unfocuses (the viewport becomes the focused area).
        if doc.get_focussed_node_id() != Some(id) {
            return js::Ret::Undef;
        }
        doc.clear_focus();
    }
    EventDriver::new(&mut rt(p).doc, Bridge(p)).flush_pending_events();
    js::Ret::Undef
}
