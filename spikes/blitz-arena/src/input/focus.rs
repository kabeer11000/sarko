//! Focus: sequential (Tab) order, focus()/blur() requests from page JS, the focused element,
//! and scrolling it into view.

use super::{Bridge, rt};
use super::bridge::{SHIM, ctx};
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

    /// Run focus()/blur() requests made by page JS. Call once per frame.
    pub fn tick_input(&mut self) {
        crate::dnd::os_tick(self); // drags from other applications (src/dnd)
        let tab = &self.tabs[self.active];
        let (Some(a), Some(r)) = (tab.arena(), tab.root()) else { return };
        if !r.js.has_ctx() {
            return;
        }
        let p = r as *mut Root;
        let (req, repaint) = a.enter(|| {
            let r = rt(p);
            let v = js::call(ctx(r), "__sarko_ipoll", 0.0, None);
            if v == 0.0 {
                js::eval(ctx(r), SHIM, "sarko:input");
            }
            (v, crate::editing::caret::to_blitz(r)) // selection highlight and caret (src/editing)
        });
        if repaint {
            self.content_dirty = true;
        }
        if std::env::var_os("SARKO_INPUT_DEBUG").is_some() && req != 1.0 {
            eprintln!("input: focus request {req}");
        }
        if req == 2.0 || req >= 16.0 {
            self.with_page(|p| {
                let doc = &mut rt(p).doc;
                if req == 2.0 {
                    doc.clear_focus();
                } else {
                    let id = NodeId::from_u64((req - 16.0) as u64);
                    if doc.get_node(id).is_some() {
                        doc.set_focus_to(id);
                    }
                }
                EventDriver::new(&mut rt(p).doc, Bridge(p)).flush_pending_events();
            });
            self.content_dirty = true;
            self.scroll_focus_into_view();
        }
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
