//! Slots and events across shadow boundaries: assigned nodes, the imperative slot API,
//! slotchange signals, and the event path with retargeting.
//! https://dom.spec.whatwg.org/#find-slotables  https://dom.spec.whatwg.org/#signal-a-slot-change
//! https://dom.spec.whatwg.org/#concept-event-dispatch  https://dom.spec.whatwg.org/#retarget
//!
//! Ops (webstd/shadow.js): 906 event path, 907 assigned nodes of a slot, 908 slot.assign,
//! 909 assigned slot of a node, 910 take the signalled slots.

use super::html::CLOSED;
use super::{nid, Shadow};
use crate::engine::Root;
use crate::js::{self, Arg, Ret};
use blitz_dom::{BaseDocument, NodeId};
use std::collections::HashMap;

impl Shadow {
    /// Record the assignment `distribute` computed for `host` and signal the slots whose
    /// assigned nodes changed (including slots that left the host's tree).
    pub(crate) fn note_assignment(&mut self, host: u64, slots: &[NodeId], assigned: &HashMap<u64, Vec<NodeId>>) {
        let mut changed = Vec::new();
        for &s in slots {
            let now: Vec<u64> = assigned.get(&s.as_u64()).map(|v| v.iter().map(|n| n.as_u64()).collect()).unwrap_or_default();
            let before = self.assigned.get(&s.as_u64()).map_or(&[][..], |(_, v)| &v[..]);
            if before != &now[..] {
                changed.push(s.as_u64());
            }
            if now.is_empty() {
                self.assigned.remove(&s.as_u64());
            } else {
                self.assigned.insert(s.as_u64(), (host, now));
            }
        }
        let gone: Vec<u64> = self.assigned.iter().filter(|(k, (h, _))| *h == host && !slots.iter().any(|s| s.as_u64() == **k)).map(|(k, _)| *k).collect();
        for k in gone {
            self.assigned.remove(&k);
            changed.push(k);
        }
        for k in changed {
            if !self.slot_changes.contains(&k) {
                self.slot_changes.push(k);
            }
        }
    }

    /// The slot `n` is assigned to.
    fn slot_of(&self, n: u64) -> Option<u64> {
        let p = *self.lparent.get(&n)?;
        self.roots.contains_key(&p).then_some(())?;
        self.assigned.iter().find(|(_, (h, v))| *h == p && v.contains(&n)).map(|(s, _)| *s)
    }

    fn closed(&self, root: u64) -> bool {
        self.flags.get(&root).is_some_and(|f| f & CLOSED != 0)
    }

    /// Composed-tree parent for the event path: the assigned slot of a slotted node, the host
    /// of a shadow root, else the (logical) parent.
    fn event_parent(&self, doc: &BaseDocument, n: NodeId) -> Option<NodeId> {
        if let Some(&h) = self.hosts.get(&n.as_u64()) {
            return Some(nid(h));
        }
        if let Some(s) = self.slot_of(n.as_u64()) {
            return Some(nid(s));
        }
        self.parent(doc, n)
    }

    /// `root` is a shadow-including inclusive ancestor of `b`.
    fn shadow_contains(&self, doc: &BaseDocument, root: u64, b: NodeId) -> bool {
        let mut x = Some(b);
        while let Some(n) = x {
            match self.tree_root(doc, n) {
                Some(r) if r == root => return true,
                Some(r) => x = Some(nid(self.hosts[&r])),
                None => return false,
            }
        }
        false
    }

    /// DOM "retarget A against B".
    fn retarget(&self, doc: &BaseDocument, mut a: NodeId, b: NodeId) -> NodeId {
        while let Some(r) = self.tree_root(doc, a) {
            if self.shadow_contains(doc, r, b) {
                break;
            }
            a = nid(self.hosts[&r]);
        }
        a
    }

    /// Event path of `target` per DOM dispatch: items, the event target and relatedTarget
    /// seen at each item, flags (1 root of a closed tree, 2 slot in a closed tree, 8 the struct
    /// has its own shadow-adjusted target: the target, or a host reached from its shadow tree),
    /// and the target / relatedTarget left on the event after dispatch (None: cleared, inside a
    /// shadow tree). None overall: the event is not dispatched (its relatedTarget retargets
    /// to the target itself).
    #[allow(clippy::type_complexity)]
    pub(crate) fn event_path(&self, doc: &BaseDocument, target: NodeId, composed: bool, related: Option<NodeId>) -> Option<(Vec<NodeId>, Vec<NodeId>, Vec<Option<NodeId>>, Vec<u8>, Option<NodeId>, Option<NodeId>)> {
        let rel_at = |item: NodeId| related.map(|r| self.retarget(doc, r, item));
        if related.is_some_and(|r| r != target) && rel_at(target) == Some(target) {
            return None;
        }
        let first_root = self.tree_root(doc, target);
        let (mut items, mut targets, mut rels, mut flags) = (vec![target], vec![target], vec![rel_at(target)], vec![8u8]);
        let mut slottable = self.slot_of(target.as_u64()).is_some();
        let (mut n, mut tgt) = (target, target);
        loop {
            if !composed && first_root == Some(n.as_u64()) {
                break;
            }
            let Some(p) = self.event_parent(doc, n) else { break };
            let rel = rel_at(p);
            // DOM dispatch 5.9: a parent in the target's scope is appended; else the path ends
            // at the relatedTarget; else the parent becomes the (adjusted) target.
            let in_scope = self.tree_root(doc, tgt).is_none_or(|r| self.shadow_contains(doc, r, p));
            if !in_scope && rel == Some(p) {
                break;
            }
            let mut f = 0;
            if std::mem::take(&mut slottable) && self.tree_root(doc, p).is_some_and(|r| self.closed(r)) {
                f |= 2;
            }
            if self.hosts.contains_key(&p.as_u64()) && self.closed(p.as_u64()) {
                f |= 1;
            }
            if !in_scope {
                f |= 8;
                tgt = p;
            }
            items.push(p);
            targets.push(tgt);
            rels.push(rel);
            flags.push(f);
            n = p;
        }
        let last = (0..items.len()).rev().find(|&i| flags[i] & 8 != 0).unwrap_or(0);
        let last_rel = rels[last];
        let clear = self.tree_root(doc, tgt).is_some() || last_rel.is_some_and(|r| self.tree_root(doc, r).is_some());
        let (after, after_rel) = if clear { (None, None) } else { (Some(tgt), last_rel) };
        Some((items, targets, rels, flags, after, after_rel))
    }

