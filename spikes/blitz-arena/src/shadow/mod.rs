//! Shadow DOM over Blitz: the logical tree (shadow roots, light and fallback children) kept
//! next to the native composed tree, slot distribution, scoped styles, declarative shadow
//! roots and the HTML fragment serialization algorithm (which needs the logical tree).
use crate::jsdom::detach;
use blitz_dom::{local_name, ns, BaseDocument, LocalName, NodeData, NodeId, QualName};
/// Maps keyed by node ids: foldhash with a fixed seed (fast for u64 keys, the same in every
/// process); std's SipHash was a quarter of `distribute` (Speedometer Lit-Complex profile).
pub(crate) type HashMap<K, V> = std::collections::HashMap<K, V, foldhash::fast::FixedState>;
type HashSet<K> = std::collections::HashSet<K, foldhash::fast::FixedState>;

mod html;
mod slots;
mod styles;
mod template_for;
pub(crate) use template_for::may_patch;
pub use html::native;
pub use slots::after_op;
pub use styles::scope_css;

// Shadow DOM. Blitz has no shadow trees, so the native tree is the *composed* (flat) tree
// that Blitz styles and renders: host > <sarko-shadow-root style=display:contents> > shadow
// content, with each <slot> (display: contents) holding its assigned light nodes (or its
// fallback content). Unassigned light nodes are detached. The logical tree page JS sees is
// kept here and every structural op is translated: light children of hosts and fallback
// children of slots have logical parents/children lists. Shadow <style> text is rewritten to
// approximate scoping (styles.rs).

#[derive(Default)]
pub struct Shadow {
    pub(crate) roots: HashMap<u64, u64>,
    pub(crate) hosts: HashMap<u64, u64>,
    pub(crate) light: HashMap<u64, Vec<u64>>,
    pub(crate) fallback: HashMap<u64, Vec<u64>>,
    pub(crate) lparent: HashMap<u64, u64>,
    /// Scoped shadow <style>s: who carries which piece of which sheet (styles.rs).
    styles: styles::Styles,
    /// shadow root -> its flags (html::CLOSED etc.; DOM "shadow root" mode, delegates focus,
    /// clonable, serializable, declarative, slot assignment). Absent = open, all false.
    pub(crate) flags: HashMap<u64, u32>,
    /// The next innerHTML parse creates declarative shadow roots (setHTMLUnsafe, op 901).
    pub(crate) dsd: bool,
    /// Constructable sheets' text by its hash (op 912): adopted sheets name it instead of
    /// copying it into every shadow root (Reddit: one 248 KB sheet, ~1290 roots).
    // ponytail: never shrinks; drop texts no host adopts when replaceSync churn shows up.
    pub(crate) adopted_text: HashMap<u64, String>,
    /// host -> its adoptedStyleSheets as `<style sarko-adopted=hash>` elements (op 913): native
    /// children of the host outside the logical tree, like the unassigned holder, so page code
    /// neither sees them nor removes them with the root's innerHTML (adopted sheets are not
    /// nodes in the DOM).
    pub(crate) adopted_on: HashMap<u64, Vec<u64>>,
    /// slot -> (host, assigned nodes) as of the last distribution (slots.rs).
    pub(crate) assigned: HashMap<u64, (u64, Vec<u64>)>,
    /// Imperative slot API: slot -> manually assigned nodes, node -> its manual slot.
    pub(crate) manual: HashMap<u64, Vec<u64>>,
    pub(crate) manual_of: HashMap<u64, u64>,
    /// Slots whose assigned nodes changed (HTML "signal a slot change"), and whether the JS
    /// microtask that fires their slotchange events is already queued.
    pub(crate) slot_changes: Vec<u64>,
    pub(crate) slot_signal: bool,
    /// host -> a display:none element under it holding the host's unassigned light children,
    /// so they stay in the native tree (document queries, getElementById) without rendering;
    /// and the reverse map (the holder has no logical parent).
    pub(crate) unassigned: HashMap<u64, u64>,
    pub(crate) holder_of: HashMap<u64, u64>,
}

pub(crate) fn nid(k: u64) -> NodeId {
    NodeId::from_u64(k)
}

