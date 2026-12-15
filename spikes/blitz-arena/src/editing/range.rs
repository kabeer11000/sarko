//! Live ranges (DOM Standard "Interface Range"): the store kept per document in the tab
//! arena, and the algorithms on it. JS Range objects hold a slot id (webstd/selection.js);
//! the selection and editing commands use slots of their own.
//! https://dom.spec.whatwg.org/#ranges

use super::dom::{self, DomErr, Kind, N, Res};
use crate::engine::Root;
use std::cmp::Ordering;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Bp {
    pub node: N,
    pub off: usize,
}

pub fn bp(node: N, off: usize) -> Bp {
    Bp { node, off }
}

#[derive(Clone, Copy, Debug)]
pub struct LiveRange {
    pub start: Bp,
    pub end: Bp,
    /// Referenced by a JS Range object / by the selection / by native code.
    pub js: bool,
    pub sel: bool,
    pub native: bool,
}

#[derive(Default)]
pub struct Ranges {
    pub slots: Vec<Option<LiveRange>>,
    free: Vec<usize>,
    pub live: usize,
}

impl Ranges {
    pub fn add(&mut self, start: Bp, end: Bp) -> usize {
        self.live += 1;
        let lr = Some(LiveRange { start, end, js: false, sel: false, native: false });
        match self.free.pop() {
            Some(i) => {
                self.slots[i] = lr;
                i
            }
            None => {
                self.slots.push(lr);
                self.slots.len() - 1
            }
        }
    }
    pub fn get(&self, id: usize) -> Option<LiveRange> {
        self.slots.get(id).copied().flatten()
    }
    pub fn get_mut(&mut self, id: usize) -> Option<&mut LiveRange> {
        self.slots.get_mut(id).and_then(|s| s.as_mut())
    }
    /// Drop the slot when nothing references it any more.
    pub fn release(&mut self, id: usize) {
        if self.get(id).is_some_and(|l| !l.js && !l.sel && !l.native) {
            self.slots[id] = None;
            self.free.push(id);
            self.live -= 1;
        }
    }
}

pub fn get(r: &Root, id: usize) -> Option<(Bp, Bp)> {
    r.js.editing.ranges.get(id).map(|l| (l.start, l.end))
}

fn st(r: &Root, id: usize) -> Bp {
    r.js.editing.ranges.get(id).map_or(bp(r.doc.root_node().id, 0), |l| l.start)
}

fn en(r: &Root, id: usize) -> Bp {
    r.js.editing.ranges.get(id).map_or(bp(r.doc.root_node().id, 0), |l| l.end)
}

pub fn set(r: &mut Root, id: usize, s: Bp, e: Bp) {
    if let Some(l) = r.js.editing.ranges.get_mut(id) {
        l.start = s;
        l.end = e;
    }
}

/// A native-owned live range (editing commands); free with `drop_native`.
pub fn new_native(r: &mut Root, s: Bp, e: Bp) -> usize {
    let id = r.js.editing.ranges.add(s, e);
    r.js.editing.ranges.get_mut(id).unwrap().native = true;
    id
}

pub fn drop_native(r: &mut Root, id: usize) {
    if let Some(l) = r.js.editing.ranges.get_mut(id) {
        l.native = false;
    }
    r.js.editing.ranges.release(id);
}

/// https://dom.spec.whatwg.org/#concept-range-bp-position
pub fn cmp(r: &Root, a: Bp, b: Bp) -> Ordering {
    if a.node == b.node {
        return a.off.cmp(&b.off);
    }
    if dom::tree_order(r, a.node, b.node) == Ordering::Greater {
        return cmp(r, b, a).reverse();
    }
    if dom::is_ancestor(r, a.node, b.node) {
        let mut child = b.node;
        while dom::parent(r, child) != Some(a.node) {
            match dom::parent(r, child) {
                Some(p) => child = p,
                None => break,
            }
        }
        if dom::index(r, child) < a.off {
            return Ordering::Greater;
        }
    }
    Ordering::Less
}

pub fn collapsed(s: Bp, e: Bp) -> bool {
    s == e
}

/// https://dom.spec.whatwg.org/#contained
pub fn contained(r: &Root, n: N, s: Bp, e: Bp) -> bool {
    dom::root_of(r, n) == dom::root_of(r, s.node) && cmp(r, bp(n, 0), s) == Ordering::Greater && cmp(r, bp(n, dom::length(r, n)), e) == Ordering::Less
}

/// https://dom.spec.whatwg.org/#partially-contained
pub fn partially_contained(r: &Root, n: N, s: Bp, e: Bp) -> bool {
    dom::is_inclusive_ancestor(r, n, s.node) != dom::is_inclusive_ancestor(r, n, e.node)
}

