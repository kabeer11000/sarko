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

/// Focusable elements in tree order (tabindex >= 0, not disabled).
pub(super) fn focus_order(doc: &BaseDocument) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![doc.root_node().id];
    while let Some(id) = stack.pop() {
        let Some(n) = doc.get_node(id) else { continue };
        if let Some(el) = n.element_data() {
            let tab_ok = el.attr(local_name!("tabindex")).and_then(|v| v.trim().parse::<i32>().ok()).is_none_or(|t| t >= 0);
            if n.is_focussable() && tab_ok && el.attr(local_name!("disabled")).is_none() && !doc.sarko_blocked_by_modal(id) {
                out.push(id);
            }
        }
        stack.extend(n.children.iter().rev());
    }
    out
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
    ensure_shim(r); // the Bridge mirrors the events through the shim
    let doc = &mut r.doc;
    let Some(id) = a.first().and_then(crate::jsdom::id_of).filter(|&n| doc.get_node(n).is_some()) else { return js::Ret::Undef };
    if op == 1170 {
        // Step 1: "If the element is not a focusable area, return": disabled elements,
        // elements that are neither focusable by default nor have a tabindex, nodes outside
        // the document (Blitz's rules, as for clicks).
        // ponytail: "being rendered" (display:none) and delegatesFocus are not checked.
        let focusable = doc.get_node(id).is_some_and(|n| n.flags.is_in_document() && focusable_area(doc, id));
        // Already focused: set_focus_to changes nothing and queues no events.
        if !focusable || !doc.set_focus_to(id) {
            return js::Ret::Undef;
        }
        // FocusOptions.focusVisible overrides the heuristic when focus moves.
        if let Some(&js::Arg::Num(v @ (0.0 | 1.0))) = a.get(1) {
            doc.sarko_set_focus_ring(id, v == 1.0);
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