    /// HTMLSlotElement.assign(...nodes).
    fn assign(&mut self, doc: &mut BaseDocument, slot: u64, nodes: &[u64]) {
        let mut hosts: Vec<u64> = Vec::new();
        for n in self.manual.remove(&slot).unwrap_or_default() {
            self.manual_of.remove(&n);
        }
        let mut set: Vec<u64> = Vec::new();
        for &n in nodes {
            if let Some(old) = self.manual_of.insert(n, slot) {
                if old != slot {
                    if let Some(v) = self.manual.get_mut(&old) {
                        v.retain(|&x| x != n);
                    }
                    hosts.extend(self.host_of_tree(doc, nid(old)));
                }
            }
            if !set.contains(&n) {
                set.push(n);
            }
        }
        self.manual.insert(slot, set);
        hosts.extend(self.host_of_tree(doc, nid(slot)));
        hosts.dedup();
        for h in hosts {
            self.distribute(doc, h);
        }
    }
}

/// After a native op (jsdom.rs dispatcher, attribute setters): queue the JS microtask that
/// fires slotchange events, once per batch.
pub fn after_op(p: *mut Root) {
    // SAFETY: called with the live Root of the realm that just ran a native op.
    let r = unsafe { &mut *p };
    if r.js.shadow.slot_changes.is_empty() || r.js.shadow.slot_signal || !r.js.has_ctx() {
        return;
    }
    r.js.shadow.slot_signal = true;
    js::call(r.js.ctx as *mut js::Context, "__sarko_slotchange", 0.0, None);
}

fn ids(v: impl IntoIterator<Item = NodeId>) -> Vec<f64> {
    v.into_iter().map(crate::jsdom::to_js).collect()
}

pub fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    // SAFETY: the dispatcher passes the live Root of the realm making the call.
    let r = unsafe { &mut *p };
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    let doc: &mut BaseDocument = &mut r.doc;
    let sh = &mut r.js.shadow;
    let node = |doc: &BaseDocument, i: usize| crate::jsdom::id_of(arg(i)).filter(|&n| doc.get_node(n).is_some());
    match op {
        906 => {
            // Args: target, composed, relatedTarget (or -1). Without shadow roots: [n, ancestors..].
            let Some(t) = node(doc, 0) else { return Ret::List(Vec::new()) };
            if !sh.active() {
                let mut out = Vec::new();
                let mut c = Some(t);
                while let Some(x) = c {
                    out.push(x);
                    c = doc.get_node(x).and_then(|n| n.parent);
                }
                let mut v = vec![out.len() as f64];
                v.extend(ids(out));
                return Ret::List(v);
            }
            // [n, items.., targets.., flags.., after, relatedTargets.. (n), afterRelated], or [-2]
            // when the event is not dispatched.
            let related = node(doc, 2);
            let Some((items, targets, rels, flags, after, after_rel)) = sh.event_path(doc, t, arg(1).int() != 0, related) else { return Ret::List(vec![-2.0]) };
            let mut v = vec![items.len() as f64];
            v.extend(ids(items));
            v.extend(ids(targets));
            v.extend(flags.iter().map(|&f| f as f64));
            v.push(after.map_or(-1.0, crate::jsdom::to_js));
            v.extend(rels.iter().map(|r| r.map_or(-1.0, crate::jsdom::to_js)));
            v.push(after_rel.map_or(-1.0, crate::jsdom::to_js));
            Ret::List(v)
        }
        907 => {
            let s = node(doc, 0).map_or(0, |n| n.as_u64());
            Ret::List(sh.assigned.get(&s).map(|(_, v)| ids(v.iter().map(|&k| nid(k)))).unwrap_or_default())
        }
        908 => {
            let Some(s) = node(doc, 0) else { return Ret::Undef };
            let list: Vec<u64> = arg(1).str().split(',').filter_map(|x| x.parse::<u64>().ok()).collect();
            sh.assign(doc, s.as_u64(), &list);
            r.js.dirty = true;
            Ret::Undef
        }
        909 => {
            // arg1 = 1: "find a slot" with open: null when the slot is in a closed tree.
            let Some(n) = node(doc, 0) else { return Ret::Num(-1.0) };
            match sh.slot_of(n.as_u64()) {
                Some(s) if arg(1).int() != 0 && sh.tree_root(doc, nid(s)).is_some_and(|rt| sh.closed(rt)) => Ret::Num(-1.0),
                Some(s) => Ret::Num(crate::jsdom::to_js(nid(s))),
                None => Ret::Num(-1.0),
            }
        }
        910 => {
            sh.slot_signal = false;
            Ret::List(ids(std::mem::take(&mut sh.slot_changes).into_iter().map(nid)))
        }
        _ => Ret::Throw(format!("unknown native op {op}")),
    }
}