pub fn common_ancestor(r: &Root, s: Bp, e: Bp) -> N {
    let mut c = s.node;
    while !dom::is_inclusive_ancestor(r, c, e.node) {
        match dom::parent(r, c) {
            Some(p) => c = p,
            None => break,
        }
    }
    c
}

/// Nodes contained in the range, tree order.
pub fn contained_nodes(r: &Root, s: Bp, e: Bp) -> Vec<N> {
    let ca = common_ancestor(r, s, e);
    dom::descendants(r, ca).into_iter().filter(|&n| contained(r, n, s, e)).collect()
}

/// https://dom.spec.whatwg.org/#concept-range-bp-set
pub fn set_bp(r: &mut Root, id: usize, start: bool, node: N, off: usize) -> Res<()> {
    if off > dom::length(r, node) {
        return Err(DomErr::IndexSize);
    }
    let p = bp(node, off);
    let (s, e) = (st(r, id), en(r, id));
    let other_root = dom::root_of(r, if start { e.node } else { s.node }) != dom::root_of(r, node);
    if start {
        let e = if other_root || cmp(r, p, e) == Ordering::Greater { p } else { e };
        set(r, id, p, e);
    } else {
        let s = if other_root || cmp(r, p, s) == Ordering::Less { p } else { s };
        set(r, id, s, p);
    }
    Ok(())
}

/// setStartBefore (0), setStartAfter (1), setEndBefore (2), setEndAfter (3).
pub fn set_around(r: &mut Root, id: usize, mode: i64, node: N) -> Res<()> {
    let parent = dom::parent(r, node).ok_or(DomErr::InvalidNodeType)?;
    let i = dom::index(r, node) + (mode & 1) as usize;
    set_bp(r, id, mode < 2, parent, i)
}

pub fn select(r: &mut Root, id: usize, node: N, contents: bool) -> Res<()> {
    if contents {
        let len = dom::length(r, node);
        set(r, id, bp(node, 0), bp(node, len));
    } else {
        let parent = dom::parent(r, node).ok_or(DomErr::InvalidNodeType)?;
        let i = dom::index(r, node);
        set(r, id, bp(parent, i), bp(parent, i + 1));
    }
    Ok(())
}

pub fn collapse(r: &mut Root, id: usize, to_start: bool) {
    let (s, e) = (st(r, id), en(r, id));
    let p = if to_start { s } else { e };
    set(r, id, p, p);
}

/// compareBoundaryPoints(how, source).
pub fn compare_points(r: &Root, id: usize, how: i64, other: usize) -> Res<i32> {
    if !(0..=3).contains(&how) {
        return Err(DomErr::NotSupported);
    }
    let (s, e, os, oe) = (st(r, id), en(r, id), st(r, other), en(r, other));
    if dom::root_of(r, s.node) != dom::root_of(r, os.node) {
        return Err(DomErr::WrongDocument);
    }
    let (a, b) = match how {
        0 => (s, os),
        1 => (e, os),
        2 => (e, oe),
        _ => (s, oe),
    };
    Ok(cmp(r, a, b) as i32)
}

fn point_check(r: &Root, id: usize, node: N, off: usize) -> Res<Option<Ordering>> {
    if dom::root_of(r, node) != dom::root_of(r, st(r, id).node) {
        return Ok(None);
    }
    if off > dom::length(r, node) {
        return Err(DomErr::IndexSize);
    }
    let p = bp(node, off);
    Ok(Some(if cmp(r, p, st(r, id)) == Ordering::Less {
        Ordering::Less
    } else if cmp(r, p, en(r, id)) == Ordering::Greater {
        Ordering::Greater
    } else {
        Ordering::Equal
    }))
}

pub fn compare_point(r: &Root, id: usize, node: N, off: usize) -> Res<i32> {
    match point_check(r, id, node, off)? {
        None => Err(DomErr::WrongDocument),
        Some(o) => Ok(o as i32),
    }
}

pub fn is_point_in(r: &Root, id: usize, node: N, off: usize) -> Res<bool> {
    Ok(point_check(r, id, node, off)? == Some(Ordering::Equal))
}

pub fn intersects(r: &Root, id: usize, node: N) -> bool {
    let (s, e) = (st(r, id), en(r, id));
    if dom::root_of(r, node) != dom::root_of(r, s.node) {
        return false;
    }
    let Some(parent) = dom::parent(r, node) else { return true };
    let i = dom::index(r, node);
    cmp(r, bp(parent, i), e) == Ordering::Less && cmp(r, bp(parent, i + 1), s) == Ordering::Greater
}

