//! Live range updates on DOM mutation (https://dom.spec.whatwg.org/#concept-live-range).
//! Called by every mutation path (jsdom ops, editing): each is O(1) when no live range exists.

use super::dom::{self, N};
use crate::engine::Root;
use crate::js::Ret;

/// A mutation record of a native edit. `kind`: 0 removed, 1 added, 2 character data,
/// 3 attribute. `text`: the attribute name; `old`: the old data or value.
#[derive(Clone)]
pub struct Record {
    pub kind: u8,
    pub target: N,
    pub node: Option<N>,
    pub prev: Option<N>,
    pub next: Option<N>,
    pub text: String,
    pub old: Option<String>,
}

/// Record a character data or attribute change of `target` (only while an edit is logged).
pub fn changed(r: &mut Root, target: N, attr: Option<&str>, old: Option<&str>) {
    if let Some(log) = r.js.editing.log.as_mut() {
        let kind = if attr.is_some() { 3 } else { 2 };
        log.push(Record { kind, target, node: None, prev: None, next: None, text: attr.unwrap_or_default().into(), old: old.map(Into::into) });
    }
}

fn child_list(r: &mut Root, kind: u8, target: N, node: N) {
    let (prev, next) = (dom::prev_sibling(r, node), dom::next_sibling(r, node));
    if let Some(log) = r.js.editing.log.as_mut() {
        log.push(Record { kind, target, node: Some(node), prev, next, text: String::new(), old: None });
    }
}

/// Op 898 (webstd/selection.js `logged`).
pub fn log_op(r: &mut Root, mode: i32, i: usize) -> Ret {
    let ed = &mut r.js.editing;
    match mode {
        0 => ed.log = Some(Vec::new()),
        1 => {
            let root = r.doc.root_node().id;
            let id = |n: N| if n == root { 0.0 } else { n.as_u64() as f64 };
            let opt = |n: Option<N>| n.map_or(-1.0, id);
            let log = ed.log.as_deref().unwrap_or_default();
            return Ret::List(log.iter().flat_map(|c| [c.kind as f64, id(c.target), opt(c.node), opt(c.prev), opt(c.next)]).collect());
        }
        2 => return ed.log.as_ref().and_then(|l| l.get(i)?.old.clone()).map_or(Ret::Null, Ret::Str),
        3 => return Ret::Str(ed.log.as_ref().and_then(|l| l.get(i)).map(|c| c.text.clone()).unwrap_or_default()),
        _ => ed.log = None,
    }
    Ret::Undef
}

fn any(r: &Root) -> bool {
    r.js.editing.ranges.live > 0
}

/// Apply `f` to every boundary point of every live range.
fn each_bp(r: &mut Root, mut f: impl FnMut(&Root, &mut N, &mut usize)) {
    let mut slots = std::mem::take(&mut r.js.editing.ranges.slots);
    for lr in slots.iter_mut().flatten() {
        f(r, &mut lr.start.node, &mut lr.start.off);
        f(r, &mut lr.end.node, &mut lr.end.off);
    }
    r.js.editing.ranges.slots = slots;
    r.js.editing.sel_version += 1;
}

/// "Removing steps" of the remove algorithm, run before `node` leaves its parent.
/// https://dom.spec.whatwg.org/#concept-node-remove (steps 4-7)
pub fn removing(r: &mut Root, node: N) {
    if r.js.editing.log.is_some() {
        if let Some(parent) = dom::parent(r, node) {
            child_list(r, 0, parent, node);
        }
    }
    if !any(r) {
        return;
    }
    let Some(parent) = dom::parent(r, node) else { return };
    let index = dom::index(r, node);
    each_bp(r, |r, n, off| {
        if dom::is_inclusive_ancestor(r, node, *n) {
            *n = parent;
            *off = index;
        } else if *n == parent && *off > index {
            *off -= 1;
        }
    });
}

/// Insert algorithm step 2: after `count` nodes were inserted into `parent` starting with
/// `first`. https://dom.spec.whatwg.org/#concept-node-insert
pub fn inserted(r: &mut Root, parent: N, first: N, count: usize) {
    if r.js.editing.log.is_some() {
        let mut n = Some(first);
        for _ in 0..count {
            let Some(c) = n else { break };
            child_list(r, 1, parent, c);
            n = dom::next_sibling(r, c);
        }
    }
    if !any(r) || count == 0 {
        return;
    }
    let index = dom::index(r, first);
    each_bp(r, |_, n, off| {
        if *n == parent && *off > index {
            *off += count;
        }
    });
}

/// "Replace all" with nothing (innerHTML / textContent setters), before the children go:
/// every boundary point inside `parent`'s subtree moves to (parent, 0).
pub fn replacing_all(r: &mut Root, parent: N) {
    if !any(r) {
        return;
    }
    each_bp(r, |r, n, off| {
        if dom::is_inclusive_ancestor(r, parent, *n) {
            *n = parent;
            *off = 0;
        }
    });
}

/// Replace data steps 8-11. https://dom.spec.whatwg.org/#concept-cd-replace
pub fn data_replaced(r: &mut Root, node: N, offset: usize, count: usize, added: usize) {
    if !any(r) {
        return;
    }
    each_bp(r, |_, n, off| {
        if *n != node {
            return;
        }
        if *off > offset && *off <= offset + count {
            *off = offset;
        } else if *off > offset + count {
            *off = *off + added - count;
        }
    });
}

/// Split text step 7.2-7.5, after `new` was inserted after `node` (at index `idx`) in `parent`.
pub fn split(r: &mut Root, node: N, new: N, offset: usize, parent: N, idx: usize) {
    if !any(r) {
        return;
    }
    each_bp(r, |_, n, off| {
        if *n == node && *off > offset {
            *n = new;
            *off -= offset;
        } else if *n == parent && *off == idx + 1 {
            *off += 1;
        }
    });
}

/// normalize(): `gone` (a Text node after `into`) was merged into `into` at `len`.
pub fn merged(r: &mut Root, gone: N, into: N, len: usize) {
    if !any(r) {
        return;
    }
    let (p, i) = (dom::parent(r, gone), dom::index(r, gone));
    each_bp(r, |_, n, off| {
        if *n == gone {
            *n = into;
            *off += len;
        } else if Some(*n) == p && *off == i {
            *n = into;
            *off = len;
        }
    });
}
