//! Live range updates on DOM mutation (https://dom.spec.whatwg.org/#concept-live-range).
//! Called by every mutation path (jsdom ops, editing): each is O(1) when no live range exists.

use super::dom::{self, N};
use crate::engine::Root;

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