impl Shadow {
    pub(crate) fn active(&self) -> bool {
        !self.roots.is_empty()
    }
    pub(crate) fn parent(&self, doc: &BaseDocument, n: NodeId) -> Option<NodeId> {
        if let Some(&p) = self.lparent.get(&n.as_u64()) {
            return Some(nid(p));
        }
        if self.hosts.contains_key(&n.as_u64()) || self.holder_of.contains_key(&n.as_u64()) {
            return None;
        }
        doc.get_node(n)?.parent
    }
    pub(crate) fn list(&self, n: NodeId) -> Option<&Vec<u64>> {
        self.light.get(&n.as_u64()).or_else(|| self.fallback.get(&n.as_u64()))
    }
    pub(crate) fn children(&self, doc: &BaseDocument, n: NodeId) -> Vec<NodeId> {
        match self.list(n) {
            Some(v) => v.iter().map(|&k| nid(k)).collect(),
            None => doc.get_node(n).map(|n| n.children.to_vec()).unwrap_or_default(),
        }
    }
    /// DOM "connected": the shadow-including root is the document.
    pub(crate) fn connected(&self, doc: &BaseDocument, mut n: NodeId) -> bool {
        while let Some(x) = self.parent(doc, n).or_else(|| self.hosts.get(&n.as_u64()).map(|&h| nid(h))) {
            n = x;
        }
        n == doc.root_node().id
    }
    /// Push what follows `n` in a shadow-including preorder walk (its shadow root, then its
    /// logical children) on `stack`, last first.
    pub(crate) fn push_children(&self, doc: &BaseDocument, n: NodeId, stack: &mut Vec<NodeId>) {
        match self.list(n) {
            Some(v) => stack.extend(v.iter().rev().map(|&k| nid(k))),
            None => stack.extend(doc.get_node(n).into_iter().flat_map(|x| x.children.iter().rev().copied())),
        }
        stack.extend(self.roots.get(&n.as_u64()).map(|&r| nid(r)));
    }
    /// The shadow root whose tree logically contains `n`.
    pub(crate) fn tree_root(&self, doc: &BaseDocument, n: NodeId) -> Option<u64> {
        let mut c = Some(n);
        while let Some(x) = c {
            if self.hosts.contains_key(&x.as_u64()) {
                return Some(x.as_u64());
            }
            c = self.parent(doc, x);
        }
        None
    }
    pub(crate) fn host_of_tree(&self, doc: &BaseDocument, n: NodeId) -> Option<u64> {
        self.tree_root(doc, n).map(|r| self.hosts[&r])
    }
    /// `n` is a logical descendant of `scope` (not crossing into or out of shadow trees).
    pub(crate) fn within(&self, doc: &BaseDocument, n: NodeId, scope: NodeId) -> bool {
        let mut c = self.parent(doc, n);
        while let Some(x) = c {
            if x == scope {
                return true;
            }
            c = self.parent(doc, x);
        }
        false
    }
    pub(crate) fn text(&self, doc: &BaseDocument, n: NodeId, out: &mut String) {
        let Some(node) = doc.get_node(n) else { return };
        match &node.data {
            NodeData::Text(t) => out.push_str(&t.content),
            NodeData::Element(_) | NodeData::AnonymousBlock(_) => {
                for c in self.children(doc, n) {
                    self.text(doc, c, out);
                }
            }
            _ => {}
        }
    }
    /// Remove `n` from its logical parent. Returns the host whose distribution changed.
    pub(crate) fn detach(&mut self, doc: &mut BaseDocument, n: NodeId) -> Vec<u64> {
        let k = n.as_u64();
        let mut affected = Vec::new();
        if let Some(p) = self.lparent.remove(&k) {
            if let Some(v) = self.light.get_mut(&p) {
                v.retain(|&x| x != k);
                kids_changed(doc, p);
                affected.push(p);
                // A slot leaving a host's light children also leaves the tree the host is in.
                if has_slot(doc, n) {
                    affected.extend(self.host_of_tree(doc, nid(p)));
                }
            } else if let Some(v) = self.fallback.get_mut(&p) {
                v.retain(|&x| x != k);
                kids_changed(doc, p);
                affected.extend(self.host_of_tree(doc, nid(p)));
            }
        } else if let Some(p) = doc.get_node(n).and_then(|x| x.parent) {
            affected.extend(self.host_of_tree(doc, p));
        }
        let connected = doc.get_node(n).is_some_and(|x| x.flags.is_in_document());
        detach(doc, n);
        // Only a connected subtree can take a carrier out of the document. Without this,
        // building DOM off-document (one detach per inserted node) scans every piece each time.
        if connected && !self.styles.is_empty() {
            self.promote_styles(doc); // the removed subtree may have held a shared style's carrier
        }
        affected
    }
    /// Logical insert of `nodes` into `parent` before `before`. Returns hosts to redistribute.
    pub(crate) fn insert(&mut self, doc: &mut BaseDocument, parent: NodeId, nodes: &[NodeId], before: Option<NodeId>) -> Vec<u64> {
        let mut dirty: Vec<u64> = nodes.iter().flat_map(|&c| self.detach(doc, c)).collect();
        let pk = parent.as_u64();
        let is_host = self.roots.contains_key(&pk);
        if is_host || self.fallback.contains_key(&pk) {
            let list = if is_host { self.light.get_mut(&pk) } else { self.fallback.get_mut(&pk) }.unwrap();
            let at = before.and_then(|b| list.iter().position(|&x| x == b.as_u64())).unwrap_or(list.len());
            list.splice(at..at, nodes.iter().map(|n| n.as_u64()));
            kids_changed(doc, pk);
            for &c in nodes {
                self.lparent.insert(c.as_u64(), pk);
            }
            dirty.extend(if is_host { Some(pk) } else { self.host_of_tree(doc, parent) });
            if is_host && nodes.iter().any(|&c| has_slot(doc, c)) {
                dirty.extend(self.host_of_tree(doc, parent));
            }
        } else {
            let mut m = doc.mutate();
            match before {
                Some(b) if m.doc.get_node(b).is_some_and(|n| n.parent == Some(parent)) => m.insert_nodes_before(b, nodes),
                _ => m.append_children(parent, nodes),
            }
            drop(m);
            if self.active() {
                dirty.extend(self.host_of_tree(doc, parent));
            }
        }
        // A piece without a connected carrier may have just gained one.
        if self.styles.orphaned && doc.get_node(parent).is_some_and(|x| x.flags.is_in_document()) {
            self.promote_styles(doc);
        }
        dirty
    }
    /// Drop every logical child of a host or slot (nodes are detached, not freed).
    pub(crate) fn clear(&mut self, doc: &mut BaseDocument, n: NodeId) {
        let kids = self.children(doc, n);
        for c in kids {
            self.detach(doc, c);
        }
    }
    pub(crate) fn attach(&mut self, doc: &mut BaseDocument, host: NodeId) -> NodeId {
        let hk = host.as_u64();
        if let Some(&r) = self.roots.get(&hk) {
            return nid(r);
        }
        let kids = doc.get_node(host).map(|n| n.children.to_vec()).unwrap_or_default();
        for &c in &kids {
            detach(doc, c);
            self.lparent.insert(c.as_u64(), hk);
        }
        let qn = QualName::new(None, ns!(html), LocalName::from("sarko-shadow-root"));
        let mut m = doc.mutate();
        let r = m.create_element(qn, Vec::new());
        m.set_attribute(r, QualName::new(None, ns!(), local_name!("style")), "display: contents");
        m.append_children(host, &[r]);
        drop(m);
        self.light.insert(hk, kids.iter().map(|c| c.as_u64()).collect());
        self.roots.insert(hk, r.as_u64());
        self.hosts.insert(r.as_u64(), hk);
        r
    }
    /// Keep `rest` (the unassigned light children of `host`, in order) in the host's hidden
    /// holder element.
    fn hold_unassigned(&mut self, doc: &mut BaseDocument, host: u64, rest: &[NodeId]) {
        let holder = match self.unassigned.get(&host) {
            Some(&h) => nid(h),
            None if rest.is_empty() => return,
            None => {
                let mut m = doc.mutate();
                let h = m.create_element(QualName::new(None, ns!(html), LocalName::from("sarko-unassigned")), Vec::new());
                m.set_attribute(h, QualName::new(None, ns!(), local_name!("style")), "display: none");
                m.append_children(nid(host), &[h]);
                drop(m);
                self.unassigned.insert(host, h.as_u64());
                self.holder_of.insert(h.as_u64(), host);
                h
            }
        };
        sync_children(doc, holder, rest);
    }
    /// Recompute slot assignment for `host` and make the native (composed) tree match.
    pub(crate) fn distribute(&mut self, doc: &mut BaseDocument, host: u64) {
        let Some(&rk) = self.roots.get(&host) else { return };
        let rid = nid(rk);
        let in_tree = |sh: &Shadow, doc: &BaseDocument, v: Vec<NodeId>| -> Vec<NodeId> { v.into_iter().filter(|&s| sh.tree_root(doc, s) == Some(rk)).collect() };
        let found = doc.query_selector_all_in(rid, "slot").map(|v| v.to_vec()).unwrap_or_default();
        let slots = in_tree(self, doc, found);
        for &s in &slots {
            let k = s.as_u64();
            if !self.fallback.contains_key(&k) {
                let kids: Vec<u64> = doc.get_node(s).map(|n| n.children.iter().map(|c| c.as_u64()).collect()).unwrap_or_default();
                for &c in &kids {
                    self.lparent.insert(c, k);
                }
                self.fallback.insert(k, kids);
            }
        }
        let mut assigned: HashMap<u64, Vec<NodeId>> = HashMap::default();
        let mut rest: Vec<NodeId> = Vec::new(); // unassigned light children
        let light: &[u64] = self.light.get(&host).map(|v| v.as_slice()).unwrap_or(&[]);
        let slottable = |doc: &BaseDocument, l: u64| doc.get_node(nid(l)).is_some_and(|n| matches!(n.data, NodeData::Element(_) | NodeData::Text(_)));
        if self.flags.get(&rk).is_some_and(|f| f & html::MANUAL_SLOTS != 0) {
            // DOM "find slottables", manual: the slot's manually assigned nodes that are
            // children of the host, in assignment order.
            for &s in &slots {
                let got: Vec<NodeId> = self.manual.get(&s.as_u64()).into_iter().flatten().filter(|&&l| light.contains(&l) && slottable(doc, l)).map(|&l| nid(l)).collect();
                if !got.is_empty() {
                    assigned.insert(s.as_u64(), got);
                }
            }
            let taken: HashSet<NodeId> = assigned.values().flatten().copied().collect();
            for &l in light {
                if !taken.contains(&nid(l)) {
                    rest.push(nid(l));
                }
            }
        } else {
            let names: Vec<String> = slots.iter().map(|&s| doc.get_node(s).and_then(|n| n.attr(local_name!("name"))).unwrap_or("").to_string()).collect();
            for &l in light {
                let name = doc.get_node(nid(l)).and_then(|n| n.attr(LocalName::from("slot"))).unwrap_or("");
                match names.iter().position(|x| x == name) {
                    Some(i) if slottable(doc, l) => assigned.entry(slots[i].as_u64()).or_default().push(nid(l)),
                    _ => rest.push(nid(l)),
                }
            }
        }
        self.note_assignment(host, &slots, &assigned);
        self.hold_unassigned(doc, host, &rest);
        for &s in &slots {
            let want: Vec<NodeId> = match assigned.get(&s.as_u64()) {
                Some(v) => v.clone(),
                None => self.fallback[&s.as_u64()].iter().map(|&k| nid(k)).collect(),
            };
            sync_children(doc, s, &want);
            styles::mark_assigned(doc, s, assigned.contains_key(&s.as_u64()));
        }
        // Approximate style scoping for <style> elements of this shadow tree (styles.rs).
        let found = doc.query_selector_all_in(rid, "style").map(|v| v.to_vec()).unwrap_or_default();
        let mut styles = in_tree(self, doc, found);
        // Not the adopted sheets of hosts inside this tree (their `<style>` is a light child of
        // that host): scoped here they reached the whole tree (an icon's `span` rule painted
        // every span of DevTools).
        styles.retain(|&n| doc.get_node(n).is_some_and(|x| x.attr(LocalName::from(styles::ADOPTED)).is_none()));
        // Adopted sheets cascade after the tree's own <style>s (CSSOM "final CSS style sheets").
        styles.extend(self.adopted_on.get(&host).into_iter().flatten().map(|&k| nid(k)).filter(|&n| doc.get_node(n).is_some()));
        self.scope_styles(doc, host, rid, &styles);
    }
}

