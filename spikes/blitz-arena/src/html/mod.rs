//! HTML semantics that need engine state (stream wpt-html, tasks/wpt-html.md): the popover
//! and dialog state bits behind `:popover-open` / `:modal`, and the DOM hooks (removal,
//! attribute changes) that run the HTML "removing steps" / "attribute change steps" of
//! showing popovers and open dialogs. The algorithms themselves (show popover, hide popover,
//! show a modal dialog, close watchers, light dismiss) are in `html/popover.js`: they fire
//! synchronous, cancelable events between their steps, and events are built in page JS.
//!
//! Ops 1180..=1199 (CLAUDE.md "Shared registries").

use crate::engine::Root;
use crate::js::{self, Arg, Ret};
use blitz_dom::{local_name, NodeId};

/// Per-document state, in the tab arena (jsdom `JsState::html`).
#[derive(Default)]
pub struct State {
    /// Elements popover.js watches (showing popovers, open dialogs). While zero, the DOM
    /// hooks below cost one comparison.
    watched: u32,
}

fn root<'a>(p: *mut Root) -> &'a mut Root {
    // SAFETY: `p` is the live Root of the document whose op is running (jsdom::native).
    unsafe { &mut *p }
}

/// Ops: 1180 (node, which, on) sets a state bit (0 :popover-open, 1 :modal);
/// 1181 (count) sets how many elements popover.js watches.
pub fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let r = root(p);
    match op {
        1180 => {
            if let Some(n) = a.first().and_then(crate::jsdom::id_of) {
                let which = a.get(1).map_or(0, |x| x.int()) as u8;
                r.doc.sarko_set_state(n, which, a.get(2).is_some_and(|x| x.int() != 0));
                r.js.dirty = true;
            }
            Ret::Undef
        }
        1181 => {
            r.js.html.watched = a.first().map_or(0, |x| x.int().max(0)) as u32;
            Ret::Undef
        }
        _ => Ret::Undef,
    }
}

/// After a node left or entered the tree (jsdom::remove_child / insert_children): popover.js
/// runs the removing steps of watched elements that are no longer connected and the insertion
/// steps of open dialogs that are connected again.
pub(crate) fn tree_changed(r: &mut Root) {
    if r.js.html.watched > 0 && r.js.has_ctx() {
        js::call(r.js.ctx as *mut js::Context, "__sarko_html_hook", 0.0, None);
    }
}

/// Before attribute `name` of element `n` changes (set or removed): whether popover.js needs
/// the change (the popover attribute of a watched element; `open` of a dialog or details,
/// `name` of a details), and if so whether the attribute was present. Pass the result to
/// `attr_changed` after the change. One comparison for any other attribute.
pub(crate) fn before_attr(r: &Root, n: NodeId, name: &str) -> Option<bool> {
    let relevant = match name.len() {
        7 if name.eq_ignore_ascii_case("popover") => r.js.html.watched > 0,
        4 if name.eq_ignore_ascii_case("open") || name.eq_ignore_ascii_case("name") => {
            let tag = r.doc.get_node(n).and_then(|x| x.element_data()).map(|e| e.name.local.clone());
            matches!(tag, Some(t) if t == local_name!("details") || (t == local_name!("dialog") && name.eq_ignore_ascii_case("open")))
        }
        _ => false,
    };
    (relevant && r.js.has_ctx()).then(|| crate::jsdom::find_attr(&r.doc, n, name).is_some())
}

/// After the change `before_attr` saw: popover.js runs the attribute change steps
/// (`had` = the attribute existed before).
pub(crate) fn attr_changed(r: &mut Root, n: NodeId, name: &str, had: Option<bool>) {
    let Some(had) = had else { return };
    let name = name.to_ascii_lowercase();
    let arg = format!("{name}:{}", had as u8);
    js::call(r.js.ctx as *mut js::Context, "__sarko_html_hook", n.as_u64() as f64, Some(&arg));
}