/// https://dom.spec.whatwg.org/#dom-range-stringifier
pub fn to_string(r: &Root, s: Bp, e: Bp) -> String {
    if s.node == e.node && dom::is_text(r, s.node) {
        return dom::sub16(dom::data(r, s.node), s.off, e.off).to_string();
    }
    let mut out = String::new();
    if dom::is_text(r, s.node) {
        let d = dom::data(r, s.node);
        out.push_str(dom::sub16(d, s.off, dom::u16len(d)));
    }
    for n in contained_nodes(r, s, e) {
        if dom::is_text(r, n) {
            out.push_str(dom::data(r, n));
        }
    }
    if dom::is_text(r, e.node) {
        out.push_str(dom::sub16(dom::data(r, e.node), 0, e.off));
    }
    out
}

/// https://dom.spec.whatwg.org/#dom-range-deletecontents
pub fn delete_contents(r: &mut Root, id: usize) -> Res<()> {
    let (s, e) = (st(r, id), en(r, id));
    if s == e {
        return Ok(());
    }
    if s.node == e.node && dom::is_chardata(r, s.node) {
        return dom::replace_data(r, s.node, s.off, e.off - s.off, "");
    }
    let all = contained_nodes(r, s, e);
    let remove: Vec<N> = all.iter().copied().filter(|&n| !dom::parent(r, n).is_some_and(|p| all.contains(&p))).collect();
    let (new_node, new_off) = if dom::is_inclusive_ancestor(r, s.node, e.node) {
        (s.node, s.off)
    } else {
        let mut refn = s.node;
        while let Some(p) = dom::parent(r, refn) {
            if dom::is_inclusive_ancestor(r, p, e.node) {
                break;
            }
            refn = p;
        }
        (dom::parent(r, refn).unwrap_or(refn), dom::index(r, refn) + 1)
    };
    if dom::is_chardata(r, s.node) {
        let len = dom::length(r, s.node);
        dom::replace_data(r, s.node, s.off, len - s.off, "")?;
    }
    for n in remove {
        dom::remove(r, n);
    }
    if dom::is_chardata(r, e.node) {
        dom::replace_data(r, e.node, 0, e.off, "")?;
    }
    set(r, id, bp(new_node, new_off), bp(new_node, new_off));
    Ok(())
}

/// Extract (clone = false) or clone the contents of the range into a new fragment.
/// https://dom.spec.whatwg.org/#concept-range-extract, #concept-range-clone
pub fn extract(r: &mut Root, id: usize, clone: bool) -> Res<N> {
    let (s, e) = (st(r, id), en(r, id));
    extract_points(r, Some(id), s, e, clone)
}

fn extract_points(r: &mut Root, id: Option<usize>, s: Bp, e: Bp, clone: bool) -> Res<N> {
    let frag = dom::create_fragment(r);
    if cmp(r, s, e) != Ordering::Less {
        return Ok(frag);
    }
    if s.node == e.node && dom::is_chardata(r, s.node) {
        let c = dom::clone_shallow(r, s.node);
        let d = dom::sub16(dom::data(r, s.node), s.off, e.off).to_string();
        dom::set_data(r, c, &d);
        dom::append(r, frag, c);
        if !clone {
            dom::replace_data(r, s.node, s.off, e.off - s.off, "")?;
        }
        return Ok(frag);
    }
    let ca = common_ancestor(r, s, e);
    let first_partial = if dom::is_inclusive_ancestor(r, s.node, e.node) {
        None
    } else {
        dom::kids(r, ca).into_iter().find(|&c| partially_contained(r, c, s, e))
    };
    let last_partial = if dom::is_inclusive_ancestor(r, e.node, s.node) {
        None
    } else {
        dom::kids(r, ca).into_iter().rev().find(|&c| partially_contained(r, c, s, e))
    };
    let contained: Vec<N> = dom::kids(r, ca).into_iter().filter(|&c| contained(r, c, s, e)).collect();
    // Doctypes cannot be extracted (none exist natively); skip that check.
    let (new_node, new_off) = if clone || dom::is_inclusive_ancestor(r, s.node, e.node) {
        (s.node, s.off)
    } else {
        let mut refn = s.node;
        while let Some(p) = dom::parent(r, refn) {
            if dom::is_inclusive_ancestor(r, p, e.node) {
                break;
            }
            refn = p;
        }
        (dom::parent(r, refn).unwrap_or(refn), dom::index(r, refn) + 1)
    };
    if let Some(fp) = first_partial {
        if dom::is_chardata(r, fp) {
            let c = dom::clone_shallow(r, fp);
            let len = dom::length(r, s.node);
            let d = dom::sub16(dom::data(r, s.node), s.off, len).to_string();
            dom::set_data(r, c, &d);
            dom::append(r, frag, c);
            if !clone {
                dom::replace_data(r, s.node, s.off, len - s.off, "")?;
            }
        } else {
            let c = dom::clone_shallow(r, fp);
            dom::append(r, frag, c);
            let len = dom::length(r, fp);
            let sub = extract_points(r, None, s, bp(fp, len), clone)?;
            dom::append(r, c, sub);
        }
    }
    for n in contained {
        if clone {
            let c = r.doc.mutate().deep_clone_node(n);
            dom::append(r, frag, c);
        } else {
            dom::append(r, frag, n);
        }
    }
    if let Some(lp) = last_partial {
        if dom::is_chardata(r, lp) {
            let c = dom::clone_shallow(r, lp);
            let d = dom::sub16(dom::data(r, e.node), 0, e.off).to_string();
            dom::set_data(r, c, &d);
            dom::append(r, frag, c);
            if !clone {
                dom::replace_data(r, e.node, 0, e.off, "")?;
            }
        } else {
            let c = dom::clone_shallow(r, lp);
            dom::append(r, frag, c);
            let sub = extract_points(r, None, bp(lp, 0), e, clone)?;
            dom::append(r, c, sub);
        }
    }
    if !clone {
        if let Some(id) = id {
            set(r, id, bp(new_node, new_off), bp(new_node, new_off));
        }
    }
    Ok(frag)
}

