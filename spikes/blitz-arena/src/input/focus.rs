//! Focus: sequential (Tab) order, focus()/blur() requests from page JS, the focused element,
//! and scrolling it into view.

use super::{Bridge, rt};
use super::bridge::{SHIM, ctx, ensure_shim};
use crate::engine::{App, Root};
use crate::js;
use blitz_dom::{BaseDocument, EventDriver, NodeId, local_name};

/// Focusable elements in tree order (tabindex >= 0, not disabled).
pub(super) fn focus_order(doc: &BaseDocument) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![doc.root_node().id];
    while let Some(id) = stack.pop() {
        let Some(n) = doc.get_node(id) else { continue };
        if let Some(el) = n.element_data() {
            let tab_ok = el.attr(local_name!("tabindex")).and_then(|v| v.trim().parse::<i32>().ok()).is_none_or(|t| t >= 0);
            if n.is_focussable() && tab_ok && el.attr(local_name!("disabled")).is_none() {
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
            crate::editing::caret::to_blitz(r) // selection highlight and caret (src/editing)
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

/// Ops 1150 focus() / 1151 blur() (node): run the focusing / unfocusing steps now, so
/// blur, focusout, focus and focusin have fired (and activeElement changed) when the call
/// returns. https://html.spec.whatwg.org/multipage/interaction.html#dom-focus
pub(crate) fn native(p: *mut Root, op: i32, a: &[js::Arg]) -> js::Ret {
    let r = rt(p);
    ensure_shim(r); // the Bridge mirrors the events through the shim
    let doc = &mut r.doc;
    let Some(id) = a.first().and_then(crate::jsdom::id_of).filter(|&n| doc.get_node(n).is_some()) else { return js::Ret::Undef };
    if op == 1150 {
        // Step 1: "If the element is not a focusable area, return": disabled elements,
        // elements that are neither focusable by default nor have a tabindex, nodes outside
        // the document (Blitz's rules, as for clicks).
        // ponytail: "being rendered" (display:none), inert and delegatesFocus are not checked.
        let focusable = doc.get_node(id).is_some_and(|n| {
            n.flags.is_in_document()
                && n.element_data().is_some_and(|e| !e.has_attr(local_name!("disabled")) && (e.is_focussable || e.attr(local_name!("tabindex")).is_some()))
        });
        // Already focused: set_focus_to changes nothing and queues no events.
        if !focusable || !doc.set_focus_to(id) {
            return js::Ret::Undef;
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
