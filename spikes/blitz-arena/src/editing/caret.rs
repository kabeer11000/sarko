//! The bridge between the DOM Selection and what the user sees and does: Blitz keeps its own
//! text selection as (inline root, byte offset in the root's layout text) and paints it; the
//! DOM Selection holds boundary points (node, UTF-16 offset). The layout's TextOffsetMap
//! (parley_web) maps between the two, so white-space collapsing is accounted for.
//!
//! - `from_blitz`: after a pointer press/drag, the DOM selection follows Blitz's.
//! - `to_blitz`: once per frame, if the DOM selection changed (script, editing commands),
//!   Blitz's highlight follows it, and a collapsed selection in a focused editing host gets
//!   a caret (BaseDocument::caret, painted by blitz-paint).
//!
//! All state is the DOM selection itself (in the arena) plus `State::painted`.

use super::dom::{self, N};
use super::exec::util::{editing_host_of, is_editable, is_editing_host};
use super::range::{Bp, bp};
use super::selection;
use crate::engine::Root;
use blitz_dom::TextAffinity;

/// The inline root laying out `n` and its offset map.
fn root_map(r: &Root, n: N) -> Option<(N, &blitz_dom::node::TextOffsetMap)> {
    // Detached nodes keep stale layout links; only connected ones are laid out.
    let root = r.doc.get_node(n).filter(|x| x.flags.is_in_document())?.inline_root_ancestor()?;
    let map = &root.element_data()?.inline_layout_data.as_ref()?.offset_map;
    Some((root.id, map))
}

/// Layout position of the first (or last) mapped node in `n`'s subtree, `n` included.
fn edge(r: &Root, n: N, last: bool) -> Option<(N, usize)> {
    let mut nodes = vec![n];
    nodes.extend(dom::descendants(r, n));
    if last {
        nodes.reverse();
    }
    nodes.into_iter().find_map(|d| {
        let (root, map) = root_map(r, d)?;
        let range = map.layout_range(d)?;
        Some((root, if last { range.end } else { range.start }))
    })
}

/// DOM boundary point -> (inline root, layout byte offset).
pub fn to_layout(r: &Root, p: Bp) -> Option<(N, usize)> {
    if dom::is_text(r, p.node) {
        let d = dom::data(r, p.node);
        let (root, map) = root_map(r, p.node)?;
        return Some((root, map.layout_offset(p.node, dom::byte_of(d, p.off))?));
    }
    if let Some(c) = dom::child_at(r, p.node, p.off) {
        if let Some(x) = edge(r, c, false) {
            return Some(x);
        }
    }
    if let Some(c) = p.off.checked_sub(1).and_then(|i| dom::child_at(r, p.node, i)) {
        if let Some(x) = edge(r, c, true) {
            return Some(x);
        }
    }
    // An empty element that is itself an inline root (an empty editing host's block).
    let el = r.doc.get_node(p.node)?;
    el.element_data()?.inline_layout_data.as_ref().map(|_| (p.node, 0))
}

/// (inline root, layout byte offset) -> DOM boundary point.
pub fn to_dom(r: &Root, root: N, off: usize) -> Option<Bp> {
    let map = &r.doc.get_node(root)?.element_data()?.inline_layout_data.as_ref()?.offset_map;
    let (n, src) = map.source_position(off, TextAffinity::Downstream)?;
    if dom::is_text(r, n) {
        let d = dom::data(r, n);
        let src = src.min(d.len());
        return Some(bp(n, dom::u16len(&d[..src])));
    }
    // A <br>, an inline box or generated text: before it, or after it past its start.
    let parent = dom::parent(r, n)?;
    let after = map.layout_range(n).is_some_and(|rg| off > rg.start);
    Some(bp(parent, dom::index(r, n) + after as usize))
}

/// After a pointer press or drag: the DOM selection follows Blitz's text selection. Returns
/// whether the selection changed (the caller schedules selectionchange).
pub fn from_blitz(r: &mut Root) -> bool {
    let points = r.doc.text_selection_points().and_then(|((ar, ao), (fr, fo))| Some((to_dom(r, ar, ao)?, to_dom(r, fr, fo)?)));
    // A press on an empty editing host or line hits no text, and Blitz then has no selection
    // or still the last one, elsewhere: the focused host gets the caret (at its start).
    let host = r.doc.get_focussed_node_id().filter(|&h| is_editing_host(r, Some(h)));
    if let Some(h) = host.filter(|&h| points.is_none_or(|(a, _)| editing_host_of(r, Some(a.node)) != Some(h))) {
        if selection::range_of(r).is_some_and(|(s, _)| editing_host_of(r, Some(s.node)) == Some(h)) {
            return false;
        }
        return set(r, bp(h, 0), bp(h, 0));
    }
    let Some((a, f)) = points else { return false };
    set(r, a, f)
}

fn set(r: &mut Root, a: Bp, f: Bp) -> bool {
    let v = r.js.editing.sel_version;
    let backward = super::range::cmp(r, f, a) == std::cmp::Ordering::Less;
    let (s, e) = if backward { (f, a) } else { (a, f) };
    selection::set_points(r, s, e, if backward { 2 } else { 1 });
    r.js.editing.painted = r.js.editing.sel_version;
    r.js.editing.sel_version != v
}

/// A press in a frame whose body is the editing host (rich text editors): keys go to the body.
pub fn focus_editable_body(r: &mut Root) {
    let focus = r.doc.get_focussed_node_id();
    let Ok(Some(body)) = r.doc.query_selector("body") else { return };
    if focus != Some(body) && is_editing_host(r, Some(body)) && editing_host_of(r, focus).is_none() {
        r.doc.set_focus_to(body);
    }
}

/// Once per frame: Blitz's highlight and the caret follow the DOM selection when it (or the
/// focus) changed since the last call. Returns whether it repainted something.
pub fn to_blitz(r: &mut Root) -> bool {
    let focus = r.doc.get_focussed_node_id();
    let key = (r.js.editing.sel_version, focus);
    if (r.js.editing.painted, r.js.editing.painted_focus) == key {
        return false;
    }
    r.js.editing.painted = key.0;
    r.js.editing.painted_focus = key.1;
    r.doc.caret = None;
    let Some((a, f)) = selection::anchor_focus(r) else {
        r.doc.clear_text_selection();
        return true;
    };
    crate::webstd::fresh(&mut r.doc); // offset maps of text the editing commands changed
    let (Some(la), Some(lf)) = (to_layout(r, a), to_layout(r, f)) else {
        r.doc.clear_text_selection(); // not laid out (display: none, detached)
        return true;
    };
    r.doc.set_text_selection(la.0, la.1, lf.0, lf.1);
    let host = editing_host_of(r, Some(a.node));
    let focused = host.is_some_and(|h| focus == Some(h)) || (r.js.editing.exec.design_mode && is_editable(r, Some(a.node)));
    if a == f && focused {
        r.doc.caret = Some(la);
    }
    true
}

/// Whether keys edit: the selection is in the focused editing host (or a designMode document).
pub fn editable(r: &Root) -> bool {
    let Some((s, _)) = selection::range_of(r) else { return false };
    let focus = r.doc.get_focussed_node_id();
    editing_host_of(r, Some(s.node)).is_some_and(|h| focus == Some(h)) || (r.js.editing.exec.design_mode && is_editable(r, Some(s.node)))
}