/// Make `parent`'s children exactly `want`, in order, moving only the nodes out of place. A
/// moved subtree restyles in full; re-appending every child on each change restyled Reddit's
/// whole page (~7000 elements in one slot) whenever one more light child was assigned.
fn sync_children(doc: &mut BaseDocument, parent: NodeId, want: &[NodeId]) {
    let have = doc.get_node(parent).map(|n| n.children.to_vec()).unwrap_or_default();
    if have == want {
        return;
    }
    let keep: HashSet<NodeId> = want.iter().copied().collect();
    for &c in have.iter().filter(|c| !keep.contains(c)) {
        detach(doc, c);
    }
    for (i, &w) in want.iter().enumerate() {
        if doc.get_node(parent).and_then(|n| n.children.get(i)) == Some(&w) {
            continue;
        }
        detach(doc, w);
        let anchor = doc.get_node(parent).and_then(|n| n.children.get(i).copied());
        let mut m = doc.mutate();
        match anchor {
            Some(a) => m.insert_nodes_before(a, &[w]),
            None => m.append_children(parent, &[w]),
        }
    }
}

/// A logical child list changed, which the native tree does not show: refresh the live
/// childNodes / children script holds (jsdom::flush_kids) and the live collections.
fn kids_changed(doc: &mut BaseDocument, parent: u64) {
    doc.sarko_kids_changed.push(nid(parent));
    doc.tree_gen = doc.tree_gen.wrapping_add(1);
}

/// `n` is a slot or has slot descendants (native subtree).
fn has_slot(doc: &BaseDocument, n: NodeId) -> bool {
    doc.get_node(n).and_then(|x| x.element_data()).is_some_and(|e| &*e.name.local == "slot") || doc.query_selector_all_in(n, "slot").is_ok_and(|v| !v.is_empty())
}