/// https://dom.spec.whatwg.org/#concept-node-ensure-pre-insertion-validity (the subset that
/// applies without doctypes).
pub fn pre_insert_check(r: &Root, node: N, parent: N, child: Option<N>) -> Res<()> {
    if !matches!(dom::kind(r, parent), Kind::Document | Kind::Fragment | Kind::Element) {
        return Err(DomErr::HierarchyRequest);
    }
    if dom::is_inclusive_ancestor(r, node, parent) {
        return Err(DomErr::HierarchyRequest);
    }
    if child.is_some_and(|c| dom::parent(r, c) != Some(parent)) {
        return Err(DomErr::NotFound);
    }
    match dom::kind(r, node) {
        Kind::Document | Kind::Other => return Err(DomErr::HierarchyRequest),
        Kind::Text if dom::kind(r, parent) == Kind::Document => return Err(DomErr::HierarchyRequest),
        _ => {}
    }
    Ok(())
}

/// https://dom.spec.whatwg.org/#concept-range-insert
pub fn insert_node(r: &mut Root, id: usize, node: N) -> Res<()> {
    let (s, _) = (st(r, id), en(r, id));
    if dom::kind(r, s.node) == Kind::Comment || (dom::is_text(r, s.node) && dom::parent(r, s.node).is_none()) || s.node == node {
        return Err(DomErr::HierarchyRequest);
    }
    let mut reference = if dom::is_text(r, s.node) { Some(s.node) } else { dom::child_at(r, s.node, s.off) };
    let parent = match reference {
        Some(x) => dom::parent(r, x).ok_or(DomErr::HierarchyRequest)?,
        None => s.node,
    };
    pre_insert_check(r, node, parent, reference)?;
    if dom::is_text(r, s.node) {
        reference = Some(dom::split_text(r, s.node, s.off)?);
    }
    if reference == Some(node) {
        reference = dom::next_sibling(r, node);
    }
    if dom::parent(r, node).is_some() {
        dom::remove(r, node);
    }
    let mut new_off = match reference {
        Some(x) => dom::index(r, x),
        None => dom::length(r, parent),
    };
    new_off += if dom::kind(r, node) == Kind::Fragment { dom::length(r, node) } else { 1 };
    dom::insert_before(r, parent, node, reference);
    let (s, e) = (st(r, id), en(r, id));
    if s == e {
        set(r, id, s, bp(parent, new_off));
    }
    Ok(())
}

/// https://dom.spec.whatwg.org/#dom-range-surroundcontents
pub fn surround(r: &mut Root, id: usize, new_parent: N) -> Res<()> {
    let (s, e) = (st(r, id), en(r, id));
    let ca = common_ancestor(r, s, e);
    if dom::descendants(r, ca).into_iter().any(|n| !dom::is_text(r, n) && partially_contained(r, n, s, e)) {
        return Err(DomErr::InvalidState);
    }
    if matches!(dom::kind(r, new_parent), Kind::Document | Kind::Fragment) {
        return Err(DomErr::InvalidNodeType);
    }
    let frag = extract(r, id, false)?;
    for c in dom::kids(r, new_parent) {
        dom::remove(r, c);
    }
    insert_node(r, id, new_parent)?;
    dom::append(r, new_parent, frag);
    select(r, id, new_parent, false)
}
